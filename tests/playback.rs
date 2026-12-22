use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
use cda::{DiscReader, Options, PooledArchive, SectorSource, TrackMode};
use sha1::{Digest, Sha1};

mod common;

#[test]
fn failed_cue_validation_preserves_playback_and_disc_selection() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("renamed.cdla");
    let bytes = fs::read("tests/fixtures/pair.cdlas")?;
    let (prefix, mut index) = common::split_index(&bytes)?;
    let cue = &mut index[1]["index"]["files"][1];
    assert_eq!(cue["name"], "disc.cue");
    cue["sha256"] = "0".repeat(64).into();
    fs::write(&path, common::with_index(prefix, &index)?)?;
    let mut reader = DiscReader::open(&path)?;
    assert_eq!(reader.disc_count(), 2);
    let mut sector = [0; 2352];
    for number in [0, 2, 2, 3] {
        let error = reader.select_disc(number).unwrap_err();
        if number == 2 {
            assert!(error.to_string().contains("CUE checksum mismatch"));
        }
        assert_eq!(reader.current_disc(), 1);
        reader.read_sector(1, &mut sector)?;
        assert_eq!(sector, [1; 2352]);
    }
    Ok(())
}

#[test]
fn subchannel_requires_complete_matching_sidecar_and_includes_stored_pregap() -> Result<()> {
    let cue = "FILE x.bin BINARY\nTRACK 01 AUDIO\nINDEX 00 00:00:00\nINDEX 01 00:00:01\n";
    for (name, size) in [("x.SUB", 192), ("y.sub", 192), ("x.sub", 191)] {
        let root = tempfile::tempdir()?;
        let sub = (0..size).map(|i| i as u8).collect();
        let path = disc(
            root.path(),
            cue,
            &[("x.bin", sectors(&[1, 2])), (name, sub)],
        )?;
        let mut reader = DiscReader::open(&path)?;
        assert_eq!(reader.disc_count(), 1);
        assert!(reader.select_disc(2).is_err());
        assert!(reader.sbi_size().is_err());
        let mut out = [0; 96];
        if name == "x.SUB" {
            reader.read_subchannel(-1, &mut out)?;
            assert_eq!(out, std::array::from_fn(|i| i as u8));
            reader.read_subchannel(0, &mut out)?;
            assert_eq!(out, std::array::from_fn(|i| (96 + i) as u8));
            assert!(reader.read_subchannel(1, &mut out).is_err());
        } else {
            assert!(reader.read_subchannel(0, &mut out).is_err());
        }
    }
    Ok(())
}

fn disc(root: &Path, cue: &str, bins: &[(&str, Vec<u8>)]) -> Result<PathBuf> {
    let folder = root.join("source");
    fs::create_dir(&folder)?;
    let mut xml = String::from(r#"<datafile><game name="synthetic">"#);
    let mut add = |name: &str, data: &[u8]| -> Result<()> {
        fs::write(folder.join(name), data)?;
        xml.push_str(&format!(
            r#"<rom name="{name}" size="{}" sha1="{:x}"/>"#,
            data.len(),
            Sha1::digest(data)
        ));
        Ok(())
    };
    add("test.cue", cue.as_bytes())?;
    for (name, bytes) in bins {
        add(name, bytes)?;
    }
    let dat = root.join("reference.dat");
    fs::write(&dat, xml + "</game></datafile>")?;
    let archive = root.join("test.cdla");
    Options {
        dat: Some(dat),
        page_payloads: Some(2),
        ..Default::default()
    }
    .compress_manual(&folder, &archive)?;
    Ok(archive)
}

fn sectors(values: &[u8]) -> Vec<u8> {
    values.iter().flat_map(|&v| [v; 2352]).collect()
}

#[test]
fn stored_pregaps_and_split_bins_follow_cue_order() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cue = concat!(
        "FILE \"z data.bin\" BINARY\r\nTRACK 01 MODE2/2352\r\nINDEX 00 00:00:00\r\nINDEX 01 00:00:02\r\n",
        "FILE a.bin BINARY\r\nTRACK 02 AUDIO\r\nFLAGS DCP\r\nINDEX 00 00:00:00\r\n",
        "INDEX 01 00:00:01\r\nINDEX 02 00:00:04\r\n"
    );
    let archive = disc(
        root.path(),
        cue,
        &[
            ("z data.bin", sectors(&[1, 2, 3, 4])),
            ("a.bin", sectors(&[5, 6, 7, 8, 9])),
        ],
    )?;
    let mut reader = DiscReader::open(&archive)?;
    assert_eq!(reader.cue(), cue);
    assert_eq!(reader.position(-2)?.index, Some(0));
    assert_eq!(reader.position(0)?.mode, TrackMode::Mode2);
    assert_eq!(reader.position(2)?.track, 2);
    assert_eq!(reader.position(2)?.index, Some(0));
    assert_eq!(reader.position(6)?.index, Some(2));
    for lba in [6, 0, 1, 2, 3, -2, 4, -1, 5] {
        let mut bytes = [0; 2352];
        reader.read_sector(lba, &mut bytes)?;
        assert_eq!(bytes, [(lba + 3) as u8; 2352]);
    }
    let mut audio = [[0xff; 2352]; 4];
    assert!(reader.read_audio(1, &mut audio).is_err());
    assert_eq!(reader.read_audio(2, &mut audio)?, 1);
    assert_eq!(audio[0], [5; 2352]);
    assert_eq!(reader.read_audio(3, &mut audio)?, 3);
    assert_eq!(audio, [[6; 2352], [7; 2352], [8; 2352], [255; 2352]]);
    for outside in [-3, 7, i64::MIN, i64::MAX] {
        assert!(reader.read_sector(outside, &mut [0; 2352]).is_err());
    }
    Ok(())
}

#[test]
fn playback_cache_counts_only_the_block_lookups_since_the_snapshot() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = disc(
        root.path(),
        "FILE music.bin BINARY\nTRACK 01 AUDIO\nINDEX 01 00:00:00\n",
        &[("music.bin", sectors(&[1, 2, 3, 4, 5, 6]))],
    )?;
    // Two sectors per block. A hit on the first block promotes it so
    // the third block evicts the second when two entries are retained.
    for (capacity, hits) in [(0, 0), (1, 1), (2, 3), (3, 4)] {
        let mut archive = PooledArchive::open(&path)?;
        archive.set_cache_blocks(capacity);
        let mut reader = DiscReader::from_archive(archive)?;
        let before = reader.stats().clone();
        assert!(before.cache_misses > 0);
        // Opening probes count toward the peak, but playback starts with an empty cache.
        let pool = &before.pool;
        assert!(pool.peak_cache_bytes > 0);
        assert_eq!(pool.cache_bytes, 0);
        let mut sector = [0; 2352];
        for lba in [0, 1, 2, 0, 4, 1, 3] {
            reader.read_sector(lba, &mut sector)?;
            assert_eq!(sector, [lba as u8 + 1; 2352]);
        }
        assert!(reader.read_sector(6, &mut sector).is_err());
        assert_eq!(reader.stats().cache_hits - before.cache_hits, hits);
        assert_eq!(reader.stats().cache_misses - before.cache_misses, 7 - hits);
    }
    Ok(())
}

#[test]
fn audio_refills_use_file_block_boundaries_and_stop_at_indexes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cue = concat!(
        "FILE data.bin BINARY\nTRACK 01 MODE2/2352\nINDEX 01 00:00:00\n",
        "FILE music.bin BINARY\nTRACK 02 AUDIO\nINDEX 00 00:00:00\n",
        "INDEX 01 00:00:01\nINDEX 02 00:00:05\n"
    );
    let archive = disc(
        root.path(),
        cue,
        &[
            ("data.bin", sectors(&[1])),
            ("music.bin", sectors(&[2, 3, 4, 5, 6, 7])),
        ],
    )?;
    let mut reader = DiscReader::open(&archive)?;
    let mut audio = [[0xff; 2352]; 4];
    assert!(reader.read_audio_block(0, &mut audio).is_err());
    assert!(reader.read_audio_block(7, &mut audio).is_err());
    assert_eq!(reader.read_audio_block(2, &mut [])?, 0);
    // Two-sector blocks start at odd LBAs. INDEX 01 starts halfway through one.
    for (lba, count) in [(1, 1), (2, 1), (3, 2), (5, 1), (6, 1)] {
        audio.fill([0xff; 2352]);
        assert_eq!(reader.read_audio_block(lba, &mut audio)?, count);
        for (i, sector) in audio.iter().enumerate() {
            let byte = if i < count {
                lba as u8 + 1 + i as u8
            } else {
                0xff
            };
            assert_eq!(*sector, [byte; 2352]);
        }
    }
    assert_eq!(reader.read_audio_block(3, &mut audio[..1])?, 1);
    assert_eq!(reader.read_audio(2, &mut audio)?, 4);
    assert_eq!(audio.as_flattened(), sectors(&[3, 4, 5, 6]));
    Ok(())
}

#[test]
fn single_bin_audio_data_audio_and_declared_gaps_do_not_shift_bytes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let cue = concat!(
        "FILE mixed.bin BINARY\nTRACK 01 AUDIO\nINDEX 01 00:00:00\nPOSTGAP 00:00:02\n",
        "TRACK 02 MODE1/2352\nPREGAP 00:00:03\nINDEX 01 00:00:02\n",
        "TRACK 03 AUDIO\nINDEX 01 00:00:04\n"
    );
    let archive = disc(
        root.path(),
        cue,
        &[("mixed.bin", sectors(&[1, 2, 3, 4, 5, 6]))],
    )?;
    let mut reader = DiscReader::open(&archive)?;
    let mut audio = [[0; 2352]; 4];
    assert_eq!(reader.read_audio(0, &mut audio)?, 2);
    assert_eq!(reader.position(2)?.source, SectorSource::DeclaredPostgap);
    assert_eq!(reader.position(4)?.source, SectorSource::DeclaredPregap);
    for lba in 2..7 {
        let mut output = [99; 2352];
        assert!(reader.read_audio_block(lba, &mut audio).is_err());
        assert!(reader.read_sector(lba, &mut output).is_err());
        assert_eq!(output, [99; 2352]);
    }
    assert_eq!(reader.position(7)?.mode, TrackMode::Mode1);
    let mut bytes = [0; 2352];
    reader.read_sector(7, &mut bytes)?;
    assert_eq!(bytes, [3; 2352]);
    assert_eq!(reader.read_audio(9, &mut audio)?, 2);
    assert_eq!(audio[0], [5; 2352]);
    Ok(())
}

#[test]
fn unsupported_playback_still_restores_the_original_files() -> Result<()> {
    for (layout, len) in [
        ("TRACK 01 MODE1/2048\nINDEX 01 00:00:00", 4096),
        ("TRACK 01 MODE2/2448\nINDEX 01 00:00:00", 4896),
        ("TRACK 01 MODE1/2352\nINDEX 01 00:00:00", 2353),
        ("REM SESSION 02\nTRACK 01 AUDIO\nINDEX 01 00:00:00", 4704),
        ("TRACK 01 AUDIO\nINDEX 01 00:00:01", 4704),
        ("TRACK 02 AUDIO\nINDEX 01 00:00:00", 4704),
        (
            "TRACK 01 AUDIO\nPREGAP 00:02:00\nINDEX 00 00:00:00\nINDEX 01 00:00:01",
            4704,
        ),
    ] {
        let root = tempfile::tempdir()?;
        let cue = format!("FILE x.bin BINARY\n{layout}\n");
        let archive = disc(root.path(), &cue, &[("x.bin", vec![42; len])])?;
        assert!(DiscReader::open(&archive).is_err(), "{layout}");
        let out = root.path().join("restored");
        Options {
            skip_dat_check: true,
            ..Default::default()
        }
        .extract(&archive, &out)?;
        assert_eq!(fs::read(out.join("x.bin"))?, vec![42; len]);
        assert_eq!(fs::read(out.join("test.cue"))?, cue.as_bytes());
    }
    Ok(())
}
