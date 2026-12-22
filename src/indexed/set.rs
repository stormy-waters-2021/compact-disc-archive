//! Compact Disc Lossless Archive Sets (CDLAS).
mod verify_bundle;

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Seek, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use tempfile::NamedTempFile;

use super::pool::{PooledArchive, collection};
use super::{CDLAS_HEADER, Format, Input, Stats, write_index};
use crate::redump::{self, Catalog};
use crate::{
    ArchiveStage, Options, ReadProgress, Report, check_restored, compare_source, extraction,
    new_output_parent,
};

#[derive(Debug)]
pub struct BundleReport {
    pub stats: Stats,
    pub order: crate::DiscOrder,
    /// Verified release names in the saved set's order.
    pub releases: Vec<String>,
}

struct PreparedDisc {
    source: collection::Source,
    release: String,
    manifest: String,
}

/// Disc numbers start at one. Keep the archive unchanged while open.
pub struct SetArchive {
    active: usize,
    members: Vec<collection::SetMember>,
    reader: PooledArchive,
}

impl SetArchive {
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_at(Input::open(path)?, 1)
    }

    fn open_at(input: Input, number: usize) -> Result<Self> {
        let active = number.checked_sub(1).context("Invalid disc number 0")?;
        ensure!(input.is_set(), "Expected a CDLAS set");
        let (members, reader) = collection::open(input.file, active)?;
        Ok(Self {
            active,
            members,
            reader,
        })
    }

    pub fn disc_count(&self) -> usize {
        self.members.len()
    }

    pub fn current_disc(&self) -> usize {
        self.active + 1
    }

    pub fn release(&self) -> &str {
        &self.members[self.active].release
    }

    pub fn file_names(&self) -> impl Iterator<Item = &str> {
        self.reader.members().map(|(name, _)| name)
    }

    /// Set-wide block totals and cache counters. Pool details describe the active disc.
    pub fn stats(&self) -> &Stats {
        self.reader.stats()
    }

    pub fn select_disc(&mut self, number: usize) -> Result<()> {
        ensure!(
            (1..=self.disc_count()).contains(&number),
            "Invalid disc number {number}"
        );
        if self.current_disc() != number {
            // Global validation binds each offset to exactly one block, so
            // shared cached blocks remain valid across disc switches.
            let next = number - 1;
            collection::switch(
                &mut self.members,
                &mut self.reader,
                self.active,
                next,
                |_| Ok(()),
            )?;
            self.active = next;
        }
        Ok(())
    }

    pub fn read_range(&mut self, name: &str, start: u64, out: &mut [u8]) -> Result<()> {
        self.reader.read_range(name, start, out)
    }

    fn restore_disc(
        &mut self,
        catalog: Option<&Catalog<'_>>,
        target: &Path,
        progress: &mut dyn FnMut(u64, u64) -> Result<()>,
    ) -> Result<(String, Report)> {
        let (manifest, reference) = restore_checked(&mut self.reader, target, catalog, progress)?;
        if let Some(found) = &reference {
            ensure!(found.release == self.release(), "Unexpected DAT release");
        }
        Ok((
            manifest,
            Report {
                replaced: false,
                files: self.file_names().count(),
                reference,
                indexed: None,
            },
        ))
    }
}

pub(crate) fn restore_checked(
    reader: &mut PooledArchive,
    target: &Path,
    catalog: Option<&Catalog<'_>>,
    progress: &mut dyn FnMut(u64, u64) -> Result<()>,
) -> Result<(String, Option<crate::Match>)> {
    let mut restored = 0;
    let manifest = reader.restore_with_progress(Some(target), &mut |done, size| {
        restored = done;
        progress(done, size)
    })?;
    let reference = check_restored(
        target,
        &manifest,
        catalog,
        restored,
        ReadProgress::AllPasses(progress),
    )?;
    Ok((manifest, reference))
}

impl Options {
    /// Bundle discs in automatically detected order, retaining input order when ambiguous.
    pub fn bundle(&self, inputs: &[PathBuf], output: &Path) -> Result<Stats> {
        self.bundle_cancellable(inputs, output, |_, _, _| Ok(()))
    }

    /// Archive folders with Balanced and verify existing CDLA inputs.
    /// Copy the stored blocks into the set, then verify each bundled disc.
    /// Returning an error through Publishing discards the temporary set.
    pub fn bundle_cancellable(
        &self,
        inputs: &[PathBuf],
        output: &Path,
        progress: impl FnMut(ArchiveStage, u64, u64) -> Result<()>,
    ) -> Result<Stats> {
        Ok(self
            .bundle_with_report(inputs, output, false, progress)?
            .stats)
    }

    /// Keep the supplied order when requested, otherwise use verified disc numbers.
    pub fn bundle_with_report(
        &self,
        inputs: &[PathBuf],
        output: &Path,
        keep_input_order: bool,
        progress: impl FnMut(ArchiveStage, u64, u64) -> Result<()>,
    ) -> Result<BundleReport> {
        self.bundle_inner(inputs, output, keep_input_order, None, progress)
    }

    /// Rebuild every disc with the selected preset before sharing blocks.
    pub fn bundle_with_preset(
        &self,
        inputs: &[PathBuf],
        output: &Path,
        keep_input_order: bool,
        preset: crate::CompressionPreset,
        progress: impl FnMut(ArchiveStage, u64, u64) -> Result<()>,
    ) -> Result<BundleReport> {
        self.bundle_inner(inputs, output, keep_input_order, Some(preset), progress)
    }

    fn bundle_inner(
        &self,
        inputs: &[PathBuf],
        output: &Path,
        keep_input_order: bool,
        preset: Option<crate::CompressionPreset>,
        mut progress: impl FnMut(ArchiveStage, u64, u64) -> Result<()>,
    ) -> Result<BundleReport> {
        ensure!(
            inputs.len() >= 2,
            "Supply at least two disc image folders or .cdla archives"
        );
        let dat = self
            .dat
            .as_deref()
            .context("Creating a set requires --dat PATH")?;
        ensure!(
            output
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("cdlas")),
            "Choose a .cdlas output"
        );
        let parent = new_output_parent(output)?;
        for input in inputs {
            if input.is_dir() {
                ensure!(
                    !parent.starts_with(input.canonicalize()?),
                    "Save the set outside the disc image folders"
                );
            }
        }
        let mut temporary = NamedTempFile::new_in(&parent)?;
        progress(ArchiveStage::VerifyingArchive, 0, 0)?;
        let xml = redump::read(dat)?;
        let catalog = Catalog::parse(&xml)?;
        let mut prepared = Vec::with_capacity(inputs.len());
        let count = inputs.len() as u64;
        for (index, path) in inputs.iter().enumerate() {
            progress(ArchiveStage::SelectingDisc, index as u64 + 1, count)?;
            let (source, manifest, found) = if preset.is_some() || path.is_dir() {
                progress(ArchiveStage::CheckingSource, 0, 0)?;
                let (file, manifest, report) = self
                    .stage_archive(
                        path,
                        &parent,
                        Some(crate::compression::Profile::Preset(
                            preset.unwrap_or(crate::CompressionPreset::Balanced),
                        )),
                        Some(&catalog),
                        &mut progress,
                    )
                    .with_context(|| {
                        format!("Archiving disc {} from {}", index + 1, path.display())
                    })?;
                let mut staged = file.into_file();
                staged.rewind()?;
                (
                    PooledArchive::load(Input::new(staged)?)?,
                    manifest,
                    report.reference,
                )
            } else {
                let mut source = PooledArchive::open(path)
                    .with_context(|| format!("Opening disc {} at {}", index + 1, path.display()))?;
                let staging = tempfile::tempdir()?;
                let checked = restore_checked(
                    &mut source,
                    staging.path(),
                    Some(&catalog),
                    &mut |done, size| progress(ArchiveStage::VerifyingArchive, done, size * 3),
                )
                .with_context(|| format!("Checking input disc {}", index + 1));
                staging
                    .close()
                    .context("Could not remove temporary input files")?;
                let (manifest, found) = checked?;
                (source, manifest, found)
            };
            let found = found.context("Missing Redump DAT match")?;
            prepared.push(PreparedDisc {
                source: source.into(),
                release: found.release,
                manifest,
            });
        }
        let order = crate::disc_order::resolve(
            inputs,
            prepared.iter().map(|d| d.release.as_str()),
            keep_input_order,
        );
        // Shared blocks can only refer to earlier discs, so copy in final order.
        let mut pending: Vec<_> = prepared.into_iter().map(Some).collect();
        let dest = temporary.as_file_mut();
        dest.write_all(CDLAS_HEADER)?;
        let mut seen = HashMap::new();
        let mut members = Vec::new();
        let mut expected = Vec::new();
        for (position, &index) in order.indices.iter().enumerate() {
            progress(ArchiveStage::SelectingDisc, position as u64 + 1, count)?;
            let disc = pending[index].take().context("Repeated disc position")?;
            expected.push(disc.manifest);
            members.push(collection::copy_member(
                disc.source,
                disc.release,
                dest,
                &mut seen,
                &mut |done, total| progress(ArchiveStage::CopyingBlocks, done, total),
            )?);
        }
        write_index(dest, &members)?;
        let releases = members.into_iter().map(|m| m.release).collect();
        drop(seen);
        let mut set = SetArchive::open(temporary.path())?;
        verify_bundle::verify(&mut set, &expected, &catalog, &mut progress)?;
        let stats = set.stats().clone();
        drop(set);
        progress(ArchiveStage::Publishing, 0, 0)?;
        temporary.persist_noclobber(output)?;
        Ok(BundleReport {
            stats,
            order,
            releases,
        })
    }

    pub fn verify_members(
        &self,
        path: &Path,
        disc: Option<usize>,
        against: Option<&Path>,
    ) -> Result<Vec<Report>> {
        self.verify_members_cancellable(path, disc, against, |_, _, _| Ok(()))
    }

    /// Verification counts bytes across all passes for the current disc.
    /// SelectingDisc reports its one-based number and the set size.
    /// A zero total means the size is unknown. Returning an error stops verification.
    pub fn verify_members_cancellable(
        &self,
        path: &Path,
        disc: Option<usize>,
        against: Option<&Path>,
        mut progress: impl FnMut(ArchiveStage, u64, u64) -> Result<()>,
    ) -> Result<Vec<Report>> {
        use ArchiveStage::{CheckingDat, CheckingHashes, VerifyingArchive};
        let input = Input::open(path)?;
        let set = input.is_set();
        ensure!(disc.is_none() || set, "--disc requires a set");
        ensure!(
            !set || against.is_none() || disc.is_some(),
            "Select --disc to compare one source folder"
        );
        // Sets always read back a staged disc. Single discs only need staging with a DAT.
        let passes = if self.dat.is_some() {
            3
        } else if set {
            2
        } else {
            1
        };
        progress(VerifyingArchive, 0, 0)?;
        let mut pending = None;
        let mut last_stage = VerifyingArchive;
        let mut report = |stage, done, size| {
            if let Some((previous, total)) = pending.take() {
                progress(previous, total, total)?;
            }
            let (stage, total) = if stage == VerifyingArchive && size > 0 {
                let stage = if passes == 3 && done >= 2 * size {
                    CheckingDat
                } else if passes > 1 && done >= size {
                    CheckingHashes
                } else {
                    VerifyingArchive
                };
                (stage, size * passes)
            } else {
                (stage, size)
            };
            last_stage = stage;
            // Report 100% only once the disc passes its final comparison.
            if stage != ArchiveStage::SelectingDisc && total > 0 && done == total {
                pending = Some((stage, total));
                return Ok(());
            }
            progress(stage, done, total)
        };
        let reports = if set {
            self.process_set(input, disc, None, against, &mut report)?
        } else {
            vec![self.verify_input(input, against, &mut report)?]
        };
        // Observe cancellation during the final catalog lookup or folder comparison.
        if let Some((stage, total)) = pending {
            progress(stage, total, total)?;
        } else {
            progress(last_stage, 0, 0)?;
        }
        Ok(reports)
    }

    pub fn extract_members(
        &self,
        path: &Path,
        disc: Option<usize>,
        destination: &Path,
    ) -> Result<Vec<Report>> {
        self.extract_members_with_progress(path, disc, destination, |_, _, _| {})
    }

    /// Extraction progress counts bytes per disc. Tar streams have no byte total.
    pub fn extract_members_with_progress(
        &self,
        path: &Path,
        disc: Option<usize>,
        destination: &Path,
        progress: impl FnMut(crate::ArchiveStage, u64, u64),
    ) -> Result<Vec<Report>> {
        self.extract_members_with_confirmation(
            path,
            disc,
            destination,
            progress,
            extraction::refuse,
        )
    }

    pub fn extract_members_with_confirmation(
        &self,
        path: &Path,
        disc: Option<usize>,
        destination: &Path,
        mut progress: impl FnMut(crate::ArchiveStage, u64, u64),
        mut confirm: impl FnMut(&[std::path::PathBuf]) -> Result<()>,
    ) -> Result<Vec<Report>> {
        self.extract_members_cancellable(
            path,
            disc,
            destination,
            |stage, done, total| {
                if total > 0 {
                    progress(stage, done, total);
                }
                Ok(())
            },
            &mut confirm,
        )
    }

    /// Sets report SelectingDisc before each disc and allow cancellation
    /// during all passes until Publishing. Only the last disc reaches 100%.
    pub fn extract_members_cancellable(
        &self,
        path: &Path,
        disc: Option<usize>,
        destination: &Path,
        mut progress: impl FnMut(crate::ArchiveStage, u64, u64) -> Result<()>,
        mut confirm: impl FnMut(&[std::path::PathBuf]) -> Result<()>,
    ) -> Result<Vec<Report>> {
        let input = Input::open(path)?;
        ensure!(disc.is_none() || input.is_set(), "--disc requires a set");
        let destination =
            extraction::Destination::new(destination, path, self.dat.as_deref(), &mut confirm);
        self.extract_inputs(input, disc, destination, &mut progress)
    }

    pub(crate) fn extract_inputs(
        &self,
        input: Input,
        disc: Option<usize>,
        destination: extraction::Destination<'_>,
        progress: &mut dyn FnMut(ArchiveStage, u64, u64) -> Result<()>,
    ) -> Result<Vec<Report>> {
        let passes = if self.dat.is_some() { 3 } else { 2 };
        let mut total = 0;
        let mut last_stage = ArchiveStage::Decoding;
        let reports = destination.restore(|folder| {
            let mut advance = |stage, done, size| {
                if stage == ArchiveStage::SelectingDisc {
                    return progress(stage, done, size);
                }
                // Tar streams have no byte total. Forward their checkpoints
                // so cancellation still works before the final rename.
                if size == 0 {
                    let stage = if done == 0 {
                        ArchiveStage::Decoding
                    } else {
                        ArchiveStage::Hashing
                    };
                    return progress(stage, done, 0);
                }
                total = size * passes;
                // Only report completion once all verified files are in place.
                if done >= total {
                    return Ok(());
                }
                last_stage = crate::extraction_stage(done, size);
                progress(last_stage, done, total)
            };
            let reports = if input.is_set() {
                self.process_set(input, disc, Some(folder), None, &mut advance)?
            } else {
                let (_, report) = self.read_input(
                    input,
                    Some(folder),
                    ReadProgress::AllPasses(&mut |done, size| {
                        advance(ArchiveStage::Decoding, done, size)
                    }),
                )?;
                vec![report]
            };
            progress(ArchiveStage::Publishing, 0, 0)?;
            Ok(reports)
        })?;
        if total > 0 {
            let _ = progress(last_stage, total, total);
        }
        Ok(reports)
    }

    pub(crate) fn verify_for_protection(
        &self,
        path: &Path,
        progress: &mut dyn FnMut(u64, u64) -> Result<()>,
    ) -> Result<()> {
        self.verify_members_cancellable(path, None, None, |stage, done, total| {
            if stage == ArchiveStage::SelectingDisc {
                return Ok(());
            }
            progress(done, total)
        })?;
        Ok(())
    }

    fn process_set(
        &self,
        input: Input,
        disc: Option<usize>,
        destination: Option<&Path>,
        against: Option<&Path>,
        progress: &mut dyn FnMut(ArchiveStage, u64, u64) -> Result<()>,
    ) -> Result<Vec<Report>> {
        ensure!(
            self.dat.is_some() || self.skip_dat_check,
            "Supply --dat PATH or use --skip-dat-check to verify stored SHA-256 hashes without a Redump DAT"
        );
        let mut set = SetArchive::open_at(input, disc.unwrap_or(1))?;
        let xml = self.dat_text()?;
        let catalog = xml.as_deref().map(Catalog::parse).transpose()?;
        let mut reports = Vec::new();
        let mut playlist = String::new();
        let numbers = disc.map_or(1..=set.disc_count(), |n| n..=n);
        for number in numbers {
            progress(
                ArchiveStage::SelectingDisc,
                number as u64,
                set.disc_count() as u64,
            )?;
            set.select_disc(number)?;
            let directory = format!("disc-{number:02}");
            let scratch;
            let target = match destination {
                None => {
                    scratch = tempfile::tempdir()?;
                    scratch.path().to_owned()
                }
                Some(folder) if disc.is_some() => folder.to_owned(),
                Some(folder) => {
                    let target = folder.join(&directory);
                    fs::create_dir(&target)?;
                    let mut cues = set
                        .file_names()
                        .filter(|name| name.to_ascii_lowercase().ends_with(".cue"));
                    if let Some(cue) = cues.next()
                        && cues.next().is_none()
                    {
                        playlist.push_str(&format!("{directory}/{cue}\n"));
                    }
                    target
                }
            };
            let (manifest, report) = set
                .restore_disc(catalog.as_ref(), &target, &mut |done, size| {
                    progress(ArchiveStage::VerifyingArchive, done, size)
                })
                .with_context(|| format!("Checking disc {number}"))?;
            if let Some(folder) = against {
                compare_source(folder, &manifest, progress)?;
            }
            reports.push(report);
        }
        if let Some(folder) = destination
            && playlist.lines().count() == set.disc_count()
        {
            File::create_new(folder.join("discs.m3u"))?.write_all(playlist.as_bytes())?;
        }
        Ok(reports)
    }

    /// Group standalone CDLA archives, or list existing CUEs in disc order.
    pub fn playlist(&self, inputs: &[PathBuf], output: &Path) -> Result<()> {
        ensure!(
            inputs.len() >= 2,
            "Supply at least two archives or CUE sheets"
        );
        let dat = self
            .dat
            .as_deref()
            .context("Creating a playlist requires --dat PATH")?;
        let extension = inputs[0]
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        ensure!(
            matches!(extension.as_str(), "cue" | "cdla"),
            "Supply .cdla archives or CUE sheets"
        );
        ensure!(
            output
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("m3u")),
            "Choose an .m3u output"
        );
        let parent = new_output_parent(output)?;
        let mut temporary = NamedTempFile::new_in(&parent)?;
        let xml = redump::read(dat)?;
        let catalog = Catalog::parse(&xml)?;
        for path in inputs {
            let path = path
                .canonicalize()
                .with_context(|| format!("Opening playlist input {}", path.display()))?;
            let folder = path.parent().context("Missing input directory")?;
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .context("Expected UTF-8 filename")?;
            crate::disc::validate_name(name)?;
            // Players may select a reader by filename extension.
            ensure!(
                path.extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case(&extension)),
                "Expected a .{extension} playlist entry, found {name}"
            );
            if extension == "cue" {
                ensure!(
                    folder.parent() == Some(parent.as_path()),
                    "Supply one CUE from each disc folder directly under the playlist directory"
                );
                let directory = folder
                    .file_name()
                    .and_then(|s| s.to_str())
                    .context("Expected UTF-8 directory")?;
                crate::disc::validate_name(directory)?;
                let found = catalog.check(folder, &crate::disc::files(folder)?)?;
                ensure!(
                    !found.unlisted.iter().any(|file| file == name),
                    "CUE is outside DAT coverage"
                );
                writeln!(temporary, "./{directory}/{name}")?;
            } else {
                ensure!(folder == parent, "Keep the playlist beside the archives");
                let input = Input::open(&path)?;
                ensure!(
                    input.format == Format::Cdla,
                    "Header does not match the .{extension} extension of {name}"
                );
                self.read(input, None, Some(&catalog))
                    .with_context(|| format!("Verifying playlist entry {name}"))?;
                writeln!(temporary, "./{name}")?;
            }
        }
        temporary.persist_noclobber(output)?;
        Ok(())
    }
}
