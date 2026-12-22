//! A fixed Windows CDLA sample exercises the same encoded bytes on every OS.
use anyhow::Result;
use cda::{DiscReader, Options, PooledArchive};
use std::fs;

const SECTOR: usize = 2352;
const CUE: &str = "FILE music.bin BINARY\nTRACK 01 AUDIO\nINDEX 01 00:00:00\n";

// Each channel wraps at a different sample. Check the original little-endian
// bytes independent of the codec, native byte order and archive metadata.
fn stereo_ramps() -> Vec<u8> {
    let mut pcm = Vec::with_capacity(65 * SECTOR);
    for i in 0..65 * 588 {
        let left = (3 * i - 32768) as i16;
        let right = (32767 - 5 * i) as i16;
        pcm.extend_from_slice(&left.to_le_bytes());
        pcm.extend_from_slice(&right.to_le_bytes());
    }
    pcm
}

#[test]
fn flac_1_5_0_stereo_playback() -> Result<()> {
    let encoded = include_bytes!("fixtures/flac.cdla").as_slice();
    let dir = tempfile::tempdir()?;
    let archive = dir.path().join("audio.cdla");
    fs::write(&archive, encoded)?;
    let expected = stereo_ramps();
    let options = Options {
        skip_dat_check: true,
        ..Default::default()
    };
    let out = dir.path().join("restored");
    options.extract(&archive, &out)?;
    assert_eq!(fs::read_to_string(out.join("test.cue"))?, CUE);
    assert!(fs::read(out.join("music.bin"))? == expected);

    let mut pool = PooledArchive::open(&archive)?;
    pool.set_cache_blocks(1);
    let mut reader = DiscReader::from_archive(pool)?;
    // Start at the short tail, then force evictions while seeking backward.
    for lba in [64, 0, 63, 64, 31] {
        let mut sector = [0; SECTOR];
        reader.read_sector(lba, &mut sector)?;
        let start = lba as usize * SECTOR;
        assert_eq!(sector, expected[start..start + SECTOR]);
    }
    let mut audio = [[0xff; SECTOR]; 4];
    assert_eq!(reader.read_audio_block(62, &mut audio)?, 2);
    assert_eq!(
        audio[..2].as_flattened(),
        &expected[62 * SECTOR..64 * SECTOR]
    );
    assert_eq!(audio[2..], [[0xff; SECTOR]; 2]);
    assert_eq!(reader.read_audio(62, &mut audio)?, 3);
    assert_eq!(audio[..3].as_flattened(), &expected[62 * SECTOR..]);
    assert_eq!(audio[3], [0xff; SECTOR]);
    assert!(reader.read_audio(65, &mut audio).is_err());

    // Corrupt only the first stored payload. The independent tail must
    // remain readable, even after a failed seek to the damaged block.
    let broken = dir.path().join("broken.cdla");
    let mut bytes = encoded.to_vec();
    bytes[64] ^= 1;
    fs::write(&broken, bytes)?;
    let mut damaged = DiscReader::open(&broken)?;
    assert!(damaged.read_sector(0, &mut audio[0]).is_err());
    damaged.read_sector(64, &mut audio[0])?;
    assert_eq!(audio[0], expected[64 * SECTOR..]);
    let failed = dir.path().join("failed");
    assert!(options.extract(&broken, &failed).is_err());
    assert!(!failed.exists());
    Ok(())
}

#[test]
fn flac_levels_check_audio_and_reject_damage() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let archive = dir.path().join("trial.cdla");
    let encoded = include_bytes!("fixtures/flac.cdla").as_slice();
    fs::write(&archive, encoded)?;
    let report = cda::flac_trial(&archive)?;
    assert!(report.starts_with("2 audio blocks checked"));
    assert!(report.contains("FLAC -5:"));
    assert!(report.contains("FLAC -8:"));
    assert_eq!(report.matches("per-block decode p95").count(), 2);
    assert_eq!(report.matches("p99").count(), 2);
    let summary = report.lines().last().unwrap();
    assert!(summary.starts_with("Smaller per block:"));
    assert_eq!(fs::read(&archive)?, encoded);
    let mut damaged = encoded.to_vec();
    damaged[64] ^= 1;
    fs::write(&archive, &damaged)?;
    assert!(cda::flac_trial(&archive).is_err());
    assert_eq!(fs::read(&archive)?, damaged);
    Ok(())
}
