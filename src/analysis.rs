//! Read-only analysis and sector planning. Extraction never consults the source CUE.
mod jaguar;

use std::collections::BTreeSet;
use std::fmt::Write;
use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::path::Path;

use anyhow::{Context, Result, ensure};

use crate::sector::{Check, Encoding, SIZE as SECTOR, SYNC};
use crate::sector_plan::SectorPlan;
use crate::{cue, disc, disc_model::DiscModel, experiments, subchannel};

// Raw data headers encode minute, second and frame as packed decimal digits.
fn has_data_header(sector: &[u8; SECTOR]) -> bool {
    sector.starts_with(&SYNC)
        && sector[12..15].iter().all(|b| b >> 4 < 10 && b & 15 < 10)
        && sector[13] < 0x60
        && sector[14] < 0x75
}

#[derive(Default)]
struct Counts {
    mode1: u64,
    form1: u64,
    form2: u64,
    audio: u64,
    unknown: u64,
    trailing: u64,
    stored_gap: u64,
    nonzero_gap: u64,
    exact: u64,
    omitted_bytes: u64,
    zero_form2: u64,
    edc_mismatch: u64,
    ecc_mismatch: u64,
    reserved_mismatch: u64,
}

impl Counts {
    fn count(&mut self, sector: &[u8; SECTOR], mode: &str) -> (Encoding, Option<&'static str>) {
        // Audio can contain any byte pattern, including a convincing data header.
        let encoding = if mode == "AUDIO" {
            self.audio += 1;
            return (Encoding::Audio, None);
        } else if !has_data_header(sector) {
            self.unknown += 1;
            return (Encoding::Literal, Some("Unrecognized data header"));
        } else if mode == "MODE1/2352" && sector[15] == 1 {
            self.mode1 += 1;
            Encoding::Mode1
        } else if mode == "MODE2/2352" && sector[15] == 2 && sector[16..20] == sector[20..24] {
            // The XA subheader is repeated. Form is bit 5 of the submode byte.
            if sector[18] & 0x20 == 0 {
                self.form1 += 1;
                Encoding::Form1
            } else {
                self.form2 += 1;
                Encoding::Form2
            }
        } else {
            self.unknown += 1;
            return (Encoding::Literal, Some("Mode or XA subheader mismatch"));
        };
        let reason = match encoding.check(sector) {
            Check::Exact => {
                self.exact += 1;
                self.omitted_bytes += (SECTOR - encoding.stored_len()) as u64;
                return (encoding, None);
            }
            Check::ZeroForm2 => {
                self.zero_form2 += 1;
                return (Encoding::Literal, None);
            }
            Check::EdcMismatch => {
                self.edc_mismatch += 1;
                "Error detection data differs from the calculated value"
            }
            Check::ReservedMismatch => {
                self.reserved_mismatch += 1;
                "Mode 1 reserved bytes differ"
            }
            Check::EccMismatch => {
                self.ecc_mismatch += 1;
                "Error correction data differs from the calculated value"
            }
        };
        (Encoding::Literal, Some(reason))
    }

    fn summary(&self, report: &mut String) -> Result<()> {
        let total = self.mode1 + self.form1 + self.form2 + self.audio + self.unknown;
        writeln!(report, "\nRaw sectors (2352 bytes each): {total}")?;
        writeln!(report, "  Mode 1: {}", self.mode1)?;
        writeln!(report, "  Mode 2 Form 1: {}", self.form1)?;
        writeln!(report, "  Mode 2 Form 2: {}", self.form2)?;
        writeln!(report, "  Audio: {}", self.audio)?;
        writeln!(report, "  Unknown: {}", self.unknown)?;
        writeln!(
            report,
            "  Included in total, stored pregap: {} ({} nonzero)",
            self.stored_gap, self.nonzero_gap
        )?;
        writeln!(
            report,
            "Trailing bytes outside complete sectors: {}",
            self.trailing
        )?;
        writeln!(report, "\nEDC/ECC reconstruction (recognized data sectors)")?;
        writeln!(report, "  Exact matches: {}", self.exact)?;
        writeln!(report, "  Zero Form 2 EDC (kept): {}", self.zero_form2)?;
        writeln!(report, "  EDC mismatch (kept): {}", self.edc_mismatch)?;
        writeln!(
            report,
            "  Mode 1 reserved bytes differ (kept): {}",
            self.reserved_mismatch
        )?;
        writeln!(
            report,
            "  Error correction data (ECC) differs, error detection data (EDC) matches (kept): {}",
            self.ecc_mismatch
        )?;
        writeln!(
            report,
            "Reconstructable bytes before compression: {}",
            self.omitted_bytes
        )?;
        writeln!(report, "These checks cannot establish dump accuracy.")?;
        Ok(())
    }
}

/// Analyze one flat disc folder and return a report without writing files.
pub fn analyze(folder: &Path) -> Result<String> {
    analyze_cancellable(folder, false, || Ok(()))
}

/// Compare temporary streams, including FLAC when the disc has audio.
pub fn analyze_with_trial(folder: &Path) -> Result<String> {
    analyze_cancellable(folder, true, || Ok(()))
}

struct Layout<'a> {
    cue_name: Option<&'a str>,
    text: String,
    files: Vec<cue::CueFile>,
    combined: BTreeSet<String>,
}

impl<'a> Layout<'a> {
    fn load(folder: &Path, names: &'a [String]) -> Result<Self> {
        let mut sheets = names
            .iter()
            .filter(|n| n.to_ascii_lowercase().ends_with(".cue"));
        let cue_name = sheets.next().map(String::as_str);
        ensure!(
            sheets.next().is_none(),
            "Multiple CUE sheets. Use one layout per folder."
        );
        let mut text = String::new();
        let files = if let Some(name) = cue_name {
            text = fs::read_to_string(folder.join(name))?;
            cue::parse(&text, names).with_context(|| format!("Reading {name:?}"))?
        } else {
            Vec::new()
        };
        let combined = subchannel::combined_files(folder, names, &files)?;
        Ok(Self {
            cue_name,
            text,
            files,
            combined,
        })
    }

    fn scan(
        &self,
        folder: &Path,
        mut report: Option<&mut String>,
        mut plan: Option<&mut SectorPlan>,
        checkpoint: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        let mut counts = Counts::default();
        for file in &self.files {
            if self.combined.contains(&file.name) {
                if let Some(report) = &mut report {
                    writeln!(
                        report,
                        "  {}: 2448-byte candidate, kept verbatim. Skipped 2352-byte analysis.",
                        file.name
                    )?;
                }
                continue;
            }
            scan_file(
                folder,
                file,
                &mut counts,
                report.as_deref_mut(),
                plan.as_deref_mut(),
                checkpoint,
            )
            .with_context(|| format!("Analyzing {:?}", file.name))?;
        }
        if let Some(report) = report
            && !self.files.is_empty()
        {
            counts.summary(report)?;
        }
        Ok(())
    }
}

pub(crate) fn sector_plan(
    folder: &Path,
    names: &[String],
    checkpoint: &mut dyn FnMut() -> Result<()>,
) -> Result<SectorPlan> {
    let mut plan = SectorPlan::default();
    Layout::load(folder, names)?.scan(folder, None, Some(&mut plan), checkpoint)?;
    Ok(plan)
}

/// Analyze a folder, optionally comparing temporary compression streams.
/// Return an error from the checkpoint to stop without a partial report.
pub fn analyze_cancellable(
    folder: &Path,
    trial: bool,
    mut checkpoint: impl FnMut() -> Result<()>,
) -> Result<String> {
    checkpoint()?;
    let mut plan = trial.then(SectorPlan::default);
    let names = disc::files(folder)?;
    let layout = Layout::load(folder, &names)?;
    checkpoint()?;
    let files = &layout.files;
    let mut report = format!("Disc Analysis (read-only)\nFiles: {}\n", names.len());
    let mut sessions = false;
    if let Some(name) = layout.cue_name {
        let tracks: usize = files.iter().map(|f| f.tracks.len()).sum();
        let audio = files
            .iter()
            .flat_map(|f| &f.tracks)
            .filter(|t| t.mode == "AUDIO")
            .count();
        writeln!(report, "CUE: {name}\nTracks: {tracks} ({audio} Audio)")?;
        for line in layout.text.trim_start_matches('\u{feff}').lines() {
            let mut words = line.split_whitespace();
            let directive = match words.next() {
                Some(first) if first.eq_ignore_ascii_case("REM") => words.next(),
                other => other,
            };
            if directive.is_some_and(|word| word.eq_ignore_ascii_case("SESSION")) {
                sessions = true;
                writeln!(report, "  {}", line.trim().escape_debug())?;
            }
            if let Some(key) = line.split_whitespace().next()
                && matches!(key.to_ascii_uppercase().as_str(), "CATALOG" | "CDTEXTFILE")
            {
                writeln!(report, "  {}", line.trim().escape_debug())?;
            }
        }
        if sessions {
            writeln!(
                report,
                "  Session markers do not establish absolute sector addresses."
            )?;
            if audio > 0 {
                writeln!(
                    report,
                    "  AUDIO is a CUE label. These tracks can contain game data."
                )?;
            }
        }
    } else {
        writeln!(
            report,
            "No CUE sheet. File inventory only for track data, no track layout inferred."
        )?;
    }
    let mut sbi = false;
    for name in &names {
        checkpoint()?;
        if Some(name.as_str()) != layout.cue_name && !files.iter().any(|f| f.name == *name) {
            let size = fs::metadata(folder.join(name))?.len();
            writeln!(report, "Other file: {name} ({size} bytes)")?;
        }
        sbi |= name.to_ascii_lowercase().ends_with(".sbi");
    }
    writeln!(
        report,
        "SBI File: {}",
        if sbi { "Present" } else { "Absent" }
    )?;
    layout.scan(folder, Some(&mut report), plan.as_mut(), &mut checkpoint)?;
    checkpoint()?;
    let model = DiscModel::from_cue(folder, files, &layout.combined, sessions)?;
    subchannel::inspect(
        folder,
        &names,
        &layout.combined,
        &model,
        trial,
        &mut report,
        &mut checkpoint,
    )?;
    if let Some(plan) = plan {
        experiments::folder::compare(&plan, folder, &names, &mut report, &mut checkpoint)?;
    }
    checkpoint()?;
    Ok(report)
}

fn scan_file(
    folder: &Path,
    layout: &cue::CueFile,
    counts: &mut Counts,
    mut report: Option<&mut String>,
    disc_plan: Option<&mut SectorPlan>,
    checkpoint: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    let file = File::open(folder.join(&layout.name))?;
    let bytes = file.metadata()?.len();
    if let Some(report) = &mut report {
        writeln!(report, "\n{} ({bytes} bytes)", layout.name)?;
    }
    // A different frame size changes offsets for every following track in the file.
    if layout.kind != "BINARY"
        || !layout
            .tracks
            .iter()
            .all(|t| matches!(t.mode.as_str(), "MODE1/2352" | "MODE2/2352" | "AUDIO"))
    {
        let Some(report) = report else { return Ok(()) };
        writeln!(
            report,
            "  Skipped: unsupported file type or track size ({:?})",
            layout.kind
        )?;
        for track in &layout.tracks {
            writeln!(
                report,
                "  Track {:02} {}",
                track.number,
                track.mode.escape_debug()
            )?;
        }
        return Ok(());
    }

    let sectors = bytes / SECTOR as u64;
    let tail = bytes % SECTOR as u64;
    let mut input = BufReader::with_capacity(SECTOR * 32, file);
    let mut plan = disc_plan.map(|plan| plan.plan_file(layout));
    let first = layout.tracks[0].start();
    ensure!(first <= sectors, "First track starts beyond the file");
    // Bytes before the first index have no established track type.
    if first > 0 {
        if let Some(report) = &mut report {
            writeln!(report, "  Before first index: {first} unknown sectors")?;
        }
        counts.unknown += first;
        if let Some(tags) = &mut plan {
            tags.resize(first.try_into()?, Encoding::Literal);
        }
        input.seek_relative((first * SECTOR as u64).try_into()?)?;
    }
    for (i, track) in layout.tracks.iter().enumerate() {
        let end = layout
            .tracks
            .get(i + 1)
            .map_or(sectors, |next| next.start());
        ensure!(end <= sectors, "Track boundary beyond the file");
        for &(index, frame) in &track.indexes {
            ensure!(
                frame < end || (frame == end && tail != 0),
                "INDEX {index:02} outside track {:02}",
                track.number
            );
        }
        if let Some(report) = &mut report {
            describe_track(report, track, end)?;
        }
        // Compression already knows the encoding of every complete AUDIO sector.
        // The writer reads and hashes the original bytes when it encodes them.
        if report.is_none()
            && track.mode == "AUDIO"
            && let Some(tags) = &mut plan
        {
            tags.resize(end.try_into()?, Encoding::Audio);
            input.seek_relative(((end - track.start()) * SECTOR as u64).try_into()?)?;
            continue;
        }
        scan_track(
            &mut input,
            track,
            end,
            counts,
            report.as_deref_mut(),
            plan.as_deref_mut(),
            checkpoint,
        )?;
    }
    if tail > 0 {
        let mut sector = [0; SECTOR];
        input.read_exact(&mut sector[..tail as usize])?;
        counts.trailing += tail;
        if let Some(report) = report {
            writeln!(report, "  Bytes in incomplete sector: {tail}")?;
        }
    }
    ensure!(input.read(&mut [0])? == 0, "File grew during analysis");
    ensure!(
        input.get_ref().metadata()?.len() == bytes,
        "Track length changed during analysis"
    );
    Ok(())
}

fn describe_track(report: &mut String, track: &cue::Track, end: u64) -> Result<()> {
    write!(
        report,
        "  Track {:02} {}: {} sectors",
        track.number,
        track.mode,
        end - track.start()
    )?;
    for (index, frame) in &track.indexes {
        write!(report, "  INDEX {index:02} @{frame}")?;
    }
    if !track.flags.is_empty() {
        write!(report, "  FLAGS {}", track.flags.escape_debug())?;
    }
    if let Some(isrc) = &track.isrc {
        write!(report, "  ISRC {}", isrc.escape_debug())?;
    }
    for (kind, gap) in [("PREGAP", track.pregap), ("POSTGAP", track.postgap)] {
        if let Some(frames) = gap {
            write!(report, "  {kind} {frames} declared")?;
        }
    }
    writeln!(report)?;

    Ok(())
}

fn sector_number(position: u64) -> String {
    let mut digits = position.to_string();
    let mut index = digits.len();
    while index > 3 {
        index -= 3;
        digits.insert(index, ',');
    }
    digits
}

fn scan_track(
    input: &mut impl Read,
    track: &cue::Track,
    end: u64,
    counts: &mut Counts,
    mut report: Option<&mut String>,
    mut plan: Option<&mut Vec<Encoding>>,
    checkpoint: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    let mut sector = [0; SECTOR];
    let gap = track.stored_gap();
    let mut nonzero = 0;
    let mut exceptions = 0;
    for offset in 0..end - track.start() {
        if offset % 512 == 0 {
            checkpoint()?;
        }
        input.read_exact(&mut sector)?;
        let (encoding, reason) = counts.count(&sector, &track.mode);
        if let Some(tags) = &mut plan {
            tags.push(encoding);
        }
        let Some(report) = &mut report else { continue };
        // Inspect INDEX 01, including when the file stores an INDEX 00 pregap.
        // The observation never changes the sector plan or the original CUE.
        if offset == gap
            && track.mode == "AUDIO"
            && let Some(order) = jaguar::header_order(&sector)
        {
            writeln!(
                report,
                "    Possible Jaguar CD data header at INDEX 01 ({order})"
            )?;
        }
        if offset < gap && sector.iter().any(|&b| b != 0) {
            nonzero += 1;
        }
        if let Some(reason) = reason {
            exceptions += 1;
            if exceptions <= 5 {
                writeln!(
                    report,
                    "    Sector {} — {reason}. Original sector preserved unchanged.",
                    sector_number(track.start() + offset)
                )?;
            }
        }
    }
    let Some(report) = report else { return Ok(()) };
    if exceptions > 5 {
        writeln!(report, "    {} more exceptions kept", exceptions - 5)?;
    }
    if gap > 0 {
        writeln!(
            report,
            "    Stored pregap sectors: {gap} ({nonzero} nonzero)"
        )?;
        counts.stored_gap += gap;
        counts.nonzero_gap += nonzero;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sector_numbers_group_digits_from_the_right() {
        assert_eq!(sector_number(0), "0");
        assert_eq!(sector_number(999), "999");
        assert_eq!(sector_number(68_351), "68,351");
        assert_eq!(sector_number(1_000_000), "1,000,000");
    }

    #[test]
    fn planning_skips_audio_without_shifting_later_data() -> Result<()> {
        let root = tempfile::tempdir()?;
        let folder = root.path();
        fs::write(
            folder.join("mixed.cue"),
            concat!(
                "FILE mixed.bin BINARY\n",
                "TRACK 01 AUDIO\nINDEX 00 00:00:01\nINDEX 01 00:00:02\n",
                "TRACK 02 AUDIO\nINDEX 01 00:00:38\n",
                "TRACK 03 MODE1/2352\nINDEX 01 00:00:40\n",
            ),
        )?;
        // Skip over more than one input buffer and leave an incomplete tail.
        let mut bytes = vec![7; 40 * SECTOR];
        let mut data = [0; SECTOR];
        data[..12].copy_from_slice(&SYNC);
        data[15] = 1;
        Encoding::Mode1.rebuild(&mut data);
        bytes.extend(data);
        bytes.extend([1, 2, 3]);
        fs::write(folder.join("mixed.bin"), bytes)?;

        let names = disc::files(folder)?;
        let plan = sector_plan(folder, &names, &mut || Ok(()))?;
        let mut full = SectorPlan::default();
        let mut report = String::new();
        Layout::load(folder, &names)?.scan(
            folder,
            Some(&mut report),
            Some(&mut full),
            &mut || Ok(()),
        )?;
        let tags = plan.sectors("mixed.bin");
        assert_eq!(tags, full.sectors("mixed.bin"));
        assert_eq!(tags.len(), 41);
        assert_eq!(tags[0], Encoding::Literal);
        assert_eq!(tags[1..40], [Encoding::Audio; 39]);
        assert_eq!(tags[40], Encoding::Mode1);
        assert_eq!(plan.audio_starts("mixed.bin"), &[2, 38]);
        assert!(report.contains("Stored pregap sectors: 1 (1 nonzero)"));
        assert!(report.contains("Bytes in incomplete sector: 3"));
        Ok(())
    }

    #[test]
    fn matching_form2_edc_cannot_resolve_conflicting_xa_subheaders() {
        let mut sector = [0; SECTOR];
        sector[..12].copy_from_slice(&SYNC);
        sector[15] = 2;
        sector[16..20].copy_from_slice(&[1, 2, 0x24, 0]);
        sector.copy_within(16..20, 20);
        let mut counts = Counts::default();
        Encoding::Form2.rebuild(&mut sector);
        assert_eq!(counts.count(&sector, "MODE2/2352").0, Encoding::Form2);

        // Both copies still indicate Form 2, but disagree on the channel.
        // The EDC covers both copies and can match even in this case.
        sector[21] ^= 1;
        Encoding::Form2.rebuild(&mut sector);
        assert_eq!(Encoding::Form2.check(&sector), Check::Exact);
        assert_eq!(counts.count(&sector, "MODE2/2352").0, Encoding::Literal);
        assert_eq!(counts.unknown, 1);
        assert_eq!(counts.exact, 1);
        assert_eq!(counts.omitted_bytes, 4);
    }
}
