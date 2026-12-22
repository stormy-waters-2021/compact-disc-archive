//! Inspect subchannel evidence without applying patches or synthesizing bytes.
mod q;
mod sbi;
mod trial;

use std::collections::BTreeSet;
use std::fmt::Write;
use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::path::Path;

use anyhow::Result;

use crate::cue::CueFile;
use crate::disc_model::{DiscModel, VERSION};
use q::{Packing, channel_q, position, valid_crc};

const PW: usize = 96;
const COMBINED: usize = 2352 + PW;

fn extension(name: &str) -> String {
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

// Require independent CRC-valid positions. A multiple of 2448 alone is
// weak evidence since many ordinary 2352-byte tracks also fit that size.
fn packing(path: &Path, stride: usize) -> Result<Option<Packing>> {
    let mut sample = Vec::new();
    File::open(path)?
        .take((stride * 64) as u64)
        .read_to_end(&mut sample)?;
    Ok(detect_packing(&sample, stride))
}

pub(crate) fn looks_combined(sample: &[u8]) -> bool {
    detect_packing(sample, COMBINED).is_some()
}

fn detect_packing(sample: &[u8], stride: usize) -> Option<Packing> {
    let mut result = None;
    for candidate in [Packing::Channels, Packing::Symbols] {
        let mut positions = BTreeSet::new();
        for frame in sample.chunks_exact(stride) {
            let q = channel_q(&frame[stride - PW..], candidate);
            if valid_crc(&q)
                && let Some((address, _)) = position(&q)
            {
                positions.insert(address);
            }
        }
        if positions.len() >= 2 {
            if result.is_some() {
                return None;
            }
            result = Some(candidate);
        }
    }
    result
}

pub(crate) fn combined_files(
    folder: &Path,
    names: &[String],
    files: &[CueFile],
) -> Result<BTreeSet<String>> {
    let mut detected = BTreeSet::new();
    for name in names {
        let ext = extension(name);
        let declared = files.iter().any(|file| {
            file.name == *name
                && file
                    .tracks
                    .iter()
                    .any(|track| track.mode.ends_with("/2448"))
        });
        if declared
            || ext == "2448"
            || (matches!(ext.as_str(), "bin" | "img" | "raw" | "mdf")
                && packing(&folder.join(name), COMBINED)?.is_some())
        {
            detected.insert(name.clone());
        }
    }
    Ok(detected)
}

#[derive(Default)]
struct Observations {
    bad_crc: u64,
    invalid: u64,
    other: u64,
    positions: u64,
    compared: u64,
    differences: u64,
    previous: Option<u64>,
    discontinuities: u64,
}

impl Observations {
    fn observe(&mut self, q: &[u8; 12], model: &DiscModel, report: &mut String) -> Result<()> {
        if !valid_crc(q) {
            self.bad_crc += 1;
        } else if q[0] & 15 != 1 || matches!(q[1], 0 | 0xaa) {
            self.other += 1;
        } else if let Some((absolute, observed)) = position(q) {
            self.positions += 1;
            if self.previous.is_some_and(|prev| absolute != prev + 1) {
                self.discontinuities += 1;
            }
            self.previous = Some(absolute);
            if let Some(expected) = model.marker(absolute) {
                self.compared += 1;
                if observed != expected {
                    self.differences += 1;
                    if self.differences <= 3 {
                        writeln!(
                            report,
                            "  Difference at absolute frame {absolute}: Q {observed}, CUE {expected}"
                        )?;
                    }
                }
            }
            return Ok(());
        } else {
            self.invalid += 1;
        }
        self.previous = None;
        Ok(())
    }
}

fn inspect_pw(
    path: &Path,
    stride: usize,
    model: &DiscModel,
    compare: bool,
    report: &mut String,
    checkpoint: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    let packing = packing(path, stride)?;
    let file = File::open(path)?;
    let len = file.metadata()?.len();
    let count = len / stride as u64;
    let tail = len % stride as u64;
    writeln!(
        report,
        "  {count} complete records, {tail} trailing bytes, {stride} bytes per record"
    )?;
    if stride == PW
        && let Some(frames) = model.frames
        && frames != count
    {
        writeln!(
            report,
            "  Length differs from CUE layout ({frames} stored frames). Association unverified."
        )?;
    }
    if let Some(order) = packing {
        writeln!(report, "  Inferred P-W packing: {order:?}")?;
    } else {
        writeln!(report, "  P-W packing uncertain. Q interpretation skipped.")?;
    }
    let mut input = BufReader::with_capacity(256 * 1024, file);
    let mut frame = [0; COMBINED];
    let mut observed = Observations::default();
    let mut trial = trial::Trial::default();
    let mut records = Vec::new();
    let mut nonzero = 0;
    let mut channels = [0_u64; 8];
    for i in 0..count {
        if i % 512 == 0 {
            checkpoint()?;
        }
        input.read_exact(&mut frame[..stride])?;
        let record = &frame[stride - PW..stride];
        if record.iter().any(|b| *b != 0) {
            nonzero += 1;
        }
        if let Some(order) = packing {
            let mask = match order {
                Packing::Symbols => record.iter().fold(0, |mask, symbol| mask | symbol),
                Packing::Channels => record.as_chunks::<12>().0.iter().fold(0, |mask, channel| {
                    (mask << 1) | u8::from(channel.iter().any(|&byte| byte != 0))
                }),
            };
            for (i, total) in channels.iter_mut().enumerate() {
                *total += u64::from(mask & (0x80 >> i) != 0);
            }
            observed.observe(&channel_q(record, order), model, report)?;
        }
        if compare {
            records.extend_from_slice(record);
            if records.len() == 4096 * PW || i + 1 == count {
                trial.measure(&records, packing)?;
                records.clear();
            }
        }
    }
    writeln!(
        report,
        "  Nonzero P-W records: {nonzero}/{count}. Capture completeness unverified."
    )?;
    if packing.is_some() {
        writeln!(
            report,
            "  Nonzero records by channel (P Q R S T U V W): {channels:?}"
        )?;
        writeln!(
            report,
            "  Q positions: {}, CRC mismatches: {}, invalid positions: {}, other Q: {}, address discontinuities: {}",
            observed.positions,
            observed.bad_crc,
            observed.invalid,
            observed.other,
            observed.discontinuities
        )?;
        writeln!(
            report,
            "  Q/CUE comparisons: {}, differences: {} (track, index, data flag)",
            observed.compared, observed.differences
        )?;
    }
    if trial.bytes > 0 {
        writeln!(
            report,
            "  P-W trial (complete records, byte-checked): {} bytes, Zstd {}, transposed Zstd {}",
            trial.bytes, trial.plain, trial.columns
        )?;
        if trial.channels > 0 {
            writeln!(
                report,
                "  Separate P-W channel streams with Zstd: {} bytes (byte-checked)",
                trial.channels
            )?;
        }
    }
    Ok(())
}

fn inspect_ccd(path: &Path, names: &[String], report: &mut String) -> Result<()> {
    let companion = |suffix: &str| -> Result<Option<u64>> {
        let expected = path.with_extension(suffix);
        let Some(name) = names.iter().find(|n| {
            expected
                .file_name()
                .is_some_and(|e| e.eq_ignore_ascii_case(n.as_str()))
        }) else {
            return Ok(None);
        };
        Ok(Some(fs::metadata(path.with_file_name(name))?.len()))
    };
    let image = companion("img")?;
    let sub = companion("sub")?;
    if image.is_none() {
        writeln!(report, "  Missing matching .img file")?;
    }
    if sub.is_none() {
        writeln!(report, "  Missing matching .sub file")?;
    }
    if let (Some(bytes), Some(pw)) = (image, sub) {
        if bytes == 0 || bytes % 2352 != 0 || pw % 96 != 0 || bytes / 2352 != pw / 96 {
            writeln!(
                report,
                "  IMG/SUB lengths inconsistent or empty under 2352+96 layout"
            )?;
        } else {
            writeln!(
                report,
                "  IMG/SUB lengths consistent with {} frames (alignment unverified)",
                bytes / 2352
            )?;
        }
    }
    Ok(())
}

pub(crate) fn inspect(
    folder: &Path,
    names: &[String],
    combined: &BTreeSet<String>,
    model: &DiscModel,
    compare: bool,
    report: &mut String,
    checkpoint: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    writeln!(report, "\nSubchannel evidence (disc model v{VERSION})")?;
    if let Some(why) = model.limitation {
        writeln!(report, "  Q/CUE comparison unavailable: {why}")?;
    } else {
        writeln!(
            report,
            "  Inferred CUE timeline anchored at track 01 INDEX 01 = 00:02:00"
        )?;
    }
    let mut pw = false;
    for name in names {
        checkpoint()?;
        let path = folder.join(name);
        let ext = extension(name);
        if combined.contains(name) || ext == "sub" {
            pw = true;
            let stride = if combined.contains(name) {
                COMBINED
            } else {
                PW
            };
            writeln!(report, "P-W candidate: {name}")?;
            inspect_pw(&path, stride, model, compare, report, checkpoint)?;
        } else if ext == "sbi" {
            writeln!(
                report,
                "Sparse Q sidecar: {name} (no Q CRC, association unverified)"
            )?;
            sbi::inspect(&path, report, checkpoint)?;
        } else if ext == "ccd" {
            writeln!(
                report,
                "CloneCD descriptor: {name} (TOC and sessions unverified)"
            )?;
            inspect_ccd(&path, names, report)?;
        } else if ext == "img" {
            let size = fs::metadata(&path)?.len();
            writeln!(
                report,
                "Image: {name} ({size} bytes, sector layout unverified)"
            )?;
        } else if matches!(ext.as_str(), "m3s" | "lsd") {
            writeln!(report, "Additional sidecar: {name} (uninterpreted)")?;
        }
    }
    if !pw {
        writeln!(
            report,
            "No 96-byte P-W source identified. Missing channels cannot be inferred."
        )?;
    }
    Ok(())
}
