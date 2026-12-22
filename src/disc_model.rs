//! Versioned analysis view. Source files remain authoritative for restoration.
//! A CUE gives file offsets. Q addresses are a separate clock on the disc.
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use crate::cue::CueFile;
use anyhow::Result;

pub(crate) const VERSION: u8 = 1;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Marker {
    pub track: u8,
    pub index: u8,
    pub data: bool,
}

impl std::fmt::Display for Marker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = if self.data { "data" } else { "audio" };
        write!(
            f,
            "track {:02} index {:02} ({kind})",
            self.track, self.index
        )
    }
}

pub(crate) struct DiscModel {
    // Only build a timeline when file offsets can be mapped unambiguously.
    starts: Vec<(u64, Marker)>,
    pub frames: Option<u64>,
    origin: u64,
    pub limitation: Option<&'static str>,
}

impl DiscModel {
    pub fn from_cue(
        folder: &Path,
        files: &[CueFile],
        combined: &BTreeSet<String>,
        sessions: bool,
    ) -> Result<Self> {
        let unknown = |why| Self {
            starts: vec![],
            frames: None,
            origin: 0,
            limitation: Some(why),
        };
        if files.is_empty() {
            return Ok(unknown("no CUE timeline"));
        }
        if sessions {
            return Ok(unknown("session declarations require a separate timeline"));
        }
        let mut starts = Vec::new();
        let mut offset = 0;
        for file in files {
            let stride = if combined.contains(&file.name) {
                2448
            } else {
                2352
            };
            let length = fs::metadata(folder.join(&file.name))?.len();
            if file.kind != "BINARY" || length % stride != 0 || file.tracks[0].start() != 0 {
                return Ok(unknown("ambiguous frame boundaries"));
            }
            for track in &file.tracks {
                if !matches!(
                    track.mode.as_str(),
                    "AUDIO" | "MODE1/2352" | "MODE2/2352" | "MODE1/2448" | "MODE2/2448"
                ) {
                    return Ok(unknown("unsupported track mode"));
                }
                if track.pregap.is_some() || track.postgap.is_some() {
                    return Ok(unknown("declared gaps have no stored frame mapping"));
                }
                for &(index, frame) in &track.indexes {
                    if frame >= length / stride {
                        return Ok(unknown("index outside stored frames"));
                    }
                    starts.push((
                        offset + frame,
                        Marker {
                            track: track.number,
                            index,
                            data: track.mode != "AUDIO",
                        },
                    ));
                }
            }
            offset += length / stride;
        }
        // The first track's INDEX 01 conventionally starts at absolute 00:02:00.
        // Never use the ordinal of a SUB record as its absolute Q address.
        let Some(&(origin, _)) = starts.iter().find(|(_, m)| m.track == 1 && m.index == 1) else {
            return Ok(unknown("no track 01 index 01 anchor"));
        };
        Ok(Self {
            starts,
            frames: Some(offset),
            origin,
            limitation: None,
        })
    }

    pub fn marker(&self, absolute: u64) -> Option<Marker> {
        let frame = (absolute + self.origin).checked_sub(150)?;
        if frame >= self.frames? {
            return None;
        }
        let i = self.starts.partition_point(|(start, _)| *start <= frame);
        Some(self.starts[i.checked_sub(1)?].1)
    }
}
