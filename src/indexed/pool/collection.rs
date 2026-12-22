//! CDLAS keeps a CDLA index per disc and shares exact stored extents.
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{Extents, Index, PoolStats, PooledArchive, Run};
use crate::indexed::{Block, HEADER_SIZE, Stats, read_index, stored_bytes};

#[derive(Serialize, Deserialize)]
pub(in crate::indexed) struct SetMember {
    pub(in crate::indexed) release: String,
    index: Index,
    #[serde(skip)]
    records: usize,
    #[serde(skip)]
    pool: PoolStats,
}

// Retain the verified handle and index until the disc order is known.
// Decoder caches and the expanded layout can be released immediately.
pub(in crate::indexed) struct Source {
    file: File,
    index: Index,
}

impl From<PooledArchive> for Source {
    fn from(archive: PooledArchive) -> Self {
        Self {
            file: archive.reader.file,
            index: archive.index,
        }
    }
}

pub(in crate::indexed) fn copy_member(
    mut source: Source,
    release: String,
    output: &mut File,
    seen: &mut HashMap<[u8; 32], Block>,
    progress: &mut dyn FnMut(u64, u64) -> Result<()>,
) -> Result<SetMember> {
    let index = &mut source.index;
    let direct = index
        .files
        .iter_mut()
        .flat_map(|file| &mut file.runs)
        .filter_map(|run| match run {
            Run::Direct(block) => Some(block),
            Run::Sectors(_) => None,
        });
    let mut blocks: Vec<_> = index.pages.iter_mut().chain(direct).collect();
    blocks.sort_unstable_by_key(|block| block.offset);
    // Repeated source offsets share a single read. Count stored bytes even
    // when a previous disc already supplied an identical destination block.
    let total = blocks
        .chunk_by(|a, b| a.offset == b.offset)
        .map(|run| u64::from(run[0].stored))
        .sum::<u64>()
        + index
            .layout
            .as_ref()
            .map_or(0, |layout| u64::from(layout.stored));
    progress(0, total)?;
    let mut done = 0;
    let mut reported = 0;
    let mut used = HashSet::new();
    let mut previous = None;
    for block in blocks {
        let original = block.offset;
        // A validated repeated source offset is an exact FLAC reference.
        if let Some((offset, destination)) = previous
            && original == offset
        {
            block.offset = destination;
            continue;
        }
        let bytes = stored_bytes(&mut source.file, block)?;
        let key = Sha256::digest(&bytes).into();
        let next = output.stream_position()?;
        block.offset = next;
        if let Some(candidate) = seen.get(&key)
            && !used.contains(&candidate.offset)
        {
            block.offset = candidate.offset;
            if candidate != block || stored_bytes(output, candidate)? != bytes {
                block.offset = next;
            }
            output.seek(SeekFrom::Start(next))?;
        }
        if block.offset == next {
            output.write_all(&bytes)?;
            seen.insert(key, block.clone());
        }
        used.insert(block.offset);
        previous = Some((original, block.offset));
        done += bytes.len() as u64;
        if done - reported >= 1024 * 1024 && done < total {
            progress(done, total)?;
            reported = done;
        }
    }
    // Keep each disc's sector map independent of the other discs.
    if let Some(layout) = &mut index.layout {
        let bytes = stored_bytes(&mut source.file, layout)?;
        layout.offset = output.stream_position()?;
        output.write_all(&bytes)?;
    }
    progress(total, total)?;
    Ok(SetMember {
        release,
        index: source.index,
        records: 0,
        pool: PoolStats::default(),
    })
}

pub(in crate::indexed) fn open(
    mut file: File,
    active: usize,
) -> Result<(Vec<SetMember>, PooledArchive)> {
    let (mut members, end, size): (Vec<SetMember>, _, _) = read_index(&mut file)?;
    ensure!(members.len() >= 2, "A set requires at least two discs");
    let mut storage = Extents {
        next: HEADER_SIZE,
        shared: Some(HashMap::new()),
    };
    let mut stats = Stats {
        index_bytes: size,
        ..Default::default()
    };
    for member in &mut members {
        let (records, disc) = member.index.validate_member(&mut storage, 0)?;
        member.records = records;
        member.pool = disc.pool;
        stats.blocks += disc.blocks;
        stats.audio_blocks += disc.audio_blocks;
        stats.index_bytes += disc.index_bytes;
        stats.saved += disc.saved;
        stats.reused += disc.reused;
    }
    ensure!(storage.next == end, "Incorrect set extent");
    drop(storage);
    ensure!(active < members.len(), "Invalid disc number {}", active + 1);
    let first = &mut members[active];
    let index = std::mem::take(&mut first.index);
    stats.pool = first.pool.clone();
    let archive = PooledArchive::from_index(file, index, first.records, stats)?;
    Ok((members, archive))
}

pub(in crate::indexed) fn switch<T>(
    members: &mut [SetMember],
    archive: &mut PooledArchive,
    active: usize,
    next: usize,
    inspect: impl FnOnce(&mut PooledArchive) -> Result<T>,
) -> Result<T> {
    // Load before committing the switch. A corrupt disc must leave the
    // previous disc readable. Only the active sector map stays resident.
    let member = &members[next];
    let mut pool = member.pool.clone();
    let layout = member
        .index
        .load_layout(&mut archive.reader.file, member.records, &mut pool)?;
    // Playback must validate the new CUE before giving up the old layout.
    // Both indexes refer to the same validated block offsets and cache.
    std::mem::swap(&mut archive.index, &mut members[next].index);
    let previous_layout = std::mem::replace(&mut archive.layout, layout);
    match inspect(archive) {
        Ok(value) => {
            let previous = &archive.reader.stats.pool;
            pool.cache_bytes = previous.cache_bytes;
            pool.peak_cache_bytes = previous.peak_cache_bytes;
            archive.reader.stats.pool = pool;
            members[active].index = std::mem::take(&mut members[next].index);
            Ok(value)
        }
        Err(error) => {
            std::mem::swap(&mut archive.index, &mut members[next].index);
            archive.layout = previous_layout;
            Err(error)
        }
    }
}
