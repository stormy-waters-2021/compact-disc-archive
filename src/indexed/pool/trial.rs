//! Measure reversible changes on verified CDLA blocks without rewriting them.
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};

use super::{PooledArchive, Run, Slot, decode};
use crate::archive::COMPRESSION_LEVEL;
use crate::{audio, blocks};

#[derive(Default)]
struct FlacMeasurements {
    bytes: u64,
    encode: Duration,
    decode: Vec<Duration>,
}

impl FlacMeasurements {
    fn measure(&mut self, raw: &[u8], level: u32) -> Result<usize> {
        let start = Instant::now();
        let stream = audio::flac::encode(raw, level)?;
        self.encode += start.elapsed();
        let start = Instant::now();
        let decoded = blocks::unpack(blocks::Kind::Flac, &stream, raw.len())?;
        self.decode.push(start.elapsed());
        ensure!(decoded == raw, "FLAC {level} round trip mismatch");
        self.bytes += stream.len() as u64;
        Ok(stream.len())
    }
}

#[derive(Default)]
struct FlacComparison {
    smaller_at_five: usize,
    ties: usize,
    saved_over_eight: u64,
}

impl FlacComparison {
    fn record(&mut self, five: usize, eight: usize) {
        if five < eight {
            self.smaller_at_five += 1;
            self.saved_over_eight += (eight - five) as u64;
        } else if five == eight {
            self.ties += 1;
        }
    }
}

/// Alternate the level order for each unique block to distribute cache effects.
pub fn flac_trial(path: &Path) -> Result<String> {
    use std::fmt::Write;

    let mut archive = PooledArchive::open(path)?;
    let mut offsets = HashSet::new();
    let mut five = FlacMeasurements::default();
    let mut eight = FlacMeasurements::default();
    let mut comparison = FlacComparison::default();
    for run in archive.index.files.iter().flat_map(|member| &member.runs) {
        let Run::Direct(block) = run else { continue };
        if !block.kind.is_audio() || !offsets.insert(block.offset) {
            continue;
        }
        let raw = decode(&mut archive.reader.file, block)?;
        let (size5, size8) = if offsets.len().is_multiple_of(2) {
            let size8 = eight.measure(&raw, 8)?;
            (five.measure(&raw, 5)?, size8)
        } else {
            (five.measure(&raw, 5)?, eight.measure(&raw, 8)?)
        };
        comparison.record(size5, size8);
    }
    ensure!(!offsets.is_empty(), "No FLAC blocks");
    let mut report = format!("{} audio blocks checked per level.\n", offsets.len());
    for (level, measurements) in [("-5", &mut five), ("-8", &mut eight)] {
        let times = &mut measurements.decode;
        times.sort_unstable();
        let percentile =
            |p: usize| times[(times.len() * p).div_ceil(100) - 1].as_secs_f64() * 1000.0;
        writeln!(
            report,
            "FLAC {level}: {} bytes, encode {:.3} ms, decode {:.3} ms, per-block decode p95 {:.3} ms, p99 {:.3} ms",
            measurements.bytes,
            measurements.encode.as_secs_f64() * 1000.0,
            times.iter().sum::<Duration>().as_secs_f64() * 1000.0,
            percentile(95),
            percentile(99)
        )?;
    }
    writeln!(
        report,
        "Smaller per block: FLAC -5 on {}, FLAC -8 on {}, tied on {}. Combined: {} bytes, saving {} bytes over -8.",
        comparison.smaller_at_five,
        offsets.len() - comparison.smaller_at_five - comparison.ties,
        comparison.ties,
        eight.bytes - comparison.saved_over_eight,
        comparison.saved_over_eight
    )?;
    Ok(report)
}

/// Measure exact audio block sharing, then a Zstandard fallback on the
/// remaining blocks. The estimates exclude changes to the archive index.
pub fn audio_trial(path: &Path) -> Result<String> {
    let mut archive = PooledArchive::open(path)?;
    let file = &mut archive.reader.file;
    let mut seen = HashMap::new();
    let mut offsets = HashSet::new();
    let mut encoder = zstd::bulk::Compressor::new(COMPRESSION_LEVEL)?;
    let mut decoder = zstd::bulk::Decompressor::new()?;
    let mut total = 0u64;
    let mut repeated = 0;
    let mut shared = 0u64;
    let mut smaller = 0;
    let mut fallback = 0u64;
    for run in archive.index.files.iter().flat_map(|member| &member.runs) {
        let Run::Direct(block) = run else { continue };
        // Existing shared references occupy no additional payload bytes.
        if !block.kind.is_audio() || !offsets.insert(block.offset) {
            continue;
        }
        let raw = decode(file, block)?;
        let stored = u64::from(block.stored);
        total += stored;
        // Re-read a candidate instead of holding an entire disc in memory.
        let key = (block.kind, block.raw, &block.sha256);
        if let Some(&first) = seen.get(&key)
            && decode(file, first)? == raw
        {
            shared += stored;
            repeated += 1;
            continue;
        }
        seen.insert(key, block);
        let (size, decoded) = measure(&raw, &mut encoder, &mut decoder)?;
        ensure!(decoded == raw, "Audio fallback mismatch");
        if (size as u64) < stored {
            smaller += 1;
            fallback += stored - size as u64;
        }
    }
    ensure!(total > 0, "No FLAC blocks");
    Ok(format!(
        "{} audio blocks checked, {total} stored bytes. Index changes excluded.\n\
         Exact repeats: {repeated} blocks, {shared} bytes.\n\
         Blocks smaller with Zstandard after sharing: {smaller}, saving {fallback} bytes.\n",
        offsets.len()
    ))
}

fn dictionary(archive: &mut PooledArchive) -> Result<Vec<u8>> {
    // Sample at most 64 pages and 128 KiB per page, spread over the disc.
    let pages = &archive.index.pages;
    let mut samples = Vec::new();
    for page in pages.iter().step_by(pages.len().div_ceil(64)) {
        let bytes = decode(&mut archive.reader.file, page)?;
        samples.extend(
            bytes
                .as_chunks::<4096>()
                .0
                .iter()
                .take(32)
                .map(|chunk| chunk.to_vec()),
        );
    }
    if samples.len() < 256 {
        return Ok(Vec::new());
    }
    Ok(zstd::dict::from_samples(&samples, 128 * 1024)?)
}

fn group(raw: &[u8], slots: &[Slot], reverse: bool) -> Vec<u8> {
    let mut order = slots.to_vec();
    order.sort_by_key(|s| s.length);
    let mut result = vec![0; raw.len()];
    let mut cursor = 0;
    for slot in order {
        let start = slot.offset as usize;
        let len = usize::from(slot.length);
        let (src, dst) = if reverse {
            (cursor, start)
        } else {
            (start, cursor)
        };
        result[dst..dst + len].copy_from_slice(&raw[src..src + len]);
        cursor += len;
    }
    result
}

// XOR adjacent same-length bodies in reverse order. Restore in forward
// order so each comparison uses the original bytes of its predecessor.
fn difference(bytes: &mut [u8], slots: &[Slot], reverse: bool) {
    for i in 1..slots.len() {
        let pos = if reverse { i } else { slots.len() - i };
        let slot = slots[pos];
        if slots[pos - 1].length != slot.length {
            continue;
        }
        let start = slot.offset as usize;
        let len = usize::from(slot.length);
        for j in start..start + len {
            bytes[j] ^= bytes[j - len];
        }
    }
}

// Group corresponding bytes of successive words. This can expose runs of
// high bytes in sample data or tables without interpreting their contents.
fn byte_planes(input: &[u8], width: usize, reverse: bool) -> Vec<u8> {
    let mut result = input.to_vec();
    let words = input.len() / width;
    // Leave a partial final word unchanged.
    for word in 0..words {
        for lane in 0..width {
            let packed = word * width + lane;
            let planar = lane * words + word;
            if reverse {
                result[packed] = input[planar];
            } else {
                result[planar] = input[packed];
            }
        }
    }
    result
}

fn measure(
    raw: &[u8],
    compressor: &mut zstd::bulk::Compressor,
    decoder: &mut zstd::bulk::Decompressor,
) -> Result<(usize, Vec<u8>)> {
    let encoded = compressor.compress(raw)?;
    Ok((encoded.len(), decoder.decompress(&encoded, raw.len())?))
}

/// Costs only the unique data pages. No permanent transform or dictionary
/// is written. Complete archive verification remains a separate operation.
pub fn page_trial(path: &Path) -> Result<String> {
    let mut archive = PooledArchive::open(path)?;
    ensure!(!archive.index.pages.is_empty(), "No data pages");
    let dict = dictionary(&mut archive)?;
    let mut trained = zstd::bulk::Compressor::with_dictionary(COMPRESSION_LEVEL, &dict)?;
    let mut trained_decoder = zstd::bulk::Decompressor::with_dictionary(&dict)?;
    let mut compressor = zstd::bulk::Compressor::new(COMPRESSION_LEVEL)?;
    let mut decoder = zstd::bulk::Decompressor::new()?;
    let mut unique: Vec<_> = archive.layout.slots().collect();
    unique.sort_unstable_by_key(|s| (s.page, s.offset));
    unique.dedup_by_key(|s| (s.page, s.offset));
    let mut totals = [0u64; 5];
    let mut plane_bytes = [0u64; 2];
    let mut plane_wins = 0;
    let mut plane_savings = 0u64;
    let pages = &archive.index.pages;
    for (page, slots) in pages
        .iter()
        .zip(unique.chunks(archive.index.page_sectors.into()))
    {
        let raw = decode(&mut archive.reader.file, page)?;
        let (base, decoded) = measure(&raw, &mut compressor, &mut decoder)?;
        ensure!(decoded == raw, "Baseline mismatch");
        let (grouped, decoded) =
            measure(&group(&raw, slots, false), &mut compressor, &mut decoder)?;
        ensure!(group(&decoded, slots, true) == raw, "Grouping mismatch");
        let mut delta = raw.clone();
        difference(&mut delta, slots, false);
        let (xor, mut decoded) = measure(&delta, &mut compressor, &mut decoder)?;
        difference(&mut decoded, slots, true);
        ensure!(decoded == raw, "XOR mismatch");
        let (shared, decoded) = measure(&raw, &mut trained, &mut trained_decoder)?;
        ensure!(decoded == raw, "Dictionary mismatch");
        let previous = base.min(grouped).min(xor).min(shared);
        let mut best = previous;
        for (total, width) in plane_bytes.iter_mut().zip([2, 4]) {
            let transformed = byte_planes(&raw, width, false);
            let (size, decoded) = measure(&transformed, &mut compressor, &mut decoder)?;
            ensure!(
                byte_planes(&decoded, width, true) == raw,
                "Byte plane mismatch"
            );
            *total += size as u64;
            best = best.min(size);
        }
        if best < previous {
            plane_wins += 1;
            plane_savings += (previous - best) as u64;
        }
        for (total, size) in totals.iter_mut().zip([base, grouped, xor, shared, best]) {
            *total += size as u64;
        }
    }
    let [base, grouped, xor, shared, best] = totals;
    let [two, four] = plane_bytes;
    let trained = if dict.is_empty() {
        "insufficient training data".to_string()
    } else {
        format!(
            "{} including {} dictionary bytes",
            shared + dict.len() as u64,
            dict.len()
        )
    };
    Ok(format!(
        "{} data pages round-tripped. Zstandard payload bytes only, excluding archive framing.\n\
         Baseline {base}, grouped by length {grouped}, adjacent XOR {xor}, dictionary {trained}.\n\
         Byte planes: 16-bit {two}, 32-bit {four}. Smaller than all prior choices on {plane_wins} pages, saving {plane_savings} additional bytes.\n\
         Smallest per page {best} before dictionary and selection metadata.\n",
        pages.len()
    ))
}

#[test]
fn byte_planes_preserve_lane_order_and_partial_words() {
    let bytes = [0, 1, 2, 3, 4, 5, 6, 7, 8];
    assert_eq!(byte_planes(&bytes, 2, false), [0, 2, 4, 6, 1, 3, 5, 7, 8]);
    assert_eq!(byte_planes(&bytes, 4, false), [0, 4, 1, 5, 2, 6, 3, 7, 8]);
    for width in [2, 4] {
        for len in 0..=bytes.len() {
            let input = &bytes[..len];
            assert_eq!(
                byte_planes(&byte_planes(input, width, false), width, true),
                input
            );
        }
    }
}

#[test]
fn only_strict_level_five_wins_save_bytes_over_level_eight() {
    let mut comparison = FlacComparison::default();
    for (five, eight) in [(80, 100), (105, 100), (50, 50), (40, 42)] {
        comparison.record(five, eight);
    }
    assert_eq!(comparison.smaller_at_five, 2);
    assert_eq!(comparison.ties, 1);
    assert_eq!(comparison.saved_over_eight, 22);
}

#[test]
fn mixed_lengths_and_deltas_restore_exactly() {
    let mut slots = Vec::new();
    let mut bytes = Vec::new();
    for length in [2352, 2048, 2048, 2048, 2324, 2352] {
        slots.push(Slot {
            page: 0,
            offset: bytes.len() as u32,
            length,
        });
        bytes.extend(vec![slots.len() as u8; length.into()]);
    }
    let grouped = group(&bytes, &slots, false);
    assert_ne!(grouped, bytes);
    assert_eq!(group(&grouped, &slots, true), bytes);
    let mut delta = bytes.clone();
    difference(&mut delta, &slots, false);
    assert_ne!(delta, bytes);
    difference(&mut delta, &slots, true);
    assert_eq!(delta, bytes);
}
