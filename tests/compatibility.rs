//! Read fixed archives with built-in decoders.
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
use cda::Options;
use tempfile::tempdir;

mod common;

fn sample(name: &str) -> PathBuf {
    Path::new("tests/fixtures").join(name)
}

fn options() -> Options {
    Options {
        dat: Some(sample("discs.dat")),
        ..Default::default()
    }
}

fn check_disc(folder: &Path, number: u8) -> Result<()> {
    let mut names = fs::read_dir(folder)?
        .map(|entry| entry.map(|file| file.file_name()))
        .collect::<std::io::Result<Vec<_>>>()?;
    names.sort();
    assert_eq!(names, ["disc.bin", "disc.cue", "disc.sbi"]);
    let mut expected = vec![17; 3 * 2352];
    expected[2352..2 * 2352].fill(number);
    assert_eq!(fs::read(folder.join("disc.bin"))?, expected);
    assert_eq!(
        fs::read(folder.join("disc.cue"))?,
        b"FILE disc.bin BINARY\r\nTRACK 01 AUDIO\r\nINDEX 01 00:00:00\r\n"
    );
    assert_eq!(fs::read(folder.join("disc.sbi"))?, [255, 0, number]);
    Ok(())
}

#[test]
fn extract_into_existing_folders_and_confirm_only_conflicts() -> Result<()> {
    let dir = tempdir()?;
    let dest = dir.path().join("restored");
    fs::create_dir(&dest)?;
    let input = sample("one.cdla");
    options().extract(&input, &dest.join(""))?;
    check_disc(&dest, 1)?;
    let keep = dest.join("other.txt");
    fs::write(&keep, "unrelated")?;
    fs::write(dest.join("disc.bin"), "old")?;
    fs::remove_file(dest.join("disc.sbi"))?;
    let run = |replace: bool| {
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_cda"));
        cmd.arg("extract")
            .arg(&input)
            .arg(&dest)
            .arg("--skip-dat-check");
        if replace {
            cmd.arg("--overwrite");
        }
        cmd.output()
    };
    let refused = run(false)?;
    assert!(!refused.status.success());
    assert!(String::from_utf8(refused.stderr)?.contains("--overwrite"));
    assert_eq!(fs::read(dest.join("disc.bin"))?, b"old");
    assert!(!dest.join("disc.sbi").exists());
    let result = run(true)?;
    assert!(result.status.success(), "{result:?}");
    assert_eq!(fs::read(&keep)?, b"unrelated");
    fs::remove_file(keep)?;
    check_disc(&dest, 1)
}

#[test]
fn cancellation_discards_staging_and_preserves_conflicts() -> Result<()> {
    use cda::ArchiveStage::*;
    let dir = tempdir()?;
    let archive = dir.path().join("input.cdla");
    let original = fs::read(sample("one.cdla"))?;
    fs::write(&archive, &original)?;
    let dest = dir.path().join("restored");
    fs::create_dir(&dest)?;
    fs::write(dest.join("disc.bin"), "old")?;
    for stop in [Decoding, Hashing, CheckingFiles, Publishing] {
        let result = options().extract_members_cancellable(
            &archive,
            None,
            &dest,
            |stage, _, _| {
                anyhow::ensure!(stage != stop, "cancel");
                Ok(())
            },
            |_| panic!("cancelled before confirmation"),
        );
        assert_eq!(
            result.err().expect("cancelled").root_cause().to_string(),
            "cancel"
        );
        assert_eq!(fs::read(&archive)?, original);
        assert_eq!(fs::read(dest.join("disc.bin"))?, b"old");
        assert_eq!(fs::read_dir(&dest)?.count(), 1);
    }
    let mut discs = 0;
    let result = options().extract_members_cancellable(
        &sample("pair.cdlas"),
        None,
        &dest,
        |stage, done, total| {
            if stage == SelectingDisc {
                discs += 1;
                assert_eq!((done, total), (discs, 2));
            }
            anyhow::ensure!(discs < 2, "cancel");
            Ok(())
        },
        |_| panic!("cancelled between discs"),
    );
    assert_eq!(result.err().expect("cancelled").to_string(), "cancel");
    assert_eq!(fs::read_dir(&dest)?.count(), 1);
    Ok(())
}

#[test]
fn set_extraction_can_stop_inside_the_last_disc_before_publication() -> Result<()> {
    use cda::ArchiveStage::*;
    let dir = tempdir()?;
    let dest = dir.path().join("set");
    let file = dest.join("disc-02").join("disc.bin");
    fs::create_dir_all(file.parent().unwrap())?;
    fs::write(&file, "keep")?;
    let set = sample("pair.cdlas");
    for stop in [Decoding, Hashing, CheckingFiles, Publishing] {
        let mut disc = 0;
        let result = options().extract_members_cancellable(
            &set,
            None,
            &dest,
            |stage, done, total| {
                if stage == SelectingDisc {
                    disc = done;
                } else if stage != Publishing {
                    assert!(done < total);
                }
                anyhow::ensure!(disc != 2 || stage != stop, "cancelled");
                Ok(())
            },
            |_| panic!("cancelled before confirmation"),
        );
        assert_eq!(
            result.err().expect("cancelled").root_cause().to_string(),
            "cancelled"
        );
        assert_eq!(fs::read(&file)?, b"keep");
        assert_eq!(fs::read_dir(&dest)?.count(), 1);
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
    }
    let mut complete = false;
    options().extract_members_cancellable(
        &set,
        None,
        &dest,
        |stage, done, total| {
            if stage != SelectingDisc && total > 0 && done == total {
                check_disc(&dest.join("disc-01"), 1)?;
                check_disc(&dest.join("disc-02"), 2)?;
                complete = true;
            }
            Ok(())
        },
        |_| Ok(()),
    )?;
    assert!(complete);
    Ok(())
}

#[test]
fn never_replace_inputs_or_new_conflicts() -> Result<()> {
    let dest = tempdir()?;
    let input = dest.path().join("disc.bin");
    fs::copy(sample("one.cdla"), &input)?;
    let result = options().extract_with_confirmation(
        &input,
        dest.path(),
        |_, _, _| {},
        |_| panic!("input conflict"),
    );
    assert!(result.is_err_and(|error| error.to_string().contains("input file")));
    assert_eq!(fs::read(&input)?, fs::read(sample("one.cdla"))?);
    let result = options().extract_with_confirmation(
        &sample("one.cdla"),
        dest.path(),
        |_, _, _| {},
        |names| {
            assert_eq!(names, &[PathBuf::from("disc.bin")]);
            fs::write(dest.path().join("disc.sbi"), "new conflict")?;
            Ok(())
        },
    );
    assert!(result.is_err());
    assert_eq!(fs::read(dest.path().join("disc.sbi"))?, b"new conflict");
    assert_eq!(fs::read(&input)?, fs::read(sample("one.cdla"))?);
    assert!(!dest.path().join("disc.cue").exists());
    Ok(())
}

#[test]
fn existing_set_subfolders_keep_unrelated_files() -> Result<()> {
    let dest = tempdir()?;
    let first = dest.path().join("disc-01");
    fs::create_dir(&first)?;
    let keep = first.join("keep.txt");
    fs::write(&keep, "keep")?;
    options().extract_members(&sample("pair.cdlas"), None, dest.path())?;
    assert_eq!(fs::read(&keep)?, b"keep");
    fs::remove_file(keep)?;
    check_disc(&first, 1)?;
    check_disc(&dest.path().join("disc-02"), 2)
}

#[test]
fn failed_catalog_check_never_reports_extraction_complete() -> Result<()> {
    let dir = tempdir()?;
    let dat = dir.path().join("wrong.dat");
    fs::write(
        &dat,
        fs::read_to_string(sample("discs.dat"))?.replace("8814E1AF", "00000000"),
    )?;
    let dest = dir.path().join("restored");
    let mut last = None;
    let result = Options {
        dat: Some(dat),
        ..Default::default()
    }
    .extract_with_progress(&sample("one.cdla"), &dest, |stage, done, total| {
        assert!(done < total);
        last = Some(stage);
    });
    assert!(result.is_err());
    assert_eq!(last, Some(cda::ArchiveStage::CheckingFiles));
    assert!(!dest.exists());
    Ok(())
}

#[test]
fn cli_uses_the_app_name_and_prefers_its_catalog_setting() -> Result<()> {
    let verify = || {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_cda"));
        command
            .env_remove("CDA_REDUMP_DAT")
            .env_remove("CDLA_REDUMP_DAT")
            .arg("verify");
        command
    };
    let help = String::from_utf8(verify().arg("--help").output()?.stdout)?;
    assert!(help.contains("Usage: cda verify") && help.contains("CDA_REDUMP_DAT"));
    let dat = sample("discs.dat");
    for (preferred, legacy) in [(None, dat.clone()), (Some(&dat), "missing.dat".into())] {
        let mut cmd = verify();
        cmd.env("CDLA_REDUMP_DAT", legacy).arg(sample("one.cdla"));
        if let Some(path) = preferred {
            cmd.env("CDA_REDUMP_DAT", path);
        }
        let result = cmd.output()?;
        assert!(result.status.success(), "{result:?}");
        assert!(String::from_utf8(result.stdout)?.contains("Redump DAT matched 3 files"));
    }
    Ok(())
}

#[test]
fn cli_skip_dat_check_keeps_integrity_checks() -> Result<()> {
    let dir = tempdir()?;
    let archive = sample("one.cdla").canonicalize()?;
    let parity = sample("single.cdlap").canonicalize()?;
    let cli = |command: &str| {
        let mut process = std::process::Command::new(env!("CARGO_BIN_EXE_cda"));
        process
            .current_dir(dir.path())
            .env("CDA_REDUMP_DAT", "missing.dat")
            .env("CDLA_REDUMP_DAT", "missing.dat")
            .arg(command);
        process
    };
    let help = String::from_utf8(cli("protect").arg("--help").output()?.stdout)?;
    assert!(help.contains("--double-parity") && !help.contains("--skip-dat-check"));
    assert!(help.contains("Single parity") && help.contains("Use double parity"));
    let missing = cli("protect")
        .env_remove("CDA_REDUMP_DAT")
        .env_remove("CDLA_REDUMP_DAT")
        .arg(&archive)
        .arg("new.cdlap")
        .output()?;
    assert!(!missing.status.success() && !dir.path().join("new.cdlap").exists());
    let error = String::from_utf8(missing.stderr)?;
    assert!(error.contains("--dat PATH") && !error.contains("--skip-dat-check"));
    let wrong_extension = cli("protect")
        .arg(&archive)
        .arg("new.cdla")
        .arg("--dat")
        .arg(sample("discs.dat").canonicalize()?)
        .output()?;
    assert!(!wrong_extension.status.success());
    assert!(String::from_utf8(wrong_extension.stderr)?.contains("Choose a new .cdlap file."));
    assert!(!dir.path().join("new.cdla").exists());
    for command in ["verify", "extract", "recover", "check-protection"] {
        let help = cli(command).arg("--help").output()?;
        let text = String::from_utf8(help.stdout)?;
        assert!(text.contains("--skip-dat-check"));
        let mut run = cli(command);
        run.arg(&archive);
        match command {
            "extract" => {
                run.arg("restored");
            }
            "recover" => {
                run.arg(&parity).arg("copy.cdla");
            }
            "check-protection" => {
                run.arg(&parity);
            }
            _ => {}
        }
        let result = run.arg("--skip-dat-check").output()?;
        assert!(result.status.success(), "{result:?}");
        assert!(String::from_utf8(result.stdout)?.contains("Redump DAT check skipped."));
    }
    check_disc(&dir.path().join("restored"), 1)?;
    let mut bytes = fs::read(&archive)?;
    assert_eq!(fs::read(dir.path().join("copy.cdla"))?, bytes);
    let conflict = cli("verify")
        .arg(&archive)
        .args(["--dat", "input.dat", "--skip-dat-check"])
        .output()?;
    assert_eq!(conflict.status.code(), Some(2));
    bytes[10] ^= 1;
    fs::write(dir.path().join("damaged.cdla"), bytes)?;
    let damaged = cli("extract")
        .args(["damaged.cdla", "failed", "--skip-dat-check"])
        .output()?;
    assert!(!damaged.status.success());
    assert!(!dir.path().join("failed").exists());
    Ok(())
}

#[test]
fn desktop_verification_tracks_decoded_bytes_and_can_stop() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("光盤.cdla");
    fs::copy(sample("one.cdla"), &path)?;
    let mut progress = Vec::new();
    let report = options().verify_cdla_with_progress(&path, |done, total| {
        progress.push((done, total));
        Ok(())
    })?;
    assert_eq!(progress, [(0, 7116), (7116, 7116)]);
    assert_eq!(report.reference.unwrap().covered, 3);
    let stopped = options().verify_cdla_with_progress(&path, |done, _| {
        anyhow::ensure!(done == 0, "cancelled");
        Ok(())
    });
    assert_eq!(stopped.err().unwrap().to_string(), "cancelled");
    assert_eq!(fs::read(path)?, fs::read(sample("one.cdla"))?);
    for name in ["one.tar.zst", "pair.cdlas"] {
        assert!(
            options()
                .verify_cdla_with_progress(&sample(name), |_, _| panic!())
                .is_err()
        );
    }
    Ok(())
}

#[test]
fn verify_cancellation_covers_all_passes_and_disc_selection() -> Result<()> {
    use cda::ArchiveStage::*;
    let set = sample("pair.cdlas");
    let original = fs::read(&set)?;
    let dir = tempdir()?;
    let folder = dir.path().join("second");
    options().extract_members(&set, Some(2), &folder)?;
    for stop in [
        SelectingDisc,
        VerifyingArchive,
        CheckingHashes,
        CheckingDat,
        ComparingSource,
    ] {
        let mut selected = false;
        let result = options().verify_members_cancellable(
            &set,
            Some(2),
            Some(&folder),
            |stage, done, total| {
                if stage == SelectingDisc {
                    assert_eq!((done, total), (2, 2));
                    selected = true;
                }
                anyhow::ensure!(!selected || stage != stop, "cancelled");
                Ok(())
            },
        );
        assert_eq!(
            result.err().expect("cancelled").root_cause().to_string(),
            "cancelled"
        );
        assert_eq!(fs::read(&set)?, original);
        check_disc(&folder, 2)?;
    }
    options().verify_members(&set, Some(2), Some(&folder))?;
    let mut steps = Vec::new();
    options().verify_members_cancellable(
        &sample("one.cdla"),
        None,
        None,
        |stage, done, total| {
            if total != 0 {
                steps.push((stage, done, total));
            }
            Ok(())
        },
    )?;
    assert_eq!(
        steps,
        [
            (VerifyingArchive, 0, 21348),
            (CheckingHashes, 7116, 21348),
            (CheckingDat, 14232, 21348),
            (CheckingDat, 21348, 21348),
        ]
    );
    Ok(())
}

#[test]
fn verify_checks_cancellation_while_searching_a_large_dat() -> Result<()> {
    use cda::ArchiveStage::CheckingDat;
    let dir = tempdir()?;
    let path = dir.path().join("large.dat");
    let catalog = fs::read_to_string(sample("discs.dat"))?;
    fs::write(
        &path,
        catalog.replace(
            "<datafile>",
            &format!("<datafile>{}", "<game/>".repeat(2048)),
        ),
    )?;
    let opts = Options {
        dat: Some(path),
        ..Default::default()
    };
    let mut checks = 0;
    let result =
        opts.verify_members_cancellable(&sample("one.cdla"), None, None, |stage, done, total| {
            if stage == CheckingDat {
                assert!(done < total);
                checks += 1;
                anyhow::ensure!(checks < 2, "cancelled");
            }
            Ok(())
        });
    assert_eq!(
        result.err().expect("cancelled").root_cause().to_string(),
        "cancelled"
    );
    opts.verify_members(&sample("one.cdla"), None, None)?;
    Ok(())
}

#[test]
fn cli_verify_reports_each_disc_only_after_the_set_passes() -> Result<()> {
    let dir = tempdir()?;
    let dat = dir.path().join("test.dat");
    let catalog = fs::read_to_string(sample("discs.dat"))?;
    let verify = || {
        std::process::Command::new(env!("CARGO_BIN_EXE_cda"))
            .arg("verify")
            .arg(sample("pair.cdlas"))
            .arg("--dat")
            .arg(&dat)
            .output()
    };
    fs::write(&dat, catalog.replace("Disc 2", "Other release"))?;
    let failure = verify()?;
    assert!(!failure.status.success() && failure.stdout.is_empty());
    assert!(String::from_utf8(failure.stderr)?.contains("Checking disc 2"));
    fs::write(&dat, catalog)?;
    let success = verify()?;
    assert!(success.status.success() && success.stderr.is_empty());
    let text = String::from_utf8(success.stdout)?;
    assert!(text.contains("Disc 1 of 2") && text.contains("Disc 2 of 2"));
    Ok(())
}

#[test]
fn archive_headers_take_precedence_over_extensions() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("renamed.tar.zst");
    for (name, count) in [("one.cdla", 1), ("pair.cdlas", 2)] {
        fs::copy(sample(name), &path)?;
        assert_eq!(options().verify_members(&path, None, None)?.len(), count);
    }
    Ok(())
}

#[test]
fn unsupported_headers_and_sidecars_fail_before_extraction() -> Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("input.cdla");
    let output = dir.path().join("restored");
    for (header, expected) in [
        (b"CDLA\x03\r\n\x1a", "Unsupported CDLA version 3"),
        (b"CDLA\x00\r\n\x1a", "Unsupported CDLA version 0"),
        (b"CDLS\x00\r\n\x1a", "Unsupported CDLAS version 0"),
        (b"CDL?\x02\r\n\x1a", "Unsupported archive signature"),
        (b"CDLS\x03\r\n\x1a", "Unsupported CDLAS version 3"),
        (b"CDLA\x02\r\n\x00", "Invalid CDLA header"),
        (b"CDLP\x02\r\n\x1a", "protection file"),
    ] {
        fs::write(&path, header)?;
        let Err(error) = options().extract_members(&path, None, &output) else {
            panic!("accepted {header:?}");
        };
        assert!(error.to_string().contains(expected), "{error}");
        assert!(!output.try_exists()?);
    }
    Ok(())
}

#[test]
fn disc_and_set_writers_reject_mislabeled_outputs_and_wrong_inputs() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let source = root.join("source");
    let opts = options();
    opts.extract(&sample("one.cdla"), &source)?;
    for name in ["wrong.cdl", "wrong.cdls", "wrong.cdlas", "wrong.cdlap"] {
        let path = root.join(name);
        assert!(opts.compress(&source, &path).is_err());
        assert!(!path.exists());
    }
    let current = root.join("new.cdla");
    opts.compress_manual(&source, &current)?;
    assert_eq!(&fs::read(&current)?[..8], b"CDLA\x02\r\n\x1a");
    let set = root.join("new.cdlas");
    let mut reader = cda::IndexedArchive::open(&sample("one.cdla"))?;
    let mut sbi = [0; 3];
    reader.read_range("disc.sbi", 0, &mut sbi)?;
    assert_eq!(sbi, [255, 0, 1]);
    for name in ["one.tar.zst", "pair.cdlas", "single.cdlap"] {
        assert!(opts.bundle(&[current.clone(), sample(name)], &set).is_err());
        assert!(!set.exists());
    }
    Ok(())
}

#[test]
fn fixed_archives_restore_exact_files_and_disc_order() -> Result<()> {
    let dir = tempdir()?;
    let opts = options();
    for name in ["one.tar.zst", "one.cdla"] {
        let out = dir.path().join(name);
        let report = opts.extract(&sample(name), &out)?;
        if name == "one.cdla" {
            assert_eq!(report.indexed.unwrap().reused, 1);
        }
        check_disc(&out, 1)?;
    }
    let all = dir.path().join("all");
    let reports = opts.extract_members(&sample("pair.cdlas"), None, &all)?;
    assert_eq!(reports.len(), 2);
    assert_eq!(
        fs::read(all.join("discs.m3u"))?,
        b"disc-01/disc.cue\ndisc-02/disc.cue\n"
    );
    check_disc(&all.join("disc-01"), 1)?;
    check_disc(&all.join("disc-02"), 2)
}

#[test]
fn set_checks_each_disc_and_reloads_the_dat_between_operations() -> Result<()> {
    let dir = tempdir()?;
    let dat = dir.path().join("catalog.dat");
    let opts = Options {
        dat: Some(dat.clone()),
        ..Default::default()
    };
    let set = sample("pair.cdlas");
    let original = fs::read_to_string(sample("discs.dat"))?;
    fs::write(&dat, &original)?;
    let discs = opts.verify_members(&set, None, None)?;
    assert_eq!(discs[0].reference.as_ref().unwrap().release, "Disc 1");
    assert_eq!(discs[1].reference.as_ref().unwrap().release, "Disc 2");

    // Both discs use the same filenames. Only the second catalog entry changes.
    fs::write(&dat, original.replace("Disc 2", "Different release"))?;
    opts.verify_members(&set, Some(1), None)?;
    let output = dir.path().join("restored");
    let error = opts
        .extract_members(&set, None, &output)
        .err()
        .expect("wrong release accepted");
    assert!(format!("{error:#}").contains("Unexpected DAT release"));
    assert!(!output.try_exists()?);
    fs::write(&dat, original)?;
    opts.extract_members(&set, None, &output)?;
    check_disc(&output.join("disc-02"), 2)
}

#[test]
fn set_ranges_follow_disc_switches() -> Result<()> {
    let mut set = cda::SetArchive::open(&sample("pair.cdlas"))?;
    for number in [1, 2, 1] {
        set.select_disc(number)?;
        let mut bytes = [0; 3];
        set.read_range("disc.bin", 2351, &mut bytes)?;
        assert_eq!(bytes, [17, number as u8, number as u8]);
        assert!(
            set.read_range("disc.bin", 3 * 2352 - 1, &mut bytes)
                .is_err()
        );
        assert!(set.select_disc(3).is_err());
        assert_eq!(set.current_disc(), number);
    }
    Ok(())
}

#[test]
fn cdla_playlist_preserves_order_and_allows_independent_repair() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let opts = options();
    let first = root.join("Disc 1.cdla");
    let second = root.join("Disc 2.CDLA");
    fs::copy(sample("one.cdla"), &first)?;
    let source = root.join("source");
    opts.extract_members(&sample("pair.cdlas"), Some(2), &source)?;
    opts.compress_manual(&source, &second)?;
    let original = fs::read(&second)?;

    let playlist = root.join("game.m3u");
    let inputs = [second.clone(), first.clone()];
    opts.playlist(&inputs, &playlist)?;
    let expected = "./Disc 2.CDLA\n./Disc 1.cdla\n";
    assert_eq!(fs::read_to_string(&playlist)?, expected);
    assert!(
        opts.playlist(&[first.clone(), second.clone()], &playlist)
            .is_err()
    );
    assert_eq!(fs::read_to_string(&playlist)?, expected);

    let parity = root.join("first.cdlap");
    opts.protect(&first, &parity)?;
    let mut damaged = fs::read(&first)?;
    damaged[8] ^= 1;
    fs::write(&first, damaged)?;
    let retry = root.join("retry.m3u");
    assert!(opts.playlist(&inputs, &retry).is_err());
    assert!(!retry.try_exists()?);
    opts.verify(&second, Some(&source))?;
    let repaired = root.join("repaired.cdla");
    opts.recover(&first, &parity, &repaired)?;
    assert_eq!(fs::read(&repaired)?, fs::read(sample("one.cdla"))?);
    opts.playlist(&[second.clone(), repaired], &retry)?;
    assert_eq!(
        fs::read_to_string(retry)?,
        "./Disc 2.CDLA\n./repaired.cdla\n"
    );
    assert_eq!(fs::read(second)?, original);
    Ok(())
}

#[test]
fn cdla_playlist_rejects_missing_mixed_or_mislabeled_members() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let first = root.join("first.cdla");
    fs::copy(sample("one.cdla"), &first)?;
    let output = root.join("game.m3u");
    for (name, source) in [
        ("missing.cdla", None),
        ("other.cue", Some("one.cdla")),
        ("set.cdla", Some("pair.cdlas")),
        ("tar.cdla", Some("one.tar.zst")),
    ] {
        let other = root.join(name);
        if let Some(source) = source {
            fs::copy(sample(source), &other)?;
        }
        assert!(
            options()
                .playlist(&[first.clone(), other], &output)
                .is_err(),
            "{name}"
        );
        assert!(!output.try_exists()?);
    }
    Ok(())
}

#[test]
fn protection_and_recovery_cancel_safely_and_retry() -> Result<()> {
    use cda::{ArchiveStage::*, ProtectionLevel};
    use sha2::{Digest, Sha256};

    for (name, level, discs) in [
        ("one.cdla", ProtectionLevel::Single, 1),
        ("pair.cdlas", ProtectionLevel::Double, 2),
    ] {
        let dir = tempdir()?;
        let archive = dir.path().join(name);
        let protection = dir.path().join("backup.cdlap");
        let recovered = dir.path().join("recovered");
        let original = fs::read(sample(name))?;
        fs::write(&archive, &original)?;
        let cancel_at = |stop| {
            move |stage, done, total| {
                assert!(done <= total);
                anyhow::ensure!(
                    stage != stop || (done == 0 && stage != Publishing),
                    "cancelled"
                );
                Ok(())
            }
        };
        for stop in [VerifyingArchive, ComputingParity, Publishing] {
            let result =
                options().protect_cancellable(&archive, &protection, level, cancel_at(stop));
            assert_eq!(result.unwrap_err().root_cause().to_string(), "cancelled");
            assert_eq!(fs::read_dir(dir.path())?.count(), 1);
            assert_eq!(fs::read(&archive)?, original);
        }
        let mut verified = 0;
        options().protect_cancellable(&archive, &protection, level, |stage, done, total| {
            if stage == VerifyingArchive && total > 0 && done == total {
                verified += 1;
            }
            Ok(())
        })?;
        assert_eq!(verified, discs);
        let parity = fs::read(&protection)?;
        for stop in [VerifyingArchive, ComputingParity, CheckingProtection] {
            let result =
                options().check_protection_cancellable(&archive, &protection, cancel_at(stop));
            assert_eq!(result.unwrap_err().root_cause().to_string(), "cancelled");
            assert_eq!(fs::read(&protection)?, parity);
        }
        options().check_protection(&archive, &protection)?;
        let mut damaged = original.clone();
        damaged[10] ^= 1;
        fs::write(&archive, &damaged)?;
        let expected = Some(Sha256::digest(&original).into());
        for stop in [
            CheckingProtection,
            Rebuilding,
            HashingArchive,
            VerifyingArchive,
            Publishing,
        ] {
            let result = options().recover_cancellable(
                &archive,
                &protection,
                &recovered,
                expected,
                cancel_at(stop),
            );
            assert_eq!(result.unwrap_err().root_cause().to_string(), "cancelled");
            assert_eq!(fs::read_dir(dir.path())?.count(), 2);
            assert_eq!(fs::read(&archive)?, damaged);
            assert_eq!(fs::read(&protection)?, parity);
        }
        assert_eq!(
            options().recover_with_expected_sha256(&archive, &protection, &recovered, expected)?,
            1
        );
        assert_eq!(fs::read(&recovered)?, original);
    }
    Ok(())
}

#[test]
fn protection_levels_match_fixed_files_and_reject_unknown_levels() -> Result<()> {
    let dir = tempdir()?;
    let original = sample("one.cdla");
    let opts = options();
    for (level, name, label) in [
        (1, "single.cdlap", "single parity"),
        (2, "double.cdlap", "double parity"),
    ] {
        let path = dir.path().join(name);
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_cda"));
        command
            .arg("protect")
            .arg(&original)
            .arg(&path)
            .arg("--dat")
            .arg(sample("discs.dat"));
        if level == 2 {
            command.arg("--double-parity");
        }
        let result = command.output()?;
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(
            String::from_utf8(result.stdout)?.trim(),
            format!("Verified archive and created a protection file with {label}.")
        );
        let mut bytes = fs::read(&path)?;
        assert_eq!(bytes, fs::read(sample(name))?);
        assert_eq!(bytes[4], level);
        // Corrupt every header so double parity has no surviving record.
        let record_size = bytes.len() / usize::from(level);
        for record in bytes.chunks_mut(record_size) {
            record[4] = 3;
        }
        fs::write(&path, bytes)?;
        assert!(
            opts.check_protection(&original, &path)
                .unwrap_err()
                .to_string()
                .contains("protection level")
        );
        let output = dir.path().join("recovered.cdla");
        assert!(opts.recover(&original, &path, &output).is_err());
        assert!(!output.try_exists()?);
    }
    Ok(())
}

#[test]
fn fixed_parity_repairs_shared_audio_without_the_encoder() -> Result<()> {
    let original = sample("one.cdla");
    let bytes = fs::read(&original)?;
    let mut damaged = bytes.clone();
    damaged[8] ^= 1;
    let opts = options();
    for name in ["single.cdlap", "double.cdlap"] {
        let dir = tempdir()?;
        let input = dir.path().join("damaged.cdla");
        let fixed = dir.path().join("fixed.cdla");
        let parity = sample(name);
        fs::write(&input, &damaged)?;
        opts.check_protection(&original, &parity)?;
        assert!(opts.verify(&input, None).is_err());
        assert_eq!(opts.recover(&input, &parity, &fixed)?, 1);
        assert_eq!(fs::read(&fixed)?, bytes);
        assert_eq!(fs::read(input)?, damaged);
        let out = dir.path().join("restored");
        opts.extract(&fixed, &out)?;
        check_disc(&out, 1)?;
    }
    Ok(())
}

#[test]
fn incomplete_parity_requires_an_intact_repair_record() -> Result<()> {
    let dir = tempdir()?;
    let input = dir.path().join("damaged.cdla");
    let parity = dir.path().join("partial.cdlap");
    let fixed = dir.path().join("fixed.cdla");
    let original = sample("one.cdla");
    let mut damaged = fs::read(&original)?;
    damaged[8] ^= 1;
    fs::write(&input, &damaged)?;
    let opts = options();
    for name in ["single.cdlap", "double.cdlap"] {
        let bytes = fs::read(sample(name))?;
        // One stripe. The two double-parity records have equal lengths.
        let first = if name == "single.cdlap" {
            bytes.len()
        } else {
            bytes.len() / 2
        };
        fs::write(&parity, &bytes[..first - 1])?;
        assert!(opts.check_protection(&original, &parity).is_err());
        assert!(opts.recover(&input, &parity, &fixed).is_err());
        assert!(!fixed.try_exists()?);
        assert_eq!(fs::read(&input)?, damaged);
    }
    // Losing the end of Q still leaves a complete P record for one loss.
    let double = fs::read(sample("double.cdlap"))?;
    fs::write(&parity, &double[..double.len() - 1])?;
    assert!(opts.check_protection(&original, &parity).is_err());
    assert_eq!(opts.recover(&input, &parity, &fixed)?, 1);
    assert_eq!(fs::read(fixed)?, fs::read(original)?);
    Ok(())
}

#[test]
fn incomplete_archives_never_publish_restored_files() -> Result<()> {
    let dir = tempdir()?;
    let out = dir.path().join("restored");
    for name in ["one.tar.zst", "one.cdla", "pair.cdlas"] {
        let bytes = fs::read(sample(name))?;
        let input = dir.path().join(name);
        for length in [7, bytes.len() / 2, bytes.len() - 1] {
            fs::write(&input, &bytes[..length])?;
            assert!(
                options().extract_members(&input, None, &out).is_err(),
                "{name} accepted at {length} bytes"
            );
            assert!(!out.try_exists()?);
            assert_eq!(fs::read(&input)?, bytes[..length]);
        }
    }
    Ok(())
}

fn reject_index_change(field: &str, value: &str, reason: &str) -> Result<()> {
    let opts = Options {
        skip_dat_check: true,
        ..Default::default()
    };
    let dir = tempdir()?;
    let output = tempdir()?;
    // JSON pointers to the first file in each fixed index layout.
    for (name, first_file) in [("one.cdla", "/files/0"), ("pair.cdlas", "/0/index/files/0")] {
        let original = fs::read(sample(name))?;
        let (prefix, mut index) = common::split_index(&original)?;
        let entry = index.pointer_mut(first_file).unwrap();
        assert_eq!(entry["name"], "disc.bin");
        entry[field] = value.into();
        let bytes = common::with_index(prefix, &index)?;
        let input = dir.path().join(name);
        fs::write(&input, &bytes)?;

        let error = opts
            .verify_members(&input, None, None)
            .err()
            .expect("invalid file entry accepted");
        assert!(format!("{error:#}").contains(reason), "{name}: {error:#}");
        assert!(
            opts.extract_members(&input, None, &output.path().join("out"))
                .is_err()
        );
        assert!(
            opts.protect(&input, &output.path().join("new.cdlap"))
                .is_err()
        );
        assert!(fs::read_dir(output.path())?.next().is_none());
        assert_eq!(fs::read(&input)?, bytes);
    }
    Ok(())
}

#[test]
fn valid_blocks_cannot_hide_a_wrong_file_hash() -> Result<()> {
    reject_index_change("sha256", &"0".repeat(64), "File SHA-256 mismatch")
}

#[test]
fn valid_index_checksum_cannot_authorize_unsafe_filenames() -> Result<()> {
    reject_index_change("name", "../escape.bin", "Invalid filename")?;
    reject_index_change("name", "CON.bin", "Reserved device name")
}

#[test]
fn unsupported_block_kind_is_rejected_before_extraction() -> Result<()> {
    let dir = tempdir()?;
    let original = fs::read(sample("flac.cdla"))?;
    let (prefix, mut index) = common::split_index(&original)?;
    let kind = index.pointer_mut("/files/0/runs/0/Direct/kind").unwrap();
    assert_eq!(kind, "Flac");
    *kind = "Unsupported".into();
    let archive = dir.path().join("unknown.cdla");
    fs::write(&archive, common::with_index(prefix, &index)?)?;
    let dest = dir.path().join("out");
    let opts = Options {
        skip_dat_check: true,
        ..Default::default()
    };
    assert!(opts.verify(&archive, None).is_err());
    assert!(opts.extract(&archive, &dest).is_err());
    assert!(!dest.exists());
    Ok(())
}

#[test]
fn late_verification_failure_discards_staged_extraction_and_repair() -> Result<()> {
    let dir = tempdir()?;
    let output = tempdir()?;
    let out = output.path().join("restored");
    let fixed = output.path().join("fixed.cdla");
    let mut opts = options();
    // Decoding and parity reconstruction can finish before a DAT mismatch.
    let wrong = dir.path().join("wrong.dat");
    fs::write(
        &wrong,
        fs::read_to_string(sample("discs.dat"))?.replace("7056", "7057"),
    )?;
    opts.dat = Some(wrong);
    let mut damaged = fs::read(sample("one.cdla"))?;
    damaged[8] ^= 1;
    let input = dir.path().join("broken.cdla");
    fs::write(&input, &damaged)?;
    for name in ["one.cdla", "pair.cdlas"] {
        assert!(opts.extract_members(&sample(name), None, &out).is_err());
        assert!(fs::read_dir(output.path())?.next().is_none());
    }
    for name in ["single.cdlap", "double.cdlap"] {
        let sidecar = sample(name);
        assert!(opts.recover(&input, &sidecar, &fixed).is_err());
        assert!(fs::read_dir(output.path())?.next().is_none());
        fs::write(&fixed, b"existing archive")?;
        assert!(options().recover(&input, &sidecar, &fixed).is_err());
        assert_eq!(fs::read(&fixed)?, b"existing archive");
        assert_eq!(fs::read(&input)?, damaged);
        fs::remove_file(&fixed)?;
    }
    Ok(())
}
