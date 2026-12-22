//! Synchronous sector requests. A discontinuity discards pending audio,
//! even when the target happens to be inside the previous refill.
use super::{DiscSpan, TrackMode, offset, source_file};
use anyhow::{Context, Result, ensure};
use std::collections::HashSet;
use std::fmt::Write;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::{Duration, Instant};

#[path = "frames.rs"]
mod frames;
pub(super) use frames::report_frames;

type Sector = [u8; 2352];
pub(super) type ReadSectors<'a> = dyn FnMut(i64, &mut [Sector]) -> Result<Refill> + 'a;

pub(super) struct Refill {
    pub sectors: usize,
    // CHD doesn't expose the CDLA block counters.
    misses: Option<u64>,
}

impl Refill {
    pub(super) fn new(sectors: usize, misses: Option<u64>) -> Self {
        Self { sectors, misses }
    }
}

pub(super) fn requests(spans: &[DiscSpan], trace: Option<&Path>) -> Result<Vec<i64>> {
    let mut requests = Vec::new();
    if let Some(path) = trace {
        for (i, line) in BufReader::new(File::open(path)?).lines().enumerate() {
            ensure!(i < 1_000_000, "Trace exceeds one million requests");
            let lba = line?
                .trim()
                .parse::<i64>()
                .with_context(|| format!("Invalid LBA on line {}", i + 1))?;
            ensure!(
                lba >= spans[0].start && lba < spans.last().unwrap().end,
                "LBA {lba} outside disc on line {}",
                i + 1
            );
            requests.push(lba);
        }
        ensure!(!requests.is_empty(), "Empty trace");
    } else {
        for span in spans {
            // Cross each index in order. Include unaligned seeks and short
            // rewinds so some speculative reads will be discarded.
            let start = span.start;
            let end = span.end;
            requests.extend(start..end.min(start + 97));
            if end - start > 256 {
                let mid = start + (end - start) / 2;
                requests.extend(mid..mid + 43);
                requests.extend(mid + 12..mid + 86);
            }
            requests.extend(start.max(end - 9)..end);
        }
    }
    Ok(requests)
}

// INDEX 00 is a stored pregap. Later indexes still belong to the same track.
fn past_track_start(span: &DiscSpan, lba: i64) -> bool {
    match span.index {
        None | Some(0) => false,
        Some(1) => lba > span.start,
        Some(_) => true,
    }
}

pub(super) fn describe(spans: &[DiscSpan], requests: &[i64]) -> String {
    let mut audio = 0;
    let mut starts = 0;
    let mut interior = 0;
    let mut seeks = Vec::new();
    let mut next = None;
    for &lba in requests {
        let span = &spans[spans.partition_point(|s| s.end <= lba)];
        if span.mode == TrackMode::Audio {
            audio += 1;
            if next != Some(lba) {
                seeks.push(lba);
                if past_track_start(span, lba) {
                    interior += 1;
                } else if span.index == Some(1) {
                    starts += 1;
                }
            }
        }
        next = Some(lba + 1);
    }
    let count = seeks.len();
    seeks.sort_unstable();
    seeks.dedup();
    format!(
        "{} requests, {audio} audio, {count} audio seeks to {} distinct {} ({starts} at track start, {interior} after, {} in pregaps)",
        requests.len(),
        seeks.len(),
        if seeks.len() == 1 { "LBA" } else { "LBAs" },
        count - starts - interior
    )
}

// Charge subsequent calls needed to serve the original seek request, even
// when a short first read defers some decoding to another frame.
struct SeekWindow {
    offset: usize,
    requested: usize,
    consumed: usize,
    first_fill: usize,
    first_misses: Option<u64>,
    total_misses: u64,
    calls: usize,
    elapsed: Duration,
    run_time: RunTime,
}

// Frame numbers in a validated log are ordered. Only reader calls made
// during retro_run contribute to the peak, even on a restore frame.
#[derive(Default)]
struct RunTime {
    current: Option<usize>,
    elapsed: Duration,
    peak: Option<(usize, Duration)>,
    misses: u64,
    peak_misses: u64,
}

impl RunTime {
    fn record(&mut self, phase: &frames::Phase, elapsed: Duration, misses: u64) {
        let frames::Phase::Run(frame) = *phase else {
            return;
        };
        if self.current != Some(frame) {
            self.current = Some(frame);
            self.elapsed = Duration::ZERO;
            self.misses = 0;
        }
        self.misses += misses;
        self.peak_misses = self.peak_misses.max(self.misses);
        self.elapsed += elapsed;
        if self.peak.is_none_or(|(_, best)| self.elapsed > best) {
            self.peak = Some((frame, self.elapsed));
        }
    }
}

#[test]
fn peak_sums_calls_per_run_and_keeps_the_first_tie() {
    use frames::Phase::*;
    let mut time = RunTime::default();
    let ns = Duration::from_nanos;
    time.record(&Outside, ns(100), 10);
    time.record(&State(1), ns(100), 10);
    assert_eq!(time.peak, None);
    assert_eq!(time.peak_misses, 0);
    time.record(&Run(1), ns(5), 1);
    time.record(&Run(2), ns(3), 0);
    time.record(&Run(2), ns(4), 1);
    time.record(&Run(4), ns(7), 1);
    time.record(&Run(4), ns(0), 1);
    assert_eq!(time.peak, Some((2, ns(7))));
    assert_eq!(time.peak_misses, 2);
}

pub(super) enum Burst {
    Rolling(usize),
    Fixed(usize),
}

pub(super) fn measure(
    label: &str,
    folder: &Path,
    spans: &[DiscSpan],
    requests: &[i64],
    burst: Burst,
    frame_log: Option<&frames::FrameLog>,
    read: &mut ReadSectors<'_>,
) -> Result<String> {
    let mut inputs = spans
        .iter()
        .map(|span| source_file(folder, span).map(BufReader::new))
        .collect::<Result<Vec<_>>>()?;
    let (Burst::Rolling(capacity) | Burst::Fixed(capacity)) = burst;
    let mut remaining = 0;
    let mut buffer = vec![[0; 2352]; capacity];
    let mut pending = buffer[..0].iter();
    let mut next = None;
    let mut data = Vec::new();
    let mut refills = Vec::new();
    let mut seeks = Vec::new();
    let mut fetched = 0;
    let mut short_refills = 0;
    let mut short_seeks = 0;
    let mut interior_seeks = Vec::new();
    let mut short_interior = 0;
    let mut total = Duration::ZERO;
    let mut windows = Vec::new();
    let mut active: Option<SeekWindow> = None;
    let mut resumes = frame_log.map_or(&[][..], |log| log.resumes.as_slice());
    let mut buffered = Vec::with_capacity(resumes.len());
    for (offset_index, &lba) in requests.iter().enumerate() {
        // Sample before a refill can hide an empty buffer at resume.
        if resumes.first() == Some(&offset_index) {
            buffered.push(pending.len());
            resumes = &resumes[1..];
        }
        let i = spans.partition_point(|s| s.end <= lba);
        let span = &spans[i];
        let seek = next != Some(lba);
        if seek || pending.len() == 0 {
            let audio = span.mode == TrackMode::Audio;
            // A jump abandons the old burst even if it lands exactly where
            // the previous short refill ended with sectors still buffered.
            let count = if !seek && remaining > 0 {
                remaining
            } else if audio {
                capacity.min((span.end - lba).try_into()?)
            } else {
                1
            };
            let started = Instant::now();
            let Refill {
                sectors: filled,
                misses,
            } = read(lba, &mut buffer[..count])?;
            let elapsed = started.elapsed();
            ensure!((1..=count).contains(&filled), "Invalid refill at LBA {lba}");
            if matches!(burst, Burst::Fixed(_)) {
                remaining = count - filled;
            }
            total += elapsed;
            if let Some(log) = frame_log {
                if seek {
                    windows.extend(active.take());
                    if audio {
                        active = Some(SeekWindow {
                            offset: offset_index,
                            requested: count,
                            consumed: 0,
                            first_fill: filled,
                            first_misses: misses,
                            total_misses: 0,
                            calls: 0,
                            elapsed: Duration::ZERO,
                            run_time: RunTime::default(),
                        });
                    }
                }
                if let Some(window) = &mut active
                    && window.consumed < window.requested
                {
                    window.calls += 1;
                    let misses = misses.unwrap_or_default();
                    window.total_misses += misses;
                    window.elapsed += elapsed;
                    window
                        .run_time
                        .record(&log.phases[offset_index], elapsed, misses);
                }
            }
            if audio {
                // The request already stops at the index boundary.
                if filled < count {
                    short_refills += 1;
                    if seek {
                        short_seeks += 1;
                    }
                }
                refills.push((elapsed, lba));
                if seek {
                    seeks.push((elapsed, lba));
                    if past_track_start(span, lba) {
                        interior_seeks.push((elapsed, lba));
                        short_interior += usize::from(filled < count);
                    }
                }
            } else {
                data.push((elapsed, lba));
            }
            fetched += filled;
            pending = buffer[..filled].iter();
        }
        if let Some(window) = &mut active
            && window.consumed < window.requested
        {
            window.consumed += 1;
        }
        let source = &mut inputs[i];
        if seek || lba == span.start {
            source.seek(SeekFrom::Start(offset(span, lba)))?;
        }
        let mut expected = [0; 2352];
        source.read_exact(&mut expected)?;
        ensure!(
            pending.next() == Some(&expected),
            "{label} mismatch at LBA {lba}"
        );
        next = Some(lba + 1);
    }
    let mut report = String::new();
    if let Some(log) = frame_log {
        let phases = &log.phases;
        for (&i, remaining) in log.resumes.iter().zip(buffered) {
            writeln!(
                report,
                "{label} sequential resume at offset {i} ({}), LBA {}, buffered sectors {remaining}",
                phases[i], requests[i]
            )?;
        }
        let mut targets = HashSet::new();
        let mut repeats = 0;
        let mut cached_first = 0;
        let mut cached_span = 0;
        let mut measured = 0;
        let mut multiple = 0;
        let mut same_frame = 0;
        for window in windows.into_iter().chain(active) {
            let i = window.offset;
            let outcome = frames::refill_outcome(requests, phases, i, window.first_fill);
            write!(
                report,
                "{label} seek at offset {i} ({}), LBA {}, requested {}, {outcome}, initial span {} sectors, reader calls {}, {} ns",
                phases[i],
                requests[i],
                window.requested,
                window.consumed,
                window.calls,
                window.elapsed.as_nanos()
            )?;
            if let Some(first) = window.first_misses {
                measured += 1;
                multiple += usize::from(window.total_misses > 1);
                same_frame += usize::from(window.run_time.peak_misses > 1);
                // A previous sequential read through this LBA isn't a seek.
                if !targets.insert(requests[i]) {
                    repeats += 1;
                    cached_first += usize::from(first == 0);
                    cached_span += usize::from(window.total_misses == 0);
                }
                write!(
                    report,
                    ", block misses {first} on first call, {} in span",
                    window.total_misses
                )?;
            }
            match window.run_time.peak {
                Some((frame, elapsed)) => writeln!(
                    report,
                    ", peak retro_run reader time {} ns at frame {frame}",
                    elapsed.as_nanos()
                )?,
                None => writeln!(report, ", no retro_run reader calls")?,
            }
        }
        if repeats > 0 {
            writeln!(
                report,
                "{label} {repeats} repeated audio seeks, first calls without misses {cached_first}, initial spans without misses {cached_span}"
            )?;
        }
        if measured > 0 {
            writeln!(
                report,
                "{label} audio seeks {measured}, initial spans with multiple block misses {multiple}, with multiple misses in one retro_run frame {same_frame}"
            )?;
        }
    }
    write!(
        report,
        "{label} {} matched, {} discarded, {:.3} ms total reader time, data {}, audio refills {}, audio seeks {}, {short_refills} short refills ({short_seeks} on seeks), seeks past track start {}, {short_interior} short",
        requests.len(),
        fetched - requests.len(),
        total.as_secs_f64() * 1000.,
        latency(data),
        latency(refills),
        latency(seeks),
        latency(interior_seeks)
    )?;
    Ok(report)
}

fn latency(mut times: Vec<(Duration, i64)>) -> String {
    if times.is_empty() {
        return "0".to_owned();
    }
    times.sort_unstable();
    let n = times.len();
    let percentile = |p: usize| times[(n * p).div_ceil(100) - 1].0.as_secs_f64() * 1000.;
    let (worst, lba) = times[n - 1];
    let slow = n - times.partition_point(|&(time, _)| time < Duration::from_millis(1));
    format!(
        "{n} (p95 {:.4}, p99 {:.4}, max {:.4} ms at LBA {lba}, {slow} >= 1 ms)",
        percentile(95),
        percentile(99),
        worst.as_secs_f64() * 1000.
    )
}

#[test]
fn latency_reports_outliers_separately_from_typical_reads() {
    let mut samples = vec![(Duration::from_micros(100), 0); 98];
    samples.push((Duration::from_millis(2), -2));
    samples.push((Duration::from_millis(1), 1));
    assert_eq!(
        latency(samples),
        "100 (p95 0.1000, p99 1.0000, max 2.0000 ms at LBA -2, 2 >= 1 ms)"
    );
}

#[cfg(test)]
fn test_span(start: i64, end: i64, index: u8, mode: TrackMode) -> DiscSpan {
    DiscSpan {
        start,
        end,
        track: 1,
        index: Some(index),
        mode,
        source: cda::SectorSource::Bin {
            name: "disc.bin".to_owned(),
            first_sector: (start + 2) as u64,
        },
    }
}

#[test]
fn audio_seeks_count_discontinuities_even_when_targets_repeat() {
    let spans = [
        test_span(-2, 3, 1, TrackMode::Mode2),
        test_span(3, 8, 1, TrackMode::Audio),
    ];
    // Sequential entry into audio is a refill, but not a seek.
    assert_eq!(
        describe(&spans, &[2, 3, 5, 6, 5, 0, 4]),
        "7 requests, 5 audio, 3 audio seeks to 2 distinct LBAs (0 at track start, 3 after, 0 in pregaps)"
    );
}

#[test]
fn later_index_boundaries_are_inside_the_audio_track() {
    let spans = [
        test_span(-2, 0, 0, TrackMode::Audio),
        test_span(0, 4, 1, TrackMode::Audio),
        test_span(4, 8, 2, TrackMode::Audio),
    ];
    assert_eq!(
        describe(&spans, &[0, 4, -1, 0, 3, 4, 0]),
        "7 requests, 7 audio, 5 audio seeks to 4 distinct LBAs (2 at track start, 2 after, 1 in pregaps)"
    );
}

#[test]
fn trace_rewinds_discard_audio_and_never_cross_an_index() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("trace.txt");
    let spans = [
        test_span(-2, 0, 0, TrackMode::Audio),
        test_span(0, 8, 1, TrackMode::Audio),
    ];
    for text in ["", "0\n-3", "8", "bad"] {
        std::fs::write(&path, text)?;
        assert!(requests(&spans, Some(&path)).is_err());
    }
    std::fs::write(&path, "-2\r\n-1\n0\n2\n3\n1\n7")?;
    let trace = requests(&spans, Some(&path))?;
    assert_eq!(
        describe(&spans, &[-2, -1, 0, 2, 3, 2]),
        "6 requests, 6 audio, 3 audio seeks to 2 distinct LBAs (0 at track start, 2 after, 1 in pregaps)"
    );
    let bytes: Vec<_> = (0u8..10).flat_map(|i| [i; 2352]).collect();
    std::fs::write(dir.path().join("disc.bin"), bytes)?;
    let csv = dir.path().join("frames.csv");
    std::fs::write(
        &csv,
        "frame,trace_begin,trace_end,trace_run_begin\n0,0,1,0\n1,1,1,1\n2,1,4,1\n3,4,4,4\n4,4,7,4\n",
    )?;
    let log = report_frames(&csv, &spans, &trace)?;
    assert_eq!(log.resumes, [1, 4]);
    let mut calls = Vec::new();
    let full = measure(
        "test",
        dir.path(),
        &spans,
        &trace,
        Burst::Rolling(4),
        Some(&log),
        &mut |lba, out| {
            calls.push((lba, out.len()));
            for (i, sector) in out.iter_mut().enumerate() {
                sector.fill((lba + 2) as u8 + i as u8);
            }
            Ok(Refill::new(out.len(), None))
        },
    )?;
    assert!(full.contains("0 short refills (0 on seeks), seeks past track start 3 ("));
    assert!(full.ends_with(", 0 short"));
    assert!(!full.contains("block misses"));
    assert!(full.contains("LBA -1, buffered sectors 1"));
    assert!(full.contains("LBA 3, buffered sectors 3"));
    assert!(full.contains("initial span 2 sectors, reader calls 1,"));
    assert_eq!(calls, [(-2, 2), (0, 4), (2, 4), (1, 4), (7, 1)]);
    for invalid in [0, 3] {
        let error = measure(
            "bad",
            dir.path(),
            &spans,
            &trace,
            Burst::Rolling(4),
            None,
            &mut |_, _| Ok(Refill::new(invalid, None)),
        )
        .unwrap_err();
        assert!(error.to_string().contains("Invalid refill"));
    }
    let mut calls = Vec::new();
    let short = measure(
        "short",
        dir.path(),
        &spans,
        &trace,
        Burst::Rolling(4),
        Some(&log),
        &mut |lba, out| {
            calls.push(lba);
            out[0].fill((lba + 2) as u8);
            Ok(Refill::new(1, Some(1)))
        },
    )?;
    assert!(short.contains("5 short refills (3 on seeks), seeks past track start 3 ("));
    assert!(short.ends_with(", 2 short"));
    assert_eq!(
        short
            .matches("block misses 1 on first call, 2 in span")
            .count(),
        2
    );
    assert_eq!(short.matches("buffered sectors 0").count(), 2);
    assert!(short.contains(
        "initial spans with multiple block misses 2, with multiple misses in one retro_run frame 0"
    ));
    assert_eq!(
        short
            .matches("initial span 2 sectors, reader calls 2")
            .count(),
        2
    );
    assert_eq!(calls, trace);

    // A third one-sector read is outside the original two-sector request.
    let trace = [0, 1, 2, 3, 4, 5, 6];
    let log = report_frames(&csv, &spans, &trace)?;
    let sequential = measure(
        "limited",
        dir.path(),
        &spans,
        &trace,
        Burst::Rolling(2),
        Some(&log),
        &mut |lba, out| {
            out[0].fill((lba + 2) as u8);
            Ok(Refill::new(1, Some(u64::from(lba != 0))))
        },
    )?;
    assert!(sequential.contains("initial span 2 sectors, reader calls 2,"));
    assert!(sequential.contains("block misses 0 on first call, 1 in span"));
    Ok(())
}

#[test]
fn repeated_seeks_distinguish_cached_first_calls_from_cached_spans() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let spans = [test_span(0, 8, 1, TrackMode::Audio)];
    std::fs::write(dir.path().join("disc.bin"), [0; 10 * 2352])?;
    let trace = [0, 1, 1, 2, 0, 1, 0, 1];
    let csv = dir.path().join("frames.csv");
    std::fs::write(
        &csv,
        "frame,trace_begin,trace_run_begin,trace_end\n0,0,0,8\n",
    )?;
    let log = report_frames(&csv, &spans, &trace)?;
    // The seek to 1 is new despite reading it sequentially. Both returns
    // to 0 hit on the first call, but the first return misses on follow-up.
    let mut misses = [1, 1, 0, 0, 0, 1, 0, 0].into_iter();
    let report = measure(
        "test",
        dir.path(),
        &spans,
        &trace,
        Burst::Rolling(2),
        Some(&log),
        &mut |_, _| Ok(Refill::new(1, misses.next())),
    )?;
    assert!(report.contains(
        "2 repeated audio seeks, first calls without misses 2, initial spans without misses 1"
    ));
    assert!(report.contains(
        "initial spans with multiple block misses 1, with multiple misses in one retro_run frame 1"
    ));
    Ok(())
}

#[test]
fn fixed_bursts_reset_on_jumps_and_stop_at_index_ends() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let spans = [test_span(0, 8, 1, TrackMode::Audio)];
    std::fs::write(dir.path().join("disc.bin"), [0; 10 * 2352])?;
    let mut calls = Vec::new();
    // Skip the second buffered sector, then split a fresh burst three ways.
    let report = measure(
        "fixed",
        dir.path(),
        &spans,
        &[0, 2, 3, 4, 5, 6, 7],
        Burst::Fixed(4),
        None,
        &mut |lba, out| {
            calls.push((lba, out.len()));
            Ok(Refill::new(
                match lba {
                    0 => 2,
                    2 | 3 => 1,
                    _ => out.len(),
                },
                None,
            ))
        },
    )?;
    assert_eq!(calls, [(0, 4), (2, 4), (3, 3), (4, 2), (6, 2)]);
    assert!(report.contains("7 matched, 1 discarded"));
    Ok(())
}
