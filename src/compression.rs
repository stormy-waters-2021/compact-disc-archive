//! Validate the requested output before opening input files. Presets also
//! depend on whether the sector plan contains complete audio sectors.
use std::path::Path;

use anyhow::{Result, ensure};

use crate::Options;

const DEFAULT_LZMA2_PRESET: u32 = 6;

#[derive(Clone, Copy, Debug)]
pub enum Preset {
    Fast,
    Balanced,
    Maximum,
}

/// CDLA processing phases. Creation reports bytes per pass. Extraction
/// reports cumulative bytes across decompression, hashing and DAT checks.
/// Protection and recovery count bytes per stage, restarting verification
/// for each disc. Publishing is the final cancellation checkpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum ArchiveStage {
    CheckingSource = 1,
    Hashing = 2,
    Planning = 3,
    Compressing = 4,
    Decoding = 5,
    CheckingFiles = 6,
    Publishing = 7,
    VerifyingArchive = 8,
    HashingArchive = 9,
    ComputingParity = 10,
    CheckingProtection = 11,
    Rebuilding = 12,
    /// One-based disc number and disc count, rather than byte counts.
    SelectingDisc = 13,
    CheckingHashes = 14,
    CheckingDat = 15,
    ComparingSource = 16,
    CopyingBlocks = 17,
    VerifyingSet = 18,
    /// One-based item number and total independent inputs.
    SelectingItem = 19,
}

pub(crate) enum Profile {
    Preset(Preset),
    Manual { data: u16, audio: u16 },
}

impl Options {
    /// A non-indexed output uses the standard tar.zst writer.
    pub(crate) fn indexed_profile(
        &self,
        output: &Path,
        preset: Option<Preset>,
    ) -> Result<Option<Profile>> {
        let extension = output.extension().unwrap_or_default().to_ascii_lowercase();
        let indexed = extension == "cdla";
        if let Some(level) = self.lzma_effort {
            ensure!(level <= 9, "LZMA2 effort must be between 0 and 9");
        }
        if let Some(preset) = preset {
            ensure!(indexed, "{preset:?} requires a .cdla output");
            ensure!(
                self.lzma_effort.is_none()
                    && !self.fast
                    && !self.track_aligned
                    && self.page_payloads.is_none()
                    && self.audio_sectors.is_none(),
                "{preset:?} selects its own block sizes and codecs"
            );
        }
        ensure!(
            indexed || (self.lzma_effort.is_none() && !self.fast),
            "Page compression requires CDLA output"
        );
        ensure!(
            !(self.fast && self.lzma_effort.is_some()),
            "Fast compression cannot use LZMA2"
        );
        if preset.is_none() && (self.track_aligned || self.flac_reuse.is_some()) {
            ensure!(
                indexed && self.audio_sectors.is_some(),
                "Block alignment and reuse require CDLA output and FLAC audio"
            );
        }
        if !indexed {
            ensure!(
                extension != "cdlas" && extension != "cdls",
                "Use bundle to create a .cdlas set"
            );
            // Reserve the archive family extensions so a typo cannot produce a mislabeled tarball.
            ensure!(
                !extension.as_encoded_bytes().starts_with(b"cdl"),
                "Choose .cdla for a disc or .tar.zst for a tar archive"
            );
            ensure!(
                self.audio_sectors.is_none() && self.page_payloads.is_none(),
                "Choose .cdla for audio compression or indexed block options"
            );
            return Ok(None);
        }
        ensure!(
            self.dat.is_some(),
            "Creating an indexed archive requires --dat PATH"
        );
        if let Some(preset) = preset {
            return Ok(Some(Profile::Preset(preset)));
        }
        Ok(Some(self.manual_profile()?))
    }

    fn manual_profile(&self) -> Result<Profile> {
        let data = self.page_payloads.unwrap_or(128);
        let audio = self.audio_sectors.unwrap_or(256);
        ensure!(
            (1..=2048).contains(&audio),
            "Expected 1 to 2048 sectors per audio block"
        );
        ensure!(
            (1..=2048).contains(&data),
            "Expected 1 to 2048 sectors per block"
        );
        Ok(Profile::Manual { data, audio })
    }
}

pub(crate) struct Settings {
    pub page_sectors: u16,
    pub audio_sectors: u16,
    pub try_level_16: bool,
    pub lzma_preset: Option<u32>,
    pub page_workers: usize,
    pub flac_workers: usize,
    pub reuse_audio: bool,
    pub track_aligned: bool,
}

impl Profile {
    pub(crate) fn resolve(self, options: &Options, has_audio: bool) -> Settings {
        match self {
            Self::Manual { data, audio } => Settings {
                page_sectors: data,
                audio_sectors: audio,
                try_level_16: !options.fast,
                lzma_preset: options.lzma_effort,
                page_workers: 1,
                flac_workers: 1,
                reuse_audio: options.flac_reuse.unwrap_or(false),
                track_aligned: options.track_aligned,
            },
            Self::Preset(preset) => {
                let workers = std::thread::available_parallelism().map_or(1, |n| n.get());
                let (page_sectors, audio_sectors, lzma_preset, page_workers) = match preset {
                    Preset::Fast => (128, 256, None, 1),
                    Preset::Balanced if has_audio => (32, 32, None, workers.min(4)),
                    // Two encoders capture most of the speedup on large data pages
                    // while limiting the extra CPU and memory used by level 16.
                    Preset::Balanced => (128, 256, None, workers.min(2)),
                    Preset::Maximum => (2048, 256, Some(DEFAULT_LZMA2_PRESET), workers.min(4)),
                };
                Settings {
                    page_sectors,
                    audio_sectors,
                    try_level_16: !matches!(preset, Preset::Fast),
                    lzma_preset,
                    page_workers,
                    flac_workers: workers.min(6),
                    reuse_audio: options.flac_reuse.unwrap_or(true),
                    track_aligned: false,
                }
            }
        }
    }
}
