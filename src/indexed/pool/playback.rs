//! A read-only view of a single-session raw BIN/CUE disc in CDLA.
//! All positions here are LBAs relative to track 01 INDEX 01.
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};

use super::{Input, PooledArchive, Run, collection};
use crate::sector::{SIZE, Sector};
use crate::{Stats, cue, subchannel};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackMode {
    Mode1,
    Mode2,
    Audio,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SectorSource {
    Bin { name: String, first_sector: u64 },
    DeclaredPregap,
    DeclaredPostgap,
}

/// A half-open interval. Only stored sectors have a CUE index number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscSpan {
    pub start: i64,
    pub end: i64,
    pub track: u8,
    pub index: Option<u8>,
    pub mode: TrackMode,
    pub source: SectorSource,
}

impl DiscSpan {
    fn stored_position(&self, lba: i64) -> Result<(&str, u64)> {
        match &self.source {
            SectorSource::Bin { name, first_sector } => {
                Ok((name, first_sector + (lba - self.start) as u64))
            }
            _ => bail!("No stored sector at LBA {lba} (declared gap)"),
        }
    }
}

/// Keep the underlying archive unchanged while open. Opening checks the
/// layout and CUE. Use Options::verify for a full file and catalog check.
pub struct DiscReader {
    archive: PooledArchive,
    members: Vec<collection::SetMember>,
    active: usize,
    cue: String,
    spans: Vec<DiscSpan>,
}

impl DiscReader {
    pub fn open(path: &Path) -> Result<Self> {
        let input = Input::open(path)?;
        if input.is_set() {
            let (members, archive) = collection::open(input.file, 0)?;
            let mut reader = Self::from_archive(archive)?;
            reader.members = members;
            Ok(reader)
        } else {
            Self::from_archive(PooledArchive::load(input)?)
        }
    }

    pub fn from_archive(mut archive: PooledArchive) -> Result<Self> {
        let (cue, spans) = Self::parse_layout(&mut archive)?;
        // Avoid pre-warming playback benchmarks with opening probes.
        archive.reader.trim_cache(0);
        Ok(Self {
            archive,
            members: Vec::new(),
            active: 0,
            cue,
            spans,
        })
    }

    pub fn disc_count(&self) -> usize {
        self.members.len().max(1)
    }

    pub fn current_disc(&self) -> usize {
        self.active + 1
    }

    /// Disc numbers start at one. A failed switch preserves the active disc.
    pub fn select_disc(&mut self, number: usize) -> Result<()> {
        ensure!(
            (1..=self.disc_count()).contains(&number),
            "Invalid disc number {number}"
        );
        if number != self.current_disc() {
            (self.cue, self.spans) = collection::switch(
                &mut self.members,
                &mut self.archive,
                self.active,
                number - 1,
                Self::parse_layout,
            )?;
            self.active = number - 1;
        }
        Ok(())
    }

    fn parse_layout(archive: &mut PooledArchive) -> Result<(String, Vec<DiscSpan>)> {
        let names: Vec<_> = archive.index.files.iter().map(|f| f.name.clone()).collect();
        let mut sheets = names
            .iter()
            .filter(|n| n.to_ascii_lowercase().ends_with(".cue"));
        let name = sheets.next().context("Expected a CUE sheet")?;
        ensure!(sheets.next().is_none(), "Multiple CUE sheets");
        let length = member_len(archive, name)?;
        ensure!(length <= 1024 * 1024, "Playback CUE exceeds 1 MiB");
        let mut bytes = vec![0; length as usize];
        archive.read_range(name, 0, &mut bytes)?;
        let entry = archive.index.member(name)?;
        ensure!(
            format!("{:x}", Sha256::digest(&bytes)) == entry.sha256,
            "CUE checksum mismatch"
        );
        let text = String::from_utf8(bytes)?;
        check_directives(&text)?;
        let files = cue::parse(&text, &names)?;
        let mut spans = Vec::new();
        let mut cursor = 0i64;
        let mut origin = None;
        let mut number = 1;
        for file in files {
            ensure!(
                file.kind == "BINARY" && file.name.to_ascii_lowercase().ends_with(".bin"),
                "Expected a BINARY BIN file"
            );
            let len = member_len(archive, &file.name)?;
            ensure!(
                len.is_multiple_of(SIZE as u64) && file.tracks[0].start() == 0,
                "Ambiguous sector boundaries"
            );
            let frames = len / SIZE as u64;
            // Reuse the analysis probe in case the sheet describes a 2448-byte
            // capture as raw data and its byte length also fits 2352.
            if len.is_multiple_of(2448) {
                let mut sample = vec![0; len.min(64 * 2448) as usize];
                archive.read_range(&file.name, 0, &mut sample)?;
                ensure!(
                    !subchannel::looks_combined(&sample),
                    "Combined subchannels need a different mapping"
                );
            }
            for (i, track) in file.tracks.iter().enumerate() {
                ensure!(
                    track.number == number,
                    "Expected consecutive tracks starting at 01"
                );
                number += 1;
                let mode = match track.mode.as_str() {
                    "MODE1/2352" => TrackMode::Mode1,
                    "MODE2/2352" => TrackMode::Mode2,
                    "AUDIO" => TrackMode::Audio,
                    other => bail!("Unsupported playback mode {other}"),
                };
                let end = file.tracks.get(i + 1).map_or(frames, |next| next.start());
                ensure!(end <= frames, "Track outside BIN");
                ensure!(
                    track.pregap.is_none() || track.indexes[0].0 != 0,
                    "Both PREGAP and INDEX 00 on one track"
                );
                let mut append = |count: u64, index, source| -> Result<()> {
                    let start = cursor;
                    cursor = cursor
                        .checked_add(count.try_into()?)
                        .context("Disc length overflow")?;
                    if count != 0 {
                        spans.push(DiscSpan {
                            start,
                            end: cursor,
                            track: track.number,
                            index,
                            mode,
                            source,
                        });
                    }
                    if track.number == 1 && index == Some(1) {
                        origin = Some(start);
                    }
                    Ok(())
                };
                if let Some(gap) = track.pregap {
                    append(gap, None, SectorSource::DeclaredPregap)?;
                }
                for (j, &(index, first)) in track.indexes.iter().enumerate() {
                    let next = track.indexes.get(j + 1).map_or(end, |&(_, f)| f);
                    ensure!(
                        first < next && next <= end,
                        "Empty or out-of-bounds CUE index"
                    );
                    append(
                        next - first,
                        Some(index),
                        SectorSource::Bin {
                            name: file.name.clone(),
                            first_sector: first,
                        },
                    )?;
                }
                if let Some(gap) = track.postgap {
                    append(gap, None, SectorSource::DeclaredPostgap)?;
                }
            }
        }
        let origin = origin.context("No track 01 INDEX 01")?;
        for span in &mut spans {
            span.start -= origin;
            span.end -= origin;
        }
        Ok((text, spans))
    }

    /// Original UTF-8 CUE including flags, comments and line endings.
    pub fn cue(&self) -> &str {
        &self.cue
    }

    pub fn spans(&self) -> &[DiscSpan] {
        &self.spans
    }

    fn sidecar(&self, suffix: &str) -> Result<(String, u64)> {
        let mut files = self
            .archive
            .members()
            .filter(|(name, _)| name.to_ascii_lowercase().ends_with(suffix));
        let (name, len) = files
            .next()
            .with_context(|| format!("No {suffix} sidecar"))?;
        ensure!(files.next().is_none(), "Multiple {suffix} sidecars");
        Ok((name.to_owned(), len))
    }

    /// Return the original 96 bytes, without guessing P-W packing or generating Q.
    /// Require one continuous BIN and a matching, complete SUB sidecar.
    pub fn read_subchannel(&mut self, lba: i64, out: &mut [u8; 96]) -> Result<()> {
        let (bin, sector) = self.position(lba)?.stored_position(lba)?;
        let stem = &bin[..bin.len() - 4];
        let (name, len) = self.sidecar(".sub")?;
        ensure!(
            name[..name.len() - 4].eq_ignore_ascii_case(stem)
                && self.spans.iter().all(
                    |span| matches!(&span.source, SectorSource::Bin {name, ..} if name == bin)
                )
                && len == member_len(&self.archive, bin)? / SIZE as u64 * 96,
            "Ambiguous or incomplete SUB mapping"
        );
        self.archive.read_range(&name, sector * 96, out)
    }

    /// SBI is a sparse patch file, not a sequence of captured subchannels.
    pub fn sbi_size(&self) -> Result<u64> {
        Ok(self.sidecar(".sbi")?.1)
    }

    pub fn read_sbi(&mut self, offset: u64, out: &mut [u8]) -> Result<()> {
        let (name, _) = self.sidecar(".sbi")?;
        self.archive.read_range(&name, offset, out)
    }

    /// Cumulative archive counters, including CUE and layout probes. Take a
    /// snapshot after opening to measure just the subsequent sector reads.
    pub fn stats(&self) -> &Stats {
        self.archive.stats()
    }

    /// Return to byte-oriented file reads after inspecting the disc layout.
    pub fn into_archive(self) -> PooledArchive {
        self.archive
    }

    pub fn position(&self, lba: i64) -> Result<&DiscSpan> {
        Self::locate(&self.spans, lba)
    }

    fn locate(spans: &[DiscSpan], lba: i64) -> Result<&DiscSpan> {
        spans
            .get(spans.partition_point(|s| s.end <= lba))
            .filter(|s| s.start <= lba)
            .context("LBA outside disc")
    }

    /// Read raw main-channel bytes. No audio conversion or gap synthesis.
    pub fn read_sector(&mut self, lba: i64, out: &mut Sector) -> Result<()> {
        let span = Self::locate(&self.spans, lba)?;
        let (name, number) = span.stored_position(lba)?;
        self.archive.read_sector(name, number, out)
    }

    /// Fill a caller-owned audio buffer at an explicit position. Stops before
    /// the next index, track or gap. Only the returned prefix is filled.
    pub fn read_audio(&mut self, lba: i64, buffer: &mut [Sector]) -> Result<usize> {
        self.fill_audio(lba, buffer, false)
    }

    /// Like `read_audio`, but stop read-ahead at the end of the current
    /// compressed block. If the sector isn't stored in a single direct
    /// block, read only the requested sector. Always use the returned count.
    pub fn read_audio_block(&mut self, lba: i64, buffer: &mut [Sector]) -> Result<usize> {
        self.fill_audio(lba, buffer, true)
    }

    fn fill_audio(&mut self, lba: i64, buffer: &mut [Sector], limit_block: bool) -> Result<usize> {
        let span = Self::locate(&self.spans, lba)?;
        ensure!(span.mode == TrackMode::Audio, "Expected an AUDIO track");
        let (name, number) = span.stored_position(lba)?;
        let offset = number * SIZE as u64;
        let mut count = buffer.len().min(usize::try_from(span.end - lba)?);
        if limit_block && count > 1 {
            // Blocks follow file offsets, not disc LBAs or CUE indexes.
            let entry = self.archive.index.member(name)?;
            let i = entry.ranges.partition_point(|r| r.end <= offset);
            count = match entry.runs.get(i).context("Missing audio range")? {
                Run::Direct(_) => {
                    let remaining = (entry.ranges[i].end - offset) / SIZE as u64;
                    count.min(usize::try_from(remaining)?.max(1))
                }
                Run::Sectors(_) => 1,
            };
        }
        self.archive
            .read_range(name, offset, buffer[..count].as_flattened_mut())?;
        Ok(count)
    }
}

fn member_len(archive: &PooledArchive, name: &str) -> Result<u64> {
    let member = archive.index.member(name)?;
    Ok(member.ranges.last().map_or(0, |r| r.end))
}

fn check_directives(text: &str) -> Result<()> {
    for line in text.trim_start_matches('\u{feff}').lines() {
        let mut words = line.split_whitespace();
        let Some(key) = words.next() else { continue };
        match key.to_ascii_uppercase().as_str() {
            "FILE" | "TRACK" | "INDEX" | "PREGAP" | "POSTGAP" | "FLAGS" | "ISRC" | "CATALOG"
            | "TITLE" | "PERFORMER" | "SONGWRITER" | "CDTEXTFILE" => {}
            "REM" => {
                if let Some(key) = words.next() {
                    ensure!(
                        !matches!(
                            key.to_ascii_uppercase().as_str(),
                            "SESSION" | "LEAD-IN" | "LEAD-OUT"
                        ),
                        "Unsupported session timeline"
                    );
                }
            }
            _ => bail!("Unsupported playback directive {key}"),
        }
    }
    Ok(())
}
