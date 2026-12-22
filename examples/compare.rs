//! Compare CDLA and MAME CHD reads on the same raw CD sectors.
#![cfg(feature = "chd-bench")]

use anyhow::{Context, Result, bail, ensure};
use cda::{DiscReader, DiscSpan, PooledArchive, SectorSource, TrackMode};
use clap::Parser;
use libchdman_rs::cd;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Instant;

#[path = "compare/playback.rs"]
mod playback;
use playback::Refill;

#[derive(Clone, Copy, clap::ValueEnum)]
enum ChdCodecs {
    /// Keep the three default CD codecs and add CD Zstandard in the fourth slot.
    AddZstd,
    /// Allow only CD Zstandard for compressed hunks.
    ZstdOnly,
}

#[derive(Clone, Parser)]
struct Args {
    /// Original, trusted CUE from the source folder.
    cue: PathBuf,
    /// One or more verified archives from the same folder.
    #[arg(required = true)]
    archives: Vec<PathBuf>,
    /// Use a previously created CHD instead of a temporary conversion.
    #[arg(long)]
    chd: Option<PathBuf>,
    /// Override codecs for new CHDs. Defaults to CD LZMA, CD zlib and CD FLAC.
    #[arg(long, value_enum, conflicts_with_all = ["chd", "cdla_only"])]
    chd_codecs: Option<ChdCodecs>,
    /// Keep a new reference CHD after checking every main-channel sector.
    #[arg(long, requires = "check_all", conflicts_with_all = ["chd", "cdla_only"])]
    save_chd: Option<PathBuf>,
    /// Skip CHD creation and reads to isolate CDLA process memory.
    #[arg(long, conflicts_with = "chd")]
    cdla_only: bool,
    /// Reuse an evicted Zstandard buffer in each CDLA reader.
    #[arg(long)]
    reuse_buffer: bool,
    #[arg(long, default_value_t = 512)]
    seeks: usize,
    #[arg(long, default_value_t = 16)]
    burst: usize,
    /// Compare every raw main-channel sector before timing.
    #[arg(long)]
    check_all: bool,
    /// Reopen readers and rotate their order on each pass.
    #[arg(long, default_value_t = 1)]
    passes: usize,
    /// Replay sequential reads, jumps and rewinds with --burst sectors of audio read-ahead.
    #[arg(long)]
    playback: bool,
    /// Replay one signed decimal LBA per line instead of the scripted requests.
    #[arg(long, conflicts_with = "playback")]
    trace: Option<PathBuf>,
    /// Locate state reads and audio seeks using the matching paced host CSV.
    #[arg(long, requires = "trace")]
    frame_log: Option<PathBuf>,
    /// Also replay each CDLA with audio read-ahead capped at compressed block ends.
    #[arg(long)]
    compare_refills: bool,
    /// Also limit follow-up reads to the remainder of each original audio burst.
    #[arg(long, requires = "compare_refills")]
    complete_burst: bool,
    /// Retained CDLA blocks per reader. Comma-separated sizes rotate within each pass.
    #[arg(long, value_delimiter = ',', default_value = "4")]
    cache_blocks: Vec<usize>,
}

fn main() -> Result<()> {
    compare(Args::parse())
}

fn compare(args: Args) -> Result<()> {
    ensure!(
        !args.reuse_buffer || !args.cache_blocks.contains(&0),
        "Buffer reuse requires a nonzero cache"
    );
    ensure!(
        !args.compare_refills || ((args.playback || args.trace.is_some()) && args.burst > 1),
        "--compare-refills needs --playback or --trace and a burst above one"
    );
    ensure!((1..=100).contains(&args.passes), "Expected 1..=100 passes");
    ensure!(
        (1..=1_000_000).contains(&args.seeks) && (1..=2048).contains(&args.burst),
        "Expected 1..=1000000 seeks and burst length 1..=2048"
    );
    let original = std::fs::read_to_string(&args.cue)?;
    let reference = DiscReader::open(&args.archives[0])?;
    ensure!(reference.cue() == original, "Original CUE differs");
    let scratch = if let Some(dest) = &args.save_chd {
        ensure!(
            args.check_all && !args.cdla_only && args.chd.is_none(),
            "Expected a new full CHD comparison"
        );
        ensure!(!dest.try_exists()?, "CHD output already exists");
        tempfile::tempdir_in(dest.parent().context("Missing CHD parent")?)?
    } else {
        tempfile::tempdir()?
    };
    let path = if args.cdla_only {
        None
    } else if let Some(path) = args.chd.clone() {
        Some(path)
    } else {
        let path = scratch.path().join("reference.chd");
        let mut options = cd::CdCreateOptions::default();
        match args.chd_codecs {
            Some(ChdCodecs::AddZstd) => options.codecs[3] = libchdman_rs::CHD_CODEC_CD_ZSTD,
            Some(ChdCodecs::ZstdOnly) => {
                options.codecs = [libchdman_rs::CHD_CODEC_CD_ZSTD, 0, 0, 0]
            }
            None => {}
        }
        let tags = options
            .codecs
            .into_iter()
            .filter(|&tag| tag != 0)
            .map(|tag| String::from_utf8_lossy(&tag.to_be_bytes()).into_owned())
            .collect::<Vec<_>>();
        println!(
            "Creating CHD with {} bytes per hunk and codecs {}",
            options.hunk_size,
            tags.join(", ")
        );
        let start = Instant::now();
        cd::create_from_cue(&args.cue, &path, options, &mut |_| {}, &|| false)
            .map_err(|e| anyhow::anyhow!("CHD creation: {e:?}"))?;
        println!("CHD creation {:.3} s", start.elapsed().as_secs_f64());
        Some(path)
    };
    if let Some(path) = &path {
        println!("CHD size {} bytes", path.metadata()?.len());
    }
    let spans = reference.spans();
    ensure!(
        spans
            .iter()
            .all(|s| matches!(s.source, SectorSource::Bin { .. })),
        "Comparison requires a fully stored timeline"
    );
    let origin = spans[0].start;
    let count = u32::try_from(spans.last().unwrap().end - origin)?;
    let open_chd = || -> Result<cd::CdAudioReader> {
        let path = path.as_ref().context("CHD disabled")?;
        let chd = libchdman_rs::Chd::open(
            path.to_str().context("Expected UTF-8 CHD path")?,
            false,
            None,
        )
        .map_err(|e| anyhow::anyhow!("Opening CHD: {e:?}"))?;
        let reader = cd::CdAudioReader::open(chd)
            .map_err(|e| anyhow::anyhow!("Opening raw sector view: {e:?}"))?;
        ensure!(reader.sector_count() == count, "CHD length differs");
        Ok(reader)
    };
    let folder = args.cue.parent().context("Missing source folder")?;
    // Check every boundary before timing, then reopen with empty reader caches.
    let mut chd = path.as_ref().map(|_| open_chd()).transpose()?;
    for (i, archive) in args.archives.iter().enumerate() {
        let mut reader = DiscReader::open(archive)?;
        ensure!(
            reader.cue() == original && reader.spans() == spans,
            "Different disc layout"
        );
        for span in spans {
            let mut source = BufReader::new(source_file(folder, span)?);
            source.seek(SeekFrom::Start(offset(span, span.start)))?;
            let mut lba = span.start;
            while lba < span.end {
                let mut expected = [0; 2352];
                let mut actual = [0; 2352];
                source.read_exact(&mut expected)?;
                reader.read_sector(lba, &mut actual)?;
                ensure!(actual == expected, "CDLA {} mismatch at LBA {lba}", i + 1);
                if i == 0
                    && let Some(chd) = &mut chd
                {
                    actual.fill(0);
                    chd.read_sectors((lba - origin).try_into()?, 1, &mut actual)
                        .map_err(|e| anyhow::anyhow!("Reading CHD: {e:?}"))?;
                    ensure!(actual == expected, "CHD mismatch at LBA {lba}");
                }
                lba += 1;
                if !args.check_all && lba < span.end - 1 {
                    lba = span.end - 1;
                    source.seek(SeekFrom::Start(offset(span, lba)))?;
                }
            }
        }
    }
    println!("{} spans, both ends matched", spans.len());
    if args.check_all {
        println!("All {count} main-channel sectors matched for every reader");
    }
    if let Some(dest) = &args.save_chd {
        // Publish the checked bytes without replacing a competing output.
        std::fs::hard_link(path.as_ref().context("Missing CHD")?, dest)?;
    }
    if args.playback || args.trace.is_some() {
        let requests = playback::requests(spans, args.trace.as_deref())?;
        println!("{}", playback::describe(spans, &requests));
        let frame_log = args
            .frame_log
            .as_deref()
            .map(|path| playback::report_frames(path, spans, &requests))
            .transpose()?;
        println!(
            "Playback with up to {} audio sectors per refill",
            args.burst
        );
        return run_passes(&args, origin, open_chd, |label, burst, read| {
            let report = playback::measure(
                label,
                folder,
                spans,
                &requests,
                burst,
                frame_log.as_ref(),
                read,
            )?;
            println!("{report}");
            Ok(())
        });
    }
    for audio in [false, true] {
        let candidates: Vec<_> = spans
            .iter()
            .filter(|s| {
                (s.mode == TrackMode::Audio) == audio
                    && s.index != Some(0)
                    && s.end - s.start >= args.burst as i64
            })
            .collect();
        if candidates.is_empty() {
            continue;
        }
        println!(
            "{} spans for {}",
            candidates.len(),
            if audio { "audio" } else { "data" }
        );
        run_passes(&args, origin, open_chd, |label, _, read| {
            measure(label, &args, &candidates, audio, read)
        })?;
    }
    Ok(())
}

fn run_passes(
    args: &Args,
    origin: i64,
    open_chd: impl Fn() -> Result<cd::CdAudioReader>,
    benchmark: impl Fn(&str, playback::Burst, &mut playback::ReadSectors<'_>) -> Result<()>,
) -> Result<()> {
    use playback::Burst;
    let policies = 1 + usize::from(args.compare_refills) + usize::from(args.complete_burst);
    let variants = policies * args.cache_blocks.len();
    let readers = args.archives.len() * variants + usize::from(!args.cdla_only);
    for pass in 0..args.passes {
        println!("Pass {}", pass + 1);
        for turn in 0..readers {
            let id = (turn + pass) % readers + usize::from(args.cdla_only);
            if id == 0 {
                let mut chd = open_chd()?;
                benchmark("CHD", Burst::Rolling(args.burst), &mut |lba, out| {
                    chd.read_sectors(
                        (lba - origin).try_into()?,
                        out.len().try_into()?,
                        out.as_flattened_mut(),
                    )
                    .map_err(|e| anyhow::anyhow!("Reading CHD: {e:?}"))?;
                    Ok(Refill::new(out.len(), None))
                })?;
                continue;
            }
            let index = (id - 1) / variants;
            let policy = (id - 1) % policies;
            let capacity = args.cache_blocks[(id - 1) % variants / policies];
            let mut archive = PooledArchive::open(&args.archives[index])?;
            archive.set_cache_blocks(capacity);
            archive.set_buffer_reuse(args.reuse_buffer);
            let mut reader = DiscReader::from_archive(archive)?;
            let before = reader.stats().clone();
            let mut label = format!("CDLA {}", index + 1);
            if args.reuse_buffer {
                label.push_str(" reuse");
            }
            if args.cache_blocks.len() > 1 || capacity != 4 {
                label.push_str(&format!(" cache={capacity}"));
            }
            let burst = match policy {
                0 => Burst::Rolling(args.burst),
                1 => {
                    label.push_str(" block-limited");
                    Burst::Rolling(args.burst)
                }
                _ => {
                    label.push_str(" complete-burst");
                    Burst::Fixed(args.burst)
                }
            };
            benchmark(&label, burst, &mut |lba, out| {
                let misses = reader.stats().cache_misses;
                let sectors = if out.len() == 1 {
                    reader.read_sector(lba, &mut out[0])?;
                    1
                } else if policy != 0 {
                    reader.read_audio_block(lba, out)?
                } else {
                    reader.read_audio(lba, out)?
                };
                Ok(Refill::new(
                    sectors,
                    Some(reader.stats().cache_misses - misses),
                ))
            })?;
            let after = reader.stats();
            let pool = &after.pool;
            println!(
                "  Block cache (limit {capacity}): {} hits, {} misses, {} peak buffer bytes",
                after.cache_hits - before.cache_hits,
                after.cache_misses - before.cache_misses,
                pool.peak_cache_bytes,
            );
            if args.reuse_buffer {
                println!(
                    "  {} peak spare buffer bytes, {} reuses",
                    pool.peak_spare_bytes,
                    pool.buffer_reuses - before.pool.buffer_reuses
                );
            }
        }
    }
    Ok(())
}

fn source_file(folder: &Path, span: &DiscSpan) -> Result<File> {
    let SectorSource::Bin { name, .. } = &span.source else {
        bail!("No BIN")
    };
    Ok(File::open(folder.join(name))?)
}

fn offset(span: &DiscSpan, lba: i64) -> u64 {
    let SectorSource::Bin { first_sector, .. } = span.source else {
        unreachable!()
    };
    (first_sector + (lba - span.start) as u64) * 2352
}

fn measure(
    label: &str,
    args: &Args,
    spans: &[&DiscSpan],
    audio: bool,
    read: &mut playback::ReadSectors<'_>,
) -> Result<()> {
    let mut seed = 12345_u64;
    let mut first = Vec::new();
    let mut bursts = Vec::new();
    let mut expected = vec![[0; 2352]; args.burst];
    let mut actual = expected.clone();
    let folder = args.cue.parent().context("Missing source folder")?;
    let mut inputs = spans
        .iter()
        .map(|span| source_file(folder, span))
        .collect::<Result<Vec<_>>>()?;
    for i in 0..args.seeks {
        let index = i % spans.len();
        let span = spans[index];
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let lba =
            span.start + (seed % ((span.end - span.start) as u64 - args.burst as u64 + 1)) as i64;
        let started = Instant::now();
        ensure!(
            read(lba, &mut actual[..1])?.sectors == 1,
            "Short sector read"
        );
        let seek = started.elapsed();
        if audio && args.burst > 1 {
            ensure!(
                read(lba + 1, &mut actual[1..])?.sectors == args.burst - 1,
                "Short audio read"
            );
        } else {
            for (n, sector) in actual.iter_mut().enumerate().skip(1) {
                ensure!(
                    read(lba + n as i64, std::slice::from_mut(sector))?.sectors == 1,
                    "Short sector read"
                );
            }
        }
        bursts.push(started.elapsed().as_secs_f64() * 1000.);
        first.push(seek.as_secs_f64() * 1000.);
        inputs[index].seek(SeekFrom::Start(offset(span, lba)))?;
        inputs[index].read_exact(expected.as_flattened_mut())?;
        ensure!(actual == expected, "{label} differs in burst at LBA {lba}");
    }
    first.sort_by(f64::total_cmp);
    bursts.sort_by(f64::total_cmp);
    let p95 = (args.seeks * 95).div_ceil(100) - 1;
    println!(
        "{label} {} matched, first p50 {:.4}, first p95 {:.4}, burst p95 {:.4}, max {:.4} ms",
        args.burst * args.seeks,
        first[args.seeks / 2],
        first[p95],
        bursts[p95],
        bursts[args.seeks - 1]
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha1::{Digest, Sha1};

    #[test]
    fn archive_only_selects_cdla() {
        let args =
            Args::try_parse_from(["compare", "disc.cue", "disc.cdla", "--cdla-only"]).unwrap();
        assert!(args.cdla_only);
    }

    #[test]
    fn chd_codec_overrides_require_creation() {
        for conflict in [vec!["--chd", "saved.chd"], vec!["--cdla-only"]] {
            let args = [
                "compare",
                "disc.cue",
                "disc.cdla",
                "--chd-codecs",
                "add-zstd",
            ];
            assert!(Args::try_parse_from(args.into_iter().chain(conflict)).is_err());
        }
    }

    #[test]
    fn compare_synthetic_audio_first_mode1_disc() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let folder = dir.path().join("source");
        std::fs::create_dir(&folder)?;
        let cue = concat!(
            "FILE \"raw.bin\" BINARY\n",
            "  TRACK 01 AUDIO\n    INDEX 01 00:00:00\n",
            "  TRACK 02 MODE1/2352\n    INDEX 00 00:04:00\n    INDEX 01 00:06:00\n",
            "  TRACK 03 AUDIO\n    INDEX 01 00:10:00\n"
        );
        // Distinct synthetic frames exercise address mapping, not disc mastering.
        let mut bytes = vec![0u8; 1050 * 2352];
        for (i, frame) in bytes.as_chunks_mut::<2352>().0.iter_mut().enumerate() {
            frame.fill((i % 251) as u8);
            frame[..4].copy_from_slice(&(i as u32).to_le_bytes());
        }
        let mut xml = String::from(r#"<datafile><game name="synthetic">"#);
        for (name, data) in [("test.cue", cue.as_bytes()), ("raw.bin", bytes.as_slice())] {
            std::fs::write(folder.join(name), data)?;
            xml.push_str(&format!(
                r#"<rom name="{name}" size="{}" sha1="{:x}"/>"#,
                data.len(),
                Sha1::digest(data)
            ));
        }
        let dat = dir.path().join("test.dat");
        std::fs::write(&dat, xml + "</game></datafile>")?;
        let archive = dir.path().join("disc.cdla");
        cda::Options {
            dat: Some(dat),
            ..Default::default()
        }
        .compress_manual(&folder, &archive)?;
        let mut args = Args {
            cue: folder.join("test.cue"),
            archives: vec![archive],
            chd: None,
            chd_codecs: None,
            save_chd: None,
            cdla_only: false,
            reuse_buffer: false,
            seeks: 32,
            burst: 16,
            passes: 2,
            check_all: true,
            playback: false,
            trace: None,
            frame_log: None,
            compare_refills: false,
            complete_burst: false,
            cache_blocks: vec![4],
        };
        let saved = dir.path().join("checked.chd");
        args.save_chd = Some(saved.clone());
        compare(args.clone())?;
        let original = std::fs::read(&saved)?;
        assert_eq!(&original[16..32], b"cdlzcdzlcdfl\0\0\0\0");
        for (selection, tags) in [
            (ChdCodecs::AddZstd, *b"cdlzcdzlcdflcdzs"),
            (ChdCodecs::ZstdOnly, *b"cdzs\0\0\0\0\0\0\0\0\0\0\0\0"),
        ] {
            let path = dir.path().join("variant.chd");
            let mut variant = args.clone();
            variant.chd_codecs = Some(selection);
            variant.save_chd = Some(path.clone());
            compare(variant)?;
            assert_eq!(&std::fs::read(&path)?[16..32], &tags);
            std::fs::remove_file(path)?;
        }
        assert!(compare(args.clone()).is_err());
        assert_eq!(std::fs::read(&saved)?, original);
        args.save_chd = None;
        args.chd = Some(saved);
        compare(args.clone())?;
        args.chd = None;
        args.compare_refills = true;
        assert!(compare(args.clone()).is_err());
        args.playback = true;
        args.complete_burst = true;
        args.check_all = false;
        args.cache_blocks = vec![0, 1, 4];
        compare(args.clone())?;
        args.playback = false;
        args.trace = Some(dir.path().join("trace.txt"));
        std::fs::write(args.trace.as_ref().unwrap(), "299\n300\n450\n750\n751\n5\n")?;
        let log = dir.path().join("frames.csv");
        std::fs::write(
            &log,
            "frame,trace_begin,trace_end,trace_run_begin\n0,1,2,1\n1,2,5,3\n",
        )?;
        args.frame_log = Some(log);
        compare(args.clone())?;
        let mut isolated = args.clone();
        isolated.cdla_only = true;
        isolated.reuse_buffer = true;
        assert!(compare(isolated.clone()).is_err());
        isolated.cache_blocks = vec![1, 4];
        isolated.check_all = true;
        compare(isolated)?;
        bytes[5 * 2352] ^= 1;
        std::fs::write(folder.join("raw.bin"), &bytes)?;
        args.passes = 1;
        assert!(
            compare(args.clone())
                .unwrap_err()
                .to_string()
                .contains("CDLA 1 cache=0 mismatch at LBA 5")
        );
        args.trace = None;
        args.frame_log = None;
        args.compare_refills = false;
        args.complete_burst = false;
        args.check_all = true;
        let rejected = dir.path().join("rejected.chd");
        args.save_chd = Some(rejected.clone());
        assert!(
            compare(args)
                .unwrap_err()
                .to_string()
                .contains("CDLA 1 mismatch at LBA 5")
        );
        assert!(!rejected.exists());
        Ok(())
    }
}
