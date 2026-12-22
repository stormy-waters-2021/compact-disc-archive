use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
use cda::{Options, SetArchive};
use sha1::{Digest, Sha1};
use sha2::Sha256;
use tempfile::tempdir;

mod common;
#[path = "sets/double.rs"]
mod double;
#[path = "sets/index_backup.rs"]
mod index_backup;
#[path = "sets/parity_trial.rs"]
mod parity_trial;

const BLOCK: usize = 128 * 2352;
const PIECE: usize = 256 * 1024;
const STRIPE_BYTES: usize = 64 * PIECE;

#[test]
fn recover_rejects_malformed_sha256_before_opening_files() -> Result<()> {
    let dir = tempdir()?;
    for hash in [
        "0".repeat(63),
        "0".repeat(65),
        "g0".repeat(32),
        "é".repeat(32),
    ] {
        let result = std::process::Command::new(env!("CARGO_BIN_EXE_cda"))
            .current_dir(dir.path())
            .args([
                "recover",
                "input",
                "parity",
                "output",
                "--skip-dat-check",
                "--expected-sha256",
            ])
            .arg(hash)
            .output()?;
        assert!(!result.status.success());
        assert!(
            String::from_utf8(result.stderr)?.contains("expected exactly 64 hexadecimal digits")
        );
    }
    assert!(!dir.path().join("output").exists());
    Ok(())
}

fn fixture(root: &Path) -> Result<(Options, Vec<PathBuf>)> {
    fixture_with_extra_blocks(root, 0)
}

fn fixture_with_extra_blocks(root: &Path, extra_blocks: usize) -> Result<(Options, Vec<PathBuf>)> {
    fixture_with_padding(root, extra_blocks, 0)
}

fn fixture_with_padding(
    root: &Path,
    extra_blocks: usize,
    padding: usize,
) -> Result<(Options, Vec<PathBuf>)> {
    let dat = root.join("test.dat");
    let options = Options {
        dat: Some(dat.clone()),
        ..Default::default()
    };
    // The first two discs share a high-entropy block. All three have
    // identical filenames and different final bytes, CUEs and sidecars.
    let mut seed = 17_u32;
    let mut noise = std::iter::repeat_with(|| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed as u8
    });
    let shared: Vec<u8> = noise.by_ref().take(BLOCK).collect();
    let mut xml = String::from("<datafile>");
    let mut inputs = Vec::new();
    for number in 1..=3u8 {
        let folder = root.join(number.to_string());
        fs::create_dir(&folder)?;
        let mut bytes = shared.clone();
        if number == 3 {
            bytes[0] ^= 1;
            bytes.extend(noise.by_ref().take(extra_blocks * BLOCK));
        }
        bytes.extend([number; 2352]);
        let cue = format!(
            "REM disc {number}\r\nFILE disc.bin BINARY\r\nTRACK 01 MODE2/2352\r\nINDEX 01 00:00:00\r\n"
        );
        fs::write(folder.join("disc.bin"), &bytes)?;
        fs::write(folder.join("disc.cue"), &cue)?;
        fs::write(folder.join("disc.sbi"), [0xff, number])?;
        if number == 3 && padding > 0 {
            fs::write(
                folder.join("padding.dat"),
                noise.by_ref().take(padding).collect::<Vec<_>>(),
            )?;
        }
        xml.push_str(&format!(r#"<game name="Disc {number}"><rom name="disc.bin" size="{}" sha1="{:x}"/><rom name="disc.cue" size="{}" sha1="{:x}"/></game>"#, bytes.len(), Sha1::digest(&bytes), cue.len(), Sha1::digest(&cue)));
        inputs.push(root.join(format!("disc {number}.cdla")));
    }
    fs::write(dat, xml + "</datafile>")?;
    for (i, path) in inputs.iter().enumerate() {
        options.compress_manual(&root.join((i + 1).to_string()), path)?;
    }
    Ok((options, inputs))
}

#[test]
fn archive_rebuilds_each_disc_with_one_preset() -> Result<()> {
    use cda::CompressionPreset::*;
    let dir = tempdir()?;
    let root = dir.path();
    let (options, _) = fixture(root)?;
    let first = root.join("first.cdla");
    let second = root.join("second.cdla");
    options.compress_maximum(&root.join("1"), &first)?;
    options.compress_balanced(&root.join("2"), &second)?;
    let original = fs::read(&first)?;
    let overwrite = Options {
        overwrite_cdla: true,
        dat: options.dat.clone(),
        ..Default::default()
    };
    assert!(overwrite.compress_fast(&first, &first).is_err());
    let inputs = [first.clone(), second, root.join("3")];
    let cancelled = root.join("cancelled.cdlas");
    let before = fs::read_dir(root)?.count();
    let result = options.bundle_with_preset(&inputs, &cancelled, false, Fast, |stage, _, _| {
        anyhow::ensure!(stage != cda::ArchiveStage::Compressing, "cancelled");
        Ok(())
    });
    assert_eq!(result.unwrap_err().root_cause().to_string(), "cancelled");
    assert_eq!(fs::read_dir(root)?.count(), before);
    for (flag, preset) in [
        ("--fast", Fast),
        ("--balanced", Balanced),
        ("--maximum", Maximum),
    ] {
        let mut expected = Vec::new();
        for disc in 1..=3 {
            let path = root.join(format!("{flag}-{disc}.cdla"));
            options.compress_cdla_cancellable(
                &root.join(disc.to_string()),
                &path,
                preset,
                |_, _, _| Ok(()),
            )?;
            expected.push(path);
        }
        let reference = root.join(format!("{flag}-reference.cdlas"));
        options.bundle(&expected, &reference)?;
        let actual = root.join(format!("{flag}.cdlas"));
        let single = root.join(format!("{flag}.cdla"));
        for (command, paths) in [
            ("archive", vec![&first, &single]),
            ("bundle", vec![&actual, &inputs[0], &inputs[1], &inputs[2]]),
        ] {
            let output = std::process::Command::new(env!("CARGO_BIN_EXE_cda"))
                .arg(command)
                .args(paths)
                .arg(flag)
                .arg("--dat")
                .arg(options.dat.as_ref().unwrap())
                .output()?;
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        assert!(fs::read(&expected[0])? == fs::read(single)?);
        assert!(fs::read(reference)? == fs::read(actual)?);
    }
    assert!(original == fs::read(&first)?);
    fs::write(&first, &original[..original.len() / 2])?;
    assert!(
        options
            .bundle_with_preset(&inputs, &cancelled, false, Balanced, |_, _, _| Ok(()))
            .is_err()
    );
    assert!(!cancelled.exists());
    Ok(())
}

#[test]
fn bundle_cancellation_discards_staging_before_publication() -> Result<()> {
    use cda::ArchiveStage::*;
    let dir = tempdir()?;
    let (options, mut inputs) = fixture(dir.path())?;
    inputs.reverse();
    let original = inputs
        .iter()
        .map(fs::read)
        .collect::<std::io::Result<Vec<_>>>()?;
    let output = dir.path().join("game.cdlas");
    let entries = fs::read_dir(dir.path())?.count();
    for stop in [VerifyingArchive, CopyingBlocks, VerifyingSet, Publishing] {
        let mut disc = 0;
        let result = options.bundle_cancellable(&inputs, &output, |stage, done, total| {
            assert!(!output.exists());
            assert!(done <= total);
            if stage == SelectingDisc {
                disc = done;
            }
            if stage == stop && (stage == Publishing || disc == 2 && done > 0) {
                anyhow::bail!("cancelled");
            }
            Ok(())
        });
        assert_eq!(result.unwrap_err().root_cause().to_string(), "cancelled");
        assert_eq!(fs::read_dir(dir.path())?.count(), entries);
        for (path, bytes) in inputs.iter().zip(&original) {
            assert_eq!(&fs::read(path)?, bytes);
        }
    }

    let mut order = Vec::new();
    options.bundle_cancellable(&inputs, &output, |stage, done, _| {
        if stage == SelectingDisc {
            order.push(done);
        }
        Ok(())
    })?;
    assert_eq!(order, [1, 2, 3, 1, 2, 3, 1, 2, 3]);
    options.verify_members(&output, Some(1), Some(&dir.path().join("1")))?;
    inputs.reverse();
    let sorted = dir.path().join("sorted.cdlas");
    options.bundle(&inputs, &sorted)?;
    assert_eq!(fs::read(&output)?, fs::read(&sorted)?);
    let saved = fs::read(&output)?;
    assert!(options.bundle(&inputs, &output).is_err());
    assert_eq!(fs::read(&output)?, saved);
    Ok(())
}

#[test]
fn bundle_readback_is_ordered_and_cancellable_during_hashing() -> Result<()> {
    use cda::ArchiveStage::*;
    let dir = tempdir()?;
    let root = dir.path();
    let (options, mut inputs) = fixture_with_extra_blocks(root, 5)?;
    inputs.reverse();
    let output = root.join("ordered.cdlas");
    let entries = fs::read_dir(root)?.count();
    let caller = std::thread::current().id();
    for cancel in [true, false] {
        let mut disc = 0;
        let mut completed = 0;
        let mut last = 0;
        let result = options.bundle_with_report(&inputs, &output, true, |stage, done, total| {
            assert_eq!(std::thread::current().id(), caller);
            if stage == SelectingDisc {
                disc = done;
                last = 0;
            }
            if stage == VerifyingSet {
                assert_eq!(disc, completed + 1);
                assert!((last..=total).contains(&done));
                last = done;
                if cancel && done > total / 2 && done < total {
                    assert_eq!(disc, 1);
                    anyhow::bail!("cancel readback");
                }
                if done == total {
                    completed += 1;
                }
            }
            Ok(())
        });
        if cancel {
            assert_eq!(
                result.unwrap_err().root_cause().to_string(),
                "cancel readback"
            );
            assert_eq!(completed, 0);
            assert!(!output.exists());
            assert_eq!(fs::read_dir(root)?.count(), entries);
        } else {
            assert_eq!(result?.releases, ["Disc 3", "Disc 2", "Disc 1"]);
            assert_eq!(completed, 3);
            options.verify_members(&output, Some(1), Some(&root.join("3")))?;
        }
    }
    Ok(())
}

#[test]
fn bundle_folders_and_archives_without_leaving_intermediate_files() -> Result<()> {
    use cda::ArchiveStage::*;
    let dir = tempdir()?;
    let root = dir.path();
    let (options, archives) = fixture(root)?;
    let inputs = [root.join("2"), archives[0].clone(), root.join("3")];
    let set = root.join("mixed.cdlas");
    let before = fs::read_dir(root)?.count();
    assert!(
        options
            .bundle(&inputs, &inputs[2].join("bad.cdlas"))
            .is_err()
    );
    assert!(!inputs[2].join("bad.cdlas").exists());
    for stop in [
        Compressing,
        Decoding,
        CopyingBlocks,
        VerifyingSet,
        Publishing,
    ] {
        let mut disc = 0;
        let result = options.bundle_cancellable(&inputs, &set, |stage, done, _| {
            if stage == SelectingDisc {
                disc = done;
            }
            if stage == stop && (stage == Publishing || (disc == 3 && done > 0)) {
                anyhow::bail!("cancelled");
            }
            Ok(())
        });
        assert_eq!(result.unwrap_err().root_cause().to_string(), "cancelled");
        assert!(!set.exists());
        assert_eq!(fs::read_dir(root)?.count(), before);
    }
    let cli = std::process::Command::new(env!("CARGO_BIN_EXE_cda"))
        .arg("bundle")
        .arg(&set)
        .args(&inputs)
        .arg("--dat")
        .arg(options.dat.as_ref().unwrap())
        .output()?;
    assert!(
        cli.status.success(),
        "{}",
        String::from_utf8_lossy(&cli.stderr)
    );
    assert_eq!(fs::read_dir(root)?.count(), before + 1);
    for (index, folder) in ["1", "2", "3"].iter().enumerate() {
        options.verify_members(&set, Some(index + 1), Some(&root.join(folder)))?;
        options.verify(&archives[index], Some(&root.join((index + 1).to_string())))?;
    }
    let saved = fs::read(&set)?;
    assert!(options.bundle(&inputs, &set).is_err());
    assert_eq!(fs::read(&set)?, saved);
    fs::write(inputs[2].join("disc.bin"), b"wrong disc")?;
    let bad = root.join("bad.cdlas");
    assert!(options.bundle(&inputs, &bad).is_err());
    assert!(!bad.exists());
    assert_eq!(fs::read_dir(root)?.count(), before + 1);
    Ok(())
}

#[test]
fn verified_disc_labels_override_names_and_ambiguous_labels_keep_input_order() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let (options, inputs) = fixture(root)?;
    let misleading = [
        root.join("Game (Disc 1).cdla"),
        root.join("Game (Disc 2).cdla"),
    ];
    fs::copy(&inputs[1], &misleading[0])?;
    fs::copy(&inputs[0], &misleading[1])?;
    let set = root.join("verified.cdlas");
    let result = options.bundle_with_report(&misleading, &set, false, |_, _, _| Ok(()))?;
    assert_eq!(result.order.indices, [1, 0]);
    assert_eq!(result.releases, ["Disc 1", "Disc 2"]);
    options.verify_members(&set, Some(1), Some(&root.join("1")))?;

    let dat = options.dat.as_ref().unwrap();
    let xml = fs::read_to_string(dat)?
        .replace("Disc 1", "Main Game")
        .replace("Disc 2", "Bonus");
    fs::write(dat, xml)?;
    let reversed = [misleading[1].clone(), misleading[0].clone()];
    let fallback = root.join("names.cdlas");
    options.bundle(&reversed, &fallback)?;
    options.verify_members(&fallback, Some(1), Some(&root.join("2")))?;
    let ambiguous = [reversed[0].clone(), root.join("bonus.cdla")];
    fs::copy(&inputs[1], &ambiguous[1])?;
    let fallback = root.join("ambiguous.cdlas");
    let report = options.bundle_with_report(&ambiguous, &fallback, false, |_, _, _| Ok(()))?;
    assert_eq!(report.order.indices, [0, 1]);
    assert!(report.order.explanation.contains("ambiguous"));
    options.verify_members(&fallback, Some(1), Some(&root.join("1")))?;
    Ok(())
}

#[test]
fn cli_bundle_and_select_disc_in_supplied_order() -> Result<()> {
    let dir = tempdir()?;
    let (options, inputs) = fixture(dir.path())?;
    let set = dir.path().join("new.cdlas");
    let cli = |action: &str| {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_cda"));
        command
            .arg(action)
            .arg(&set)
            .arg("--dat")
            .arg(options.dat.as_ref().unwrap());
        command
    };
    let automatic = dir.path().join("automatic.cdlas");
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_cda"))
        .arg("bundle")
        .arg(&automatic)
        .arg(&inputs[1])
        .arg(&inputs[0])
        .arg("--dat")
        .arg(options.dat.as_ref().unwrap())
        .output()?;
    assert!(result.status.success());
    let summary = String::from_utf8(result.stdout)?;
    assert!(summary.contains("verified Redump DAT entries"));
    assert!(summary.contains("Disc 1  Disc 1") && summary.contains("Disc 2  Disc 2"));
    let restored = dir.path().join("automatic");
    options.extract_members(&automatic, None, &restored)?;
    assert_eq!(
        fs::read(restored.join("disc-01/disc.bin"))?,
        fs::read(dir.path().join("1/disc.bin"))?
    );
    assert_eq!(
        fs::read_to_string(restored.join("discs.m3u"))?,
        "disc-01/disc.cue\ndisc-02/disc.cue\n"
    );
    let result = cli("bundle")
        .arg("--keep-input-order")
        .arg(&inputs[1])
        .arg(&inputs[0])
        .output()?;
    assert!(result.status.success(), "{:?}", result.stderr);
    assert!(String::from_utf8(result.stdout)?.contains("Verified 2 discs"));
    let result = cli("verify").args(["--disc", "1"]).output()?;
    assert!(result.status.success());
    assert!(String::from_utf8(result.stdout)?.contains("Disc 2"));
    let folder = dir.path().join("one");
    let result = cli("extract").arg(&folder).args(["--disc", "2"]).output()?;
    assert!(result.status.success());
    assert_eq!(
        fs::read(folder.join("disc.bin"))?,
        fs::read(dir.path().join("1/disc.bin"))?
    );
    assert!(!folder.join("discs.m3u").exists());
    let bad = cli("verify").args(["--disc", "3"]).output()?;
    assert!(
        !bad.status.success() && String::from_utf8(bad.stderr)?.contains("Invalid disc number 3")
    );
    Ok(())
}

#[test]
fn switches_preserve_order_ranges_metadata_and_sidecars() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let (options, inputs) = fixture(root)?;
    let set = root.join("game.cdlas");
    let stats = options.bundle(&inputs, &set)?;
    assert_eq!(&fs::read(&set)?[..8], b"CDLS\x02\r\n\x1a");
    assert_eq!(stats.reused, 1);
    assert!(stats.saved > PIECE as u64);
    let mut playback = cda::DiscReader::open(&set)?;
    for number in [1, 3, 2, 1] {
        playback.select_disc(number)?;
        assert!(playback.cue().starts_with(&format!("REM disc {number}")));
        let mut sector = [0; 2352];
        playback.read_sector(128, &mut sector)?;
        assert_eq!(sector, [number as u8; 2352]);
    }
    let mut reader = SetArchive::open(&set)?;
    assert_eq!(reader.disc_count(), 3);
    for number in [1, 2, 3, 2, 1] {
        reader.select_disc(number)?;
        assert_eq!(reader.stats().pool.pages, 2);
        assert_eq!(reader.current_disc(), number);
        assert_eq!(reader.release(), format!("Disc {number}"));
        let mut buffer = [0; 8];
        reader.read_range("disc.bin", (BLOCK - 4) as u64, &mut buffer)?;
        let source = fs::read(root.join(format!("{number}/disc.bin")))?;
        assert_eq!(buffer, source[BLOCK - 4..BLOCK + 4]);
        reader.read_range("disc.bin", 0, &mut buffer)?;
        assert_eq!(buffer, source[..8]);
    }
    assert!(reader.stats().cache_hits > 0);
    assert!(reader.select_disc(0).is_err());
    assert!(reader.select_disc(4).is_err());
    assert_eq!(reader.current_disc(), 1);
    let reports = options.verify_members(&set, None, None)?;
    assert_eq!(reports.len(), 3);
    for report in reports {
        let found = report.reference.unwrap();
        assert_eq!(found.covered, 2);
        assert_eq!(found.unlisted, ["disc.sbi"]);
    }
    let all = root.join("all");
    options.extract_members(&set, None, &all)?;
    assert_eq!(
        fs::read(all.join("discs.m3u"))?,
        b"disc-01/disc.cue\ndisc-02/disc.cue\ndisc-03/disc.cue\n"
    );
    for (index, path) in inputs.iter().enumerate() {
        options.verify(path, Some(&all.join(format!("disc-{:02}", index + 1))))?;
    }
    let single = root.join("one");
    options.extract_members(&set, Some(2), &single)?;
    options.verify_members(&set, Some(2), Some(&single))?;
    assert!(
        options
            .verify_members(&set, Some(1), Some(&single))
            .is_err()
    );
    assert!(options.extract_members(&set, Some(1), &single).is_err());
    assert!(options.bundle(&inputs, &set).is_err());
    let playlist = root.join("game.m3u");
    options.playlist(&inputs, &playlist)?;
    assert_eq!(
        fs::read_to_string(&playlist)?,
        "./disc 1.cdla\n./disc 2.cdla\n./disc 3.cdla\n"
    );
    assert!(options.playlist(&inputs, &playlist).is_err());
    let cues = [root.join("2/disc.cue"), root.join("1/disc.cue")];
    let playback = root.join("play.m3u");
    options.playlist(&cues, &playback)?;
    assert_eq!(
        fs::read_to_string(playback)?,
        "./2/disc.cue\n./1/disc.cue\n"
    );
    let mixed = [cues[0].clone(), inputs[0].clone()];
    assert!(options.playlist(&mixed, &root.join("mixed.m3u")).is_err());
    assert!(!root.join("mixed.m3u").exists());
    Ok(())
}

#[test]
fn set_validates_shared_offsets_and_isolates_damaged_disc_layouts() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let (options, inputs) = fixture(root)?;
    let set = root.join("game.cdlas");
    options.bundle(&inputs, &set)?;
    let bytes = fs::read(&set)?;
    let (prefix, mut members) = common::split_index(&bytes)?;
    let damaged = root.join("damaged.cdlas");
    for (index, healthy) in [(0, 2), (1, 1)] {
        let offset = members[index]["index"]["layout"]["offset"]
            .as_u64()
            .unwrap() as usize;
        let mut changed = bytes.clone();
        changed[offset] ^= 1;
        fs::write(&damaged, changed)?;
        options.verify_members(&damaged, Some(healthy), None)?;
        assert!(options.verify_members(&damaged, None, None).is_err());
    }
    let mut reader = SetArchive::open(&damaged)?;
    assert!(reader.select_disc(2).is_err());
    assert_eq!(reader.current_disc(), 1);
    let mut tail = [0];
    reader.read_range("disc.bin", BLOCK as u64, &mut tail)?;
    assert_eq!(tail, [1]);

    // Recompute the outer checksum so a conflicting descriptor reaches validation.
    let page = &mut members[1]["index"]["pages"][0];
    page["crc"] = (page["crc"].as_u64().unwrap() ^ 1).into();
    fs::write(&damaged, common::with_index(prefix, &members)?)?;
    assert!(SetArchive::open(&damaged).is_err());
    Ok(())
}

#[test]
fn shared_damage_is_detected_isolated_and_recoverable() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let (options, inputs) = fixture(root)?;
    let set = root.join("game.cdlas");
    let parity = root.join("game.cdlap");
    let recovered = root.join("new.cdlas");
    options.bundle(&inputs, &set)?;
    options.protect(&set, &parity)?;
    let original = fs::read(&set)?;
    let mut damaged = original.clone();
    damaged[8] ^= 1;
    fs::write(&set, &damaged)?;
    for disc in [None, Some(1), Some(2)] {
        let target = root.join("failed");
        assert!(options.extract_members(&set, disc, &target).is_err());
        assert!(!target.exists());
    }
    let third = root.join("third");
    options.extract_members(&set, Some(3), &third)?;
    options.verify(&inputs[2], Some(&third))?;
    assert_eq!(options.recover(&set, &parity, &recovered)?, 1);
    assert_eq!(fs::read(&recovered)?, original);
    assert_eq!(fs::read(&set)?, damaged);
    assert!(options.recover(&set, &parity, &recovered).is_err());
    damaged[PIECE] ^= 1;
    fs::write(&set, damaged)?;
    let failed = root.join("unrecoverable.cdlas");
    assert!(options.recover(&set, &parity, &failed).is_err());
    assert!(!failed.exists());
    Ok(())
}

#[test]
fn recovery_crosses_stripes_but_rejects_two_losses_in_the_second() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    // Two distinct original blocks plus 55 more put the shared index
    // in the second piece of the second stripe after compression.
    let (options, inputs) = fixture_with_extra_blocks(root, 55)?;
    let set = root.join("game.cdlas");
    let parity = root.join("game.cdlap");
    options.bundle(&inputs, &set)?;
    options.protect(&set, &parity)?;
    let original = fs::read(&set)?;
    let index_byte = original.len() - 41;
    assert_eq!(index_byte / PIECE, 65);
    parity_trial::compare_payload_losses(&options, &original, &parity)?;

    let mut damaged = original.clone();
    damaged[STRIPE_BYTES - 1] ^= 1;
    damaged[STRIPE_BYTES] ^= 1;
    fs::write(&set, &damaged)?;
    let restored = root.join("restored.cdlas");
    assert_eq!(options.recover(&set, &parity, &restored)?, 2);
    assert_eq!(fs::read(&restored)?, original);
    assert_eq!(fs::read(&set)?, damaged);

    // The first stripe can still be repaired, but the second now has
    // separate payload and index losses. Never publish a partial repair.
    damaged[index_byte] ^= 1;
    fs::write(&set, &damaged)?;
    let failed = root.join("failed.cdlas");
    let error = options.recover(&set, &parity, &failed).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Multiple damaged pieces in one stripe")
    );
    assert!(!failed.exists());
    assert_eq!(fs::read(&set)?, damaged);
    Ok(())
}

#[test]
fn standalone_recovery_protects_index_and_checks_reference_and_parity() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let (options, inputs) = fixture(root)?;
    let path = &inputs[0];
    let parity = root.join("disc.cdlap");
    options.protect(path, &parity)?;
    options.check_protection(path, &parity)?;
    assert!(options.protect(path, &parity).is_err());
    let original = fs::read(path)?;
    let mut damaged = original.clone();
    *damaged.last_mut().unwrap() ^= 1;
    fs::write(path, damaged)?;
    let recovered = root.join("recovered.cdla");
    fs::write(options.dat.as_ref().unwrap(), "<datafile/>")?;
    assert!(options.recover(path, &parity, &recovered).is_err());
    assert!(!recovered.exists());
    let skip_dat_check = Options {
        skip_dat_check: true,
        ..Default::default()
    };
    let expected = Sha256::digest(&original).into();
    let error = skip_dat_check
        .recover_with_expected_sha256(path, &parity, &recovered, Some([0; 32]))
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Recovered archive SHA-256 mismatch")
    );
    assert!(!recovered.exists());
    assert_eq!(
        skip_dat_check.recover_with_expected_sha256(path, &parity, &recovered, Some(expected))?,
        1
    );
    assert_eq!(fs::read(&recovered)?, original);
    let mut bytes = fs::read(&parity)?;
    bytes[20] ^= 1;
    fs::write(&parity, bytes)?;
    assert!(
        skip_dat_check
            .check_protection(&recovered, &parity)
            .is_err()
    );
    assert!(
        skip_dat_check
            .recover(path, &parity, &root.join("failed"))
            .is_err()
    );
    Ok(())
}

#[test]
fn set_requires_dat_and_refuses_bad_selection_or_damaged_index() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let (options, inputs) = fixture(root)?;
    let set = root.join("game.cdlas");
    let skip_dat_check = Options {
        skip_dat_check: true,
        ..Default::default()
    };
    assert!(skip_dat_check.bundle(&inputs, &set).is_err());
    assert!(options.bundle(&inputs[..1], &set).is_err());
    assert!(options.verify_members(&inputs[0], Some(1), None).is_err());
    options.bundle(&inputs, &set)?;
    assert!(Options::default().verify_members(&set, None, None).is_err());
    assert!(options.verify_members(&set, Some(0), None).is_err());
    assert!(
        options
            .verify_members(&set, None, Some(&root.join("1")))
            .is_err()
    );
    assert!(
        skip_dat_check.verify_members(&set, Some(1), None)?[0]
            .reference
            .is_none()
    );
    fs::write(options.dat.as_ref().unwrap(), "<datafile/>")?;
    let failed = root.join("bad.cdlas");
    assert!(options.bundle(&inputs, &failed).is_err());
    assert!(!failed.exists());
    assert!(options.verify_members(&set, None, None).is_err());
    let mut bytes = fs::read(&set)?;
    let index_byte = bytes.len() - 41;
    bytes[index_byte] ^= 1;
    fs::write(&set, bytes)?;
    assert!(SetArchive::open(&set).is_err());
    Ok(())
}
