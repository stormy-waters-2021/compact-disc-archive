//! Synchronous Rust bridge for the desktop app. Call on a worker thread.
use std::ffi::{CStr, c_char};
use std::path::PathBuf;

use anyhow::{Result, bail, ensure};
use cda::{ArchiveStage, CompressionPreset, Options, ProtectionLevel};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Action {
    BatchArchive,
    BatchVerify,
    BatchExtract,
    Verify,
    Archive,
    Bundle,
    PreviewOrder,
    Extract,
    Protect,
    CheckProtection,
    Recover,
    Analyze,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    action: Action,
    input: Option<PathBuf>,
    archives: Option<Vec<PathBuf>>,
    disc: Option<usize>,
    output: Option<PathBuf>,
    dat: Option<PathBuf>,
    skip_dat_check: bool,
    #[serde(default)]
    overwrite: bool,
    #[serde(default)]
    keep_input_order: bool,
    #[serde(default)]
    double_parity: bool,
    protection_file: Option<PathBuf>,
    preset: Option<String>,
}

#[derive(Debug)]
struct Cancelled(String);

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Cancelled {}

type Progress = extern "C" fn(ArchiveStage, u64, u64) -> i32;
type Reply = extern "C" fn(*const u8, usize);
type Confirm = extern "C" fn(*const u8, usize) -> i32;

fn disc_report(report: &cda::Report, skip_dat_check: bool) -> Value {
    json!({
        "files": report.files, "skip_dat_check": skip_dat_check, "replaced": report.replaced,
        "release": report.reference.as_ref().map(|m| &m.release),
        "covered": report.reference.as_ref().map(|m| m.covered),
        "unlisted": report.reference.as_ref().map(|m| &m.unlisted),
    })
}

fn member_reports(reports: &[cda::Report], skip_dat_check: bool, disc: Option<usize>) -> Value {
    if let [report] = reports {
        let mut result = disc_report(report, skip_dat_check);
        result["disc"] = json!(disc);
        return result;
    }
    let discs: Vec<_> = reports
        .iter()
        .map(|r| disc_report(r, skip_dat_check))
        .collect();
    json!({"discs": discs, "skip_dat_check": skip_dat_check})
}

fn run(request: Request, progress: Progress, confirm: Confirm) -> Result<Value> {
    let Request {
        action,
        input,
        archives,
        disc,
        output,
        dat,
        skip_dat_check,
        overwrite,
        keep_input_order,
        double_parity,
        protection_file,
        preset,
    } = request;
    if matches!(action, Action::PreviewOrder) {
        let order = cda::preview_disc_order(archives.as_deref().unwrap_or_default());
        return Ok(json!({"order": order.indices, "order_note":order.explanation}));
    }
    let preset = match preset.as_deref() {
        Some("Fast") => CompressionPreset::Fast,
        Some("Balanced") | None => CompressionPreset::Balanced,
        Some("Maximum") => CompressionPreset::Maximum,
        _ => bail!("Unknown Compression Preset"),
    };
    if matches!(action, Action::Bundle) {
        ensure!(
            dat.is_some() && !skip_dat_check,
            "Choose a local Redump DAT file to create a set."
        );
        let output = output
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("Choose a new .cdlas file."))?;
        let archives = archives.unwrap_or_default();
        let options = Options {
            dat,
            ..Default::default()
        };
        let report = options.bundle_with_preset(
            &archives,
            output,
            keep_input_order,
            preset,
            |stage, done, total| {
                ensure!(
                    progress(stage, done, total) == 0,
                    Cancelled("Bundle cancelled. No set was saved.".to_owned())
                );
                Ok(())
            },
        )?;
        return Ok(
            json!({"disc_count": archives.len(), "reused": report.stats.reused,
            "order": report.order.indices, "order_note": report.order.explanation, "releases": report.releases}),
        );
    }
    let batch_folder = || {
        output
            .clone()
            .ok_or_else(|| anyhow::anyhow!("Choose an existing destination folder."))
    };
    let batch = match action {
        Action::BatchArchive => Some(cda::Batch::Archive(batch_folder()?, preset)),
        Action::BatchVerify => Some(cda::Batch::Verify),
        Action::BatchExtract => Some(cda::Batch::Extract(batch_folder()?)),
        _ => None,
    };
    if let Some(batch) = batch {
        let options = Options {
            dat,
            skip_dat_check,
            overwrite_cdla: matches!(batch, cda::Batch::Archive(..)),
            ..Default::default()
        };
        let report = batch.run_with_confirmation(
            &options,
            &archives.unwrap_or_default(),
            |stage, done, total| progress(stage, done, total) != 0,
            |output| {
                let bytes = serde_json::to_vec(&[output])?;
                match confirm(bytes.as_ptr(), bytes.len()) {
                    1 => Ok(true),
                    0 => Ok(false),
                    _ => bail!("Could not confirm archive replacement."),
                }
            },
        )?;
        if report.cancelled {
            return Err(Cancelled(report.message).into());
        }
        ensure!(report.failed == 0, "{}", report.message);
        return Ok(json!({"analysis": report.message, "skip_dat_check": skip_dat_check}));
    }
    let input = input.ok_or_else(|| anyhow::anyhow!("Choose an input."))?;
    if matches!(action, Action::Analyze) {
        let analysis = cda::analyze_cancellable(&input, false, || {
            ensure!(
                progress(ArchiveStage::Planning, 0, 0) == 0,
                Cancelled("Analysis cancelled.".to_owned())
            );
            Ok(())
        })?;
        return Ok(json!({"analysis": analysis}));
    }
    if matches!(action, Action::Archive) {
        ensure!(
            dat.is_some() && !skip_dat_check,
            "Choose a local Redump DAT file to create an archive."
        );
    } else if matches!(action, Action::Protect) {
        ensure!(
            dat.is_some() && !skip_dat_check,
            "Choose a local Redump DAT file to create protection."
        );
    } else {
        ensure!(
            dat.is_some() != skip_dat_check,
            "Choose a local Redump DAT file or select “Skip the Redump DAT Check” to verify using the original SHA-256 checksums saved in the archive."
        );
    }
    let options = Options {
        dat,
        skip_dat_check,
        overwrite_cdla: overwrite,
        ..Default::default()
    };
    let destination = || {
        output
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("Choose a destination."))
    };
    let cancellable = |message: &'static str| {
        move |stage, done, total| {
            ensure!(
                progress(stage, done, total) == 0,
                Cancelled(message.to_owned())
            );
            Ok(())
        }
    };
    let report = match action {
        Action::Verify => {
            let reports = options.verify_members_cancellable(
                &input,
                disc,
                None,
                cancellable("Verification cancelled."),
            )?;
            return Ok(member_reports(&reports, skip_dat_check, disc));
        }
        Action::Archive => {
            let output = destination()?;
            ensure!(
                output
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("cdla")),
                "Choose a New .cdla File"
            );

            options.compress_cdla_cancellable(&input, output, preset, |stage, done, total| {
                ensure!(
                    progress(stage, done, total) == 0,
                    Cancelled(
                        "Archive creation cancelled. No archive was saved or replaced.".to_owned()
                    )
                );
                Ok(())
            })?
        }
        Action::Extract => {
            let reports = options.extract_members_cancellable(
                &input,
                disc,
                destination()?,
                |stage, done, total| {
                    let stop = progress(stage, done, total) != 0;
                    if stop && (stage == ArchiveStage::SelectingDisc || total == 0 || done < total)
                    {
                        return Err(Cancelled(
                            "Extraction cancelled. No files were replaced.".to_owned(),
                        )
                        .into());
                    }
                    Ok(())
                },
                |names| {
                    let bytes = serde_json::to_vec(names)?;
                    match confirm(bytes.as_ptr(), bytes.len()) {
                        1 => Ok(()),
                        0 => Err(Cancelled(
                            "Extraction cancelled. No files were replaced.".to_owned(),
                        )
                        .into()),
                        _ => bail!("Could not confirm file replacement. No files were replaced."),
                    }
                },
            )?;
            return Ok(member_reports(&reports, skip_dat_check, disc));
        }
        Action::Protect => {
            let output = destination()?;
            let level = if double_parity {
                ProtectionLevel::Double
            } else {
                ProtectionLevel::Single
            };
            options.protect_cancellable(
                &input,
                output,
                level,
                cancellable("Protection cancelled. No protection file was saved."),
            )?;
            return Ok(json!({"double_parity": double_parity}));
        }
        Action::CheckProtection | Action::Recover => {
            let protection_file = protection_file
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("Choose a CDLAP file"))?;
            if matches!(action, Action::CheckProtection) {
                options.check_protection_cancellable(
                    &input,
                    protection_file,
                    cancellable("Protection check cancelled."),
                )?;
                return Ok(json!({"skip_dat_check": skip_dat_check}));
            }
            let repaired = options.recover_cancellable(
                &input,
                protection_file,
                destination()?,
                None,
                cancellable("Recovery cancelled. No recovered archive was saved."),
            )?;
            return Ok(json!({"repaired": repaired, "skip_dat_check": skip_dat_check}));
        }
        Action::Analyze
        | Action::Bundle
        | Action::PreviewOrder
        | Action::BatchArchive
        | Action::BatchVerify
        | Action::BatchExtract => unreachable!(),
    };
    Ok(disc_report(&report, skip_dat_check))
}

/// # Safety
/// Supply a NUL-terminated UTF-8 JSON request and synchronous callbacks
/// valid until return. Copy the reply bytes during the callback. Callbacks
/// must not unwind. Confirm receives a JSON list of conflicting names and
/// must return 1 to replace them. Return nonzero from progress to cancel.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cda_run_v4(
    request: *const c_char,
    progress: Progress,
    confirm: Confirm,
    reply: Reply,
) -> i32 {
    let result = std::panic::catch_unwind(|| -> Result<Value> {
        ensure!(!request.is_null(), "Missing request");
        let bytes = unsafe { CStr::from_ptr(request) }.to_bytes();
        run(serde_json::from_slice(bytes)?, progress, confirm)
    });
    let (code, body) = match result {
        Ok(Ok(report)) => (0, report),
        Ok(Err(e)) if e.is::<Cancelled>() => (2, json!({"message": e.root_cause().to_string()})),
        Ok(Err(e)) => (1, json!({"message": format!("{e:#}")})),
        Err(_) => (1, json!({"message": "Internal archive error"})),
    };
    let bytes = body.to_string();
    reply(bytes.as_ptr(), bytes.len());
    code
}
