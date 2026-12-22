//! Independent jobs share settings. Protect all inputs and earlier outputs.
use std::collections::HashSet;
use std::fmt::Write;
use std::path::{Path, PathBuf};

use anyhow::{Result, ensure};

use crate::{ArchiveStage, CompressionPreset, Options};

pub enum Batch {
    Archive(PathBuf, CompressionPreset),
    Verify,
    Extract(PathBuf),
}

pub struct BatchReport {
    pub message: String,
    pub failed: usize,
    pub cancelled: bool,
}

impl Batch {
    fn run_item(
        &self,
        options: &Options,
        input: &Path,
        mut progress: impl FnMut(ArchiveStage, u64, u64) -> Result<()>,
        confirm_replace: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<(Option<PathBuf>, bool)> {
        let extension = input.extension().unwrap_or_default();
        let disc = extension.eq_ignore_ascii_case("cdla");
        if let Self::Archive(folder, preset) = self {
            let mut name = input
                .file_name()
                .ok_or_else(|| anyhow::anyhow!("Choose a named disc folder or .cdla file."))?
                .to_owned();
            if input.is_dir() {
                name.push(".cdla");
            } else {
                ensure!(
                    disc && input.is_file(),
                    "Choose an existing disc folder or .cdla file."
                );
            }
            let output = folder.join(name);
            let report = options.compress_reporting(
                input,
                &output,
                Some(*preset),
                &mut progress,
                confirm_replace,
            )?;
            return Ok((Some(output), report.replaced));
        }
        ensure!(
            disc || extension.eq_ignore_ascii_case("cdlas"),
            "Choose a .cdla or .cdlas file."
        );
        if let Self::Extract(folder) = self {
            let stem = input.file_stem().unwrap();
            ensure!(
                Path::new(stem).file_name() == Some(stem),
                "Invalid destination name."
            );
            let output = folder.join(stem);
            crate::ensure_new_output(&output)?;
            options.extract_members_cancellable(
                input,
                None,
                &output,
                progress,
                crate::extraction::refuse,
            )?;
            return Ok((Some(output), false));
        }
        options.verify_members_cancellable(input, None, None, progress)?;
        Ok((None, false))
    }

    /// A true callback result stops the batch at the next safe checkpoint.
    pub fn run(
        &self,
        options: &Options,
        inputs: &[PathBuf],
        cancel: impl FnMut(ArchiveStage, u64, u64) -> bool,
    ) -> Result<BatchReport> {
        self.run_with_confirmation(options, inputs, cancel, |_| Ok(true))
    }

    /// When overwrite_cdla is enabled, confirm each eligible replacement.
    /// Declining stops the batch and preserves completed outputs.
    pub fn run_with_confirmation(
        &self,
        options: &Options,
        inputs: &[PathBuf],
        mut cancel: impl FnMut(ArchiveStage, u64, u64) -> bool,
        mut confirm: impl FnMut(&Path) -> Result<bool>,
    ) -> Result<BatchReport> {
        ensure!(!inputs.is_empty(), "Add at least one batch input.");
        ensure!(
            !options.overwrite_cdla || matches!(self, Self::Archive(..)),
            "Only Batch Archive can replace existing archives."
        );
        if matches!(self, Self::Archive(..)) {
            ensure!(
                !options.skip_dat_check && options.dat.is_some(),
                "Choose a local Redump DAT file to create archives."
            );
        } else {
            ensure!(
                options.skip_dat_check != options.dat.is_some(),
                "Choose a local Redump DAT file or skip the Redump DAT check."
            );
        }
        if let Some(dat) = &options.dat {
            ensure!(
                dat.is_file(),
                "Redump DAT file not found at {}.",
                dat.display()
            );
        }
        if let Self::Archive(folder, _) | Self::Extract(folder) = self {
            ensure!(folder.is_dir(), "Choose an existing destination folder.");
            if matches!(self, Self::Archive(..)) {
                let destination = folder.canonicalize()?;
                for input in inputs.iter().filter(|p| p.is_dir()) {
                    ensure!(
                        !destination.starts_with(input.canonicalize()?),
                        "Choose a destination outside all source folders."
                    );
                }
            }
        }
        let mut protected = HashSet::new();
        if options.overwrite_cdla {
            for path in inputs.iter().chain(options.dat.iter()) {
                if path.try_exists()? {
                    protected.insert(path.canonicalize()?);
                }
            }
        }
        let mut details = String::new();
        let mut replaced_any = false;
        let mut succeeded = 0;
        let mut failed = 0;
        let mut cancelled = false;
        for (index, input) in inputs.iter().enumerate() {
            if cancel(
                ArchiveStage::SelectingItem,
                index as u64 + 1,
                inputs.len() as u64,
            ) {
                cancelled = true;
                break;
            }
            let mut declined = false;
            let result = self.run_item(
                options,
                input,
                |stage, done, total| {
                    cancelled |= cancel(stage, done, total);
                    ensure!(!cancelled, "Batch cancelled.");
                    Ok(())
                },
                |output| {
                    ensure!(
                        !protected.contains(&output.canonicalize()?),
                        "Cannot replace a batch input or an earlier output at {}",
                        output.display()
                    );
                    declined = !confirm(output)?;
                    ensure!(
                        !declined,
                        "Replacement cancelled. The existing archive is unchanged."
                    );
                    Ok(())
                },
            );
            cancelled |= declined;
            match result {
                Ok((output, replaced)) => {
                    succeeded += 1;
                    write!(details, "\nVerified {}", input.display())?;
                    if let Some(output) = output {
                        write!(details, " -> {}", output.display())?;
                        if replaced {
                            replaced_any = true;
                            details.push_str(" (replaced)");
                        }
                        if options.overwrite_cdla {
                            protected.insert(output.canonicalize()?);
                        }
                    }
                }
                Err(error) if cancelled => {
                    write!(details, "\nCancelled {}: {error:#}", input.display())?;
                    break;
                }
                Err(error) => {
                    failed += 1;
                    write!(details, "\nFailed {}: {error:#}", input.display())?;
                }
            }
            if cancelled {
                break;
            }
        }
        let remaining = inputs.len() - succeeded - failed;
        let mut message =
            format!("{succeeded} succeeded, {failed} failed, {remaining} unfinished.");
        if succeeded > 0 {
            message.push_str(if options.skip_dat_check {
                "\nSuccessful items passed SHA-256 verification."
            } else {
                "\nSuccessful items passed SHA-256 verification and the Redump DAT check."
            });
        }
        if options.skip_dat_check {
            message.push_str("\nRedump DAT check skipped.");
        }
        if replaced_any {
            message.push_str("\nIf you use a protection file (.cdlap), recreate it for each replaced archive with Protect.");
        }
        message.push('\n');
        message.push_str(&details);
        Ok(BatchReport {
            message,
            failed,
            cancelled,
        })
    }
}
