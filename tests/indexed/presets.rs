use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::Result;
use cda::{Options, PooledArchive};
use tempfile::tempdir;

use super::{fixture, rom};

const DATA_CUE: &[u8] = b"FILE x.bin BINARY\nTRACK 01 MODE1/2352\nINDEX 01 00:00:00\n";

fn data_disc(root: &Path, bin: &[u8]) -> Result<PathBuf> {
    let source = root.join("disc");
    fs::create_dir(&source)?;
    fs::write(source.join("x.bin"), bin)?;
    fs::write(source.join("x.cue"), DATA_CUE)?;
    let dat = root.join("test.dat");
    fs::write(
        &dat,
        format!(
            r#"<datafile><game name="disc">{}{}</game></datafile>"#,
            rom("x.bin", bin),
            rom("x.cue", DATA_CUE)
        ),
    )?;
    Ok(dat)
}

#[test]
fn default_pages_choose_the_smaller_frame_unless_fast_is_requested() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let source = root.join("disc");
    // One page of distinct literal sectors where level 16 beats level 6.
    let mut bin = vec![0u8; 128 * 2352];
    let mut state = 1u32;
    for byte in &mut bin {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        *byte = (state >> 24) as u8 % 12;
    }
    let dat = data_disc(root, &bin)?;
    let level_6 = zstd::bulk::compress(&bin, 6)?;
    let level_16 = zstd::bulk::compress(&bin, 16)?;
    assert!(level_16.len() < level_6.len());
    for (fast, expected) in [(false, level_16), (true, level_6)] {
        let path = root.join(format!("fast-{fast}.cdla"));
        let mut command = Command::new(env!("CARGO_BIN_EXE_cda"));
        command
            .arg("archive")
            .arg(&source)
            .arg(&path)
            .arg("--dat")
            .arg(&dat);
        if fast {
            command.arg("--fast");
        }
        let output = command.output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(fs::read(&path)?[8..].starts_with(&expected));
        let opts = Options {
            dat: Some(dat.clone()),
            ..Default::default()
        };
        opts.verify(&path, Some(&source))?;
    }
    Ok(())
}

#[test]
fn balanced_data_pages_match_serial_encoding_and_cancel_cleanly() -> Result<()> {
    use cda::{ArchiveStage, CompressionPreset};

    let dir = tempdir()?;
    let root = dir.path();
    let source = root.join("disc");
    // Distinct sectors fill two pairs of pages and leave a partial final page.
    let mut bin = vec![0; 513 * 2352];
    for (i, sector) in bin.as_chunks_mut::<2352>().0.iter_mut().enumerate() {
        sector[..4].copy_from_slice(&(i as u32).to_le_bytes());
    }
    let opts = Options {
        dat: Some(data_disc(root, &bin)?),
        ..Default::default()
    };
    let serial = root.join("serial.cdla");
    let balanced = root.join("balanced.cdla");
    opts.compress_manual(&source, &serial)?;
    let error = opts
        .compress_cdla_cancellable(
            &source,
            &balanced,
            CompressionPreset::Balanced,
            |stage, done, total| {
                if stage == ArchiveStage::Compressing && done > 0 && done < total {
                    anyhow::bail!("cancel during data compression");
                }
                Ok(())
            },
        )
        .err()
        .expect("expected cancellation");
    assert_eq!(
        error.root_cause().to_string(),
        "cancel during data compression"
    );
    assert!(!balanced.exists());
    opts.compress_balanced(&source, &balanced)?;
    assert_eq!(fs::read(serial)?, fs::read(&balanced)?);
    opts.verify(&balanced, Some(&source))?;
    Ok(())
}

#[test]
fn conflicting_profiles_leave_no_archive() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let opts = fixture(root)?;
    let source = root.join("disc");
    let path = root.join("disc.cdla");
    for flags in [&["--fast", "--balanced"], &["--fast", "--maximum"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_cda"))
            .arg("archive")
            .arg(&source)
            .arg(&path)
            .args(flags)
            .arg("--dat")
            .arg(opts.dat.as_ref().unwrap())
            .output()?;
        assert_eq!(output.status.code(), Some(2), "{flags:?}");
    }
    assert!(!path.exists());
    Ok(())
}

#[test]
fn maximum_rejects_conflicting_settings_and_invalid_outputs() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let source = root.join("disc");
    let mut opts = fixture(root)?;
    let path = root.join("disc.cdla");
    assert!(
        opts.compress_maximum(&source, &root.join("disc.cdlas"))
            .is_err()
    );
    opts.fast = true;
    let error = opts.compress_maximum(&source, &path).err().unwrap();
    assert!(error.to_string().contains("selects its own"));
    let output = Command::new(env!("CARGO_BIN_EXE_cda"))
        .arg("archive")
        .arg(&source)
        .arg(&path)
        .args(["--balanced", "--maximum"])
        .output()?;
    assert_eq!(output.status.code(), Some(2));
    assert!(!path.exists());
    Ok(())
}

#[test]
fn presets_reject_tar_and_manual_settings() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let source = root.join("disc");
    let mut opts = fixture(root)?;
    let output = root.join("mixed.cdla");
    for profile in ["--fast", "--balanced", "--maximum"] {
        let tar = root.join("wrong.tar.zst");
        let result = Command::new(env!("CARGO_BIN_EXE_cda"))
            .arg("archive")
            .arg(&source)
            .arg(&tar)
            .arg(profile)
            .output()?;
        assert!(!result.status.success());
        assert!(!tar.exists());
    }
    for ext in ["cdlas", "tar.zst"] {
        let path = root.join(format!("wrong.{ext}"));
        assert!(opts.compress_balanced(&source, &path).is_err());
        assert!(!path.exists());
    }
    opts.page_payloads = Some(128);
    let err = opts.compress_balanced(&source, &output).err().unwrap();
    assert!(err.to_string().contains("selects its own"));
    assert!(!output.exists());
    Ok(())
}

#[test]
fn serial_lzma2_checks_encoder_effort() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let source = root.join("disc");
    let mut opts = fixture(root)?;
    let path = root.join("manual.cdla");
    opts.lzma_effort = Some(1);
    assert!(opts.compress_balanced(&source, &path).is_err());
    assert!(opts.compress_maximum(&source, &path).is_err());
    opts.lzma_effort = Some(10);
    assert!(opts.compress_manual(&source, &path).is_err());
    assert!(!path.exists());
    for level in [0, 4, 9] {
        let archive = root.join(format!("preset-{level}.cdla"));
        opts.lzma_effort = Some(level);
        opts.compress_manual(&source, &archive)?;
        opts.verify(&archive, Some(&source))?;
    }
    Ok(())
}

#[test]
fn presets_select_page_encoders_and_preserve_existing_output() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let source = root.join("disc");
    // Distinct literal sectors with long-range patterns that favor LZMA2.
    let bin: Vec<_> = (0..129 * 2352 / 4).flat_map(u32::to_le_bytes).collect();
    let dat = data_disc(root, &bin)?;
    let opts = Options {
        dat: Some(dat),
        ..Default::default()
    };
    let path = root.join("balanced.cdla");
    let stats = opts.compress_balanced(&source, &path)?.indexed.unwrap();
    assert_eq!(stats.pool.pages, 2);
    assert!(opts.compress_balanced(&source, &path).is_err());
    let maximum = root.join("maximum.cdla");
    let stats = opts.compress_maximum(&source, &maximum)?.indexed.unwrap();
    assert_eq!(stats.pool.pages, 1);
    assert!(opts.compress_maximum(&source, &maximum).is_err());
    let restored = root.join("restored");
    opts.extract(&maximum, &restored)?;
    assert_eq!(fs::read(restored.join("x.bin"))?, bin);
    assert_eq!(fs::read(restored.join("x.cue"))?, DATA_CUE);
    let explicit = root.join("explicit.cdla");
    let mut control = Options {
        lzma_effort: Some(6),
        page_payloads: Some(2048),
        dat: opts.dat.clone(),
        ..Default::default()
    };
    control.compress_manual(&source, &explicit)?;
    assert_eq!(fs::read(&maximum)?, fs::read(&explicit)?);
    let preset_one = root.join("preset_one.cdla");
    control.lzma_effort = Some(1);
    control.compress_manual(&source, &preset_one)?;
    assert_ne!(fs::read(&maximum)?, fs::read(&preset_one)?);
    for (archive, preset) in [(maximum, 6), (preset_one, 1)] {
        use std::io::Write;
        let mut settings = lzma_rust2::Lzma2Options::with_preset(preset);
        settings.lzma_options.dict_size = 512 * 1024;
        let mut writer = lzma_rust2::Lzma2Writer::new(Vec::new(), settings);
        writer.write_all(&bin)?;
        let expected = writer.finish()?;
        assert!(
            fs::read(&archive)?
                .windows(expected.len())
                .any(|page| page == expected),
            "missing preset {preset} page"
        );
        opts.verify(&archive, Some(&source))?;
    }
    let manual = root.join("manual.cdla");
    Options {
        page_payloads: Some(128),
        ..opts
    }
    .compress_manual(&source, &manual)?;
    assert_eq!(fs::read(path)?, fs::read(manual)?);
    Ok(())
}

#[test]
fn presets_allow_disabling_flac_sharing_without_changing_version() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let source = root.join("disc");
    fs::create_dir(&source)?;
    let cue = b"FILE a.bin BINARY\nTRACK 01 AUDIO\nINDEX 01 00:00:00\nFILE b.bin BINARY\nTRACK 02 AUDIO\nINDEX 01 00:00:00\n";
    let a = vec![17u8; 256 * 2352];
    let mut b = [a.as_slice(), a.as_slice(), &a[..2352]].concat();
    b[256 * 2352 - 1] ^= 1;
    fs::write(source.join("a.bin"), &a)?;
    fs::write(source.join("b.bin"), &b)?;
    fs::write(source.join("disc.cue"), cue)?;
    let dat = root.join("test.dat");
    fs::write(
        &dat,
        format!(
            r#"<datafile><game name="disc">{}{}{}</game></datafile>"#,
            rom("a.bin", &a),
            rom("b.bin", &b),
            rom("disc.cue", cue)
        ),
    )?;
    let mut opts = Options {
        dat: Some(dat.clone()),
        ..Default::default()
    };
    for (preset, refs) in [("fast", 1), ("balanced", 22), ("maximum", 1)] {
        let auto = root.join(format!("{preset}.cdla"));
        let original = root.join(format!("{preset}-unshared.cdla"));
        let result = Command::new(env!("CARGO_BIN_EXE_cda"))
            .arg("archive")
            .arg(&source)
            .arg(&auto)
            .arg(format!("--{preset}"))
            .arg("--dat")
            .arg(&dat)
            .env_remove("PATH")
            .output()?;
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(fs::read(&auto)?[4], 2);
        assert_eq!(PooledArchive::open(&auto)?.stats().reused, refs);
        opts.flac_reuse = Some(false);
        match preset {
            "balanced" => opts.compress_balanced(&source, &original)?,
            "fast" => opts.compress_fast(&source, &original)?,
            _ => opts.compress_maximum(&source, &original)?,
        };
        opts.flac_reuse = None;
        assert_eq!(fs::read(&original)?[4], 2);
        assert!(auto.metadata()?.len() < original.metadata()?.len());
        let mut reader = PooledArchive::open(&auto)?;
        let mut restored = vec![0; b.len()];
        reader.read_range("b.bin", 0, &mut restored)?;
        assert_eq!(restored, b);
    }
    let set = root.join("profiles.cdlas");
    opts.bundle(
        &[root.join("balanced.cdla"), root.join("maximum.cdla")],
        &set,
    )?;
    for disc in [1, 2] {
        opts.verify_members(&set, Some(disc), Some(&source))?;
    }
    Ok(())
}

#[test]
fn default_embedded_flac_round_trips_mixed_disc_with_literal_tail() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let source = root.join("disc");
    let opts = fixture(root)?;
    let path = root.join("mixed.cdla");
    let report = opts.compress(&source, &path)?;
    assert_eq!(report.indexed.unwrap().audio_blocks, 1);
    let restored = root.join("restored");
    opts.extract(&path, &restored)?;
    opts.verify(&path, Some(&source))?;
    for name in ["disc.bin", "disc.cue", "disc.sbi"] {
        assert_eq!(fs::read(source.join(name))?, fs::read(restored.join(name))?);
    }
    Ok(())
}

#[test]
fn balanced_mixed_matches_manual_flac_and_restores_sidecars() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let source = root.join("disc");
    let mut opts = fixture(root)?;
    let path = root.join("balanced.cdla");
    let stats = opts.compress_balanced(&source, &path)?.indexed.unwrap();
    assert_eq!(stats.audio_blocks, 1);
    let default = root.join("default.cdla");
    let result = Command::new(env!("CARGO_BIN_EXE_cda"))
        .arg("archive")
        .arg(&source)
        .arg(&default)
        .arg("--dat")
        .arg(opts.dat.as_ref().unwrap())
        .output()?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(fs::read(&default)?, fs::read(&path)?);
    let manual = root.join("manual.cdla");
    let maximum = root.join("maximum.cdla");
    opts.compress_maximum(&source, &maximum)?;
    opts.lzma_effort = Some(6);
    opts.page_payloads = Some(2048);
    opts.audio_sectors = Some(256);
    let storage = root.join("storage.cdla");
    opts.compress_manual(&source, &storage)?;
    assert_eq!(fs::read(&maximum)?, fs::read(&storage)?);
    opts.verify(&maximum, Some(&source))?;
    opts.verify(&storage, Some(&source))?;
    opts.lzma_effort = None;
    opts.page_payloads = Some(32);
    opts.audio_sectors = Some(32);
    opts.compress_manual(&source, &manual)?;
    assert_eq!(fs::read(&path)?, fs::read(manual)?);
    let dest = root.join("restored");
    opts.extract(&path, &dest)?;
    for name in ["disc.bin", "disc.cue", "disc.sbi"] {
        assert_eq!(fs::read(source.join(name))?, fs::read(dest.join(name))?);
    }
    Ok(())
}
