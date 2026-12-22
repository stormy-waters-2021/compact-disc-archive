use std::io::IsTerminal;
use std::path::PathBuf;

use cda::{ArchiveStage, CompressionPreset, ProtectionLevel};

use anyhow::Result;
use clap::{Args, Parser};

#[test]
fn version_shows_the_app_name() {
    use clap::CommandFactory;
    assert_eq!(Command::command().get_bin_name(), Some("cda"));
    assert_eq!(
        Command::command().render_version(),
        concat!("Compact Disc Archive ", env!("CARGO_PKG_VERSION"), "\n")
    );
}

#[test]
fn help_exposes_cancellation_and_compression_options() {
    use clap::CommandFactory;
    let cli = Command::command();
    for name in [
        "analyze",
        "batch",
        "archive",
        "bundle",
        "verify",
        "extract",
        "protect",
        "check-protection",
        "recover",
    ] {
        let mut command = cli.find_subcommand(name).unwrap().clone();
        assert!(command.render_long_help().to_string().contains("Ctrl+C"));
    }
    let archive = cli.find_subcommand("archive").unwrap();
    let mut options: Vec<_> = archive
        .get_arguments()
        .filter_map(|arg| arg.get_long())
        .collect();
    options.sort_unstable();
    assert_eq!(options, ["balanced", "dat", "fast", "maximum", "overwrite"]);
}

#[test]
fn parses_archive_and_verify_with_skip_dat_check() {
    assert!(Command::try_parse_from(["cda", "archive", "input", "output.cdla"]).is_ok());
    assert!(Command::try_parse_from(["cda", "verify", "game.cdla", "--skip-dat-check"]).is_ok());
}

#[derive(Args)]
struct CompressionArgs {
    /// Prioritize encoding speed with Zstandard level 6.
    #[arg(long, conflicts_with_all = ["balanced", "maximum"])]
    fast: bool,
    /// Balance playback and size (default for CDLA).
    #[arg(long, conflicts_with = "maximum")]
    balanced: bool,
    /// Prioritize storage savings with larger data pages and LZMA2.
    #[arg(long)]
    maximum: bool,
}

impl CompressionArgs {
    fn preset(&self) -> CompressionPreset {
        if self.fast {
            CompressionPreset::Fast
        } else if self.maximum {
            CompressionPreset::Maximum
        } else {
            CompressionPreset::Balanced
        }
    }
}

#[derive(Args)]
struct Settings {
    /// Extracted Redump XML DAT. Also accepts CDA_REDUMP_DAT.
    #[arg(long, value_name = "PATH")]
    dat: Option<PathBuf>,
}

#[derive(Args)]
struct ReadSettings {
    #[command(flatten)]
    settings: Settings,
    /// Skip the Redump DAT check, including CDA_REDUMP_DAT. Still verify stored SHA-256 hashes.
    #[arg(long, conflicts_with = "dat")]
    skip_dat_check: bool,
}

impl ReadSettings {
    fn options(self) -> cda::Options {
        if self.skip_dat_check {
            cda::Options {
                skip_dat_check: true,
                ..Default::default()
            }
        } else {
            self.settings.options()
        }
    }
}

fn catalog(dat: Option<PathBuf>) -> Option<PathBuf> {
    // Older development builds used the format name. Keep their catalog
    // checks active until users migrate their shell settings.
    dat.or_else(|| {
        std::env::var_os("CDA_REDUMP_DAT")
            .or_else(|| std::env::var_os("CDLA_REDUMP_DAT"))
            .map(PathBuf::from)
    })
}

impl Settings {
    fn options(self) -> cda::Options {
        cda::Options {
            dat: catalog(self.dat),
            ..Default::default()
        }
    }
}

#[derive(clap::Subcommand)]
enum BatchCommand {
    /// Create one verified .cdla per disc folder or .cdla in an existing folder.
    Archive {
        #[arg(long)]
        destination: PathBuf,
        /// Replace existing .cdla files only after each new archive passes verification.
        #[arg(long)]
        overwrite: bool,
        #[command(flatten)]
        compression: CompressionArgs,
        #[command(flatten)]
        settings: Settings,
        #[arg(required = true)]
        inputs: Vec<PathBuf>,
    },
    /// Verify each .cdla or whole .cdlas set.
    Verify {
        #[command(flatten)]
        settings: ReadSettings,
        #[arg(required = true)]
        inputs: Vec<PathBuf>,
    },
    /// Extract each .cdla or whole .cdlas into a new subfolder of an existing folder.
    Extract {
        #[arg(long)]
        destination: PathBuf,
        #[command(flatten)]
        settings: ReadSettings,
        #[arg(required = true)]
        inputs: Vec<PathBuf>,
    },
}

impl BatchCommand {
    fn run(self) -> Result<()> {
        let (batch, options, inputs) = match self {
            Self::Archive {
                destination,
                overwrite,
                compression,
                settings,
                inputs,
            } => (
                cda::Batch::Archive(destination, compression.preset()),
                cda::Options {
                    overwrite_cdla: overwrite,
                    ..settings.options()
                },
                inputs,
            ),
            Self::Verify { settings, inputs } => (cda::Batch::Verify, settings.options(), inputs),
            Self::Extract {
                destination,
                settings,
                inputs,
            } => (cda::Batch::Extract(destination), settings.options(), inputs),
        };
        let check = cancellation_handler("Batch cancelled.")?;
        let interactive = std::io::stderr().is_terminal();
        let report = batch.run(&options, &inputs, |stage, done, total| {
            if interactive && stage == ArchiveStage::SelectingItem {
                eprintln!(
                    "Item {done} of {total}  {}",
                    inputs[done as usize - 1].display()
                );
            }
            check().is_err()
        })?;
        println!("{}", report.message);
        anyhow::ensure!(!report.cancelled, "Batch cancelled.");
        anyhow::ensure!(report.failed == 0, "Batch finished with errors.");
        Ok(())
    }
}

#[derive(Parser)]
#[command(
    display_name = "Compact Disc Archive",
    bin_name = env!("CARGO_BIN_NAME"),
    version,
    about
)]
enum Command {
    /// Process inputs separately. Continue after errors. Ctrl+C cancels remaining work.
    #[command(subcommand)]
    Batch(BatchCommand),
    /// Show the project license and notices for the FLAC encoder and Rust bindings.
    Licenses,
    /// Measure exact repeats and Zstandard fallback on CDLA audio blocks.
    AudioTrial { archive: PathBuf },
    /// Compare FLAC levels 5 and 8 on stored CDLA audio blocks.
    FlacTrial { archive: PathBuf },
    /// Compare reversible data-page transforms on a .cdla archive without writing files.
    PageTrial { archive: PathBuf },
    /// Measure reversible data-sector layouts. No archive is written.
    SectorTrial {
        folder: PathBuf,
        /// Reset references every N sectors (multiple of 128, maximum 65536).
        #[arg(long, default_value_t = 4096)]
        window_sectors: usize,
        /// Also compare a bounded sample using this trusted 7-Zip executable.
        #[arg(long, value_name = "PATH")]
        seven_zip: Option<PathBuf>,
    },
    /// Compare a complete disc folder against one Redump release.
    Check {
        folder: PathBuf,
        #[arg(long, value_name = "PATH")]
        dat: PathBuf,
    },
    /// Analyze tracks and sectors without writing an archive. Press Ctrl+C to cancel.
    Analyze {
        folder: PathBuf,
        /// Also check coverage against this extracted Redump XML DAT.
        #[arg(long, value_name = "PATH")]
        dat: Option<PathBuf>,
        /// Measure temporary streams, including FLAC for complete audio sectors.
        #[arg(long)]
        trial: bool,
    },
    /// Archive a disc as CDLA (.cdla, requires DAT), or standard .tar.zst.
    /// For CDLA, press Ctrl+C to cancel before saving the verified archive.
    Archive {
        /// Disc image folder, or a .cdla archive to recompress into a new .cdla.
        #[arg(value_name = "INPUT")]
        folder: PathBuf,
        archive: PathBuf,
        #[command(flatten)]
        compression: CompressionArgs,
        /// Replace an existing .cdla only after the new archive passes verification.
        #[arg(long)]
        overwrite: bool,
        /// Extracted Redump XML DAT. Also accepts CDA_REDUMP_DAT.
        #[arg(long, value_name = "PATH")]
        dat: Option<PathBuf>,
    },
    /// Bundle disc image folders or CDLA archives into a new .cdlas set.
    /// Sort by Redump DAT disc numbers, then input names. Keep input order if unclear.
    /// Each folder must contain one disc. Every disc is compressed with the selected preset, including existing .cdla inputs.
    /// Press Ctrl+C to cancel before saving the verified set.
    Bundle {
        #[command(flatten)]
        compression: CompressionArgs,
        output: PathBuf,
        /// Keep input order instead of sorting by detected disc numbers.
        #[arg(long)]
        keep_input_order: bool,
        #[arg(required=true, num_args=2.., value_name="DISC")]
        archives: Vec<PathBuf>,
        #[command(flatten)]
        settings: Settings,
    },
    /// Write an M3U of .cdla files or CUEs in disc subfolders.
    Playlist {
        output: PathBuf,
        #[arg(required=true, num_args=2..)]
        archives: Vec<PathBuf>,
        #[command(flatten)]
        settings: Settings,
    },
    /// Verify with a required local Redump DAT and write a new .cdlap file. Single parity is the default.
    /// Press Ctrl+C to cancel before saving the protection file.
    Protect {
        archive: PathBuf,
        protection: PathBuf,
        /// Use double parity to repair up to two damaged pieces per 16 MiB group instead of one.
        #[arg(long)]
        double_parity: bool,
        #[command(flatten)]
        settings: Settings,
    },
    /// Verify the archive and compare its protection file to freshly generated parity.
    /// Press Ctrl+C to cancel the check.
    CheckProtection {
        archive: PathBuf,
        protection: PathBuf,
        #[command(flatten)]
        settings: ReadSettings,
    },
    /// Rebuild damaged pieces into a new verified archive using single or double parity.
    /// Press Ctrl+C to cancel before saving the recovered archive.
    Recover {
        archive: PathBuf,
        protection: PathBuf,
        output: PathBuf,
        /// Require the original archive's SHA-256 (64 hexadecimal digits).
        #[arg(long, value_name = "HASH", value_parser = parse_sha256)]
        expected_sha256: Option<[u8; 32]>,
        #[command(flatten)]
        settings: ReadSettings,
    },
    /// Decompress and verify files without extracting them to a destination.
    /// Press Ctrl+C to cancel verification, including the DAT and source folder checks.
    Verify {
        archive: PathBuf,
        /// Check only one member of a set, starting at 1.
        #[arg(long)]
        disc: Option<usize>,
        #[arg(long)]
        against: Option<PathBuf>,
        #[command(flatten)]
        settings: ReadSettings,
    },
    /// Extract verified files to a new or existing destination folder. Preserve unrelated files.
    /// Press Ctrl+C to cancel before files are published.
    Extract {
        archive: PathBuf,
        destination: PathBuf,
        /// Replace conflicting files without prompting after verification.
        #[arg(long)]
        overwrite: bool,
        /// Restore a single member of a set, starting at 1.
        #[arg(long)]
        disc: Option<usize>,
        #[command(flatten)]
        settings: ReadSettings,
    },
}

fn parse_sha256(value: &str) -> Result<[u8; 32], &'static str> {
    const INVALID: &str = "expected exactly 64 hexadecimal digits";
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(INVALID);
    }
    let mut digest = [0; 32];
    for (i, byte) in digest.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[2 * i..2 * i + 2], 16).map_err(|_| INVALID)?;
    }
    Ok(digest)
}

fn count_label(count: usize, singular: &str) -> String {
    let suffix = if count == 1 { "" } else { "s" };
    format!("{count} {singular}{suffix}")
}

fn reference(found: &cda::Match) {
    println!(
        "Redump DAT matched {} for {}",
        count_label(found.covered, "file"),
        found.release
    );
    for name in &found.unlisted {
        println!("Outside DAT coverage: {name}");
    }
}

fn report_protection_check(options: &cda::Options) {
    if options.skip_dat_check {
        println!("Stored SHA-256 hashes matched. Redump DAT check skipped.");
    } else if options.dat.is_some() {
        println!("Redump DAT check passed.");
    }
}

fn show_progress(stage: ArchiveStage, done: u64, total: u64, disc: &str) {
    let label = match stage {
        ArchiveStage::Publishing | ArchiveStage::SelectingDisc | ArchiveStage::SelectingItem => {
            return;
        }
        ArchiveStage::CheckingHashes => "Checking stored SHA-256 hashes",
        ArchiveStage::CheckingDat => "Checking files against the Redump DAT",
        ArchiveStage::ComparingSource => "Comparing source folder",
        ArchiveStage::CopyingBlocks => "Copying disc blocks",
        ArchiveStage::VerifyingSet => "Verifying bundled disc",
        ArchiveStage::VerifyingArchive => "Verifying archive",
        ArchiveStage::HashingArchive => "Calculating archive SHA-256",
        ArchiveStage::ComputingParity => "Calculating parity",
        ArchiveStage::CheckingProtection => "Checking protection file",
        ArchiveStage::Rebuilding => "Rebuilding archive",
        ArchiveStage::CheckingSource => "Checking original files against the Redump DAT",
        ArchiveStage::Hashing => "Calculating original SHA-256 checksums",
        ArchiveStage::Planning => "Analyzing disc layout",
        ArchiveStage::Compressing => "Compressing files",
        ArchiveStage::Decoding => "Decompressing archive",
        ArchiveStage::CheckingFiles => {
            "Checking decompressed files against the originals and Redump DAT"
        }
    };
    let percent = if total == 0 {
        String::new()
    } else {
        format!(" {}%", u128::from(done) * 100 / u128::from(total))
    };
    let line = if (stage as u32) <= ArchiveStage::CheckingFiles as u32 {
        format!("{disc}Step {} of 6  {label}{percent}", stage as u32)
    } else {
        format!("{disc}{label}{percent}")
    };
    eprint!("\r{line:<78}");
}

fn cancellation_handler(message: &'static str) -> Result<impl Fn() -> Result<()>> {
    use std::sync::atomic::{AtomicBool, Ordering};
    static CANCELLED: AtomicBool = AtomicBool::new(false);
    ctrlc::set_handler(|| CANCELLED.store(true, Ordering::Relaxed))?;
    Ok(move || {
        anyhow::ensure!(!CANCELLED.load(Ordering::Relaxed), message);
        Ok(())
    })
}

fn with_progress<T>(
    message: &'static str,
    operation: impl FnOnce(&mut dyn FnMut(ArchiveStage, u64, u64) -> Result<()>) -> Result<T>,
) -> Result<T> {
    let check_cancel = cancellation_handler(message)?;
    let interactive = std::io::stderr().is_terminal();
    let mut disc = String::new();
    let result = operation(&mut |stage, done, total| {
        check_cancel()?;
        if interactive {
            if stage == ArchiveStage::SelectingDisc {
                disc = format!("Disc {done} of {total}  ");
            } else {
                show_progress(stage, done, total, &disc);
            }
        }
        Ok(())
    });
    if interactive {
        eprintln!();
    }
    result
}

fn main() -> Result<()> {
    let command = Command::parse();
    let creating = matches!(command, Command::Archive { .. });
    let extracting = matches!(command, Command::Extract { .. });
    let selected_disc = match &command {
        Command::Verify { disc, .. } | Command::Extract { disc, .. } => *disc,
        _ => None,
    };
    let reports = match command {
        Command::Batch(batch) => return batch.run(),
        Command::Licenses => {
            println!("{}", include_str!("../LICENSE.txt"));
            print!("{}", include_str!("../THIRD_PARTY_LICENSES.txt"));
            return Ok(());
        }
        Command::FlacTrial { archive } => {
            print!("{}", cda::flac_trial(&archive)?);
            return Ok(());
        }
        Command::AudioTrial { archive } => {
            print!("{}", cda::audio_trial(&archive)?);
            return Ok(());
        }
        Command::PageTrial { archive } => {
            print!("{}", cda::page_trial(&archive)?);
            return Ok(());
        }
        Command::SectorTrial {
            folder,
            window_sectors,
            seven_zip,
        } => {
            print!(
                "{}",
                cda::sector_trial(&folder, window_sectors, seven_zip.as_deref())?
            );
            return Ok(());
        }
        Command::Check { folder, dat } => {
            reference(&cda::check_dat(&folder, &dat)?);
            return Ok(());
        }
        Command::Analyze { folder, dat, trial } => {
            let check = cancellation_handler("Analysis cancelled.")?;
            let report = cda::analyze_cancellable(&folder, trial, &check)?;
            let result = dat.map(|path| cda::check_dat_cancellable(&folder, &path, &check));
            check()?;
            print!("{report}");
            if let Some(found) = result {
                reference(&found?);
            }
            return Ok(());
        }
        Command::Archive {
            folder,
            archive,
            compression,
            overwrite,
            dat,
        } => {
            let options = cda::Options {
                dat: catalog(dat),
                overwrite_cdla: overwrite,
                ..Default::default()
            };
            let preset = compression.preset();
            vec![if compression.fast
                || compression.balanced
                || compression.maximum
                || archive
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("cdla"))
            {
                let interactive = std::io::stderr().is_terminal();
                let check_cancel = cancellation_handler(
                    "Archive creation cancelled. No archive was saved or replaced.",
                )?;
                let result = options.compress_cdla_cancellable(
                    &folder,
                    &archive,
                    preset,
                    |stage, done, total| {
                        if interactive {
                            show_progress(stage, done, total, "");
                        }
                        check_cancel()
                    },
                );
                if interactive {
                    eprintln!();
                }
                result?
            } else {
                options.compress(&folder, &archive)?
            }]
        }
        Command::Bundle {
            compression,
            output,
            keep_input_order,
            archives,
            settings,
        } => {
            let report = with_progress("Bundle cancelled. No set was saved.", |progress| {
                settings.options().bundle_with_preset(
                    &archives,
                    &output,
                    keep_input_order,
                    compression.preset(),
                    progress,
                )
            })?;
            println!(
                "Verified {} discs against the Redump DAT and original SHA-256 checksums. Reused {}, including repeats within discs.",
                archives.len(),
                count_label(report.stats.reused, "block")
            );
            println!("{}", report.order.explanation);
            for (i, release) in report.releases.iter().enumerate() {
                println!("Disc {}  {}", i + 1, release);
            }
            return Ok(());
        }
        Command::Playlist {
            output,
            archives,
            settings,
        } => {
            settings.options().playlist(&archives, &output)?;
            println!("Wrote playlist for {} verified discs.", archives.len());
            return Ok(());
        }
        Command::Protect {
            archive,
            protection,
            double_parity,
            settings,
        } => {
            let options = settings.options();
            anyhow::ensure!(
                options.dat.is_some(),
                "Supply --dat PATH or set CDA_REDUMP_DAT to create protection."
            );
            let level = if double_parity {
                ProtectionLevel::Double
            } else {
                ProtectionLevel::Single
            };
            with_progress(
                "Protection cancelled. No protection file was saved.",
                |progress| options.protect_cancellable(&archive, &protection, level, progress),
            )?;
            if double_parity {
                println!("Verified archive and created a protection file with double parity.");
            } else {
                println!("Verified archive and created a protection file with single parity.");
            }
            return Ok(());
        }
        Command::CheckProtection {
            archive,
            protection,
            settings,
        } => {
            let options = settings.options();
            with_progress("Protection check cancelled.", |progress| {
                options.check_protection_cancellable(&archive, &protection, progress)
            })?;
            println!("Archive verified and protection file matches.");
            report_protection_check(&options);
            return Ok(());
        }
        Command::Recover {
            archive,
            protection,
            output,
            expected_sha256,
            settings,
        } => {
            let options = settings.options();
            let n = with_progress(
                "Recovery cancelled. No recovered archive was saved.",
                |progress| {
                    options.recover_cancellable(
                        &archive,
                        &protection,
                        &output,
                        expected_sha256,
                        progress,
                    )
                },
            )?;
            println!(
                "Rebuilt {} in a new verified copy.",
                count_label(n, "piece")
            );
            report_protection_check(&options);
            return Ok(());
        }
        Command::Verify {
            archive,
            disc,
            against,
            settings,
        } => with_progress("Verification cancelled.", |progress| {
            settings.options().verify_members_cancellable(
                &archive,
                disc,
                against.as_deref(),
                progress,
            )
        })?,
        Command::Extract {
            archive,
            disc,
            destination,
            overwrite,
            settings,
        } => {
            let interactive = std::io::stderr().is_terminal();
            let mut printed = false;
            let mut disc_label = String::new();
            let check_cancel =
                cancellation_handler("Extraction cancelled. No files were replaced.")?;
            let result = settings.options().extract_members_cancellable(
                &archive,
                disc,
                &destination,
                |stage, done, total| {
                    if stage == ArchiveStage::SelectingDisc {
                        disc_label = format!("Disc {done} of {total}  ");
                        return check_cancel();
                    }
                    if total == 0 || done < total {
                        check_cancel()?;
                    }
                    if interactive && total > 0 {
                        let label = match stage {
                            ArchiveStage::Decoding => "Extracting files",
                            ArchiveStage::Hashing => {
                                "Checking restored files against the original SHA-256 checksums"
                            }
                            _ => "Checking files against the Redump DAT",
                        };
                        let percent = u128::from(done) * 100 / u128::from(total);
                        eprint!("\r{disc_label}{label:<64} {percent:>3}%");
                        printed = true;
                    }
                    Ok(())
                },
                |names| {
                    check_cancel()?;
                    if overwrite {
                        return Ok(());
                    }
                    anyhow::ensure!(interactive && std::io::stdin().is_terminal(),
                        "Destination already contains {}. Use --overwrite to replace conflicting files or choose another folder.", names[0].display());
                    eprintln!("\nThese files already exist in {}:", destination.display());
                    for name in names {
                        eprintln!("  {}", name.display());
                    }
                    eprint!("Replace these files? [y/N] ");
                    let mut answer = String::new();
                    std::io::stdin().read_line(&mut answer)?;
                    check_cancel()?;
                    anyhow::ensure!(matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes"),
                        "Extraction cancelled. No files were replaced.");
                    Ok(())
                },
            );
            if printed {
                eprintln!();
            }
            result?
        }
    };
    if let Some(number) = selected_disc {
        println!("Disc {number}");
    }
    let count = reports.len();
    for (index, report) in reports.into_iter().enumerate() {
        if count > 1 {
            println!("Disc {} of {count}", index + 1);
        }
        if creating {
            let checked_files = if report.files == 1 {
                "the file".to_owned()
            } else {
                format!("all {} files", report.files)
            };
            println!(
                "SHA-256 checksums matched for {checked_files} before compression and after decompression."
            );
            if report.replaced {
                println!(
                    "If you use a protection file (.cdlap), run the protect command again for the new archive."
                );
            }
        } else if extracting {
            if report.files == 1 {
                println!(
                    "The restored file matched the original file’s SHA-256 checksum saved in the archive."
                );
            } else {
                println!(
                    "All {} restored files matched the original files’ SHA-256 checksums saved in the archive.",
                    report.files
                );
            }
        } else {
            println!(
                "Verified {} with SHA-256.",
                count_label(report.files, "file")
            );
        }
        if let Some(found) = &report.reference {
            reference(found)
        } else {
            println!("Redump DAT check skipped.")
        }
        if let Some(stats) = report.indexed {
            let pool = stats.pool;
            println!(
                "{} ({} LZMA2), {} ({} raw bytes), {}, {} bytes of index and framing.",
                count_label(pool.pages, "data page"),
                pool.lzma_pages,
                count_label(pool.references, "reused sector payload"),
                pool.reused_bytes,
                count_label(stats.audio_blocks, "audio-coded block"),
                stats.index_bytes
            );
            if stats.reused > 0 {
                println!(
                    "{}, {} stored bytes saved before index changes.",
                    count_label(stats.reused, "shared FLAC reference"),
                    stats.saved
                );
            }
        }
    }
    Ok(())
}
