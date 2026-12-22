//! CDLA single discs, CDLAS sets and standard tar.zst.
mod analysis;
mod archive;
mod audio;
mod batch;
mod blocks;
mod compression;
mod cue;
mod disc;
mod disc_model;
mod disc_order;
mod experiments;
mod extraction;
mod indexed;
mod pcm;
mod recovery;
mod redump;
mod sector;
mod sector_plan;
mod subchannel;

pub use analysis::{analyze, analyze_cancellable, analyze_with_trial};
pub use batch::{Batch, BatchReport};
pub use compression::{ArchiveStage, Preset as CompressionPreset};
pub use disc_order::{DiscOrder, preview_disc_order};
pub use experiments::sector::sector_trial;
pub use indexed::Stats;
pub use indexed::pool::PooledArchive as IndexedArchive;
pub use indexed::pool::playback::{DiscReader, DiscSpan, SectorSource, TrackMode};
pub use indexed::pool::{PoolStats, PooledArchive, audio_trial, flac_trial, page_trial};
pub use indexed::set::{BundleReport, SetArchive};
pub use recovery::ProtectionLevel;
pub use redump::Match;

use std::io::{BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use compression::Preset;
use indexed::Input;
use redump::Catalog;

enum ReadProgress<'a> {
    Decode(&'a mut dyn FnMut(u64, u64) -> Result<()>),
    AllPasses(&'a mut dyn FnMut(u64, u64) -> Result<()>),
}

#[derive(Default)]
pub struct Options {
    /// Override block reuse for controlled FLAC comparisons.
    pub flac_reuse: Option<bool>,
    /// Start a fresh FLAC block at each AUDIO INDEX 01 in manual trials.
    pub track_aligned: bool,
    /// Restrict manual compression to Zstandard level 6.
    pub fast: bool,
    /// Optional LZMA2 effort for serial benchmark pages (0–9).
    pub lzma_effort: Option<u32>,
    pub dat: Option<PathBuf>,
    /// Distinct payloads per CDLA data page.
    pub page_payloads: Option<u16>,
    /// Manual FLAC block size. Omit to use Zstandard for manual audio comparisons.
    pub audio_sectors: Option<u16>,
    /// Allow Verify, Extract, Check Protection and Recover without a Redump DAT.
    /// Stored SHA-256 checks still run. Leave `dat` unset when using this option.
    pub skip_dat_check: bool,
    /// Permit compression to replace an existing single-disc CDLA after verification.
    pub overwrite_cdla: bool,
}

pub struct Report {
    /// True only after a verified archive replaces an existing CDLA.
    pub replaced: bool,
    pub files: usize,
    pub reference: Option<Match>,
    pub indexed: Option<Stats>,
}

pub fn compress(folder: &Path, output: &Path) -> Result<usize> {
    Ok(Options::default().compress(folder, output)?.files)
}

pub fn verify(input: &Path, against: Option<&Path>) -> Result<usize> {
    Ok(Options::default().verify(input, against)?.files)
}

pub fn extract(input: &Path, destination: &Path) -> Result<usize> {
    Ok(Options::default().extract(input, destination)?.files)
}

pub fn check_dat(folder: &Path, dat: &Path) -> Result<Match> {
    check_dat_cancellable(folder, dat, || Ok(()))
}

/// Check for cancellation around DAT parsing, while hashing and during catalog searches.
pub fn check_dat_cancellable(
    folder: &Path,
    dat: &Path,
    mut checkpoint: impl FnMut() -> Result<()>,
) -> Result<Match> {
    checkpoint()?;
    let names = disc::files(folder)?;
    let text = redump::read(dat)?;
    let catalog = Catalog::parse(&text)?;
    checkpoint()?;
    let found = catalog.check_with_progress(folder, &names, &mut |_| checkpoint())?;
    checkpoint()?;
    Ok(found)
}

impl Options {
    fn dat_text(&self) -> Result<Option<String>> {
        self.dat.as_deref().map(redump::read).transpose()
    }

    /// Use Balanced for CDLA and the standard tar writer for non-indexed output.
    pub fn compress(&self, folder: &Path, output: &Path) -> Result<Report> {
        if output
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cdla"))
        {
            self.compress_balanced(folder, output)
        } else {
            self.compress_inner(folder, output, None)
        }
    }

    /// CDLA speed preset with level 6 data pages and shared FLAC audio.
    pub fn compress_fast(&self, folder: &Path, output: &Path) -> Result<Report> {
        self.compress_inner(folder, output, Some(Preset::Fast))
    }

    /// Low-level writer for benchmarks and compatibility tests.
    pub fn compress_manual(&self, folder: &Path, output: &Path) -> Result<Report> {
        self.compress_inner(folder, output, None)
    }

    /// CDLA playback preset with shorter FLAC blocks for CUE audio.
    pub fn compress_balanced(&self, folder: &Path, output: &Path) -> Result<Report> {
        self.compress_inner(folder, output, Some(Preset::Balanced))
    }

    /// CDLA storage preset with LZMA2 preset 6 and Zstandard.
    pub fn compress_maximum(&self, folder: &Path, output: &Path) -> Result<Report> {
        self.compress_inner(folder, output, Some(Preset::Maximum))
    }

    fn compress_inner(
        &self,
        folder: &Path,
        output: &Path,
        preset: Option<Preset>,
    ) -> Result<Report> {
        self.compress_reporting(folder, output, preset, &mut |_, _, _| Ok(()), |_| Ok(()))
    }

    /// Report the current stage, bytes processed and total bytes in that stage.
    /// A zero total means no percentage is available. Only success confirms publication.
    pub fn compress_cdla_with_progress(
        &self,
        folder: &Path,
        output: &Path,
        preset: CompressionPreset,
        mut progress: impl FnMut(ArchiveStage, u64, u64),
    ) -> Result<Report> {
        // Keep the original six-stage notifications for existing callers.
        let mut previous = None;
        self.compress_cdla_cancellable(folder, output, preset, |stage, done, total| {
            if stage != ArchiveStage::Publishing && (total != 0 || previous != Some(stage)) {
                progress(stage, done, total);
            }
            previous = Some(stage);
            Ok(())
        })
    }

    /// Return an error to discard the temporary archive. Publishing (0, 0)
    /// is the last checkpoint before committing the verified file.
    pub fn compress_cdla_cancellable(
        &self,
        folder: &Path,
        output: &Path,
        preset: CompressionPreset,
        mut progress: impl FnMut(ArchiveStage, u64, u64) -> Result<()>,
    ) -> Result<Report> {
        self.compress_reporting(folder, output, Some(preset), &mut progress, |_| Ok(()))
    }

    fn compress_reporting(
        &self,
        input: &Path,
        output: &Path,
        preset: Option<Preset>,
        progress: &mut dyn FnMut(ArchiveStage, u64, u64) -> Result<()>,
        confirm_replace: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<Report> {
        let replace = if self.overwrite_cdla {
            ensure!(
                output
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("cdla")),
                "Replacement is available only for .cdla archives"
            );
            existing_cdla(output)?
        } else {
            ensure_new_output(output)?;
            None
        };
        let parent = output_parent(output)?;
        let source_path = input.canonicalize()?;
        ensure!(
            !parent.starts_with(&source_path),
            "Save the archive outside the disc folder"
        );
        if replace.is_some() {
            ensure!(
                output.canonicalize()? != source_path,
                "Choose an output different from the input archive"
            );
            confirm_replace(output)?;
        }
        let profile = self.indexed_profile(output, preset)?;
        progress(ArchiveStage::CheckingSource, 0, 0)?;
        let xml = self.dat_text().context("Source DAT check failed")?;
        let catalog = xml
            .as_deref()
            .map(Catalog::parse)
            .transpose()
            .context("Source DAT check failed")?;
        let (temporary, _, mut report) =
            self.stage_archive(input, &parent, profile, catalog.as_ref(), progress)?;
        progress(ArchiveStage::Publishing, 0, 0)?;
        if let Some(original) = replace {
            // Check the header, length and modification time again before replacing.
            ensure!(
                existing_cdla(output)? == Some(original),
                "The destination changed during compression. Check {} and try again.",
                output.display()
            );
            temporary.persist(output)?;
            report.replaced = true;
        } else {
            temporary.persist_noclobber(output)?;
        }
        Ok(report)
    }

    // Bundle consumes the verified temporary archive directly, without saving
    // an intermediate CDLA or signalling publication of the whole set.
    fn stage_archive(
        &self,
        input: &Path,
        parent: &Path,
        profile: Option<compression::Profile>,
        catalog: Option<&Catalog<'_>>,
        progress: &mut dyn FnMut(ArchiveStage, u64, u64) -> Result<()>,
    ) -> Result<(tempfile::NamedTempFile, String, Report)> {
        if matches!(profile, Some(compression::Profile::Preset(_))) && input.is_file() {
            ensure!(
                input
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("cdla")),
                "Choose a disc image folder or a .cdla archive"
            );
            let staging = tempfile::tempdir()?;
            let mut reader = indexed::pool::PooledArchive::open(input)?;
            let (original, reference) = indexed::set::restore_checked(
                &mut reader,
                staging.path(),
                catalog,
                &mut |done, size| progress(ArchiveStage::VerifyingArchive, done, size * 3),
            )?;
            drop(reader);
            let (archive, manifest, report) =
                self.stage_folder(staging.path(), parent, profile, catalog, progress)?;
            staging
                .close()
                .context("Could not remove temporary input files")?;
            ensure!(
                original == manifest && reference == report.reference,
                "Recompressed disc differs from the input archive"
            );
            return Ok((archive, manifest, report));
        }
        self.stage_folder(input, parent, profile, catalog, progress)
    }

    fn stage_folder(
        &self,
        folder: &Path,
        parent: &Path,
        profile: Option<compression::Profile>,
        catalog: Option<&Catalog<'_>>,
        progress: &mut dyn FnMut(ArchiveStage, u64, u64) -> Result<()>,
    ) -> Result<(tempfile::NamedTempFile, String, Report)> {
        let names = disc::files(folder)?;
        let mut pending = 0u64;
        let mut advance = |stage, bytes: u64| {
            pending += bytes;
            if bytes == 0 || pending >= 1024 * 1024 {
                progress(stage, 0, 0)?;
                pending = 0;
            }
            Ok(())
        };
        let source = catalog
            .map(|dat| {
                dat.check_with_progress(folder, &names, &mut |bytes| {
                    advance(ArchiveStage::CheckingSource, bytes)
                })
            })
            .transpose()
            .context("Source DAT check failed")?;
        advance(ArchiveStage::Hashing, 0)?;
        let manifest = archive::manifest_with_progress(folder, &names, &mut |bytes| {
            advance(ArchiveStage::Hashing, bytes)
        })?;
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        if let Some(profile) = profile {
            progress(ArchiveStage::Planning, 0, 0)?;
            indexed::pool::write(
                temporary.as_file_mut(),
                folder,
                &names,
                profile,
                self,
                progress,
            )?;
        } else {
            let mut writer = BufWriter::new(temporary.as_file_mut());
            archive::write(&mut writer, folder, &names, &manifest)?;
            writer.flush()?;
        }
        // Verify the encoder with the built-in decoder that readers will use.
        let (restored, report) = self.read_with_progress(
            Input::new(temporary.reopen()?)?,
            None,
            catalog,
            ReadProgress::AllPasses(&mut |done, total| {
                if done <= total {
                    progress(ArchiveStage::Decoding, done, total)?;
                }
                if done >= total {
                    progress(ArchiveStage::CheckingFiles, 0, 0)?;
                }
                Ok(())
            }),
        )?;
        ensure!(
            restored == manifest,
            "Archive differs from the original files"
        );
        ensure!(
            source == report.reference,
            "The decompressed files matched a different Redump release than the originals"
        );
        Ok((temporary, manifest, report))
    }

    pub fn verify(&self, input: &Path, against: Option<&Path>) -> Result<Report> {
        self.verify_input(Input::open(input)?, against, &mut |_, _, _| Ok(()))
    }

    /// Verify a single CDLA. Returning an error from the decoded-byte
    /// callback stops the operation and removes any scratch files.
    pub fn verify_cdla_with_progress(
        &self,
        path: &Path,
        mut progress: impl FnMut(u64, u64) -> Result<()>,
    ) -> Result<Report> {
        let input = Input::open(path)?;
        ensure!(
            input.is_indexed() && !input.is_set(),
            "Select a single CDLA archive"
        );
        let (_, report) = self.read_input(input, None, ReadProgress::Decode(&mut progress))?;
        Ok(report)
    }

    fn verify_input(
        &self,
        input: Input,
        against: Option<&Path>,
        progress: &mut dyn FnMut(ArchiveStage, u64, u64) -> Result<()>,
    ) -> Result<Report> {
        let (manifest, report) = self.read_input(
            input,
            None,
            ReadProgress::AllPasses(&mut |done, size| {
                progress(ArchiveStage::VerifyingArchive, done, size)
            }),
        )?;
        if let Some(folder) = against {
            compare_source(folder, &manifest, progress)?;
        }
        Ok(report)
    }

    pub fn extract(&self, input: &Path, destination: &Path) -> Result<Report> {
        self.extract_with_progress(input, destination, |_, _, _| {})
    }

    /// For CDLA, count bytes across restoration, SHA-256 readback and the
    /// optional DAT check. Only report completion after publication.
    pub fn extract_with_progress(
        &self,
        input: &Path,
        destination: &Path,
        mut progress: impl FnMut(ArchiveStage, u64, u64),
    ) -> Result<Report> {
        self.extract_with_confirmation(input, destination, &mut progress, extraction::refuse)
    }

    /// Ask once about conflicting paths relative to the destination, after verification.
    pub fn extract_with_confirmation(
        &self,
        input: &Path,
        destination: &Path,
        mut progress: impl FnMut(ArchiveStage, u64, u64),
        mut confirm: impl FnMut(&[PathBuf]) -> Result<()>,
    ) -> Result<Report> {
        self.extract_cancellable(
            input,
            destination,
            |stage, done, total| {
                if stage != ArchiveStage::Publishing {
                    progress(stage, done, total);
                }
                Ok(())
            },
            &mut confirm,
        )
    }

    /// Return an error to stop before publishing. Publishing (0, 0) is the
    /// final checkpoint. Completion is informational once files are in place.
    pub fn extract_cancellable(
        &self,
        input: &Path,
        destination: &Path,
        mut progress: impl FnMut(ArchiveStage, u64, u64) -> Result<()>,
        mut confirm: impl FnMut(&[PathBuf]) -> Result<()>,
    ) -> Result<Report> {
        let output =
            extraction::Destination::new(destination, input, self.dat.as_deref(), &mut confirm);
        let input = Input::open(input)?;
        ensure!(!input.is_set(), "Use extract_members for a CDLAS set");
        self.extract_inputs(input, None, output, &mut progress)?
            .pop()
            .context("Missing disc report")
    }

    fn read_input(
        &self,
        input: Input,
        destination: Option<&Path>,
        progress: ReadProgress<'_>,
    ) -> Result<(String, Report)> {
        let xml = self.dat_text().context("Could not read the Redump DAT")?;
        let catalog = xml
            .as_deref()
            .map(Catalog::parse)
            .transpose()
            .context("Could not parse the Redump DAT")?;
        self.read_with_progress(input, destination, catalog.as_ref(), progress)
    }

    // A DAT check reads the actual decoded files, never hashes claimed by the index.
    fn read(
        &self,
        input: Input,
        destination: Option<&Path>,
        catalog: Option<&Catalog<'_>>,
    ) -> Result<(String, Report)> {
        self.read_with_progress(
            input,
            destination,
            catalog,
            ReadProgress::Decode(&mut |_, _| Ok(())),
        )
    }

    fn read_with_progress(
        &self,
        input: Input,
        destination: Option<&Path>,
        catalog: Option<&Catalog<'_>>,
        progress: ReadProgress<'_>,
    ) -> Result<(String, Report)> {
        ensure!(
            !input.is_set(),
            "Use verify_members or extract_members for a CDLAS set"
        );
        let native = input.is_indexed();
        ensure!(
            !native || catalog.is_some() || self.skip_dat_check,
            "Supply --dat PATH or use --skip-dat-check to verify stored SHA-256 hashes without a Redump DAT"
        );
        let scratch = if catalog.is_some() && destination.is_none() {
            Some(tempfile::tempdir()?)
        } else {
            None
        };
        let target = destination.or_else(|| scratch.as_ref().map(|dir| dir.path()));
        let result = Self::decode(input, target, catalog, progress);
        if let Some(dir) = scratch {
            dir.close()
                .context("Could not remove temporary verification files")?;
        }
        result
    }

    fn decode(
        input: Input,
        target: Option<&Path>,
        catalog: Option<&Catalog<'_>>,
        mut progress: ReadProgress<'_>,
    ) -> Result<(String, Report)> {
        let native = input.is_indexed();
        let mut restored = 0;
        let (manifest, indexed) = if native {
            let mut reader = IndexedArchive::load(input)?;
            let manifest = reader.restore_with_progress(target, &mut |done, size| {
                match &mut progress {
                    ReadProgress::Decode(callback) => callback(done, size)?,
                    ReadProgress::AllPasses(callback) => {
                        restored = done;
                        callback(done, size)?;
                    }
                }
                Ok(())
            })?;
            (manifest, Some(reader.stats().clone()))
        } else {
            // A tar stream has no upfront byte total. Still poll for cancellation.
            let mut bytes = 0;
            let mut advance = |n| {
                bytes += n;
                if bytes >= 1024 * 1024 {
                    if let ReadProgress::AllPasses(callback) = &mut progress {
                        callback(0, 0)?;
                    }
                    bytes = 0;
                }
                Ok(())
            };
            let manifest = archive::read(BufReader::new(input.into_file()), target, &mut advance)?;
            (manifest, None)
        };
        let reference = if let Some(folder) = target {
            check_restored(folder, &manifest, catalog, restored, progress)?
        } else {
            None
        };
        let files = manifest.lines().count();
        Ok((
            manifest,
            Report {
                replaced: false,
                files,
                reference,
                indexed,
            },
        ))
    }
}

fn extraction_stage(done: u64, size: u64) -> ArchiveStage {
    if done < size {
        ArchiveStage::Decoding
    } else if done < 2 * size {
        ArchiveStage::Hashing
    } else {
        ArchiveStage::CheckingFiles
    }
}

fn check_restored(
    folder: &Path,
    manifest: &str,
    catalog: Option<&Catalog<'_>>,
    restored: u64,
    mut progress: ReadProgress<'_>,
) -> Result<Option<Match>> {
    let mut done = restored;
    let mut reported = done;
    let mut advance = |bytes| {
        if let ReadProgress::AllPasses(callback) = &mut progress {
            if bytes == 0 {
                return callback(reported, restored);
            }
            done += bytes;
            // The final DAT byte is only confirmed once the catalog entry matches.
            if restored > 0 && done == 3 * restored {
                return Ok(());
            }
            if done - reported >= 1024 * 1024 || done == 2 * restored {
                callback(done, restored)?;
                reported = done;
            }
        }
        Ok(())
    };
    let names = compare_folder_with_progress(folder, manifest, &mut advance)?;
    let reference = catalog
        .map(|dat| dat.check_with_progress(folder, &names, &mut advance))
        .transpose()
        .context("Checking decompressed files against the Redump DAT")?;
    if reference.is_some()
        && restored > 0
        && let ReadProgress::AllPasses(callback) = progress
    {
        callback(done, restored)?;
    }
    Ok(reference)
}

fn compare_source(
    folder: &Path,
    manifest: &str,
    progress: &mut dyn FnMut(ArchiveStage, u64, u64) -> Result<()>,
) -> Result<()> {
    progress(ArchiveStage::ComparingSource, 0, 0)?;
    let mut bytes = 0;
    let mut reported = 0;
    compare_folder_with_progress(folder, manifest, &mut |n| {
        bytes += n;
        if bytes - reported >= 1024 * 1024 {
            progress(ArchiveStage::ComparingSource, bytes, 0)?;
            reported = bytes;
        }
        Ok(())
    })?;
    Ok(())
}

fn compare_folder_with_progress(
    folder: &Path,
    manifest: &str,
    advance: &mut dyn FnMut(u64) -> Result<()>,
) -> Result<Vec<String>> {
    let names = disc::files(folder)?;
    ensure!(
        archive::manifest_with_progress(folder, &names, advance)? == manifest,
        "File names or contents differ from {}",
        folder.display()
    );
    Ok(names)
}

fn existing_cdla(path: &Path) -> Result<Option<(u64, std::time::SystemTime)>> {
    let metadata = match path.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        metadata.is_file(),
        "Cannot replace a folder or link at {}",
        path.display()
    );
    let input = Input::open(path)
        .with_context(|| format!("Cannot identify the archive at {}", path.display()))?;
    ensure!(
        input.is_indexed() && !input.is_set(),
        "Only a single-disc CDLA archive can be replaced at {}",
        path.display()
    );
    Ok(Some((metadata.len(), metadata.modified()?)))
}

fn ensure_new_output(path: &Path) -> Result<()> {
    ensure!(
        !path.try_exists()?,
        "Output already exists at {}. Choose a different name.",
        path.display()
    );
    Ok(())
}

fn new_output_parent(path: &Path) -> Result<PathBuf> {
    ensure_new_output(path)?;
    output_parent(path)
}

fn output_parent(path: &Path) -> Result<PathBuf> {
    let parent = path.parent().context("Missing output directory")?;
    Ok(parent.join(".").canonicalize()?)
}
