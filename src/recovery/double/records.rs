//! Each double-parity record can be located and checked independently.
use super::super::ProtectionLevel;
use super::{PIECE, STRIPE_BYTES, stripe_len};
use anyhow::{Result, ensure};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};

const MAGIC: &[u8; 8] = &ProtectionLevel::Double.header();
const HEADER: usize = 57;
pub(super) type Hash = [u8; 32];

pub(super) struct Record {
    pub hashes: Vec<Hash>,
    pub parity: Vec<u8>,
}

impl Record {
    pub fn write(
        &self,
        dest: &mut impl Write,
        kind: u8,
        stripe: u64,
        length: u64,
        hash: Hash,
    ) -> Result<()> {
        let mut digest = Sha256::new();
        for field in [
            MAGIC.as_slice(),
            &[kind],
            &stripe.to_le_bytes(),
            &length.to_le_bytes(),
            &hash,
            self.hashes.as_flattened(),
            &self.parity,
        ] {
            digest.update(field);
            dest.write_all(field)?;
        }
        dest.write_all(&digest.finalize())?;
        Ok(())
    }
}

struct Frame {
    stripe: u64,
    kind: u8,
    hash: Hash,
    record: Record,
}

// Invalid candidates are skipped. Propagate actual I/O errors.
fn candidate(reader: &mut impl Read, available: u64, length: u64) -> Result<Option<Frame>> {
    if available < HEADER as u64 {
        return Ok(None);
    }
    let mut header = [0; HEADER];
    reader.read_exact(&mut header[..8])?;
    if &header[..8] != MAGIC {
        return Ok(None);
    }
    reader.read_exact(&mut header[8..])?;
    let kind = header[8];
    let stripe = u64::from_le_bytes(header[9..17].try_into()?);
    if !matches!(kind, b'P' | b'Q')
        || stripe >= length.div_ceil(STRIPE_BYTES)
        || header[17..25] != length.to_le_bytes()
    {
        return Ok(None);
    }
    // Never use an unchecked size or offset from a damaged header.
    let size = stripe_len(length, stripe);
    let count = size.div_ceil(PIECE);
    let width = size.min(PIECE);
    if available < (HEADER + count * 32 + width + 32) as u64 {
        return Ok(None);
    }
    let mut hashes = vec![[0; 32]; count];
    let mut parity = vec![0; width];
    let mut checksum = [0; 32];
    reader.read_exact(hashes.as_flattened_mut())?;
    reader.read_exact(&mut parity)?;
    reader.read_exact(&mut checksum)?;
    let actual = Sha256::new()
        .chain_update(header)
        .chain_update(hashes.as_flattened())
        .chain_update(&parity)
        .finalize();
    if actual[..] != checksum {
        return Ok(None);
    }
    Ok(Some(Frame {
        stripe,
        kind,
        hash: header[25..].try_into()?,
        record: Record { hashes, parity },
    }))
}

// Store two offsets per stripe in a temporary file so reordered records
// don't require keeping the sidecar or a growing index in memory.
pub(super) struct Index {
    offsets: File,
    pub hash: Hash,
    end: u64,
    length: u64,
}

fn slot(stripe: u64, kind: u8) -> u64 {
    stripe * 16 + if kind == b'P' { 0 } else { 8 }
}

fn offset_at(file: &mut File, slot: u64) -> Result<u64> {
    file.seek(SeekFrom::Start(slot))?;
    let mut bytes = [0; 8];
    file.read_exact(&mut bytes)?;
    Ok(u64::from_le_bytes(bytes))
}

impl Index {
    pub fn scan(
        sidecar: &mut File,
        length: u64,
        expected: Option<Hash>,
        progress: &mut dyn FnMut(u64, u64) -> Result<()>,
    ) -> Result<Self> {
        let end = sidecar.metadata()?.len();
        sidecar.rewind()?;
        let mut reader = BufReader::new(sidecar);
        let mut offsets = tempfile::tempfile()?;
        offsets.set_len(length.div_ceil(STRIPE_BYTES) * 16)?;
        let mut identity = None;
        let mut pos = 0;
        progress(0, end)?;
        let mut reported = 0;
        while end.saturating_sub(pos) >= HEADER as u64 {
            if pos - reported >= super::PIECE as u64 {
                progress(pos, end)?;
                reported = pos;
            }
            let bytes = reader.fill_buf()?;
            ensure!(!bytes.is_empty(), "Sidecar changed during recovery");
            let skip = bytes
                .iter()
                .position(|&b| b == MAGIC[0])
                .unwrap_or(bytes.len());
            if skip > 0 {
                reader.consume(skip);
                pos += skip as u64;
                continue;
            }
            // Avoid a file seek for every stray 'C' in a damaged payload.
            if bytes.len() >= MAGIC.len() && !bytes.starts_with(MAGIC) {
                reader.consume(1);
                pos += 1;
                continue;
            }
            if let Some(frame) = candidate(&mut reader, end - pos, length)? {
                ensure!(
                    expected.is_none_or(|hash| hash == frame.hash),
                    "Recovered archive SHA-256 mismatch"
                );
                ensure!(
                    identity.get_or_insert(frame.hash) == &frame.hash,
                    "Mixed CDLAP archive hashes"
                );
                let slot = slot(frame.stripe, frame.kind);
                ensure!(
                    offset_at(&mut offsets, slot)? == 0,
                    "Duplicate CDLAP record"
                );
                offsets.seek(SeekFrom::Start(slot))?;
                offsets.write_all(&(pos + 1).to_le_bytes())?;
                pos = reader.stream_position()?;
            } else {
                // A deletion may put the next marker inside the failed candidate.
                pos += 1;
                reader.seek(SeekFrom::Start(pos))?;
            }
        }
        progress(end, end)?;
        let hash = identity
            .ok_or_else(|| anyhow::anyhow!("No valid CDLAP records for this archive length"))?;
        Ok(Self {
            offsets,
            hash,
            end,
            length,
        })
    }

    pub fn read(&mut self, sidecar: &mut File, stripe: u64, kind: u8) -> Result<Option<Record>> {
        let offset = offset_at(&mut self.offsets, slot(stripe, kind))?;
        if offset == 0 {
            return Ok(None);
        }
        sidecar.seek(SeekFrom::Start(offset - 1))?;
        let frame = candidate(sidecar, self.end - (offset - 1), self.length)?
            .filter(|f| f.stripe == stripe && f.kind == kind && f.hash == self.hash)
            .ok_or_else(|| anyhow::anyhow!("CDLAP record changed during recovery"))?;
        Ok(Some(frame.record))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_and_checksum_cross_buffer_boundaries() -> Result<()> {
        let hash = [5; 32];
        let record = Record {
            hashes: vec![[9; 32]],
            parity: MAGIC.to_vec(),
        };
        let capacity = BufReader::new(std::io::empty()).capacity();
        for split in [1, 7, HEADER + 32 + 8 + 1, HEADER + 32 + 8 + 31] {
            let mut file = tempfile::tempfile()?;
            file.write_all(&vec![0; capacity - split])?;
            record.write(&mut file, b'Q', 0, 8, hash)?;
            let mut index = Index::scan(&mut file, 8, Some(hash), &mut |_, _| Ok(()))?;
            assert!(index.read(&mut file, 0, b'P')?.is_none());
            assert_eq!(index.read(&mut file, 0, b'Q')?.unwrap().parity, MAGIC);
        }
        Ok(())
    }
}
