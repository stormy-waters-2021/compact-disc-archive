//! Correlate the host's paced CSV with the original, unfiltered trace.
use super::{DiscSpan, TrackMode, past_track_start};
use anyhow::{Context, Result, ensure};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

#[derive(Debug, PartialEq)]
pub(super) enum Phase {
    Outside,
    State(usize),
    Run(usize),
}

fn phases(input: impl BufRead, count: usize) -> Result<Vec<Phase>> {
    let mut lines = input.lines();
    let header = lines.next().context("Empty frame log")??;
    // The host writes only numeric fields, without quoting.
    let columns: Vec<_> = header.split(',').collect();
    let column = |name| {
        let mut matches = columns
            .iter()
            .enumerate()
            .filter_map(|(i, &s)| (s == name).then_some(i));
        let index = matches.next().with_context(|| format!("Missing {name}"))?;
        ensure!(matches.next().is_none(), "Duplicate {name}");
        Ok::<_, anyhow::Error>(index)
    };
    let frame = column("frame")?;
    let begin = column("trace_begin")?;
    let run = column("trace_run_begin")?;
    let end = column("trace_end")?;
    let mut result = Vec::with_capacity(count);
    let mut fields = Vec::new();
    for (i, line) in lines.enumerate() {
        let line = line?;
        fields.clear();
        for value in line.split(',') {
            fields.push(
                value
                    .parse::<i64>()
                    .with_context(|| format!("Invalid frame log row {i}"))?,
            );
        }
        ensure!(
            fields.len() == columns.len() && fields[frame] == i as i64,
            "Invalid frame log row {i}"
        );
        let start = usize::try_from(fields[begin])?;
        let split = usize::try_from(fields[run])?;
        let stop = usize::try_from(fields[end])?;
        ensure!(
            result.len() <= start && start <= split && split <= stop && stop <= count,
            "Invalid trace offsets at frame {i}"
        );
        result.resize_with(start, || Phase::Outside);
        result.resize_with(split, || Phase::State(i));
        result.resize_with(stop, || Phase::Run(i));
    }
    ensure!(!fields.is_empty(), "No frames in log");
    // Startup, between-frame and shutdown requests have no enclosing frame.
    result.resize_with(count, || Phase::Outside);
    Ok(result)
}

// Only adjacent trace entries can bound a run of frames without BIN reads.
fn sequential_gap(previous: Option<(i64, usize)>, lba: i64, frame: usize) -> Option<usize> {
    let (last_lba, last_frame) = previous?;
    (lba == last_lba + 1 && frame > last_frame + 1).then(|| frame - last_frame - 1)
}

pub(crate) struct FrameLog {
    pub(super) phases: Vec<Phase>,
    pub(super) resumes: Vec<usize>,
}

pub(crate) fn report_frames(path: &Path, spans: &[DiscSpan], requests: &[i64]) -> Result<FrameLog> {
    let phases = phases(BufReader::new(File::open(path)?), requests.len())?;
    let mut resumes = Vec::new();
    let mut previous_audio = None;
    for (i, (&lba, phase)) in requests.iter().zip(&phases).enumerate() {
        let span = &spans[spans.partition_point(|s| s.end <= lba)];
        let previous = previous_audio.take();
        if span.mode == TrackMode::Audio
            && let Phase::Run(frame) = phase
        {
            if let Some(idle) = sequential_gap(previous, lba, *frame) {
                resumes.push(i);
                println!(
                    "Trace offset {i}, frame {frame} retro_run, sequential audio at LBA {lba} after {idle} frames without BIN reads"
                );
            }
            previous_audio = Some((lba, *frame));
        }
        let seek = span.mode == TrackMode::Audio && (i == 0 || requests[i - 1] + 1 != lba);
        if !seek && !matches!(phase, Phase::State(_)) {
            continue;
        }
        let event = if !seek {
            "read"
        } else if past_track_start(span, lba) {
            "audio seek past track start"
        } else if span.index == Some(1) {
            "audio seek at track start"
        } else {
            "audio seek in pregap"
        };
        println!("Trace offset {i}, {phase}, {event} at LBA {lba}");
    }
    Ok(FrameLog { phases, resumes })
}

// A jump discards the buffer even if it lands inside the fetched range.
pub(super) fn refill_outcome(
    requests: &[i64],
    phases: &[Phase],
    offset: usize,
    filled: usize,
) -> String {
    let lba = requests[offset];
    let used = requests[offset..]
        .iter()
        .take(filled)
        .enumerate()
        .take_while(|&(i, &actual)| actual == lba + i as i64)
        .count();
    let next = offset + used;
    let outcome = match requests.get(next) {
        None => "trace ended".to_owned(),
        Some(&target) if target != lba + used as i64 => "jumped".to_owned(),
        Some(_) => format!("next sequential read at offset {next} ({})", phases[next]),
    };
    format!("used {used} of {filled} sectors, {outcome}")
}

impl std::fmt::Display for Phase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Outside => f.write_str("outside frames"),
            Self::State(frame) => write!(f, "frame {frame} state"),
            Self::Run(frame) => write!(f, "frame {frame} retro_run"),
        }
    }
}

#[test]
fn only_uninterrupted_reads_exhaust_a_seek_refill() {
    use Phase::*;
    let trace = [20, 21, 22, 21, 22];
    let phases = [State(1), Run(1), Run(2), Run(3), Outside];
    let outcome = |i, n| refill_outcome(&trace, &phases, i, n);
    assert_eq!(
        outcome(0, 1),
        "used 1 of 1 sectors, next sequential read at offset 1 (frame 1 retro_run)"
    );
    assert_eq!(
        outcome(0, 2),
        "used 2 of 2 sectors, next sequential read at offset 2 (frame 2 retro_run)"
    );
    assert_eq!(outcome(0, 4), "used 3 of 4 sectors, jumped");
    assert_eq!(outcome(3, 4), "used 2 of 4 sectors, trace ended");
}

#[test]
fn sequential_gaps_exclude_seeks_and_busy_frames() {
    let previous = Some((100, 10));
    assert_eq!(sequential_gap(previous, 101, 14), Some(3));
    assert_eq!(sequential_gap(previous, 101, 12), Some(1));
    assert_eq!(sequential_gap(previous, 101, 11), None);
    assert_eq!(sequential_gap(previous, 101, 10), None);
    assert_eq!(sequential_gap(previous, 102, 14), None);
    assert_eq!(sequential_gap(previous, 100, 14), None);
    assert_eq!(sequential_gap(None, 101, 14), None);
}

#[test]
fn state_and_run_ranges_preserve_unframed_reads() -> Result<()> {
    let csv = b"frame,trace_begin,trace_end,trace_run_begin\n0,1,3,2\n1,3,3,3\n2,4,5,4\n";
    use Phase::*;
    assert_eq!(
        phases(&csv[..], 6)?,
        [Outside, State(0), Run(0), Outside, Run(2), Outside]
    );
    Ok(())
}

#[test]
fn reject_ambiguous_or_inconsistent_frame_logs() {
    let header = "frame,trace_begin,trace_end,trace_run_begin\n";
    for rows in [
        "",
        "1,0,0,0",
        "0,1,2,0",
        "0,0,2,3",
        "0,0,4,0",
        "0,0,2,1\n1,1,3,1",
        "0,0,2",
        "0,-1,2,0",
    ] {
        assert!(phases(format!("{header}{rows}").as_bytes(), 3).is_err());
    }
    for csv in [
        "frame,trace_begin,trace_end\n0,0,2",
        "frame,trace_begin,trace_end,trace_run_begin,trace_end\n0,0,2,0,2",
    ] {
        assert!(phases(csv.as_bytes(), 3).is_err());
    }
}
