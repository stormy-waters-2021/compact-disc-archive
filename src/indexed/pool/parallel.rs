//! Decode upcoming LZMA2 pages together only during full restoration.
use std::thread;

use anyhow::{Result, anyhow};

use super::{Block, Kind, PoolStats, Reader};
use crate::indexed::{decode_stored, stored_bytes};

pub(super) struct PageBatch {
    workers: usize,
    ready: Vec<(usize, Vec<u8>)>,
}

impl PageBatch {
    pub(super) fn for_restore(stats: &PoolStats) -> Option<Self> {
        if stats.lzma_pages < 2 {
            return None;
        }
        let workers = thread::available_parallelism().ok()?.get().min(4);
        (workers > 1).then(|| Self {
            workers,
            ready: Vec::new(),
        })
    }

    pub(super) fn decode(
        &mut self,
        reader: &mut Reader,
        pages: &[Block],
        page: usize,
        upcoming: impl Iterator<Item = usize>,
    ) -> Result<Vec<u8>> {
        if let Some(i) = self.ready.iter().position(|(id, _)| *id == page) {
            return Ok(self.ready.swap_remove(i).1);
        }
        // Avoid thread startup for small pages and cheap codecs.
        let eligible = |p: &Block| p.kind == Kind::Lzma2 && p.raw >= 1024 * 1024;
        if !self.ready.is_empty() || !eligible(&pages[page]) {
            return reader.decode_miss(&pages[page]);
        }
        // Only the caller touches the file cursor and cache. Join every
        // worker before returning to the next progress checkpoint.
        thread::scope(|scope| {
            let mut jobs = Vec::new();
            // References can reach older pages. Follow sector order, but
            // scan at most four full Maximum pages worth of records.
            for id in upcoming.take(4 * 2048) {
                let block = &pages[id];
                if id == page
                    || !eligible(block)
                    || jobs.iter().any(|(n, _)| *n == id)
                    || reader
                        .cache
                        .iter()
                        .any(|(offset, _)| *offset == block.offset)
                {
                    continue;
                }
                let stored = stored_bytes(&mut reader.file, block)?;
                // If the OS cannot start a helper, leave this page for
                // the normal demand read instead of failing restoration.
                let Ok(job) = thread::Builder::new()
                    .spawn_scoped(scope, move || decode_stored(block, &stored))
                else {
                    break;
                };
                jobs.push((id, job));
                if jobs.len() == self.workers - 1 {
                    break;
                }
            }
            let first = reader.decode_miss(&pages[page])?;
            for (id, job) in jobs {
                let bytes = job.join().map_err(|_| anyhow!("Page decoder panicked"))??;
                self.ready.push((id, bytes));
            }
            Ok(first)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blocks;
    use sha2::{Digest, Sha256};
    use std::io::{Seek, Write};

    fn fixture() -> Result<(Reader, Vec<Block>, PageBatch)> {
        let mut file = tempfile::tempfile()?;
        let mut pages = Vec::new();
        for value in 0..3u8 {
            let raw = vec![value; 1024 * 1024];
            let stored = blocks::pack_lzma2(&raw, 1)?;
            pages.push(Block {
                offset: file.stream_position()?,
                stored: stored.len() as u32,
                raw: raw.len() as u32,
                kind: Kind::Lzma2,
                crc: crc32fast::hash(&stored),
                sha256: format!("{:x}", Sha256::digest(&raw)),
            });
            file.write_all(&stored)?;
        }
        let reader = Reader {
            file,
            stats: Default::default(),
            capacity: 1,
            cache: Default::default(),
            spare: None,
        };
        Ok((
            reader,
            pages,
            PageBatch {
                workers: 2,
                ready: Vec::new(),
            },
        ))
    }

    #[test]
    fn references_follow_sector_order_without_evicting_cached_pages() -> Result<()> {
        let (mut reader, pages, mut batch) = fixture()?;
        reader.block(&pages[1])?;
        let first = batch.decode(&mut reader, &pages, 2, [2, 1, 0, 0].into_iter())?;
        assert!(first.iter().all(|&byte| byte == 2));
        assert_eq!(reader.cache[0].0, pages[1].offset);
        assert_eq!(batch.ready.len(), 1);
        assert_eq!(batch.ready[0].0, 0);
        let next = batch.decode(&mut reader, &pages, 0, std::iter::empty())?;
        assert!(next.iter().all(|&byte| byte == 0));
        assert!(batch.ready.is_empty());
        Ok(())
    }

    #[test]
    fn damaged_upcoming_page_fails_before_cache_admission() -> Result<()> {
        let (mut reader, mut pages, mut batch) = fixture()?;
        let mut bad_crc = pages[2].clone();
        bad_crc.crc ^= 1;
        let mut bad_hash = pages[2].clone();
        bad_hash.sha256 = "0".repeat(64);
        for (block, message) in [(bad_crc, "CRC mismatch"), (bad_hash, "SHA-256 mismatch")] {
            pages[2] = block;
            let error = reader
                .block_with(&pages[0], |reader| {
                    batch.decode(reader, &pages, 0, [2, 1].into_iter())
                })
                .unwrap_err();
            assert!(error.to_string().contains(message));
            assert!(reader.cache.is_empty());
            assert!(batch.ready.is_empty());
        }
        Ok(())
    }
}
