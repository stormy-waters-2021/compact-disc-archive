//! Write CDLA in source order, sharing exact payloads across files.
mod flac;

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;

use anyhow::{Result, ensure};
use sha2::{Digest, Sha256};

use super::{Index, MAX_RECORDS, Member, REFERENCE, Run};
use crate::blocks::{self, Kind};
use crate::compression::{Profile, Settings};
use crate::indexed::{Block, CDLA_HEADER, write_index};
use crate::sector::{Encoding, SIZE, Sector};
use crate::{ArchiveStage, Options, analysis, archive};
use flac::FlacWriter;

fn store(output: &mut File, kind: Kind, raw: &[u8], bytes: &[u8]) -> Result<Block> {
    store_hashed(output, kind, raw.len(), Sha256::digest(raw), bytes)
}

fn store_hashed(
    output: &mut File,
    kind: Kind,
    raw_len: usize,
    digest: sha2::digest::Output<Sha256>,
    bytes: &[u8],
) -> Result<Block> {
    let block = Block {
        offset: output.stream_position()?,
        stored: bytes.len().try_into()?,
        raw: raw_len.try_into()?,
        kind,
        crc: crc32fast::hash(bytes),
        sha256: format!("{digest:x}"),
    };
    output.write_all(bytes)?;
    Ok(block)
}

struct Candidate {
    id: u32,
    file: usize,
    start: u64,
    len: usize,
}

#[derive(Default)]
struct Pool {
    seen: HashMap<[u8; 32], Candidate>,
    sources: HashMap<usize, File>,
    unique: u32,
    records: usize,
    layout: Vec<u8>,
    pending: Vec<u8>,
}

impl Pool {
    fn add(&mut self, tag: Encoding, sector: &Sector, file: usize, start: u64) -> Result<()> {
        self.records += 1;
        ensure!(self.records <= MAX_RECORDS, "Too many pooled sectors");
        let (header, body) = sector[..tag.stored_len()].split_at(tag.header_len());
        let key: [u8; 32] = Sha256::digest(body).into();
        // Keep only the lookup and source location in memory. A hash hit
        // always triggers an exact comparison using a separate read cursor.
        if let Some(candidate) = self.seen.get(&key)
            && candidate.len == body.len()
        {
            let source = self.sources.get_mut(&candidate.file).unwrap();
            source.seek(SeekFrom::Start(candidate.start))?;
            let mut other = [0; SIZE];
            source.read_exact(&mut other[..body.len()])?;
            if other[..body.len()] == *body {
                self.layout.push(tag as u8 | REFERENCE);
                self.layout.extend(header);
                self.layout.extend(candidate.id.to_le_bytes());
                return Ok(());
            }
        }
        self.layout.push(tag as u8);
        self.layout.extend(header);
        self.pending.extend(body);
        self.seen.insert(
            key,
            Candidate {
                id: self.unique,
                file,
                start: start + header.len() as u64,
                len: body.len(),
            },
        );
        self.unique += 1;
        Ok(())
    }
}

// Keep at most one raw page and one encoder per worker. Only the writer
// assigns offsets, in input order, even when pages finish out of order.
struct PageBatch {
    encoders: Vec<PageEncoder>,
    pages: Vec<Vec<u8>>,
}

impl PageBatch {
    fn new(workers: usize, try_level_16: bool, lzma_preset: Option<u32>) -> Result<Self> {
        let encoders = (0..workers)
            .map(|_| PageEncoder::new(try_level_16, lzma_preset))
            .collect::<Result<_>>()?;
        Ok(Self {
            encoders,
            pages: Vec::with_capacity(workers),
        })
    }

    fn push(&mut self, pending: &mut Vec<u8>, output: &mut File, index: &mut Index) -> Result<()> {
        if pending.is_empty() {
            return Ok(());
        }
        if self.encoders.len() == 1 {
            let (kind, bytes) = self.encoders[0].encode(pending)?;
            index.pages.push(store(output, kind, pending, &bytes)?);
            pending.clear();
            return Ok(());
        }
        self.pages.push(std::mem::take(pending));
        if self.pages.len() == self.encoders.len() {
            self.flush(output, index)?;
        }
        Ok(())
    }

    fn flush(&mut self, output: &mut File, index: &mut Index) -> Result<()> {
        if self.pages.is_empty() {
            return Ok(());
        }
        std::thread::scope(|scope| -> Result<()> {
            let mut jobs = Vec::new();
            for (encoder, raw) in self.encoders.iter_mut().zip(&self.pages) {
                jobs.push(
                    std::thread::Builder::new().spawn_scoped(scope, move || encoder.encode(raw))?,
                );
            }
            for (job, raw) in jobs.into_iter().zip(&self.pages) {
                let (kind, bytes) = job
                    .join()
                    .map_err(|_| anyhow::anyhow!("Page encoder panicked"))??;
                index.pages.push(store(output, kind, raw, &bytes)?);
            }
            Ok(())
        })?;
        self.pages.clear();
        Ok(())
    }
}

// Reuse encoder allocations, but every frame starts with an empty history.
// Ties prefer the standard encoding so reads never need extra state.
struct PageEncoder {
    standard: zstd::bulk::Compressor<'static>,
    level_16: Option<zstd::bulk::Compressor<'static>>,
    lzma_preset: Option<u32>,
}

impl PageEncoder {
    fn new(try_level_16: bool, lzma_preset: Option<u32>) -> Result<Self> {
        Ok(Self {
            standard: zstd::bulk::Compressor::new(archive::COMPRESSION_LEVEL)?,
            level_16: try_level_16
                .then(|| zstd::bulk::Compressor::new(16))
                .transpose()?,
            lzma_preset,
        })
    }

    fn encode(&mut self, raw: &[u8]) -> Result<(Kind, Vec<u8>)> {
        let mut best = self.standard.compress(raw)?;
        if let Some(level_16) = &mut self.level_16 {
            let candidate = level_16.compress(raw)?;
            if candidate.len() < best.len() {
                best = candidate;
            }
        }
        if let Some(preset) = self.lzma_preset {
            let candidate = blocks::pack_lzma2(raw, preset)?;
            if candidate.len() < best.len() {
                return Ok((Kind::Lzma2, candidate));
            }
        }
        Ok((Kind::Zstd, best))
    }
}

pub(crate) fn write(
    output: &mut File,
    folder: &Path,
    names: &[String],
    profile: Profile,
    options: &Options,
    progress: &mut dyn FnMut(ArchiveStage, u64, u64) -> Result<()>,
) -> Result<()> {
    let plan = analysis::sector_plan(folder, names, &mut || {
        progress(ArchiveStage::Planning, 0, 0)
    })?;
    let preset_audio = matches!(profile, Profile::Preset(_))
        && names
            .iter()
            .any(|name| plan.sectors(name).contains(&Encoding::Audio));
    let settings = profile.resolve(options, preset_audio);
    let flac =
        (preset_audio || options.audio_sectors.is_some()).then(|| FlacWriter::new(&settings));
    let total = names.iter().try_fold(0u64, |sum, name| -> Result<u64> {
        Ok(sum + folder.join(name).metadata()?.len())
    })?;
    progress(ArchiveStage::Compressing, 0, total)?;
    let mut done = 0;
    let mut reported = 0;
    let mut advance = |bytes| {
        done += bytes;
        if done - reported >= 1024 * 1024 && done < total {
            progress(ArchiveStage::Compressing, done, total)?;
            reported = done;
        }
        Ok(())
    };
    let mut writer = Writer::new(output, flac, &settings, &mut advance)?;
    for (file, name) in names.iter().enumerate() {
        let starts = if settings.track_aligned {
            plan.audio_starts(name)
        } else {
            &[]
        };
        writer.write_file(file, folder, name, plan.sectors(name), starts)?;
    }
    writer.finish()?;
    ensure!(done == total, "Input size changed during compression");
    progress(ArchiveStage::Compressing, done, total)?;
    Ok(())
}

// The payload pool, partial page and shared FLAC references span files.
// File hashes and run lists belong to a single input.
struct Writer<'a> {
    output: &'a mut File,
    index: Index,
    pool: Pool,
    batch: PageBatch,
    flac: Option<FlacWriter>,
    advance: &'a mut dyn FnMut(u64) -> Result<()>,
}

impl<'a> Writer<'a> {
    fn new(
        output: &'a mut File,
        flac: Option<FlacWriter>,
        settings: &Settings,
        advance: &'a mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<Self> {
        let batch = PageBatch::new(
            settings.page_workers,
            settings.try_level_16,
            settings.lzma_preset,
        )?;
        output.write_all(CDLA_HEADER)?;
        Ok(Self {
            output,
            index: Index {
                page_sectors: settings.page_sectors,
                ..Index::default()
            },
            pool: Pool::default(),
            batch,
            flac,
            advance,
        })
    }

    fn write_file(
        &mut self,
        file: usize,
        folder: &Path,
        name: &str,
        tags: &[Encoding],
        starts: &[u64],
    ) -> Result<()> {
        let path = folder.join(name);
        let mut input = BufReader::new(File::open(&path)?);
        let length = input.get_ref().metadata()?.len();
        ensure!(
            tags.is_empty() || tags.len() as u64 == length / SIZE as u64,
            "Track length changed"
        );
        let mut hash = Sha256::new();
        let mut runs = Vec::new();
        let mut start = 0;
        for run in tags.chunk_by(|a, b| (*a == Encoding::Audio) == (*b == Encoding::Audio)) {
            let bytes = run.len() as u64 * SIZE as u64;
            if run[0] != Encoding::Audio {
                if let Entry::Vacant(entry) = self.pool.sources.entry(file) {
                    entry.insert(File::open(&path)?);
                }
                runs.push(Run::Sectors(run.len().try_into()?));
                self.write_data(&mut input, &mut hash, file, start, run)?;
            } else if let Some(flac) = &mut self.flac {
                let mut remaining = run.len();
                let mut offset = start;
                while remaining > 0 {
                    let len = flac.batch_len(remaining, offset / SIZE as u64, starts)?;
                    let raw = read_bytes(&mut input, &mut hash, len)?;
                    runs.extend(flac.write(self.output, &path, offset, &raw)?);
                    (self.advance)(len as u64)?;
                    offset += len as u64;
                    remaining -= len / SIZE;
                }
            } else {
                self.write_blocks(&mut input, &mut hash, &mut runs, bytes)?;
            }
            start += bytes;
        }
        // Sidecars, unclassified files and incomplete final sectors stay literal.
        self.write_blocks(&mut input, &mut hash, &mut runs, length - start)?;
        ensure!(input.read(&mut [0])? == 0, "File grew during compression");
        self.index.files.push(Member {
            name: name.to_owned(),
            sha256: format!("{:x}", hash.finalize()),
            runs,
            ranges: vec![],
        });
        Ok(())
    }

    fn write_data(
        &mut self,
        input: &mut impl Read,
        hash: &mut Sha256,
        file: usize,
        mut offset: u64,
        tags: &[Encoding],
    ) -> Result<()> {
        let per_page = u32::from(self.index.page_sectors);
        let mut sector = [0; SIZE];
        for &tag in tags {
            input.read_exact(&mut sector)?;
            hash.update(sector.as_slice());
            self.pool.add(tag, &sector, file, offset)?;
            if self.pool.unique.is_multiple_of(per_page) {
                self.batch
                    .push(&mut self.pool.pending, self.output, &mut self.index)?;
            }
            offset += SIZE as u64;
            (self.advance)(SIZE as u64)?;
        }
        // Only completed pages precede the next audio or sidecar block.
        self.batch.flush(self.output, &mut self.index)
    }

    fn write_blocks(
        &mut self,
        input: &mut impl Read,
        hash: &mut Sha256,
        runs: &mut Vec<Run>,
        mut remaining: u64,
    ) -> Result<()> {
        let limit = u64::from(self.index.page_sectors) * SIZE as u64;
        while remaining > 0 {
            let len = remaining.min(limit);
            let raw = read_bytes(input, hash, len as usize)?;
            let stored = blocks::pack(Kind::Zstd, &raw)?;
            runs.push(Run::Direct(store(self.output, Kind::Zstd, &raw, &stored)?));
            remaining -= len;
            (self.advance)(len)?;
        }
        Ok(())
    }

    fn finish(mut self) -> Result<()> {
        self.batch
            .push(&mut self.pool.pending, self.output, &mut self.index)?;
        self.batch.flush(self.output, &mut self.index)?;
        let layout = &self.pool.layout;
        if !layout.is_empty() {
            let bytes = blocks::pack(Kind::Zstd, layout)?;
            self.index.layout = Some(store(self.output, Kind::Zstd, layout, &bytes)?);
        }
        write_index(self.output, &self.index)
    }
}

fn read_bytes(input: &mut impl Read, hash: &mut Sha256, len: usize) -> Result<Vec<u8>> {
    let mut bytes = vec![0; len];
    input.read_exact(&mut bytes)?;
    hash.update(&bytes);
    Ok(bytes)
}

#[test]
fn parallel_pages_match_serial_bytes_across_partial_batches() -> Result<()> {
    fn encode(workers: usize, output: &mut File) -> Result<()> {
        let mut batch = PageBatch::new(workers, true, Some(6))?;
        let mut index = Index {
            page_sectors: 8,
            pages: vec![],
            layout: None,
            files: vec![],
        };
        for n in 0..7u8 {
            let mut raw = vec![n; 8 * SIZE];
            raw[0] = 123;
            batch.push(&mut raw, output, &mut index)?;
            assert!(raw.is_empty());
            if n == 4 {
                batch.flush(output, &mut index)?;
                output.write_all(b"sidecar")?;
            }
        }
        batch.flush(output, &mut index)?;
        assert_eq!(index.pages.len(), 7);
        write_index(output, &index)
    }

    let serial = tempfile::NamedTempFile::new()?;
    let parallel = tempfile::NamedTempFile::new()?;
    encode(1, &mut serial.reopen()?)?;
    encode(3, &mut parallel.reopen()?)?;
    assert_eq!(
        std::fs::read(serial.path())?,
        std::fs::read(parallel.path())?
    );
    let mut read_only = File::open(serial.path())?;
    assert!(encode(3, &mut read_only).is_err());
    Ok(())
}

#[test]
fn default_frames_are_independent_and_never_larger_than_level_six() -> Result<()> {
    let mut encoder = PageEncoder::new(true, None)?;
    let pages = [
        (0..128 * SIZE)
            .map(|i| (i.wrapping_mul(i / 23) % 179) as u8)
            .collect(),
        vec![7; 65 * SIZE],
        vec![0; 15],
    ];
    let mut frames = Vec::new();
    for raw in &pages {
        let (kind, frame) = encoder.encode(raw)?;
        assert_eq!(kind, Kind::Zstd);
        let standard = blocks::pack(Kind::Zstd, raw)?;
        let stronger = zstd::bulk::compress(raw, 16)?;
        assert_eq!(frame.len(), standard.len().min(stronger.len()));
        frames.push(frame);
    }
    for (raw, frame) in pages.iter().zip(frames).rev() {
        assert_eq!(blocks::unpack(Kind::Zstd, &frame, raw.len())?, *raw);
    }
    Ok(())
}
