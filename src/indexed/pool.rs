//! CDLA range reads and block validation. Each data sector points to a page.
//! No other sector, file or previous decoder state is needed to read it.
pub(super) mod collection;
mod layout;
mod parallel;
pub(crate) mod playback;
mod trial;
mod writer;

pub use trial::{audio_trial, flac_trial, page_trial};
pub(crate) use writer::write;

use std::collections::VecDeque;
use std::fs::File;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use super::{
    Block, DEFAULT_CACHE_BLOCKS, Format, HEADER_SIZE, Input, MAX_INDEX, RestoredFile, Stats,
    decode, read_index,
};
use crate::blocks::{self, Kind};
use crate::disc;
use crate::sector::{SIZE, Sector};
use layout::Layout;

const MAX_RECORDS: usize = 1_000_000;
const REFERENCE: u8 = 0x80;

#[derive(Debug, Clone, Default)]
pub struct PoolStats {
    /// Bytes for the in-memory sector records, excluding caches and the JSON index.
    pub record_bytes: usize,
    /// Uncompressed length of the sector layout consumed during opening.
    pub layout_bytes: usize,
    /// Retained run and range capacities, including direct block SHA-256 strings.
    pub run_index_bytes: usize,
    /// Allocated bytes in verified block buffers, including the active block.
    pub cache_bytes: usize,
    /// Largest cache_bytes after eviction since opening, excluding decoder scratch space.
    pub peak_cache_bytes: usize,
    /// Peak capacity of the optional spare, excluded from cache_bytes.
    pub peak_spare_bytes: usize,
    /// Successful Zstandard decodes into an evicted buffer.
    pub buffer_reuses: u64,
    pub pages: usize,
    pub lzma_pages: usize,
    pub references: usize,
    pub reused_bytes: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct Index {
    page_sectors: u16,
    pages: Vec<Block>,
    layout: Option<Block>,
    files: Vec<Member>,
}

#[derive(Serialize, Deserialize)]
struct Member {
    name: String,
    sha256: String,
    runs: Vec<Run>,
    #[serde(skip)]
    ranges: Vec<Range>,
}

#[derive(Serialize, Deserialize)]
enum Run {
    Sectors(u32),
    Direct(Block),
}

struct Range {
    start: u64,
    end: u64,
    first: usize,
}

#[derive(Clone, Copy)]
struct Slot {
    page: u32,
    offset: u32,
    length: u16,
}

// CDLAS uses one physical address space. Only previously validated
// descriptors from earlier discs can be reused across disc boundaries.
struct Extents {
    next: u64,
    shared: Option<std::collections::HashMap<u64, Block>>,
}

impl Index {
    fn validate(&mut self, end: u64, index_bytes: u64) -> Result<(usize, Stats)> {
        let mut extents = Extents {
            next: HEADER_SIZE,
            shared: None,
        };
        let result = self.validate_member(&mut extents, index_bytes)?;
        ensure!(extents.next == end, "Incorrect archive extent");
        Ok(result)
    }

    fn member(&self, name: &str) -> Result<&Member> {
        let i = self
            .files
            .binary_search_by(|e| e.name.as_str().cmp(name))
            .map_err(|_| anyhow::anyhow!("Unknown file"))?;
        Ok(&self.files[i])
    }

    fn validate_member(
        &mut self,
        storage: &mut Extents,
        mut index_bytes: u64,
    ) -> Result<(usize, Stats)> {
        ensure!((1..=2048).contains(&self.page_sectors), "Invalid page size");
        ensure!(!self.files.is_empty(), "Empty index");
        let mut extents = Vec::new();
        let mut records = 0;
        let mut last = "";
        let mut audio_blocks = 0;
        let mut run_index_bytes = 0;
        for member in &mut self.files {
            disc::validate_name(&member.name)?;
            ensure!(member.name.as_str() > last, "Duplicate or unordered name");
            last = &member.name;
            member.runs.shrink_to_fit();
            member.ranges.reserve_exact(member.runs.len());
            let mut start = 0u64;
            for run in &member.runs {
                let first = records;
                let len = match run {
                    Run::Sectors(n) => {
                        ensure!(
                            *n > 0 && *n as usize <= MAX_RECORDS - records,
                            "Invalid record count"
                        );
                        records += *n as usize;
                        u64::from(*n) * SIZE as u64
                    }
                    Run::Direct(block) => {
                        run_index_bytes += block.sha256.capacity();
                        ensure!(
                            block.kind == Kind::Zstd || block.kind.is_audio(),
                            "Invalid direct codec"
                        );
                        if block.kind.is_audio() {
                            ensure!(
                                (block.raw as usize).is_multiple_of(SIZE),
                                "Invalid audio block"
                            );
                            audio_blocks += 1;
                        }
                        extents.push((block, blocks::MAX_BYTES));
                        u64::from(block.raw)
                    }
                };
                let end = start.checked_add(len).context("Member too large")?;
                member.ranges.push(Range { start, end, first });
                start = end;
            }
            run_index_bytes += member.runs.capacity() * size_of::<Run>()
                + member.ranges.capacity() * size_of::<Range>();
        }
        let mut pool = PoolStats {
            run_index_bytes,
            layout_bytes: self.layout.as_ref().map_or(0, |b| b.raw as usize),
            pages: self.pages.len(),
            ..Default::default()
        };
        for page in &self.pages {
            ensure!(
                matches!(page.kind, Kind::Zstd | Kind::Lzma2),
                "Invalid page codec"
            );
            pool.lzma_pages += usize::from(page.kind == Kind::Lzma2);
            extents.push((page, usize::from(self.page_sectors) * SIZE));
        }
        let blocks = extents.len();
        ensure!(
            self.layout.is_some() == (records > 0),
            "Incorrect layout presence"
        );
        if let Some(layout) = &self.layout {
            ensure!(layout.kind == Kind::Zstd, "Invalid layout codec");
            extents.push((layout, MAX_INDEX));
            index_bytes += u64::from(layout.stored);
        }
        let layout_offset = self.layout.as_ref().map(|block| block.offset);
        let (reused, saved) = storage.validate(extents, layout_offset)?;

        Ok((
            records,
            Stats {
                blocks,
                reused,
                saved,
                audio_blocks,
                index_bytes,
                pool,
                ..Default::default()
            },
        ))
    }
}

impl Extents {
    // Compare blocks in physical order so gaps and overlaps stay visible even
    // when data pages, audio blocks and sidecars are interleaved.
    fn validate(
        &mut self,
        mut extents: Vec<(&Block, usize)>,
        layout_offset: Option<u64>,
    ) -> Result<(usize, u64)> {
        extents.sort_unstable_by_key(|(b, _)| b.offset);
        let member_start = self.next;
        let mut previous = None;
        let mut reused = 0;
        let mut saved = 0;
        for (block, limit) in extents {
            ensure!(
                (1..=limit).contains(&(block.raw as usize))
                    && (1..=limit * 2).contains(&(block.stored as usize)),
                "Invalid extent size"
            );
            // The cache is keyed by offset. Equal offsets must agree on every
            // field, including codec, both lengths and both checksums.
            if block.kind == Kind::Flac && previous == Some(block) {
                reused += 1;
                saved += u64::from(block.stored);
                continue;
            }
            ensure!(
                previous.is_none_or(|b: &Block| b.offset != block.offset),
                "Invalid duplicate extent"
            );
            previous = Some(block);
            if let Some(shared) = &mut self.shared
                && layout_offset != Some(block.offset)
            {
                if block.offset < member_start {
                    ensure!(
                        shared.get(&block.offset) == Some(block),
                        "Invalid cross-disc extent"
                    );
                    reused += 1;
                    saved += u64::from(block.stored);
                    continue;
                }
                shared.insert(block.offset, block.clone());
            }
            ensure!(block.offset == self.next, "Missing or overlapping extent");
            self.next = self
                .next
                .checked_add(u64::from(block.stored))
                .context("Offset overflow")?;
        }
        Ok((reused, saved))
    }
}

struct Reader {
    file: File,
    stats: Stats,
    capacity: usize,
    cache: VecDeque<(u64, Vec<u8>)>,
    spare: Option<Vec<u8>>,
}

impl Reader {
    fn evict(&mut self) -> Vec<u8> {
        let (_, bytes) = self.cache.pop_back().unwrap();
        self.stats.pool.cache_bytes -= bytes.capacity();
        bytes
    }

    fn trim_cache(&mut self, limit: usize) {
        while self.cache.len() > limit {
            self.evict();
        }
    }

    fn decode_miss(&mut self, block: &Block) -> Result<Vec<u8>> {
        let Some(spare) = &mut self.spare else {
            return decode(&mut self.file, block);
        };
        // Zstandard can write up to the vector capacity. Keep the same
        // bound as a fresh decode even when page sizes vary.
        if block.kind != Kind::Zstd || spare.capacity() != block.raw as usize {
            return decode(&mut self.file, block);
        }
        let stored = super::stored_bytes(&mut self.file, block)?;
        spare.clear();
        zstd::bulk::Decompressor::new()?.decompress_to_buffer(&stored, spare)?;
        let bytes = super::verify_block(block, std::mem::take(spare))?;
        self.stats.pool.buffer_reuses += 1;
        Ok(bytes)
    }

    fn block(&mut self, block: &Block) -> Result<&[u8]> {
        self.block_with(block, |reader| reader.decode_miss(block))
    }

    fn block_with(
        &mut self,
        block: &Block,
        on_miss: impl FnOnce(&mut Self) -> Result<Vec<u8>>,
    ) -> Result<&[u8]> {
        let bytes = if let Some(pos) = self.cache.iter().position(|(key, _)| *key == block.offset) {
            self.stats.cache_hits += 1;
            // A sequential read usually stays on the most recent page.
            if pos == 0 {
                return Ok(&self.cache[0].1);
            }
            self.cache.remove(pos).unwrap().1
        } else {
            self.stats.cache_misses += 1;
            // Keep the old entries on decode failure. Count only buffers
            // retained once the new block has passed verification.
            let bytes = on_miss(self)?;
            if self.cache.len() == self.capacity.max(1) {
                let old = self.evict();
                if self.capacity > 0
                    && let Some(spare) = &mut self.spare
                {
                    let pool = &mut self.stats.pool;
                    pool.peak_spare_bytes = pool.peak_spare_bytes.max(old.capacity());
                    *spare = old;
                }
            }
            let pool = &mut self.stats.pool;
            pool.cache_bytes += bytes.capacity();
            pool.peak_cache_bytes = pool.peak_cache_bytes.max(pool.cache_bytes);
            bytes
        };
        self.cache.push_front((block.offset, bytes));
        Ok(&self.cache[0].1)
    }
}

/// CDLA reader. Keep the archive unchanged while open.
pub struct PooledArchive {
    index: Index,
    layout: Layout,
    reader: Reader,
}

impl PooledArchive {
    pub fn open(path: &Path) -> Result<Self> {
        Self::load(Input::open(path)?)
    }

    pub(crate) fn load(input: Input) -> Result<Self> {
        let Input { mut file, format } = input;
        ensure!(format == Format::Cdla, "Expected a CDLA disc");
        let (mut index, end, size): (Index, _, _) = read_index(&mut file)?;
        let (count, stats) = index.validate(end, size)?;
        Self::from_index(file, index, count, stats)
    }

    fn from_index(mut file: File, index: Index, count: usize, mut stats: Stats) -> Result<Self> {
        let layout = index.load_layout(&mut file, count, &mut stats.pool)?;
        let reader = Reader {
            file,
            stats,
            capacity: DEFAULT_CACHE_BLOCKS,
            cache: VecDeque::new(),
            spare: None,
        };
        Ok(Self {
            index,
            layout,
            reader,
        })
    }

    pub fn stats(&self) -> &Stats {
        &self.reader.stats
    }

    /// Original file names and uncompressed lengths, in archive order.
    pub fn members(&self) -> impl Iterator<Item = (&str, u64)> {
        self.index
            .files
            .iter()
            .map(|file| (file.name.as_str(), file.ranges.last().map_or(0, |r| r.end)))
    }

    /// Read a complete 2,352-byte sector by its zero-based position within
    /// a raw BIN. The caller maps disc addresses to files using the CUE.
    pub fn read_sector(&mut self, name: &str, number: u64, out: &mut Sector) -> Result<()> {
        let offset = number
            .checked_mul(SIZE as u64)
            .context("Sector offset overflow")?;
        self.read_range(name, offset, out)
    }

    /// Set how many pages to retain between reads. Zero keeps only
    /// the active page within a single call.
    pub fn set_cache_blocks(&mut self, blocks: usize) {
        self.reader.capacity = blocks;
        self.reader.trim_cache(blocks);
        if let Some(spare) = &mut self.reader.spare {
            *spare = Vec::new();
        }
    }

    /// Retain one evicted buffer for Zstandard reads of the same decoded size.
    /// Disabled by default. Disabling releases the spare immediately.
    pub fn set_buffer_reuse(&mut self, enabled: bool) {
        self.reader.spare = enabled.then(Vec::new);
    }

    pub fn read_range(&mut self, name: &str, start: u64, mut out: &mut [u8]) -> Result<()> {
        if self.reader.capacity == 0 {
            self.reader.trim_cache(0);
        }
        let entry = self.index.member(name)?;
        let end = start
            .checked_add(out.len() as u64)
            .context("Range overflow")?;
        ensure!(
            end <= entry.ranges.last().map_or(0, |r| r.end),
            "Read beyond end of file"
        );
        let first = entry.ranges.partition_point(|r| r.end <= start);
        for (range, run) in entry.ranges[first..].iter().zip(&entry.runs[first..]) {
            if out.is_empty() {
                break;
            }
            let mut pos = (start.saturating_sub(range.start)) as usize;
            match run {
                Run::Direct(block) => {
                    let bytes = &self.reader.block(block)?[pos..];
                    let n = out.len().min(bytes.len());
                    out[..n].copy_from_slice(&bytes[..n]);
                    out = &mut out[n..];
                }
                Run::Sectors(count) => {
                    while !out.is_empty() && pos / SIZE < *count as usize {
                        let sector = self.reader.sector(
                            &self.index.pages,
                            &self.layout,
                            range.first + pos / SIZE,
                            None,
                        )?;
                        let bytes = &sector[pos % SIZE..];
                        let n = out.len().min(bytes.len());
                        out[..n].copy_from_slice(&bytes[..n]);
                        out = &mut out[n..];
                        pos += n;
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn restore_with_progress(
        &mut self,
        folder: Option<&Path>,
        progress: &mut dyn FnMut(u64, u64) -> Result<()>,
    ) -> Result<String> {
        let total = self.members().map(|(_, size)| size).sum();
        let mut done = 0;
        let mut reported = 0;
        progress(0, total)?;
        let mut advance = |bytes: u64| -> Result<()> {
            done += bytes;
            if done - reported >= 1024 * 1024 && done < total {
                progress(done, total)?;
                reported = done;
            }
            Ok(())
        };
        let mut manifest = String::new();
        let mut batch = parallel::PageBatch::for_restore(&self.reader.stats.pool);
        for entry in &self.index.files {
            let mut output = RestoredFile::new(folder, &entry.name)?;
            for (run, range) in entry.runs.iter().zip(&entry.ranges) {
                match run {
                    Run::Direct(block) => {
                        output.write(self.reader.block(block)?)?;
                        advance(u64::from(block.raw))?;
                    }
                    Run::Sectors(n) => {
                        for pos in range.first..range.first + *n as usize {
                            let sector = self.reader.sector(
                                &self.index.pages,
                                &self.layout,
                                pos,
                                batch.as_mut(),
                            )?;
                            output.write(&sector)?;
                            advance(sector.len() as u64)?;
                        }
                    }
                }
            }
            output.finish(&entry.sha256, &mut manifest)?;
        }
        progress(done, total)?;
        Ok(manifest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::io::Write;

    #[test]
    fn reused_output_must_pass_sha256_before_admission() -> Result<()> {
        let raw = [7; SIZE];
        let stored = zstd::bulk::compress(&raw, 1)?;
        let mut file = tempfile::tempfile()?;
        file.write_all(&stored)?;
        let mut block = Block {
            offset: 0,
            stored: stored.len() as u32,
            raw: SIZE as u32,
            kind: Kind::Zstd,
            crc: crc32fast::hash(&stored),
            sha256: "0".repeat(64),
        };
        let mut reader = Reader {
            file,
            stats: Stats::default(),
            capacity: 1,
            cache: VecDeque::new(),
            spare: Some(Vec::with_capacity(SIZE)),
        };
        let err = reader.block(&block).unwrap_err();
        assert!(err.to_string().contains("Block SHA-256 mismatch"));
        assert!(reader.cache.is_empty());
        assert_eq!(reader.stats.pool.buffer_reuses, 0);
        block.sha256 = format!("{:x}", Sha256::digest(raw));
        assert_eq!(reader.block(&block)?, raw);
        assert_eq!(reader.stats.cache_misses, 2);
        Ok(())
    }

    #[test]
    fn repeated_extents_require_identical_flac_descriptors() -> Result<()> {
        let first = Block {
            offset: 8,
            stored: 100,
            raw: SIZE as u32,
            kind: Kind::Flac,
            crc: 1,
            sha256: "a".repeat(64),
        };
        let validate = |a: Block, b: Block| {
            let mut index = Index {
                page_sectors: 32,
                pages: vec![],
                layout: None,
                files: vec![Member {
                    name: "test.bin".into(),
                    sha256: String::new(),
                    runs: vec![Run::Direct(a), Run::Direct(b)],
                    ranges: vec![],
                }],
            };
            index.validate(108, 0)
        };
        let (_, stats) = validate(first.clone(), first.clone())?;
        assert_eq!((stats.audio_blocks, stats.reused, stats.saved), (2, 1, 100));
        let other = Block {
            kind: Kind::Zstd,
            ..first.clone()
        };
        assert!(validate(other.clone(), other).is_err());
        for other in [
            Block {
                offset: 9,
                ..first.clone()
            },
            Block {
                stored: 99,
                ..first.clone()
            },
            Block {
                raw: 2 * SIZE as u32,
                ..first.clone()
            },
            Block {
                kind: Kind::Zstd,
                ..first.clone()
            },
            Block {
                crc: 2,
                ..first.clone()
            },
            Block {
                sha256: "b".repeat(64),
                ..first.clone()
            },
        ] {
            assert!(validate(first.clone(), other).is_err());
        }
        Ok(())
    }

    #[test]
    fn lzma2_requires_one_complete_bounded_stream() -> Result<()> {
        let bytes = vec![11; 128 * SIZE];
        let decode = |data: &[u8], len| blocks::unpack(Kind::Lzma2, data, len);
        for preset in [1, 6] {
            let mut encoded = blocks::pack_lzma2(&bytes, preset)?;
            assert_eq!(decode(&encoded, bytes.len())?, bytes);
            assert!(decode(&encoded, bytes.len() - 1).is_err());
            assert!(decode(&encoded, bytes.len() + 1).is_err());
            assert!(decode(&encoded[..encoded.len() - 1], bytes.len()).is_err());
            encoded.push(0);
            assert!(decode(&encoded, bytes.len()).is_err());
        }
        Ok(())
    }
}
