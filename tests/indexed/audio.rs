use std::fs;

use anyhow::Result;
use cda::{IndexedArchive, Options, PooledArchive};
use tempfile::tempdir;

use super::{BLOCK, fixture, rom};

#[test]
fn automatic_audio_sharing_respects_both_parity_limits() -> Result<()> {
    const PIECE: usize = 256 * 1024;
    let dir = tempdir()?;
    let source = dir.path().join("disc");
    fs::create_dir(&source)?;
    let cue = b"FILE disc.bin BINARY\nTRACK 01 AUDIO\nINDEX 01 00:00:00\n";
    // The outer runs share one stored block. Incompressible middle audio
    // pushes the archive into a third parity piece in the same stripe.
    let run_bytes = 256 * 2352;
    let mut audio = vec![17; 3 * run_bytes];
    let mut seed = 17_u32;
    for byte in &mut audio[run_bytes..2 * run_bytes] {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        *byte = seed as u8;
    }
    fs::write(source.join("disc.bin"), &audio)?;
    fs::write(source.join("disc.cue"), cue)?;
    let dat = dir.path().join("disc.dat");
    fs::write(
        &dat,
        format!(
            r#"<datafile><game name="disc">{}{}</game></datafile>"#,
            rom("disc.bin", &audio),
            rom("disc.cue", cue)
        ),
    )?;
    let opts = Options {
        dat: Some(dat),
        ..Default::default()
    };
    for sectors_per_block in [32, 256] {
        let root = tempdir()?;
        let archive = root.path().join("good.cdla");
        let report = if sectors_per_block == 32 {
            opts.compress_balanced(&source, &archive)?
        } else {
            opts.compress_maximum(&source, &archive)?
        };
        assert_eq!(report.indexed.unwrap().reused, 512 / sectors_per_block - 1);
        let original = fs::read(&archive)?;
        assert_eq!(original[4], 2);
        assert_eq!(original.len().div_ceil(PIECE), 3);
        let damaged = root.path().join("damaged.cdla");
        let mut broken = original.clone();
        broken[8] ^= 1;
        fs::write(&damaged, &broken)?;
        let mut reader = PooledArchive::open(&damaged)?;
        let mut sector = [0; 2352];
        for start in (0..768).step_by(sectors_per_block) {
            let read = reader.read_sector("disc.bin", start as u64, &mut sector);
            if (256..512).contains(&start) {
                read?;
                assert_eq!(sector, audio[start * 2352..(start + 1) * 2352]);
            } else {
                assert!(read.is_err(), "shared block at {start} escaped detection");
            }
        }
        drop(reader);
        for limit in [1, 2] {
            let parity = root.path().join(format!("{limit}.cdlap"));
            let fixed = root.path().join(format!("fixed-{limit}.cdla"));
            if limit == 1 {
                opts.protect(&archive, &parity)?;
            } else {
                opts.protect_double(&archive, &parity)?;
            }
            let mut damage = broken.clone();
            if limit == 2 {
                damage[PIECE] ^= 1;
            }
            fs::write(&damaged, &damage)?;
            assert_eq!(opts.recover(&damaged, &parity, &fixed)?, limit);
            assert_eq!(fs::read(&fixed)?, original);
            opts.verify(&fixed, Some(&source))?;
            assert_eq!(fs::read(&damaged)?, damage);

            damage[limit * PIECE] ^= 1;
            fs::write(&damaged, &damage)?;
            let rejected = root.path().join("rejected.cdla");
            assert!(opts.recover(&damaged, &parity, &rejected).is_err());
            assert!(!rejected.try_exists()?);
            assert_eq!(fs::read(&damaged)?, damage);
        }
    }
    Ok(())
}

#[test]
fn sharing_and_alignment_only_accept_flac_cdla() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let mut opts = fixture(root)?;
    let source = root.join("disc");
    for (size, name) in [(None, "no-audio.cdla"), (Some(32), "wrong.tar.zst")] {
        opts.audio_sectors = size;
        let dest = root.join(name);
        for aligned in [false, true] {
            opts.flac_reuse = (!aligned).then_some(true);
            opts.track_aligned = aligned;
            let result = opts.compress_manual(&source, &dest);
            assert!(result.err().unwrap().to_string().contains("FLAC"));
            assert!(!dest.exists());
        }
    }
    Ok(())
}

#[test]
fn flac_alignment_restarts_at_each_audio_index_one_in_one_bin() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let source = root.join("disc");
    fs::create_dir(&source)?;
    let cue = concat!(
        "FILE disc.bin BINARY\nTRACK 01 AUDIO\nINDEX 01 00:00:00\n",
        "TRACK 02 AUDIO\nINDEX 00 00:00:04\nINDEX 01 00:00:05\nINDEX 02 00:00:07\n",
        "TRACK 03 AUDIO\nINDEX 01 00:00:10\n"
    )
    .as_bytes();
    let data = (0..14).flat_map(|i| [i; 2352]).collect::<Vec<u8>>();
    fs::write(source.join("disc.bin"), &data)?;
    fs::write(source.join("disc.cue"), cue)?;
    let dat = root.join("disc.dat");
    fs::write(
        &dat,
        format!(
            r#"<datafile><game name="disc">{}{}</game></datafile>"#,
            rom("disc.bin", &data),
            rom("disc.cue", cue)
        ),
    )?;
    let mut opts = Options {
        audio_sectors: Some(4),
        dat: Some(dat),
        ..Default::default()
    };
    for (name, aligned, shared, blocks) in [
        ("ordinary", false, false, 4),
        ("aligned", true, false, 5),
        ("shared", true, true, 5),
    ] {
        opts.track_aligned = aligned;
        opts.flac_reuse = Some(shared);
        let archive = root.join(format!("{name}.cdla"));
        let stats = opts.compress_manual(&source, &archive)?.indexed.unwrap();
        assert_eq!(stats.audio_blocks, blocks);
        let mut disc = cda::DiscReader::open(&archive)?;
        let mut buffer = [[0; 2352]; 4];
        assert_eq!(
            disc.read_audio_block(10, &mut buffer)?,
            if aligned { 4 } else { 2 }
        );
        let restored = root.join(name);
        opts.extract(&archive, &restored)?;
        assert_eq!(fs::read(restored.join("disc.bin"))?, data);
        assert_eq!(fs::read(restored.join("disc.cue"))?, cue);
    }
    Ok(())
}

#[test]
fn shared_flac_reuses_a_block_across_a_full_encoder_batch() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let source = root.join("source");
    fs::create_dir(&source)?;
    let cue = b"FILE track.bin BINARY\nTRACK 01 AUDIO\nINDEX 01 00:00:00\n";
    // 128 distinct files in one invocation, then a repeat and a partial block.
    let mut raw = (0..128u8).flat_map(|i| [i; 2 * 2352]).collect::<Vec<_>>();
    raw.extend_from_within(..2 * 2352);
    raw.extend([42; 2352]);
    fs::write(source.join("track.cue"), cue)?;
    fs::write(source.join("track.bin"), &raw)?;
    let dat = root.join("test.dat");
    fs::write(
        &dat,
        format!(
            r#"<datafile><game name="disc">{}{}</game></datafile>"#,
            rom("track.cue", cue),
            rom("track.bin", &raw)
        ),
    )?;
    let options = Options {
        audio_sectors: Some(2),
        flac_reuse: Some(true),
        dat: Some(dat),
        ..Default::default()
    };
    let archive = root.join("batch.cdla");
    let stats = options.compress_manual(&source, &archive)?.indexed.unwrap();
    assert_eq!((stats.audio_blocks, stats.reused), (130, 1));
    let restored = root.join("restored");
    options.extract(&archive, &restored)?;
    assert_eq!(fs::read(restored.join("track.bin"))?, raw);
    assert_eq!(fs::read(restored.join("track.cue"))?, cue);
    Ok(())
}

#[test]
fn shared_flac_across_tracks_seeks_and_recovers_exactly() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let source = root.join("disc");
    fs::create_dir(&source)?;
    let cue = b"FILE a.bin BINARY\r\nTRACK 01 AUDIO\r\nINDEX 01 00:00:00\r\nFILE b.bin BINARY\r\nTRACK 02 AUDIO\r\nINDEX 00 00:00:00\r\nINDEX 01 00:00:01\r\n";
    let a = [17u8; 2352];
    let mut distinct = a;
    distinct[2351] ^= 1;
    let b = [a, distinct, a].concat();
    fs::write(source.join("a.bin"), a)?;
    fs::write(source.join("b.bin"), &b)?;
    fs::write(source.join("disc.cue"), cue)?;
    let dat = root.join("disc.dat");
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
        audio_sectors: Some(1),
        dat: Some(dat),
        ..Default::default()
    };
    let original = root.join("unshared.cdla");
    let shared = root.join("shared.cdla");
    assert_eq!(
        opts.compress_manual(&source, &original)?
            .indexed
            .unwrap()
            .reused,
        0
    );
    assert_eq!(fs::read(&original)?[4], 2);
    opts.flac_reuse = Some(true);
    let stats = opts.compress_manual(&source, &shared)?.indexed.unwrap();
    assert_eq!((stats.audio_blocks, stats.reused), (4, 2));
    assert!(stats.saved > 0);
    assert!(shared.metadata()?.len() < original.metadata()?.len());
    assert!(cda::audio_trial(&shared)?.contains("Exact repeats: 0 blocks"));
    assert!(cda::flac_trial(&shared)?.starts_with("2 audio blocks checked"));
    let mut disc = cda::DiscReader::open(&shared)?;
    let mut pair = [[0; 2352]; 2];
    assert_eq!(disc.read_audio_block(2, &mut pair)?, 1);
    assert_eq!(pair, [distinct, [0; 2352]]);
    assert_eq!(disc.read_audio_block(3, &mut pair)?, 1);
    assert_eq!(pair[0], a);
    for (lba, expected) in [(3, a), (2, distinct), (1, a), (0, a)] {
        let mut sector = [0; 2352];
        disc.read_sector(lba, &mut sector)?;
        assert_eq!(sector, expected);
    }
    let mut reader = PooledArchive::open(&shared)?;
    let mut bytes = vec![0; b.len()];
    reader.read_range("b.bin", 0, &mut bytes)?;
    assert_eq!(bytes, b);
    assert_eq!(reader.stats().cache_hits, 1);
    let mut data = fs::read(&shared)?;
    assert_eq!(&data[..8], b"CDLA\x02\r\n\x1a");
    let damaged = root.join("damaged.cdla");
    let sidecar = root.join("protection.cdlap");
    opts.protect(&shared, &sidecar)?;
    data[8] ^= 1;
    fs::write(&damaged, &data)?;
    let mut broken = PooledArchive::open(&damaged)?;
    let mut playback = cda::DiscReader::open(&damaged)?;
    assert_eq!(playback.read_audio_block(2, &mut pair)?, 1);
    assert_eq!(pair[0], distinct);
    assert!(playback.read_audio_block(3, &mut pair).is_err());
    for (name, n) in [("a.bin", 0), ("b.bin", 0), ("b.bin", 2)] {
        assert!(broken.read_sector(name, n, &mut [0; 2352]).is_err());
    }
    broken.read_sector("b.bin", 1, &mut [0; 2352])?;
    let out = root.join("out");
    assert!(opts.extract(&damaged, &out).is_err());
    assert!(!out.exists());
    let fixed = root.join("fixed.cdla");
    assert_eq!(opts.recover(&damaged, &sidecar, &fixed)?, 1);
    assert_eq!(fs::read(&fixed)?, fs::read(&shared)?);
    opts.extract(&fixed, &out)?;
    assert_eq!(fs::read(out.join("disc.cue"))?, cue);
    assert_eq!(fs::read(out.join("a.bin"))?, a);
    assert_eq!(fs::read(out.join("b.bin"))?, b);
    Ok(())
}

#[test]
fn audio_trial_checks_repeated_blocks_and_rejects_corruption() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let source = root.join("disc");
    fs::create_dir(&source)?;
    let cue = b"FILE x.bin BINARY\nTRACK 01 AUDIO\nINDEX 01 00:00:00\n";
    let raw = [0u8; 3 * 2352];
    fs::write(source.join("a.cue"), cue)?;
    fs::write(source.join("x.bin"), raw)?;
    let dat = root.join("test.dat");
    fs::write(
        &dat,
        format!(
            "<datafile><game name=\"disc\">{}{}</game></datafile>",
            rom("a.cue", cue),
            rom("x.bin", &raw),
        ),
    )?;
    let path = root.join("audio.cdla");
    Options {
        dat: Some(dat),
        audio_sectors: Some(1),
        ..Default::default()
    }
    .compress_manual(&source, &path)?;
    let mut original = fs::read(&path)?;
    let report = cda::audio_trial(&path)?;
    assert!(report.contains("3 audio blocks checked"));
    assert!(report.contains("Exact repeats: 2 blocks"));
    assert!(report.contains("smaller with Zstandard after sharing: 1,"));
    assert_eq!(fs::read(&path)?, original);
    // The final direct block precedes the compressed index.
    let footer = original.len() - 8;
    let index_len = u64::from_le_bytes(original[footer..].try_into()?) as usize;
    original[footer - 32 - index_len - 1] ^= 1;
    let broken = root.join("damaged.cdla");
    fs::write(&broken, original)?;
    assert!(cda::audio_trial(&broken).is_err());
    Ok(())
}

#[test]
fn indexed_flac_reads_across_boundaries() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let mut options = fixture(root)?;
    let archive = root.join("disc.cdla");
    let source = root.join("disc");
    options.audio_sectors = Some(1);
    let report = options.compress_manual(&source, &archive)?;
    assert!(cda::audio_trial(&archive)?.contains("Exact repeats: 0 blocks"));
    assert_eq!(report.indexed.unwrap().audio_blocks, 2);
    options.extract(&archive, &root.join("out"))?;
    options.verify(&archive, Some(&source))?;
    let mut reader = IndexedArchive::open(&archive)?;
    let mut bytes = vec![0; 2 * 2352 + 4];
    reader.read_range("disc.bin", (2 * BLOCK - 1) as u64, &mut bytes)?;
    assert_eq!(bytes, &fs::read(source.join("disc.bin"))?[2 * BLOCK - 1..]);
    assert_eq!(
        fs::read(root.join("out/disc.bin"))?,
        fs::read(source.join("disc.bin"))?
    );
    Ok(())
}
