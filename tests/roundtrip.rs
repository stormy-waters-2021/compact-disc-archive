use std::fs;

use anyhow::Result;
use cda::{compress, extract, verify};
use tempfile::tempdir;

#[test]
fn mixed_mode_disc_restores_every_byte() -> Result<()> {
    let root = tempdir()?;
    let original = root.path().join("Original");
    let archive = root.path().join("Example.tar.zst");
    let restored = root.path().join("Restored");
    fs::create_dir(&original)?;

    let cue = concat!(
        "\u{feff}REM Keep spacing and CRLF\r\n",
        "FILE \"Track 01.bin\" BINARY\r\n",
        "  TRACK 01 MODE2/2352\r\n    INDEX 01 00:00:00\r\n",
        "file Audio.bin BINARY\r\n",
        "  TRACK 02 AUDIO\r\n    INDEX 01 00:00:00\r\n",
    );
    let data: Vec<u8> = (0..=255).cycle().take(2352 * 43).collect();
    fs::write(original.join("Track 01.bin"), data)?;
    fs::write(original.join("Audio.bin"), vec![0x8a; 2352 * 12])?;
    fs::write(original.join("Disc.cue"), cue)?;
    fs::write(original.join("Disc.sbi"), b"SBI\0\xff")?;
    fs::write(original.join("notes.txt"), "")?;

    assert_eq!(compress(&original, &archive)?, 5);
    assert_eq!(verify(&archive, Some(&original))?, 5);
    assert_eq!(extract(&archive, &restored)?, 5);
    for file in fs::read_dir(&original)? {
        let file = file?;
        assert_eq!(
            fs::read(file.path())?,
            fs::read(restored.join(file.file_name()))?
        );
    }
    Ok(())
}

#[test]
fn tar_extraction_can_stop_during_decompression_and_readback() -> Result<()> {
    use cda::{ArchiveStage, Options};

    let root = tempdir()?;
    let source = root.path().join("source");
    let archive = root.path().join("disc.tar.zst");
    let destination = root.path().join("restored");
    fs::create_dir(&source)?;
    // One progress checkpoint per pass, with a short final chunk.
    let data = vec![0x41; 1024 * 1024 + 1];
    fs::write(source.join("disc.bin"), &data)?;
    compress(&source, &archive)?;

    for stop in [ArchiveStage::Decoding, ArchiveStage::Hashing] {
        let result = Options::default().extract_members_cancellable(
            &archive,
            None,
            &destination,
            |stage, _, total| {
                assert_eq!(total, 0);
                anyhow::ensure!(stage != stop, "cancelled during {stop:?}");
                Ok(())
            },
            |_| panic!("unexpected replacement"),
        );
        let error = result.err().expect("extraction missed the checkpoint");
        assert_eq!(error.to_string(), format!("cancelled during {stop:?}"));
        assert!(!destination.exists());
        assert_eq!(fs::read_dir(root.path())?.count(), 2);
    }
    extract(&archive, &destination)?;
    assert_eq!(fs::read(destination.join("disc.bin"))?, data);
    Ok(())
}

#[test]
fn bin_with_long_unicode_name_round_trips() -> Result<()> {
    let root = tempdir()?;
    let source = root.path().join("source");
    fs::create_dir(&source)?;
    let name = format!("日本語 {}.bin", "1234567890".repeat(11));
    fs::write(source.join(&name), [0x55; 2048])?;
    let archive = root.path().join("disc.tar.zst");
    let restored = root.path().join("restored");
    compress(&source, &archive)?;
    extract(&archive, &restored)?;
    assert_eq!(fs::read(restored.join(name))?, [0x55; 2048]);
    Ok(())
}

#[test]
fn missing_cue_track_prevents_publication() -> Result<()> {
    let root = tempdir()?;
    let source = root.path().join("source");
    fs::create_dir(&source)?;
    fs::write(source.join("disc.cue"), "FILE \"missing.bin\" BINARY\n")?;
    let archive = root.path().join("disc.tar.zst");
    let error = compress(&source, &archive).unwrap_err();
    assert!(error.to_string().contains("missing.bin"));
    assert!(!archive.exists());
    Ok(())
}

#[test]
fn existing_outputs_and_source_folder_are_protected() -> Result<()> {
    let root = tempdir()?;
    let source = root.path().join("source");
    fs::create_dir(&source)?;
    fs::write(source.join("disc.bin"), "original")?;
    let archive = root.path().join("disc.tar.zst");
    assert!(compress(&source, &source.join("new.tar.zst")).is_err());
    compress(&source, &archive)?;
    let original = fs::read(&archive)?;
    assert_eq!(
        compress(&source, &archive).unwrap_err().to_string(),
        format!(
            "Output already exists at {}. Choose a different name.",
            archive.display()
        )
    );
    assert!(
        extract(&archive, &source)
            .unwrap_err()
            .to_string()
            .contains("disc.bin")
    );
    assert_eq!(fs::read(&archive)?, original);
    assert_eq!(fs::read(source.join("disc.bin"))?, b"original");
    Ok(())
}

#[test]
fn independent_comparison_detects_different_originals() -> Result<()> {
    let root = tempdir()?;
    let source = root.path().join("source");
    fs::create_dir(&source)?;
    let archive = root.path().join("disc.tar.zst");
    fs::write(source.join("disc.bin"), "original")?;
    compress(&source, &archive)?;
    fs::write(source.join("disc.bin"), "modified")?;
    assert!(verify(&archive, Some(&source)).is_err());
    verify(&archive, None)?;
    Ok(())
}

#[test]
fn truncated_frame_and_changed_payload_leave_no_restored_files() -> Result<()> {
    let root = tempdir()?;
    let source = root.path().join("source");
    let archive = root.path().join("disc.tar.zst");
    let restored = root.path().join("restored");
    fs::create_dir(&source)?;
    fs::write(source.join("disc.bin"), "original bytes")?;
    compress(&source, &archive)?;
    let original = fs::read(&archive)?;
    let mut tar = zstd::decode_all(&original[..])?;
    tar[512] ^= 1; // Change the first payload byte while keeping the tar header intact.
    let changed = zstd::encode_all(&tar[..], 1)?;
    for damaged in [&original[..original.len() - 1], &changed[..]] {
        fs::write(&archive, damaged)?;
        assert!(verify(&archive, None).is_err());
        assert!(extract(&archive, &restored).is_err());
        assert!(!restored.exists());
    }
    Ok(())
}
