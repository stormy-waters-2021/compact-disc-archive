//! Compare deterministic sector reads with a source BIN. Report index
//! opening separately from lookup, decoding and block verification.
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use cda::IndexedArchive;
use clap::Parser;

#[derive(Parser)]
struct Args {
    archive: PathBuf,
    original_bin: PathBuf,
    #[arg(long, default_value_t = 32)]
    count: usize,
    /// Maximum retained blocks. Set to zero to time every decode.
    #[arg(long, default_value_t = 4)]
    cache_blocks: usize,
    /// Retain one evicted CDLA buffer for matching Zstandard reads.
    #[arg(long)]
    reuse_buffer: bool,
    /// Read consecutive sectors from the beginning instead of random positions.
    #[arg(long)]
    sequential: bool,
    /// Read this many consecutive sectors per random seek. Count includes all reads.
    #[arg(long, default_value_t = NonZeroUsize::MIN, conflicts_with = "sequential")]
    burst: NonZeroUsize,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let start = Instant::now();
    let mut archive = IndexedArchive::open(&args.archive)?;
    println!("Open {:.3} ms", start.elapsed().as_secs_f64() * 1000.);
    archive.set_cache_blocks(args.cache_blocks);
    ensure!(
        !args.reuse_buffer || args.cache_blocks > 0,
        "Buffer reuse requires a nonzero cache"
    );
    archive.set_buffer_reuse(args.reuse_buffer);
    measure(&args, |name, number, out| {
        archive.read_range(
            name,
            number.checked_mul(2352).context("Sector offset overflow")?,
            out,
        )?;
        Ok(archive.stats().cache_misses)
    })?;
    let stats = archive.stats();
    println!("{} hits, {} misses", stats.cache_hits, stats.cache_misses);
    let pool = &stats.pool;
    println!("{} bytes in the sector table", pool.record_bytes);
    println!("{} decoded layout bytes at open", pool.layout_bytes);
    println!("{} bytes in the run index", pool.run_index_bytes);
    println!("{} peak cache buffer bytes", pool.peak_cache_bytes);
    if args.reuse_buffer {
        println!(
            "{} peak spare buffer bytes, {} reuses",
            pool.peak_spare_bytes, pool.buffer_reuses
        );
    }
    Ok(())
}

fn measure(
    args: &Args,
    mut read: impl FnMut(&str, u64, &mut [u8; 2352]) -> Result<u64>,
) -> Result<()> {
    let name = args
        .original_bin
        .file_name()
        .and_then(|n| n.to_str())
        .context("Expected a BIN filename")?;
    let mut source = File::open(&args.original_bin)?;
    let sectors = source.metadata()?.len() / 2352;
    ensure!(
        sectors > 0 && args.count > 0,
        "Need at least one sector and one read"
    );
    let mut state = 12345_u64;
    let mut times = Timings::default();
    let mut position = 0;
    let mut seeks = Timings::default();
    // Both readers open with an empty range cache. A read spanning
    // multiple blocks counts as a miss if it needed any decoding.
    let mut previous_misses = 0;
    let burst = args.burst.get();
    ensure!(burst as u64 <= sectors, "Burst exceeds BIN length");
    for i in 0..args.count {
        let seek = !args.sequential && i.is_multiple_of(burst);
        if seek {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            position = state % (sectors - burst as u64 + 1);
        }
        let offset = position * 2352;
        let mut actual = [0; 2352];
        let mut expected = [0; 2352];
        let start = Instant::now();
        let current_misses = read(name, position, &mut actual)?;
        let elapsed = start.elapsed().as_secs_f64() * 1000.;
        let missed = current_misses != previous_misses;
        previous_misses = current_misses;
        times.record(elapsed, missed);
        if seek && burst > 1 {
            seeks.record(elapsed, missed);
        }
        position = (position + 1) % sectors;
        source.seek(SeekFrom::Start(offset))?;
        source.read_exact(&mut expected)?;
        ensure!(actual == expected, "Different bytes at offset {offset}");
    }
    summarize("reads matched", &mut times.all);
    summarize("cached reads", &mut times.hits);
    summarize("reads with misses", &mut times.misses);
    if burst > 1 {
        summarize("first reads after seeks", &mut seeks.all);
        summarize("cached first reads", &mut seeks.hits);
        summarize("first reads with misses", &mut seeks.misses);
    }
    Ok(())
}

#[derive(Default)]
struct Timings {
    all: Vec<f64>,
    hits: Vec<f64>,
    misses: Vec<f64>,
}

impl Timings {
    fn record(&mut self, elapsed: f64, missed: bool) {
        self.all.push(elapsed);
        if missed {
            self.misses.push(elapsed);
        } else {
            self.hits.push(elapsed);
        }
    }
}

fn summarize(label: &str, times: &mut [f64]) {
    if times.is_empty() {
        return;
    }
    times.sort_by(f64::total_cmp);
    let count = times.len();
    println!(
        "{} {label}, median {:.6} ms, p95 {:.6} ms, p99 {:.6} ms, max {:.6} ms, total {:.3} ms",
        count,
        times[count / 2],
        times[(count * 95).div_ceil(100) - 1],
        times[(count * 99).div_ceil(100) - 1],
        times[count - 1],
        times.iter().sum::<f64>()
    );
}
