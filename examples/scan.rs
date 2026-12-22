//! Run one reader per process so its peak memory excludes the other reader.
#![cfg(feature = "chd-bench")]

use anyhow::{Context, Result, bail, ensure};
use cda::{DiscReader, SectorSource};
use clap::Parser;
use libchdman_rs::{Chd, cd::CdAudioReader};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::time::Instant;

#[derive(Parser)]
struct Args {
    /// One verified CDLA or reference CHD with a fully stored timeline.
    image: PathBuf,
}

fn main() -> Result<()> {
    let path = Args::parse().image;
    let extension = path.extension().and_then(|s| s.to_str()).unwrap_or("");
    if extension.eq_ignore_ascii_case("cdla") {
        let mut reader = DiscReader::open(&path)?;
        let spans = reader.spans();
        ensure!(
            spans
                .iter()
                .all(|s| matches!(s.source, SectorSource::Bin { .. })),
            "Scan requires a fully stored timeline"
        );
        // Include stored INDEX 00 sectors before the first track's LBA zero.
        let first = spans.first().context("No stored sectors")?.start;
        let count = u32::try_from(spans.last().unwrap().end - first)?;
        scan(count, |i, sector| {
            reader.read_sector(first + i64::from(i), sector)
        })
    } else if extension.eq_ignore_ascii_case("chd") {
        let chd = Chd::open(path.to_str().context("Expected UTF-8 path")?, false, None)
            .map_err(|e| anyhow::anyhow!("Opening CHD: {e:?}"))?;
        let mut reader =
            CdAudioReader::open(chd).map_err(|e| anyhow::anyhow!("Opening sector view: {e:?}"))?;
        scan(reader.sector_count(), |i, sector| {
            reader
                .read_sectors(i, 1, sector)
                .map_err(|e| anyhow::anyhow!("Reading CHD: {e:?}"))
        })
    } else {
        bail!("Expected a .cdla or .chd file")
    }
}

fn scan(count: u32, mut read: impl FnMut(u32, &mut [u8; 2352]) -> Result<()>) -> Result<()> {
    ensure!(count > 0, "Empty sector stream");
    let mut sector = [0; 2352];
    let mut hash = Sha256::new();
    let start = Instant::now();
    for i in 0..count {
        read(i, &mut sector).with_context(|| format!("Stored sector {i}"))?;
        hash.update(sector.as_slice());
    }
    let digest = hash.finalize();
    let elapsed = start.elapsed().as_nanos();
    println!("{count} {digest:x} {elapsed}");
    Ok(())
}
