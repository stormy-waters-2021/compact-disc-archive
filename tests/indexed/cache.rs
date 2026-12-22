use std::fs;

use anyhow::Result;
use cda::{IndexedArchive, Options, PooledArchive};
use tempfile::tempdir;

use super::{BLOCK, fixture, rom};

#[test]
fn pooled_cache_tracks_verified_buffer_capacity_across_evictions() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let options = fixture(root)?;
    let path = root.join("cache.cdla");
    options.compress_manual(&root.join("disc"), &path)?;
    let mut reader = PooledArchive::open(&path)?;
    let memory = |reader: &PooledArchive| {
        let pool = &reader.stats().pool;
        (pool.cache_bytes, pool.peak_cache_bytes)
    };
    let mut byte = [0];
    assert_eq!(memory(&reader), (0, 0));
    reader.set_cache_blocks(2);
    reader.read_range("disc.cue", 0, &mut byte)?;
    let cue = memory(&reader).0;
    assert!(cue >= fs::metadata(root.join("disc/disc.cue"))?.len() as usize);
    reader.read_range("disc.bin", 0, &mut byte)?;
    let peak = memory(&reader).0;
    assert!(peak >= cue + 2352);
    reader.read_range("disc.cue", 0, &mut byte)?;
    assert_eq!(memory(&reader), (peak, peak));
    reader.read_range("disc.sbi", 0, &mut byte)?;
    let small = memory(&reader).0;
    assert!(small > cue && small < peak);
    reader.set_cache_blocks(1);
    assert_eq!(memory(&reader), (small - cue, peak));
    reader.set_cache_blocks(0);
    assert_eq!(memory(&reader), (0, peak));
    for _ in 0..2 {
        reader.read_range("disc.cue", 0, &mut byte)?;
        assert_eq!(memory(&reader), (cue, peak));
    }
    assert!(reader.read_range("missing", 0, &mut byte).is_err());
    assert_eq!(memory(&reader), (0, peak));
    Ok(())
}

#[test]
fn pooled_buffer_reuse_preserves_verified_pages_on_failure() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let source = root.join("disc");
    fs::create_dir(&source)?;
    let bin = [[1; 2352], [2; 2352], [3; 2352]].concat();
    let cue = b"FILE disc.bin BINARY\nTRACK 01 MODE1/2352\nINDEX 01 00:00:00\n";
    fs::write(source.join("disc.bin"), &bin)?;
    fs::write(source.join("disc.cue"), cue)?;
    let dat = root.join("disc.dat");
    fs::write(
        &dat,
        format!(
            r#"<datafile><game name="disc">{}{}</game></datafile>"#,
            rom("disc.bin", &bin),
            rom("disc.cue", cue)
        ),
    )?;
    let options = Options {
        dat: Some(dat),
        page_payloads: Some(1),
        ..Default::default()
    };
    let path = root.join("good.cdla");
    options.compress_manual(&source, &path)?;
    let mut bytes = fs::read(&path)?;
    bytes[8] ^= 1;
    let damaged = root.join("damaged.cdla");
    fs::write(&damaged, bytes)?;
    let mut reader = PooledArchive::open(&damaged)?;
    reader.set_cache_blocks(1);
    let mut sector = [0; 2352];
    let reuses = |r: &PooledArchive| r.stats().pool.buffer_reuses;
    for n in [1, 2, 1] {
        reader.read_sector("disc.bin", n, &mut sector)?;
        assert_eq!(sector, [n as u8 + 1; 2352]);
    }
    assert_eq!(reuses(&reader), 0);
    reader.set_buffer_reuse(true);
    for n in [2, 1, 2] {
        reader.read_sector("disc.bin", n, &mut sector)?;
        assert_eq!(sector, [n as u8 + 1; 2352]);
    }
    assert_eq!(reuses(&reader), 2);
    let pool = &reader.stats().pool;
    assert_eq!(pool.peak_spare_bytes, pool.cache_bytes);
    assert!(reader.read_sector("disc.bin", 0, &mut sector).is_err());
    reader.read_sector("disc.bin", 2, &mut sector)?;
    assert_eq!(reader.stats().cache_hits, 1);
    assert_eq!(sector, [3; 2352]);
    reader.set_cache_blocks(0);
    for n in [1, 2, 1] {
        reader.read_sector("disc.bin", n, &mut sector)?;
    }
    assert_eq!(reuses(&reader), 2);
    assert_eq!(reader.stats().cache_hits, 1);
    Ok(())
}

#[test]
fn range_cache_reuses_physical_offsets_and_evicts_least_recently_used() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let options = fixture(root)?;
    let path = root.join("cached.cdla");
    options.compress_manual(&root.join("disc"), &path)?;
    let mut reader = IndexedArchive::open(&path)?;
    reader.set_cache_blocks(2);
    let mut byte = [0];
    // The first two blocks of disc.bin share a physical offset.
    reader.read_range("disc.bin", 0, &mut byte)?;
    reader.read_range("disc.cue", 0, &mut byte)?;
    reader.read_range("disc.bin", BLOCK as u64, &mut byte)?;
    assert_eq!(byte, [0x11]);
    reader.read_range("disc.sbi", 0, &mut byte)?;
    reader.read_range("disc.bin", 0, &mut byte)?;
    reader.read_range("disc.cue", 0, &mut byte)?;
    assert_eq!(byte, [b'F']);
    assert_eq!(reader.stats().cache_hits, 2);
    assert_eq!(reader.stats().cache_misses, 4);
    reader.set_cache_blocks(0);
    for _ in 0..2 {
        reader.read_range("disc.cue", 0, &mut byte)?;
    }
    assert_eq!(reader.stats().cache_misses, 6);
    Ok(())
}

#[test]
fn corrupt_blocks_never_enter_the_range_cache() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let options = fixture(root)?;
    let path = root.join("damaged.cdla");
    options.compress_manual(&root.join("disc"), &path)?;
    let mut stored = fs::read(&path)?;
    stored[8] ^= 1;
    fs::write(&path, stored)?;
    let mut reader = IndexedArchive::open(&path)?;
    for _ in 0..2 {
        // With a partial data page the first stored extent is the audio run.
        assert!(
            reader
                .read_range("disc.bin", (2 * BLOCK) as u64, &mut [0])
                .is_err()
        );
    }
    assert_eq!(reader.stats().cache_hits, 0);
    assert_eq!(reader.stats().cache_misses, 2);
    Ok(())
}
