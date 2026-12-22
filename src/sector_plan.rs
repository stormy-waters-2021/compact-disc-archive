//! Per-file sector encodings and audio track boundaries shared by the CDLA
//! writer and compression experiments. Unplanned files are kept verbatim.
use std::collections::BTreeMap;

use crate::cue::CueFile;
use crate::sector::Encoding;

#[derive(Default)]
pub(crate) struct SectorPlan {
    files: BTreeMap<String, Vec<Encoding>>,
    audio_starts: BTreeMap<String, Vec<u64>>,
}

impl SectorPlan {
    pub(crate) fn sectors_mut(&mut self, name: &str) -> &mut Vec<Encoding> {
        self.files.entry(name.to_owned()).or_default()
    }

    /// Record AUDIO INDEX 01 positions in file sectors, after any stored pregap.
    pub(crate) fn plan_file(&mut self, layout: &CueFile) -> &mut Vec<Encoding> {
        let starts = layout
            .tracks
            .iter()
            .filter(|track| track.mode == "AUDIO")
            .map(|track| track.start() + track.stored_gap())
            .collect();
        self.audio_starts.insert(layout.name.clone(), starts);
        self.sectors_mut(&layout.name)
    }

    pub(crate) fn audio_starts(&self, name: &str) -> &[u64] {
        self.audio_starts
            .get(name)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    pub(crate) fn sectors(&self, name: &str) -> &[Encoding] {
        self.files.get(name).map(Vec::as_slice).unwrap_or_default()
    }
}
