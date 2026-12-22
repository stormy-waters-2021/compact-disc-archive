use std::fs;
use std::process::Command;

use anyhow::Result;
use cda::sector_trial;

#[test]
fn references_reset_at_window_audio_and_file_boundaries() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let folder = dir.path();
    // A repeated literal across a block boundary. The following audio
    // frame and incomplete file tail must never enter the data dictionary.
    let mut bytes = vec![0x42; 131 * 2352 + 1];
    bytes[129 * 2352..130 * 2352].fill(7);
    fs::write(folder.join("first.bin"), &bytes)?;
    fs::write(folder.join("second.bin"), [0x42; 2352])?;
    fs::write(
        folder.join("test.cue"),
        concat!(
            "FILE first.bin BINARY\nTRACK 01 MODE1/2352\nINDEX 01 00:00:00\n",
            "TRACK 02 AUDIO\nINDEX 01 00:01:54\n",
            "TRACK 03 MODE2/2352\nINDEX 01 00:01:55\n",
            "FILE second.bin BINARY\nTRACK 04 MODE1/2352\nINDEX 01 00:00:00\n"
        ),
    )?;
    let small = sector_trial(folder, 128, None)?;
    assert!(
        small.contains("Non-audio sectors: 131, reused payloads: 127"),
        "{small}"
    );
    let big = sector_trial(folder, 65536, None)?;
    assert!(big.contains("reused payloads: 128"), "{big}");
    for invalid in [0, 1, 129, 65664] {
        assert!(sector_trial(folder, invalid, None).is_err());
    }
    assert!(sector_trial(folder, 128, Some(&folder.join("missing-7z"))).is_err());
    assert_eq!(fs::read(folder.join("first.bin"))?, bytes);
    assert_eq!(fs::read_dir(folder)?.count(), 3);
    Ok(())
}

#[test]
fn cli_declines_audio_only_input_without_writing_an_archive() -> Result<()> {
    let dir = tempfile::tempdir()?;
    fs::write(dir.path().join("disc.bin"), [1; 2352])?;
    fs::write(
        dir.path().join("disc.cue"),
        "FILE disc.bin BINARY\nTRACK 01 AUDIO\nINDEX 01 00:00:00\n",
    )?;
    let result = Command::new(env!("CARGO_BIN_EXE_cda"))
        .arg("sector-trial")
        .arg(dir.path())
        .output()?;
    assert!(!result.status.success());
    assert!(String::from_utf8(result.stderr)?.contains("No complete planned non-audio sectors"));
    assert_eq!(fs::read_dir(dir.path())?.count(), 2);
    Ok(())
}
