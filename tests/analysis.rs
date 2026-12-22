use std::fs;
use std::process::Command;

use anyhow::Result;
use cda::{analyze, compress, extract};
use tempfile::tempdir;

#[test]
fn analysis_can_stop_during_a_scan_and_retry() -> Result<()> {
    let dir = tempdir()?;
    let folder = dir.path();
    let cue = "FILE disc.bin BINARY\nTRACK 01 AUDIO\nINDEX 01 00:00:00\n";
    let track = vec![0x55; 2352 * 1025];
    fs::write(folder.join("disc.cue"), cue)?;
    fs::write(folder.join("disc.bin"), &track)?;
    let mut polls = 0;
    let error = cda::analyze_cancellable(folder, false, || {
        polls += 1;
        // Start, layout and two inventory entries precede the sector scan.
        anyhow::ensure!(polls < 6, "Analysis cancelled.");
        Ok(())
    })
    .unwrap_err();
    assert!(error.to_string().contains("Analyzing"));
    assert_eq!(error.root_cause().to_string(), "Analysis cancelled.");
    assert_eq!(fs::read(folder.join("disc.bin"))?, track);
    assert_eq!(fs::read_to_string(folder.join("disc.cue"))?, cue);
    assert_eq!(fs::read_dir(folder)?.count(), 2);
    let report = cda::analyze_cancellable(folder, false, || Ok(()))?;
    assert!(report.contains("Audio: 1025"));
    assert_eq!(report, analyze(folder)?);
    Ok(())
}

#[test]
fn session_audio_header_is_advisory_and_starts_at_index_one() -> Result<()> {
    let dir = tempdir()?;
    let folder = dir.path();
    let cue = concat!(
        "REM SESSION 01\nFILE a.bin BINARY\nTRACK 01 AUDIO\nINDEX 01 00:00:00\n",
        "REM SESSION 02\nFILE b.bin BINARY\nTRACK 02 AUDIO\n",
        "INDEX 00 00:00:00\nINDEX 01 00:00:01\n"
    );
    fs::write(folder.join("disc.cue"), cue)?;
    let mut frame = [0u8; 2352];
    frame[2..66].copy_from_slice(&b"ATRI".repeat(16));
    frame[66..98].copy_from_slice(b"ATARI APPROVED DATA HEADER ATRI ");
    // A matching pregap must not be interpreted as a second header.
    fs::write(folder.join("a.bin"), [0; 2352])?;
    let mut stored = frame.to_vec();
    stored.extend(frame);
    for expected in ["normal byte order", "byte-swapped pairs"] {
        fs::write(folder.join("b.bin"), &stored)?;
        let report = analyze(folder)?;
        assert!(report.contains("AUDIO is a CUE label"));
        assert!(report.contains("Audio: 3"));
        assert_eq!(report.matches("Possible Jaguar CD").count(), 1);
        assert!(report.contains(expected));
        for pair in stored[2352..].as_chunks_mut::<2>().0 {
            pair.swap(0, 1);
        }
    }
    stored[2352 + 2] ^= 1;
    fs::write(folder.join("b.bin"), &stored)?;
    assert!(!analyze(folder)?.contains("Possible Jaguar CD"));
    assert_eq!(fs::read(folder.join("b.bin"))?, stored);
    assert_eq!(fs::read_to_string(folder.join("disc.cue"))?, cue);
    Ok(())
}

#[test]
fn audio_trial_skips_partial_sectors_and_checks_long_runs() -> Result<()> {
    let dir = tempdir()?;
    let folder = dir.path();
    fs::write(folder.join("audio.bin"), [0u8; 2351])?;
    fs::write(
        folder.join("disc.cue"),
        "FILE audio.bin BINARY\nTRACK 01 AUDIO\nINDEX 01 00:00:00\n",
    )?;
    let report = cda::analyze_with_trial(folder)?;
    assert!(report.contains("Audio trial skipped"));
    // Span two bounded FLAC streams and leave one literal byte.
    fs::write(folder.join("audio.bin"), vec![0x55; 2049 * 2352 + 1])?;
    let report = cda::analyze_with_trial(folder)?;
    assert!(report.contains("2049 audio sectors, SHA-256 checked"));
    Ok(())
}

#[test]
fn flac_trial_restores_shared_bin_gaps_tail_and_sidecars() -> Result<()> {
    let dir = tempdir()?;
    let folder = dir.path();
    let cue = concat!(
        "FILE disc.bin BINARY\r\nTRACK 01 MODE2/2352\r\nINDEX 01 00:00:00\r\n",
        "TRACK 02 AUDIO\r\nFLAGS DCP\r\nINDEX 00 00:00:01\r\nINDEX 01 00:00:02\r\n",
        "TRACK 03 MODE1/2352\r\nINDEX 01 00:00:04\r\n",
        "TRACK 04 AUDIO\r\nINDEX 01 00:00:05\r\n",
    );
    let mut original = [
        sector(2, 0x24),
        [17; 2352],
        sector(1, 0),
        [0; 2352],
        [42; 2352],
        [255; 2352],
    ]
    .concat();
    original.extend(b"odd");
    fs::write(folder.join("disc.bin"), &original)?;
    fs::write(folder.join("disc.cue"), cue)?;
    fs::write(folder.join("disc.sbi"), b"SBI\0\xff")?;
    let result = Command::new(env!("CARGO_BIN_EXE_cda"))
        .arg("analyze")
        .arg(folder)
        .arg("--trial")
        .output()?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let report = String::from_utf8(result.stdout)?;
    assert!(report.contains("4 audio sectors, SHA-256 checked"));
    assert!(report.contains("Stored pregap sectors: 1 (1 nonzero)"));
    assert_eq!(fs::read_dir(folder)?.count(), 3);
    assert_eq!(fs::read(folder.join("disc.bin"))?, original);
    assert_eq!(fs::read(folder.join("disc.cue"))?, cue.as_bytes());
    assert_eq!(fs::read(folder.join("disc.sbi"))?, b"SBI\0\xff");
    Ok(())
}

fn sector(mode: u8, submode: u8) -> [u8; 2352] {
    let mut data = [0; 2352];
    data[1..11].fill(0xff);
    data[15] = mode;
    data[18] = submode;
    data[22] = submode;
    data
}

#[test]
fn shared_bin_keeps_stored_pregap_and_extra_indexes() -> Result<()> {
    let dir = tempdir()?;
    let source = dir.path().join("Original");
    fs::create_dir(&source)?;
    let cue = concat!(
        "\u{feff}CATALOG 1234567890128\r\n",
        "file \"Shared Audio.bin\" binary\r\n",
        "  TRACK 01 MODE2/2352\r\n    INDEX 01 00:00:00\r\n",
        "  track 02 audio\r\n    FLAGS DCP\r\n",
        "    ISRC USABC2600001\r\n",
        "    INDEX 00 00:00:02\r\n    INDEX 01 00:00:04\r\n",
        "    INDEX 02 00:00:05\r\n",
    );
    let data = [
        sector(2, 0x08),
        sector(2, 0x24),
        [0; 2352],
        [17; 2352],
        sector(1, 0),
        [88; 2352],
    ]
    .concat();
    fs::write(source.join("Disc.CUE"), cue)?;
    fs::write(source.join("Shared Audio.bin"), &data)?;
    fs::write(source.join("Disc.SBI"), b"SBI\0\xff")?;

    let output = Command::new(env!("CARGO_BIN_EXE_cda"))
        .arg("analyze")
        .arg(&source)
        .output()?;
    assert!(output.status.success(), "{:?}", output.stderr);
    let report = String::from_utf8(output.stdout)?;
    for expected in [
        "Tracks: 2 (1 Audio)",
        "CATALOG 1234567890128",
        "FLAGS DCP",
        "ISRC USABC2600001",
        "INDEX 02 @5",
        "SBI File: Present",
        "Raw sectors (2352 bytes each): 6",
        "Audio: 4",
        "Mode 1: 0",
        "Mode 2 Form 1: 1",
        "Mode 2 Form 2: 1",
        "Stored pregap sectors: 2 (1 nonzero)",
        "Unknown: 0",
    ] {
        assert!(
            report.contains(expected),
            "{expected} missing from {report}"
        );
    }
    assert!(!report.contains("Verified"));
    assert_eq!(fs::read_dir(&source)?.count(), 3);
    assert_eq!(fs::read(source.join("Shared Audio.bin"))?, data);
    assert_eq!(fs::read(source.join("Disc.CUE"))?, cue.as_bytes());

    let archive = dir.path().join("copy.tar.zst");
    let restored = dir.path().join("Restored");
    compress(&source, &archive)?;
    extract(&archive, &restored)?;
    assert_eq!(fs::read(restored.join("Disc.CUE"))?, cue.as_bytes());
    assert_eq!(analyze(&restored)?, report);
    Ok(())
}

#[test]
fn split_bins_reset_offsets_and_declared_gaps_add_no_bytes() -> Result<()> {
    let dir = tempdir()?;
    let folder = dir.path();
    fs::write(
        folder.join("Disc.cue"),
        concat!(
            "FILE a.bin BINARY\nTRACK 01 MODE1/2352\nINDEX 01 00:00:00\n",
            "FILE b.bin BINARY\nTRACK 02 AUDIO\nPREGAP 00:02:00\n",
            "INDEX 01 00:00:00\nPOSTGAP 00:00:02\n",
        ),
    )?;
    fs::write(folder.join("a.bin"), sector(1, 0))?;
    fs::write(folder.join("b.bin"), [0; 2352])?;
    let report = analyze(folder)?;
    assert!(report.contains("Mode 1: 1"));
    assert!(report.contains("PREGAP 150 declared"));
    assert!(report.contains("POSTGAP 2 declared"));
    assert!(report.contains("Audio: 1"));
    assert!(report.contains("stored pregap: 0"));
    assert!(report.contains("Raw sectors (2352 bytes each): 2"));
    Ok(())
}

#[test]
fn ambiguous_data_and_trailing_bytes_stay_unclassified() -> Result<()> {
    let dir = tempdir()?;
    let folder = dir.path();
    fs::write(
        folder.join("disc.cue"),
        "FILE a.bin BINARY\nTRACK 01 MODE2/2352\nINDEX 01 00:00:01\n",
    )?;
    let mut mismatch = sector(2, 0x20);
    mismatch[20] ^= 1;
    let mut bad_address = sector(2, 0x08);
    bad_address[14] = 0x75;
    let mut bytes = [
        sector(2, 8),
        mismatch,
        bad_address,
        sector(1, 0),
        [3; 2352],
        sector(2, 0x28),
    ]
    .concat();
    bytes.extend([1, 2, 3]);
    fs::write(folder.join("a.bin"), &bytes)?;
    let report = analyze(folder)?;
    assert!(report.contains("Unknown: 5"));
    assert!(report.contains("Mode 2 Form 2: 1"));
    assert!(report.contains("Bytes in incomplete sector: 3"));
    assert_eq!(fs::read(folder.join("a.bin"))?, bytes);
    Ok(())
}

#[test]
fn split_audio_with_partial_final_sector_and_multiple_sheets() -> Result<()> {
    let dir = tempdir()?;
    let folder = dir.path();
    let cue = concat!(
        "FILE first.bin BINARY\nTRACK 01 AUDIO\nINDEX 01 00:00:00\n",
        "FILE second.bin BINARY\nTRACK 02 AUDIO\nINDEX 00 00:00:00\n",
        "INDEX 01 00:00:01\n",
    );
    fs::write(folder.join("disc.cue"), cue)?;
    fs::write(folder.join("first.bin"), [0; 2352])?;
    fs::write(folder.join("second.bin"), [1; 2353])?;
    let report = analyze(folder)?;
    assert!(report.contains("Audio: 2"));
    assert!(report.contains("Stored pregap sectors: 1 (1 nonzero)"));
    assert!(report.contains("Bytes in incomplete sector: 1"));
    fs::write(folder.join("alternative.cue"), cue)?;
    assert!(analyze(folder).is_err());
    Ok(())
}

#[test]
fn no_guessing_from_names_or_unsupported_track_sizes() -> Result<()> {
    let dir = tempdir()?;
    let folder = dir.path();
    fs::write(folder.join("disc.bin"), sector(1, 0))?;
    let report = analyze(folder)?;
    assert!(report.contains("File inventory only"));
    assert!(!report.contains("Mode 1:"));
    fs::write(
        folder.join("disc.cue"),
        "FILE disc.bin BINARY\nTRACK 01 MODE1/2048\nINDEX 01 00:00:00\n",
    )?;
    let report = analyze(folder)?;
    assert!(report.contains("Skipped"));
    assert!(report.contains("Raw sectors (2352 bytes each): 0"));
    Ok(())
}

#[test]
fn trial_keeps_mismatched_subheaders_and_zero_checksums_literal() -> Result<()> {
    let dir = tempdir()?;
    let folder = dir.path();
    fs::write(
        folder.join("disc.cue"),
        "FILE disc.bin BINARY\nTRACK 01 MODE2/2352\nINDEX 01 00:00:00\n",
    )?;
    let mut inconsistent = sector(2, 0x24);
    inconsistent[20..24].copy_from_slice(&[1, 2, 0x08, 4]);
    let original = [inconsistent, sector(2, 0x24)].concat();
    fs::write(folder.join("disc.bin"), &original)?;
    let output = Command::new(env!("CARGO_BIN_EXE_cda"))
        .args(["analyze", "--trial"])
        .arg(folder)
        .output()?;
    assert!(output.status.success(), "{:?}", output.stderr);
    let report = String::from_utf8(output.stdout)?;
    assert!(report.contains(
        "Sector 0 — Mode or XA subheader mismatch. Original sector preserved unchanged."
    ));
    assert!(report.contains("Zero Form 2 EDC (kept): 1"));
    assert!(report.contains("Bytes saved: 0 (0.00%)"));
    assert_eq!(fs::read(folder.join("disc.bin"))?, original);
    Ok(())
}

#[test]
fn invalid_layouts_fail_without_tightening_archive_rules() -> Result<()> {
    let dir = tempdir()?;
    let folder = dir.path().join("disc");
    fs::create_dir(&folder)?;
    fs::write(folder.join("a.bin"), [0; 2352])?;
    let cue = folder.join("disc.cue");
    for layout in [
        "INDEX 01 00:00:75",
        "INDEX 01 00:60:00",
        "INDEX 01 00:00:02",
        "INDEX 01 00:00:00\nINDEX 00 00:00:00",
        "INDEX 01 00:00:00\nTRACK 02 AUDIO\nINDEX 01 00:00:00",
        "INDEX 00 00:00:00",
    ] {
        fs::write(
            &cue,
            format!("FILE a.bin BINARY\nTRACK 01 AUDIO\n{layout}\n"),
        )?;
        assert!(analyze(&folder).is_err(), "{layout}");
    }
    compress(&folder, &dir.path().join("unchanged.tar.zst"))?;
    fs::write(&cue, "FILE missing.bin BINARY\n")?;
    assert!(analyze(&folder).is_err());
    Ok(())
}
