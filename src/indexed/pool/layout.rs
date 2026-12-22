//! Decode and validate the sector map before serving reads from data pages.
use std::fs::File;
use std::io::{BufReader, Read};

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};

use super::{Index, PoolStats, REFERENCE, Reader, Slot};
use crate::indexed::{Block, MAX_INDEX, stored_bytes, verify_block};
use crate::sector::{Encoding, SIZE, SYNC, Sector};

struct Record {
    header: Header,
    slot: Slot,
}

// Only omit a sync pattern after comparing its bytes. Older archives can
// contain arbitrary headers, even on references to otherwise identical data.
enum Header {
    Literal,
    Standard { tag: Encoding, tail: [u8; 12] },
    Unusual { tag: Encoding, index: u32 },
}

impl Header {
    fn read(data: &mut impl Read, tag: Encoding, unusual: &mut Vec<[u8; 24]>) -> Result<Self> {
        let len = tag.header_len();
        if len == 0 {
            return Ok(Self::Literal);
        }
        let mut bytes = [0; 24];
        data.read_exact(&mut bytes[..len])?;
        if bytes.starts_with(&SYNC) {
            let mut tail = [0; 12];
            tail.copy_from_slice(&bytes[SYNC.len()..]);
            Ok(Self::Standard { tag, tail })
        } else {
            let index = unusual.len().try_into()?;
            unusual.push(bytes);
            Ok(Self::Unusual { tag, index })
        }
    }

    fn restore(&self, sector: &mut Sector, unusual: &[[u8; 24]]) -> Encoding {
        match *self {
            Self::Literal => Encoding::Literal,
            Self::Standard { tag, tail } => {
                sector[..SYNC.len()].copy_from_slice(&SYNC);
                let n = tag.header_len() - SYNC.len();
                sector[SYNC.len()..tag.header_len()].copy_from_slice(&tail[..n]);
                tag
            }
            Self::Unusual { tag, index } => {
                let n = tag.header_len();
                sector[..n].copy_from_slice(&unusual[index as usize][..n]);
                tag
            }
        }
    }
}

pub(super) struct Layout {
    records: Vec<Record>,
    unusual: Vec<[u8; 24]>,
}

// Hash decoded chunks before buffering the small reads for individual fields.
struct LayoutReader<R> {
    decoder: R,
    hash: Sha256,
    bytes: usize,
}

impl<R: Read> Read for LayoutReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.decoder.read(buf)?;
        self.hash.update(&buf[..n]);
        self.bytes += n;
        Ok(n)
    }
}

impl Layout {
    pub(super) fn slots(&self) -> impl Iterator<Item = Slot> + '_ {
        self.records.iter().map(|record| record.slot)
    }
}

impl Index {
    pub(super) fn load_layout(
        &self,
        file: &mut File,
        count: usize,
        stats: &mut PoolStats,
    ) -> Result<Layout> {
        let Some(block) = &self.layout else {
            return self.records(&[][..], count, stats);
        };
        ensure!(block.raw as usize >= count, "Truncated sector layout");
        let stored = stored_bytes(file, block)?;
        let mut decoder = zstd::Decoder::with_buffer(stored.as_slice())?;
        // Bound the streaming decoder's history by the format's layout limit.
        decoder.window_log_max(MAX_INDEX.ilog2())?;
        let mut input = BufReader::new(LayoutReader {
            decoder: decoder.take(u64::from(block.raw) + 1),
            hash: Sha256::new(),
            bytes: 0,
        });
        let layout = match self.records(&mut input, count, stats) {
            Ok(layout) => layout,
            // Zstd frames can advertise a window larger than their entire
            // output. The original bulk decoder uses the bounded output as
            // history and can still read these without a large window.
            Err(error) if error.is::<std::io::Error>() => {
                drop(input);
                let raw = zstd::bulk::decompress(&stored, block.raw as usize)?;
                let raw = verify_block(block, raw)?;
                return self.records(raw.as_slice(), count, stats);
            }
            Err(error) => return Err(error),
        };
        let checked = input.into_inner();
        ensure!(
            checked.bytes == block.raw as usize
                && format!("{:x}", checked.hash.finalize()) == block.sha256,
            "Block SHA-256 mismatch"
        );
        Ok(layout)
    }

    fn records(&self, mut data: impl Read, count: usize, stats: &mut PoolStats) -> Result<Layout> {
        let per_page = usize::from(self.page_sectors);
        // A reference names the ordinal of a unique payload. Keep just the
        // first record's position while loading, then discard this lookup.
        let mut first_uses: Vec<u32> = Vec::with_capacity(count);
        let mut records: Vec<Record> = Vec::with_capacity(count);
        let mut unusual = Vec::new();
        let mut offset = 0;
        let mut reused_bytes = 0;
        for _ in 0..count {
            let mut byte = [0];
            data.read_exact(&mut byte)?;
            let tag = match byte[0] & !REFERENCE {
                0 => Encoding::Literal,
                1 => Encoding::Mode1,
                2 => Encoding::Form1,
                3 => Encoding::Form2,
                _ => anyhow::bail!("Invalid sector tag"),
            };
            let header = Header::read(&mut data, tag, &mut unusual)?;
            let length = tag.stored_len() - tag.header_len();
            let slot = if byte[0] & REFERENCE != 0 {
                let mut id = [0; 4];
                data.read_exact(&mut id)?;
                let first = *first_uses
                    .get(u32::from_le_bytes(id) as usize)
                    .context("Unknown payload")?;
                let slot = records[first as usize].slot;
                ensure!(usize::from(slot.length) == length, "Wrong payload length");
                reused_bytes += length as u64;
                slot
            } else {
                let page = first_uses.len() / per_page;
                let size = self.pages.get(page).context("Missing page")?.raw as usize;
                let slot = Slot {
                    page: page.try_into()?,
                    offset: offset.try_into()?,
                    length: length.try_into()?,
                };
                first_uses.push(records.len().try_into()?);
                offset += length;
                ensure!(offset <= size, "Payload outside page");
                if first_uses.len().is_multiple_of(per_page) {
                    ensure!(offset == size, "Unused page bytes");
                    offset = 0;
                }
                slot
            };
            records.push(Record { header, slot });
        }
        ensure!(
            first_uses.len().div_ceil(per_page) == self.pages.len(),
            "Unused pages"
        );
        if offset != 0 {
            ensure!(
                Some(offset) == self.pages.last().map(|p| p.raw as usize),
                "Unused final page bytes"
            );
        }
        ensure!(data.read(&mut [0])? == 0, "Trailing layout bytes");
        stats.references = count - first_uses.len();
        stats.reused_bytes = reused_bytes;
        stats.record_bytes =
            records.capacity() * size_of::<Record>() + unusual.capacity() * size_of::<[u8; 24]>();
        Ok(Layout { records, unusual })
    }
}

impl Reader {
    pub(super) fn sector(
        &mut self,
        pages: &[Block],
        layout: &Layout,
        position: usize,
        batch: Option<&mut super::parallel::PageBatch>,
    ) -> Result<Sector> {
        let record = &layout.records[position];
        let slot = record.slot;
        let page = slot.page as usize;
        let bytes = match batch {
            Some(batch) => self.block_with(&pages[page], |reader| {
                let upcoming = layout.records[position + 1..]
                    .iter()
                    .map(|r| r.slot.page as usize);
                batch.decode(reader, pages, page, upcoming)
            })?,
            None => self.block(&pages[page])?,
        };
        let offset = slot.offset as usize;
        let mut sector = [0; SIZE];
        let tag = record.header.restore(&mut sector, &layout.unusual);
        sector[tag.header_len()..tag.stored_len()]
            .copy_from_slice(&bytes[offset..offset + usize::from(slot.length)]);
        tag.rebuild(&mut sector);
        Ok(sector)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blocks::Kind;
    use std::io::Write;

    #[test]
    fn headers_keep_every_byte_and_reject_truncation() -> Result<()> {
        assert!(size_of::<Record>() <= 28);
        let mut unusual = Vec::new();
        for tag in [Encoding::Mode1, Encoding::Form1, Encoding::Form2] {
            let mut raw = std::array::from_fn::<_, 24, _>(|i| i as u8);
            raw[..SYNC.len()].copy_from_slice(&SYNC);
            for changed in [false, true] {
                if changed {
                    raw[5] ^= 1;
                }
                let prefix = &raw[..tag.header_len()];
                let mut input = prefix;
                let header = Header::read(&mut input, tag, &mut unusual)?;
                assert!(input.is_empty());
                let mut sector = [0; SIZE];
                assert_eq!(header.restore(&mut sector, &unusual), tag);
                assert_eq!(&sector[..prefix.len()], prefix);
                assert!(Header::read(&mut &prefix[1..], tag, &mut unusual).is_err());
            }
        }
        assert_eq!(unusual.len(), 3);
        Ok(())
    }

    #[test]
    fn streamed_layout_checks_length_hash_and_frame_end() -> Result<()> {
        // Cross multiple buffer boundaries with references to one literal.
        let count = 5000;
        let mut raw = vec![0];
        for _ in 1..count {
            raw.extend([REFERENCE, 0, 0, 0, 0]);
        }
        let stored = zstd::bulk::compress(&raw, 1)?;
        let block = Block {
            offset: 0,
            stored: stored.len().try_into()?,
            raw: raw.len().try_into()?,
            kind: Kind::Zstd,
            crc: crc32fast::hash(&stored),
            sha256: format!("{:x}", Sha256::digest(&raw)),
        };
        let load = |bytes: &[u8], layout: Block| -> Result<Layout> {
            let mut file = tempfile::tempfile()?;
            file.write_all(bytes)?;
            let index = Index {
                page_sectors: 1,
                pages: vec![Block {
                    raw: SIZE as u32,
                    ..block.clone()
                }],
                files: vec![],
                layout: Some(layout),
            };
            index.load_layout(&mut file, count, &mut PoolStats::default())
        };
        assert_eq!(load(&stored, block.clone())?.records.len(), count);
        // A frame with a 64 MiB window, no content size and one raw block.
        let mut wide = vec![0x28, 0xb5, 0x2f, 0xfd, 0, 0x80];
        wide.extend(&((block.raw << 3) | 1).to_le_bytes()[..3]);
        wide.extend(&raw);
        let mut compatible = block.clone();
        compatible.stored = wide.len().try_into()?;
        compatible.crc = crc32fast::hash(&wide);
        assert_eq!(load(&wide, compatible)?.records.len(), count);
        for len in [block.raw - 1, block.raw + 1] {
            let mut wrong = block.clone();
            wrong.raw = len;
            assert!(load(&stored, wrong).is_err());
        }
        let mut wrong = block.clone();
        wrong.sha256.clear();
        assert!(load(&stored, wrong).is_err());
        let mut wrong = block.clone();
        wrong.crc ^= 1;
        assert!(load(&stored, wrong).is_err());
        // A second frame must not hide extra output behind the declared length.
        let mut extra = stored;
        extra.extend(zstd::bulk::compress(&[0], 1)?);
        let mut wrong = block.clone();
        wrong.stored = extra.len().try_into()?;
        wrong.crc = crc32fast::hash(&extra);
        assert!(load(&extra, wrong).is_err());
        Ok(())
    }

    #[test]
    fn layout_rejects_unreachable_bytes_and_invalid_references() -> Result<()> {
        let index = Index {
            page_sectors: 2,
            pages: vec![Block {
                offset: 8,
                stored: 10,
                raw: SIZE as u32,
                kind: Kind::Zstd,
                crc: 0,
                sha256: String::new(),
            }],
            files: vec![],
            layout: None,
        };
        let parse = |bytes: &[u8], count| index.records(bytes, count, &mut PoolStats::default());
        assert!(parse(&[0, REFERENCE, 0, 0, 0, 0], 2).is_ok());
        assert!(parse(&[REFERENCE, 0, 0, 0, 0], 1).is_err());
        assert!(parse(&[0, REFERENCE, 1, 0, 0, 0], 2).is_err());
        assert!(parse(&[0, REFERENCE, 0], 2).is_err());
        assert!(parse(&[0, 0], 2).is_err());
        assert!(parse(&[0, 0], 1).is_err());
        assert!(parse(&[1; 17], 1).is_err());
        assert!(parse(&[4], 1).is_err());
        let mut wrong_size = vec![0; 22];
        wrong_size[1] = REFERENCE | Encoding::Mode1 as u8;
        assert!(parse(&wrong_size, 2).is_err());
        Ok(())
    }
}
