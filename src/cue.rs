//! File-relative CUE positions for sector planning. Never regenerate a sheet from this view.
use anyhow::{Context, Result, ensure};

use crate::disc::cue_reference;

pub(crate) struct CueFile {
    pub name: String,
    pub kind: String,
    pub tracks: Vec<Track>,
}

#[derive(Default)]
pub(crate) struct Track {
    pub number: u8,
    pub mode: String,
    pub indexes: Vec<(u8, u64)>,
    pub pregap: Option<u64>,
    pub postgap: Option<u64>,
    pub flags: String,
    pub isrc: Option<String>,
}

impl Track {
    // INDEX 00 is part of the file. A PREGAP directive consumes no input bytes.
    pub fn start(&self) -> u64 {
        self.indexes[0].1
    }

    pub fn stored_gap(&self) -> u64 {
        if self.indexes[0].0 == 0 {
            self.indexes[1].1 - self.start()
        } else {
            0
        }
    }
}

fn frames(time: &str) -> Result<u64> {
    let mut fields = time.split(':');
    let mut next = || -> Result<u64> {
        let digits = fields.next().context("Expected MM:SS:FF")?;
        ensure!(
            digits.bytes().all(|b| b.is_ascii_digit()),
            "Invalid time {time}"
        );
        Ok(digits.parse::<u32>()?.into())
    };
    let (minutes, seconds, frames) = (next()?, next()?, next()?);
    ensure!(
        seconds < 60 && frames < 75 && fields.next().is_none(),
        "Invalid time {time}"
    );
    Ok((minutes * 60 + seconds) * 75 + frames)
}

pub(crate) fn parse(text: &str, names: &[String]) -> Result<Vec<CueFile>> {
    let mut files = Vec::new();
    for (i, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        parse_line(line.trim(), names, &mut files)
            .with_context(|| format!("CUE line {}", i + 1))?;
    }
    let mut last_track = 0;
    for file in &files {
        ensure!(!file.tracks.is_empty(), "Missing TRACK for {:?}", file.name);
        for track in &file.tracks {
            ensure!(
                track.number > last_track,
                "Out-of-order TRACK {}",
                track.number
            );
            last_track = track.number;
            ensure!(
                track.indexes.iter().any(|&(n, _)| n == 1),
                "Missing INDEX 01 for track {}",
                track.number
            );
        }
        for pair in file.tracks.windows(2) {
            ensure!(
                pair[0]
                    .indexes
                    .iter()
                    .all(|&(_, frame)| frame < pair[1].start()),
                "Overlapping tracks in {:?}",
                file.name
            );
        }
    }
    Ok(files)
}

fn parse_line(line: &str, names: &[String], files: &mut Vec<CueFile>) -> Result<()> {
    let mut parts = line.splitn(2, char::is_whitespace);
    let command = parts.next().unwrap_or_default().to_ascii_uppercase();
    let args = parts.next().unwrap_or_default().trim_start();
    let track = files.last_mut().and_then(|f| f.tracks.last_mut());
    match command.as_str() {
        "FILE" => {
            let (name, kind) = cue_reference(args).context("Invalid FILE")?;
            ensure!(names.iter().any(|n| n == name), "Missing file {name:?}");
            ensure!(
                !files.iter().any(|f| f.name == name),
                "Repeated FILE {name:?}"
            );
            files.push(CueFile {
                name: name.to_owned(),
                kind: kind.trim().to_ascii_uppercase(),
                tracks: Vec::new(),
            });
        }
        "TRACK" | "INDEX" => {
            let mut fields = args.split_whitespace();
            let number = fields.next().context("Expected a number")?.parse::<u8>()?;
            let value = fields.next().context("Missing mode or time")?;
            ensure!(number <= 99 && fields.next().is_none(), "Invalid {command}");
            if command == "TRACK" {
                let file = files.last_mut().context("TRACK before FILE")?;
                file.tracks.push(Track {
                    number,
                    mode: value.to_ascii_uppercase(),
                    ..Track::default()
                });
            } else {
                let track = track.context("INDEX before TRACK")?;
                let frame = frames(value)?;
                if let Some(&(prev, offset)) = track.indexes.last() {
                    ensure!(number > prev && frame >= offset, "Out-of-order INDEX");
                }
                track.indexes.push((number, frame));
            }
        }
        "PREGAP" | "POSTGAP" => {
            let track = track.context("Gap before TRACK")?;
            let gap = if command == "PREGAP" {
                &mut track.pregap
            } else {
                &mut track.postgap
            };
            ensure!(gap.is_none(), "Repeated {command}");
            *gap = Some(frames(args)?);
        }
        "FLAGS" => track.context("FLAGS before TRACK")?.flags = args.to_owned(),
        "ISRC" => track.context("ISRC before TRACK")?.isrc = Some(args.to_owned()),
        _ => {} // Other directives remain intact in the original CUE.
    }
    Ok(())
}
