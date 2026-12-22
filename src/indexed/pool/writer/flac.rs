//! Batch independent FLAC streams and share blocks only after comparing PCM bytes.
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use anyhow::Result;
use sha2::{Digest, Sha256};

use super::{Run, store, store_hashed};
use crate::blocks::{self, Kind};
use crate::compression::Settings;
use crate::indexed::Block;
use crate::sector::SIZE;

struct AudioCandidate {
    path: PathBuf,
    start: u64,
    block: Block,
}

impl AudioCandidate {
    // A digest is a lookup key. Only identical source bytes may share storage.
    fn matches(&self, raw: &[u8]) -> Result<bool> {
        if self.block.raw as usize != raw.len() {
            return Ok(false);
        }
        let mut source = File::open(&self.path)?;
        source.seek(SeekFrom::Start(self.start))?;
        let mut other = vec![0; raw.len()];
        source.read_exact(&mut other)?;
        Ok(other == raw)
    }
}

pub(super) struct FlacWriter {
    sectors_per_block: usize,
    workers: usize,
    seen: Option<HashMap<[u8; 32], AudioCandidate>>,
}

impl FlacWriter {
    pub(super) fn new(settings: &Settings) -> Self {
        Self {
            sectors_per_block: settings.audio_sectors.into(),
            workers: settings.flac_workers,
            seen: settings.reuse_audio.then(HashMap::new),
        }
    }

    fn blocks_per_worker(&self) -> usize {
        // Smaller parallel batches keep cancellation checks frequent even
        // with six workers. Keep complete blocks and the serial trial limits.
        let bytes = if self.workers > 1 {
            blocks::MAX_BYTES / 2
        } else {
            blocks::MAX_BYTES
        };
        (bytes / (self.sectors_per_block * SIZE)).clamp(1, 128)
    }

    pub(super) fn batch_len(&self, remaining: usize, sector: u64, starts: &[u64]) -> Result<usize> {
        let limit = self.blocks_per_worker() * self.workers * self.sectors_per_block;
        let mut count = remaining.min(limit);
        // With alignment enabled, end even a partial batch before the next INDEX 01.
        if let Some(&next) = starts.get(starts.partition_point(|&s| s <= sector)) {
            count = count.min((next - sector).try_into()?);
        }
        Ok(count * SIZE)
    }

    fn encode_chunk(inputs: &[&[u8]]) -> Result<Vec<Vec<u8>>> {
        inputs
            .iter()
            .map(|raw| blocks::pack(Kind::Flac, raw))
            .collect()
    }

    fn encode(&self, inputs: &[&[u8]]) -> Result<Vec<Vec<u8>>> {
        // Short tracks and batches with shared blocks still benefit from
        // parallel encoding. Only distinct blocks need an encoder.
        let workers = self.workers.min(inputs.len());
        if workers <= 1 {
            return Self::encode_chunk(inputs);
        }
        // Join in input order to preserve archive offsets.
        std::thread::scope(|scope| {
            let mut jobs = Vec::new();
            for chunk in inputs.chunks(inputs.len().div_ceil(workers)) {
                jobs.push(
                    std::thread::Builder::new()
                        .spawn_scoped(scope, move || Self::encode_chunk(chunk))?,
                );
            }
            let mut streams = Vec::with_capacity(inputs.len());
            for job in jobs {
                streams.extend(
                    job.join()
                        .map_err(|_| anyhow::anyhow!("FLAC worker panicked"))??,
                );
            }
            Ok(streams)
        })
    }

    pub(super) fn write(
        &mut self,
        output: &mut File,
        path: &Path,
        start: u64,
        raw: &[u8],
    ) -> Result<Vec<Run>> {
        enum Location {
            Stored(Block),
            Pending(usize),
        }
        let mut order = Vec::new();
        let mut inputs = Vec::new();
        let mut origins = Vec::new();
        let size = self.sectors_per_block * SIZE;
        for (i, bytes) in raw.chunks(size).enumerate() {
            if let Some(seen) = &self.seen {
                let key = <[u8; 32]>::from(Sha256::digest(bytes));
                if let Some(first) = seen.get(&key)
                    && first.matches(bytes)?
                {
                    order.push(Location::Stored(first.block.clone()));
                    continue;
                }
                // Pending blocks still have their original PCM in memory.
                if let Some(id) = origins
                    .iter()
                    .enumerate()
                    .position(|(j, &(hash, _))| hash == key && inputs[j] == bytes)
                {
                    order.push(Location::Pending(id));
                    continue;
                }
                origins.push((key, start + (i * size) as u64));
            }
            order.push(Location::Pending(inputs.len()));
            inputs.push(bytes);
        }
        let encoded = self.encode(&inputs)?;
        let mut blocks = Vec::new();
        for (i, (bytes, stored)) in inputs.into_iter().zip(encoded).enumerate() {
            let block = if let Some(seen) = &mut self.seen {
                let (key, start) = origins[i];
                let block = store_hashed(output, Kind::Flac, bytes.len(), key.into(), &stored)?;
                seen.insert(
                    key,
                    AudioCandidate {
                        path: path.to_owned(),
                        start,
                        block: block.clone(),
                    },
                );
                block
            } else {
                store(output, Kind::Flac, bytes, &stored)?
            };
            blocks.push(block);
        }
        Ok(order
            .into_iter()
            .map(|location| {
                Run::Direct(match location {
                    Location::Stored(block) => block,
                    Location::Pending(i) => blocks[i].clone(),
                })
            })
            .collect())
    }
}

#[test]
fn flac_batches_respect_data_and_memory_limits() -> Result<()> {
    let mut writer = FlacWriter {
        sectors_per_block: 2,
        workers: 1,
        seen: None,
    };
    assert_eq!(writer.batch_len(5, 10, &[10, 13])?, 3 * SIZE);
    assert_eq!(writer.batch_len(300, 0, &[])?, 256 * SIZE);
    for sectors in [16, 32, 64, 256] {
        writer.sectors_per_block = sectors;
        assert_eq!(writer.batch_len(3000, 0, &[])?, blocks::MAX_BYTES);
    }
    writer.sectors_per_block = 1000;
    assert_eq!(writer.batch_len(3000, 0, &[])?, 2000 * SIZE);
    writer.sectors_per_block = 2048;
    assert_eq!(writer.batch_len(3000, 0, &[])?, blocks::MAX_BYTES);
    writer.workers = 6;
    for sectors in [32, 256] {
        writer.sectors_per_block = sectors;
        assert_eq!(writer.batch_len(9000, 0, &[])?, 3 * blocks::MAX_BYTES);
    }
    assert_eq!(writer.batch_len(2100, 0, &[])?, 2100 * SIZE);
    assert!(writer.encode(&[&[0][..]; 65]).is_err());
    Ok(())
}

#[test]
fn parallel_flac_matches_serial_across_partial_batches() -> Result<()> {
    for sectors_per_block in [32, 256] {
        let writer = FlacWriter {
            sectors_per_block,
            workers: 6,
            seen: None,
        };
        // Distinct content makes reordered results visible, including
        // on short tracks and batches with an incomplete final block.
        let mut raw = vec![0; 2 * blocks::MAX_BYTES + SIZE];
        for (i, sector) in raw.chunks_mut(SIZE).enumerate() {
            sector[..4].copy_from_slice(&(i as u32).to_le_bytes());
        }
        let inputs: Vec<_> = raw.chunks(sectors_per_block * SIZE).collect();
        for count in [0, 1, 3, 7, inputs.len()] {
            let short = &inputs[..count];
            assert_eq!(writer.encode(short)?, FlacWriter::encode_chunk(short)?);
        }
    }
    Ok(())
}

#[test]
fn flac_batch_preserves_independent_streams_and_exact_references() -> Result<()> {
    let mut writer = FlacWriter {
        sectors_per_block: 2,
        workers: 1,
        seen: Some(HashMap::new()),
    };
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("track.bin");
    let a = vec![1; SIZE * 2];
    let mut b = a.clone();
    b[SIZE * 2 - 1] ^= 1;
    let tail = &a[..SIZE];
    let raw = [a.as_slice(), &b, &a, tail].concat();
    std::fs::write(&path, &raw)?;
    let mut out = tempfile::tempfile()?;
    let runs = writer.write(&mut out, &path, 0, &raw)?;
    assert_eq!(runs.len(), 4);
    let mut expected = Vec::new();
    for bytes in [&a[..], &b, tail] {
        expected.extend(crate::audio::flac::encode(bytes, 8)?);
    }
    // A second pass must reuse every stored block without appending bytes.
    assert_eq!(writer.write(&mut out, &path, 0, &raw)?.len(), 4);
    out.rewind()?;
    let mut actual = Vec::new();
    out.read_to_end(&mut actual)?;
    assert_eq!(actual, expected);
    Ok(())
}
