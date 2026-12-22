use std::fs;
use std::path::Path;

use anyhow::Result;
use cda::{IndexedArchive, Options, PooledArchive, check_dat};
use md5::Md5;
use sha1::{Digest, Sha1};
use tempfile::tempdir;

#[path = "indexed/audio.rs"]
mod audio;
#[path = "indexed/cache.rs"]
mod cache;
#[path = "indexed/presets.rs"]
mod presets;

const BLOCK: usize = 128 * 2352;

fn rom(name: &str, bytes: &[u8]) -> String {
    format!(
        r#"<rom name="{name}" size="{}" sha1="{:X}" crc="{:08x}" md5="{:x}"/>"#,
        bytes.len(),
        Sha1::digest(bytes),
        crc32fast::hash(bytes),
        Md5::digest(bytes)
    )
}

fn fixture(root: &Path) -> Result<Options> {
    let source = root.join("disc");
    fs::create_dir(&source)?;
    let cue = concat!(
        "FILE disc.bin BINARY\r\nTRACK 01 MODE2/2352\r\nINDEX 01 00:00:00\r\n",
        "TRACK 02 AUDIO\r\nFLAGS DCP\r\nINDEX 00 00:03:31\r\nINDEX 01 00:03:32\r\n"
    )
    .as_bytes();
    let mut data = vec![0x11; 2 * BLOCK];
    data.extend([0xab; 2352]);
    data.extend([0x23; 2352]);
    data.extend(b"odd");
    fs::write(source.join("disc.bin"), &data)?;
    fs::write(source.join("disc.cue"), cue)?;
    fs::write(source.join("disc.sbi"), b"SBI\0\xff")?;
    let dat = root.join("psx.dat");
    let xml = format!(
        r#"<?xml version="1.0"?><!DOCTYPE datafile SYSTEM "http://example.invalid/unused.dtd"><datafile><game name="Disc &amp; test">{}{}</game></datafile>"#,
        rom("disc.bin", &data),
        rom("disc.cue", cue)
    );
    fs::write(&dat, xml)?;
    Ok(Options {
        dat: Some(dat),
        ..Default::default()
    })
}

#[test]
fn fast_pages_support_checked_sector_reads_and_preserve_the_file_set() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let mut options = fixture(root)?;
    let source = root.join("disc");
    options.fast = true;
    for name in ["invalid.tar.zst", "invalid.cdlas"] {
        let path = root.join(name);
        assert!(options.compress_manual(&source, &path).is_err());
        assert!(!path.exists());
    }
    let path = root.join("fast.cdla");
    options.compress_manual(&source, &path)?;
    assert!(cda::audio_trial(&path).is_err());
    let original = fs::read(source.join("disc.bin"))?;
    let mut archive = PooledArchive::open(&path)?;
    let pool = &archive.stats().pool;
    assert_eq!(pool.lzma_pages, 0);
    assert_eq!(pool.references, 255);
    assert_eq!(pool.layout_bytes, 256 + 255 * 4);
    assert!(pool.run_index_bytes > 0);
    assert!(pool.record_bytes <= 256 * 40);
    let mut sector = [0; 2352];
    for n in [255, 0, 256, 257, 128] {
        archive.read_sector("disc.bin", n, &mut sector)?;
        let start = n as usize * sector.len();
        assert_eq!(sector, original[start..start + sector.len()]);
    }
    for n in [258, u64::MAX] {
        assert!(archive.read_sector("disc.bin", n, &mut sector).is_err());
    }
    assert!(archive.read_sector("missing", 0, &mut sector).is_err());
    let trial = cda::page_trial(&path)?;
    assert!(trial.contains("insufficient training data"));
    let dest = root.join("restored");
    options.extract(&path, &dest)?;
    options.verify(&path, Some(&source))?;
    assert_eq!(fs::read(dest.join("disc.bin"))?, original);
    Ok(())
}

#[test]
fn replacing_a_cdla_requires_opt_in_and_a_verified_new_copy() -> Result<()> {
    use cda::{ArchiveStage, CompressionPreset};
    let dir = tempdir()?;
    let mut options = fixture(dir.path())?;
    let source = dir.path().join("disc");
    let output = dir.path().join("Disc 1.cdla");
    assert!(!options.compress(&source, &output)?.replaced);
    let old = fs::read(&output)?;
    assert!(options.compress(&source, &output).is_err());
    options.overwrite_cdla = true;
    let sidecar = source.join("disc.sbi");
    let failed = options.compress_cdla_with_progress(
        &source,
        &output,
        CompressionPreset::Fast,
        |stage, _, _| {
            assert_eq!(fs::read(&output).unwrap(), old);
            if stage == ArchiveStage::Planning {
                fs::write(&sidecar, b"changed").unwrap();
            }
        },
    );
    assert!(failed.is_err());
    assert_eq!(fs::read(&output)?, old);
    assert!(options.compress_fast(&source, &output)?.replaced);
    assert_ne!(fs::read(&output)?, old);
    options.verify(&output, Some(&source))?;

    let changed = options.compress_cdla_with_progress(
        &source,
        &output,
        CompressionPreset::Fast,
        |stage, _, _| {
            if stage == ArchiveStage::CheckingFiles {
                fs::write(&output, b"unrelated data").unwrap();
            }
        },
    );
    assert!(changed.is_err());
    assert!(options.compress(&source, &output).is_err());
    assert_eq!(fs::read(&output)?, b"unrelated data");
    assert!(options.compress(&source, &source.join("new.cdla")).is_err());
    Ok(())
}

#[test]
fn archive_cancellation_discards_staging_and_preserves_existing_files() -> Result<()> {
    use cda::ArchiveStage::*;
    use cda::CompressionPreset::Fast;

    let dir = tempdir()?;
    let mut options = fixture(dir.path())?;
    let source = dir.path().join("disc");
    let output = dir.path().join("disc.cdla");
    options.compress_fast(&source, &output)?;
    let original = fs::read(&output)?;
    options.overwrite_cdla = true;
    let sidecar = source.join("disc.sbi");
    let bytes = vec![7; 2 * 1024 * 1024];
    fs::write(&sidecar, &bytes)?;

    // Stop inside each pass, including readback of the temporary archive.
    for stop in [
        CheckingSource,
        Hashing,
        Planning,
        Compressing,
        Decoding,
        CheckingFiles,
        Publishing,
    ] {
        let mut seen = 0;
        let result = options.compress_cdla_cancellable(&source, &output, Fast, |stage, _, _| {
            if stage == stop {
                seen += 1;
                if seen == 2 || stage == Publishing {
                    anyhow::bail!("cancelled");
                }
            }
            Ok(())
        });
        assert_eq!(
            result
                .err()
                .expect("expected cancellation")
                .root_cause()
                .to_string(),
            "cancelled",
            "{stop:?}"
        );
        assert_eq!(fs::read(&output)?, original);
        assert_eq!(fs::read(&sidecar)?, bytes);
        assert_eq!(fs::read_dir(dir.path())?.count(), 3);
    }
    assert!(options.compress_fast(&source, &output)?.replaced);
    options.verify(&output, Some(&source))?;
    Ok(())
}

#[test]
fn creation_progress_counts_original_bytes_and_checks_precompression_hashes() -> Result<()> {
    use cda::{ArchiveStage, CompressionPreset};

    let dir = tempdir()?;
    let options = fixture(dir.path())?;
    let folder = dir.path().join("disc");
    // Include an unlisted sidecar so this crosses multiple progress intervals.
    let sidecar = folder.join("disc.sbi");
    fs::write(&sidecar, vec![7; 2 * 1024 * 1024])?;
    let total: u64 = fs::read_dir(&folder)?
        .map(|entry| Ok(entry?.metadata()?.len()))
        .collect::<Result<Vec<u64>>>()?
        .into_iter()
        .sum();
    let output = dir.path().join("disc.cdla");
    let mut events = Vec::new();
    options.compress_cdla_with_progress(
        &folder,
        &output,
        CompressionPreset::Balanced,
        |stage, done, size| {
            assert!(!output.exists());
            events.push((stage, done, size));
        },
    )?;
    for stage in [ArchiveStage::Compressing, ArchiveStage::Decoding] {
        let bytes: Vec<_> = events
            .iter()
            .filter(|e| e.0 == stage)
            .map(|&(_, done, size)| {
                assert_eq!(size, total);
                done
            })
            .collect();
        assert_eq!(bytes.first(), Some(&0));
        assert_eq!(bytes.last(), Some(&total));
        assert!(bytes.len() >= 3 && bytes.windows(2).all(|pair| pair[0] < pair[1]));
    }
    assert_eq!(events.last(), Some(&(ArchiveStage::CheckingFiles, 0, 0)));
    options.verify(&output, Some(&folder))?;

    for passes in [2, 3] {
        let dest = dir.path().join(format!("restored-{passes}"));
        let skip = Options {
            skip_dat_check: true,
            ..Default::default()
        };
        let reader = if passes == 2 { &skip } else { &options };
        events.clear();
        reader.extract_with_progress(&output, &dest, |stage, done, size| {
            assert_eq!(size, passes * total);
            assert_eq!(dest.exists(), done == size);
            events.push((stage, done, size));
        })?;
        assert_eq!(events[0].1, 0);
        assert_eq!(events.last().unwrap().1, passes * total);
        assert!(events.windows(2).all(|pair| pair[0].1 < pair[1].1));
        for (pass, stage) in [
            ArchiveStage::Decoding,
            ArchiveStage::Hashing,
            ArchiveStage::CheckingFiles,
        ]
        .into_iter()
        .take(passes as usize)
        .enumerate()
        {
            let start = pass as u64 * total;
            assert!(
                events
                    .iter()
                    .any(|&(s, done, _)| s == stage && done > start && done < start + total)
            );
        }
    }

    // The catalog doesn't cover this file. A same-length change after hashing
    // must still fail the final comparison even if the new bytes decode correctly.
    let changed = dir.path().join("changed.cdla");
    let result = options.compress_cdla_with_progress(
        &folder,
        &changed,
        CompressionPreset::Fast,
        |stage, _, _| {
            if stage == ArchiveStage::Planning {
                fs::write(&sidecar, vec![8; 2 * 1024 * 1024]).unwrap();
            }
        },
    );
    assert!(
        result
            .err()
            .unwrap()
            .to_string()
            .contains("differs from the original")
    );
    assert!(!changed.exists());
    Ok(())
}

#[test]
fn pooled_round_trip_keeps_audio_tail_and_dat_policy() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let mut options = fixture(root)?;
    let source = root.join("disc");
    let archive = root.join("disc.cdla");
    let out = root.join("restored");
    assert!(cda::compress(&source, &archive).is_err());
    options.lzma_effort = Some(6);
    assert!(
        options
            .compress_manual(&source, &root.join("disc.tar.zst"))
            .is_err()
    );
    let report = options.compress_manual(&source, &archive)?;
    assert!(options.compress_manual(&source, &archive).is_err());
    let stats = report.indexed.unwrap();
    let pool = stats.pool;
    assert_eq!(pool.pages, 1);
    assert_eq!(pool.references, 255);
    assert_eq!(stats.audio_blocks, 0);
    assert!(cda::verify(&archive, None).is_err());
    assert_eq!(&fs::read(&archive)?[..8], b"CDLA\x02\r\n\x1a");
    let mut reader = PooledArchive::open(&archive)?;
    let original = fs::read(source.join("disc.bin"))?;
    let mut bytes = vec![0; original.len() - BLOCK + 1];
    reader.read_range("disc.bin", (BLOCK - 1) as u64, &mut bytes)?;
    assert_eq!(bytes, &original[BLOCK - 1..]);
    assert_eq!(reader.stats().cache_misses, 3);
    assert!(reader.read_range("disc.bin", u64::MAX, &mut [0]).is_err());
    assert!(
        reader
            .read_range("disc.bin", original.len() as u64, &mut [0])
            .is_err()
    );
    assert!(reader.read_range("missing", 0, &mut []).is_err());
    options.extract(&archive, &out)?;
    options.verify(&archive, Some(&out))?;
    options.verify(&archive, Some(&source))?;
    let wrong = Options {
        dat: Some(root.join("disc/disc.cue")),
        ..Default::default()
    };
    let failed = root.join("failed");
    assert!(wrong.extract(&archive, &failed).is_err());
    assert!(!failed.exists());
    Ok(())
}

#[test]
fn shared_page_corruption_affects_both_files_and_parity_recovers_exactly() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let source = root.join("disc");
    fs::create_dir(&source)?;
    let a = [42u8; 2352];
    let b = [[7; 2352], a].concat();
    let cue = b"FILE a.bin BINARY\nTRACK 01 MODE1/2352\nINDEX 01 00:00:00\nFILE b.bin BINARY\nTRACK 02 MODE2/2352\nINDEX 01 00:00:00\n";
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
    let opts = Options {
        dat: Some(dat),
        page_payloads: Some(1),
        ..Default::default()
    };
    let archive = root.join("good.cdla");
    let sidecar = root.join("good.cdlap");
    let damaged = root.join("bad.cdla");
    let restored = root.join("fixed.cdla");
    let pool = opts
        .compress_manual(&source, &archive)?
        .indexed
        .unwrap()
        .pool;
    assert_eq!((pool.pages, pool.references), (2, 1));
    opts.protect(&archive, &sidecar)?;
    let mut bytes = fs::read(&archive)?;
    bytes[8] ^= 1;
    fs::write(&damaged, &bytes)?;
    assert!(cda::page_trial(&damaged).is_err());
    let mut reader = PooledArchive::open(&damaged)?;
    reader.set_cache_blocks(1);
    let mut unaffected = [0; 2352];
    reader.read_range("b.bin", 0, &mut unaffected)?;
    let cached = reader.stats().pool.cache_bytes;
    assert!(reader.read_range("a.bin", 0, &mut [0]).is_err());
    assert!(reader.read_range("b.bin", 2352, &mut [0]).is_err());
    assert_eq!(reader.stats().pool.cache_bytes, cached);
    unaffected.fill(0);
    reader.read_range("b.bin", 0, &mut unaffected)?;
    assert_eq!(reader.stats().cache_hits, 1);
    assert_eq!(unaffected, [7; 2352]);
    assert!(opts.verify(&damaged, None).is_err());
    let dest = root.join("failed");
    assert!(opts.extract(&damaged, &dest).is_err());
    assert!(!dest.exists());
    assert_eq!(opts.recover(&damaged, &sidecar, &restored)?, 1);
    assert_eq!(fs::read(&restored)?, fs::read(&archive)?);
    assert_eq!(fs::read(&damaged)?, bytes);
    opts.verify(&restored, Some(&source))?;
    let double = root.join("double.cdlap");
    let second = root.join("second.cdla");
    opts.protect_double(&archive, &double)?;
    assert_eq!(opts.recover(&damaged, &double, &second)?, 1);
    assert_eq!(fs::read(second)?, fs::read(&archive)?);
    Ok(())
}

#[test]
fn indexed_default_restores_all_files_and_random_ranges() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let options = fixture(root)?;
    let source = root.join("disc");
    let archive = root.join("disc.cdla");
    let target = root.join("out");
    assert!(cda::compress(&source, &archive).is_err());
    let report = options.compress_manual(&source, &archive)?;
    let found = report.reference.unwrap();
    assert_eq!(found.release, "Disc & test");
    assert_eq!(found.covered, 2);
    assert_eq!(found.unlisted, ["disc.sbi"]);
    let stats = report.indexed.unwrap();
    assert_eq!(stats.audio_blocks, 0);
    assert_eq!(stats.pool.references, 255);
    assert!(options.compress_manual(&source, &archive).is_err());
    options.verify(&archive, Some(&source))?;
    options.extract(&archive, &target)?;
    assert!(options.extract(&archive, &target).is_err());
    assert!(cda::verify(&archive, None).is_err());
    let skip_dat_check = Options {
        skip_dat_check: true,
        ..Default::default()
    };
    assert!(
        skip_dat_check
            .verify(&archive, Some(&target))?
            .reference
            .is_none()
    );
    let mut archive = IndexedArchive::open(&archive)?;
    let data = fs::read(source.join("disc.bin"))?;
    for offset in [2 * BLOCK - 7, 0, BLOCK - 3, data.len() - 13] {
        let mut output = [0; 13];
        archive.read_range("disc.bin", offset as u64, &mut output)?;
        assert_eq!(data[offset..offset + 13], output);
    }
    assert!(
        archive
            .read_range("disc.bin", data.len() as u64, &mut [0])
            .is_err()
    );
    assert!(archive.read_range("missing", 0, &mut []).is_err());
    Ok(())
}

#[test]
fn indexed_block_limits_and_explicit_sizes() -> Result<()> {
    let dir = tempdir()?;
    let mut options = fixture(dir.path())?;
    let source = dir.path().join("disc");
    let archive = dir.path().join("test.cdla");
    for size in [0, 2049] {
        options.audio_sectors = Some(size);
        assert!(options.compress_manual(&source, &archive).is_err());
        assert!(!archive.exists());
    }
    options.audio_sectors = None;
    for n in [0, 2049] {
        options.page_payloads = Some(n);
        assert!(options.compress_manual(&source, &archive).is_err());
        assert!(!archive.exists());
    }
    options.page_payloads = Some(512);
    let stats = options.compress_manual(&source, &archive)?.indexed.unwrap();
    // One data page plus audio, the odd tail, CUE and SBI.
    assert_eq!(stats.blocks, 5);
    assert_eq!(stats.pool.pages, 1);
    options.verify(&archive, Some(&source))?;
    Ok(())
}

#[test]
fn wrong_dat_and_corrupt_blocks_never_publish() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let options = fixture(root)?;
    let source = root.join("disc");
    let target = root.join("out");
    let archive = root.join("disc.cdla");
    options.compress_manual(&source, &archive)?;
    let original = fs::read(&archive)?;
    for offset in [8, original.len() - 41, original.len() - 1] {
        let mut broken = original.clone();
        broken[offset] ^= 1;
        fs::write(&archive, broken)?;
        assert!(options.extract(&archive, &target).is_err());
        assert!(!target.exists());
    }
    fs::write(&archive, original)?;
    let dat = options.dat.as_ref().unwrap();
    let good = fs::read_to_string(dat)?;
    for field in ["sha1", "md5", "crc", "size"] {
        let bad = good.replace(&format!("{field}=\""), &format!("{field}=\"F"));
        fs::write(dat, bad)?;
        let rejected = root.join("bad.cdla");
        assert!(options.compress_manual(&source, &rejected).is_err());
        assert!(!rejected.exists());
        assert!(options.verify(&archive, None).is_err());
        assert!(options.extract(&archive, &target).is_err());
        assert!(!target.exists());
    }
    Ok(())
}

#[test]
fn dat_requires_a_bin_track_even_if_a_sidecar_matches() -> Result<()> {
    let dir = tempdir()?;
    let folder = dir.path().join("disc");
    fs::create_dir(&folder)?;
    let dat = dir.path().join("catalog.dat");
    let sidecar = rom("disc.sbi", b"sidecar");
    fs::write(folder.join("disc.sbi"), b"sidecar")?;
    fs::write(
        &dat,
        format!(r#"<datafile><game name="A">{sidecar}</game></datafile>"#),
    )?;
    let output = dir.path().join("test.cdla");
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_cda"))
        .arg("archive")
        .arg(&folder)
        .arg(&output)
        .arg("--dat")
        .arg(&dat)
        .output()?;
    assert!(!result.status.success() && !output.exists());
    assert!(String::from_utf8(result.stderr)?.contains("requires at least one BIN track"));
    let track = rom("disc.BIN", b"track");
    fs::write(folder.join("disc.BIN"), b"track")?;
    fs::write(
        &dat,
        format!(r#"<datafile><game name="A">{sidecar}{track}</game></datafile>"#),
    )?;
    assert_eq!(check_dat(&folder, &dat)?.covered, 2);
    Ok(())
}

#[test]
fn dat_requires_one_complete_release_including_the_cue() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let options = fixture(root)?;
    let folder = root.join("disc");
    let dat = options.dat.as_ref().unwrap();
    let tar = root.join("copy.tar.zst");
    options.compress_manual(&folder, &tar)?;
    options.verify(&tar, None)?;
    options.extract(&tar, &root.join("restored"))?;
    let cue = fs::read(folder.join("disc.cue"))?;
    fs::write(folder.join("disc.cue"), b"FILE disc.bin BINARY\n")?;
    assert!(check_dat(&folder, dat).is_err());
    fs::write(folder.join("disc.cue"), cue)?;
    fs::write(folder.join("more.bin"), b"extra")?;
    assert!(check_dat(&folder, dat).is_err());
    let xml = format!(
        r#"<datafile><game name="A">{}{}</game><game name="B">{}{}</game></datafile>"#,
        rom("disc.bin", &fs::read(folder.join("disc.bin"))?),
        rom("more.bin", b"wrong"),
        rom("disc.bin", b"wrong"),
        rom("more.bin", b"extra")
    );
    fs::write(dat, xml)?;
    assert!(check_dat(&folder, dat).is_err());
    assert!(options.extract(&tar, &root.join("mismatch")).is_err());
    assert!(!root.join("mismatch").exists());
    Ok(())
}
