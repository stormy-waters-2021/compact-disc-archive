use std::{fs, path::Path, process::Command};

use anyhow::Result;
use cda::{ArchiveStage, Batch, Options};
use tempfile::tempdir;

fn batch(folder: &Path, args: &[&str], success: bool) -> String {
    let result = Command::new(env!("CARGO_BIN_EXE_cda"))
        .current_dir(folder)
        .env_remove("CDA_REDUMP_DAT")
        .env_remove("CDLA_REDUMP_DAT")
        .arg("batch")
        .args(args)
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(result.status.success(), success, "{text}");
    text
}

#[test]
fn independent_round_trip_and_conflicts() -> Result<()> {
    let root = tempdir()?;
    let dir = root.path();
    for name in ["one.cdla", "pair.cdlas", "discs.dat"] {
        fs::copy(Path::new("tests/fixtures").join(name), dir.join(name))?;
    }
    for name in ["source", "output", "restored"] {
        fs::create_dir(dir.join(name))?;
    }
    let extract = [
        "extract",
        "one.cdla",
        "pair.cdlas",
        "--destination",
        "source",
        "--dat",
        "discs.dat",
    ];
    let success = batch(dir, &extract, true);
    assert!(
        success.contains("2 succeeded")
            && success.contains("passed SHA-256 verification and the Redump DAT check")
    );
    let failed = batch(dir, &extract, false);
    assert!(failed.contains("2 failed") && !failed.contains("passed SHA-256"));
    let wrong_dat = fs::read_to_string(dir.join("discs.dat"))?.replace("disc.bin", "other.bin");
    fs::write(dir.join("wrong.dat"), wrong_dat)?;
    let mismatch = batch(
        dir,
        &[
            "archive",
            "source/one",
            "--destination",
            "output",
            "--dat",
            "wrong.dat",
        ],
        false,
    );
    assert!(
        mismatch.contains("0 succeeded, 1 failed")
            && mismatch.contains("Source DAT check failed")
            && !mismatch.contains("passed SHA-256"),
        "{mismatch}"
    );
    assert!(!dir.join("output/one.cdla").exists());
    fs::write(dir.join("output/one.cdla"), b"keep")?;
    fs::rename(dir.join("source/one"), dir.join("source/Disc.1"))?;
    let report = batch(
        dir,
        &[
            "archive",
            "one.cdla",
            "source/Disc.1",
            "--destination",
            "output",
            "--dat",
            "discs.dat",
        ],
        false,
    );
    assert!(
        report.contains("1 succeeded, 1 failed") && report.contains("already exists"),
        "{report}"
    );
    assert_eq!(fs::read(dir.join("output/one.cdla"))?, b"keep");
    let verify = batch(
        dir,
        &[
            "verify",
            "output/one.cdla",
            "output/Disc.1.cdla",
            "pair.cdlas",
            "--skip-dat-check",
        ],
        false,
    );
    assert!(
        verify.contains("2 succeeded, 1 failed") && verify.contains("Redump DAT check skipped.")
    );
    batch(
        dir,
        &[
            "extract",
            "output/Disc.1.cdla",
            "--destination",
            "restored",
            "--skip-dat-check",
        ],
        true,
    );
    for name in ["disc.bin", "disc.cue", "disc.sbi"] {
        assert_eq!(
            fs::read(dir.join("source/Disc.1").join(name))?,
            fs::read(dir.join("restored/Disc.1").join(name))?
        );
    }
    Ok(())
}

#[test]
fn archive_overwrite_requires_verified_replacement_and_protects_batch_paths() -> Result<()> {
    let root = tempdir()?;
    let dir = root.path();
    fs::create_dir(dir.join("out"))?;
    fs::copy("tests/fixtures/discs.dat", dir.join("discs.dat"))?;
    fs::copy("tests/fixtures/one.cdla", dir.join("one.cdla"))?;
    let output = dir.join("out/one.cdla");
    let previous = fs::read("tests/fixtures/flac.cdla")?;
    fs::write(&output, &previous)?;
    let archive = |inputs: &[&str], success| {
        let mut args = vec!["archive", "--destination", "out", "--dat", "discs.dat"];
        args.extend_from_slice(inputs);
        batch(dir, &args, success)
    };
    assert!(archive(&["one.cdla"], false).contains("already exists"));
    assert!(archive(&["one.cdla", "out/one.cdla", "--overwrite"], false).contains("2 failed"));
    assert_eq!(fs::read(&output)?, previous);
    fs::write(&output, b"unrelated")?;
    archive(&["one.cdla", "--overwrite"], false);
    assert_eq!(fs::read(&output)?, b"unrelated");
    fs::write(&output, &previous)?;
    let options = Options {
        dat: Some(dir.join("discs.dat")),
        overwrite_cdla: true,
        ..Default::default()
    };
    let job = Batch::Archive(dir.join("out"), cda::CompressionPreset::Balanced);
    let inputs = [dir.join("one.cdla")];
    let stopped = job.run(&options, &inputs, |stage, _, _| {
        stage == ArchiveStage::Publishing
    })?;
    assert!(stopped.cancelled);
    assert_eq!(fs::read(&output)?, previous);
    let replaced = archive(&["one.cdla", "--overwrite"], true);
    assert!(replaced.contains("(replaced)") && replaced.contains(".cdlap"));
    assert_ne!(fs::read(&output)?, previous);
    batch(dir, &["verify", "out/one.cdla", "--dat", "discs.dat"], true);
    let duplicate = archive(&["one.cdla", "one.cdla", "--overwrite"], false);
    assert!(
        duplicate.contains("1 succeeded, 1 failed") && duplicate.contains("earlier output"),
        "{duplicate}"
    );
    Ok(())
}

#[test]
fn cancel_second_publication_keeps_first_and_skips_third() -> Result<()> {
    let root = tempdir()?;
    let options = Options {
        skip_dat_check: true,
        ..Default::default()
    };
    let mut publications = 0;
    let report = Batch::Extract(root.path().to_owned()).run(
        &options,
        &[
            "tests/fixtures/one.cdla".into(),
            "tests/fixtures/pair.cdlas".into(),
            "tests/fixtures/flac.cdla".into(),
        ],
        |stage, _, _| {
            if stage == ArchiveStage::Publishing {
                publications += 1;
            }
            publications == 2
        },
    )?;
    assert!(
        report.cancelled
            && report
                .message
                .contains("1 succeeded, 0 failed, 2 unfinished")
    );
    assert!(root.path().join("one/disc.bin").is_file());
    assert_eq!(fs::read_dir(root.path())?.count(), 1);
    Ok(())
}

#[test]
fn batch_help_and_validation() -> Result<()> {
    let root = tempdir()?;
    let dir = root.path();
    for mode in ["archive", "extract", "verify"] {
        let help = batch(dir, &[mode, "--help"], true);
        assert_eq!(help.contains("--skip-dat-check"), mode != "archive");
        assert_eq!(help.contains("--destination"), mode != "verify");
        assert_eq!(help.contains("--overwrite"), mode == "archive");
    }
    assert!(batch(dir, &["verify", "one.cdla"], false).contains("Redump DAT"));
    assert!(
        batch(dir, &["archive", "one.cdla", "--destination", "."], false).contains("Redump DAT")
    );
    assert!(
        batch(
            dir,
            &[
                "extract",
                "one.cdla",
                "--destination",
                "missing",
                "--skip-dat-check"
            ],
            false
        )
        .contains("existing destination")
    );
    assert_eq!(fs::read_dir(dir)?.count(), 0);
    Ok(())
}
