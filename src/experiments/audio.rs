//! Bounded FLAC streams for the temporary folder trial.
use std::io::{Read, Write};

use anyhow::{Context, Result, ensure};

use crate::{audio::flac, blocks::MAX_BYTES, pcm};

// A run can span a whole disc. Use the same block limit in both directions.
fn chunks(length: u64) -> impl Iterator<Item = usize> {
    (0..length)
        .step_by(MAX_BYTES)
        .map(move |start| (length - start).min(MAX_BYTES as u64) as usize)
}

pub(super) fn encode(input: &mut impl Read, length: u64, output: &mut impl Write) -> Result<()> {
    for len in chunks(length) {
        let mut raw = vec![0; len];
        input.read_exact(&mut raw)?;
        output.write_all(&flac::encode(&raw, 8)?)?;
    }
    Ok(())
}

pub(super) fn decode(input: &mut impl Read, length: u64, output: &mut impl Write) -> Result<()> {
    for len in chunks(length) {
        let mut size = [0; 8];
        input.read_exact(&mut size)?;
        let bytes = u64::from_le_bytes(size);
        ensure!(bytes <= 2 * MAX_BYTES as u64, "Oversized FLAC stream");
        let mut stream = vec![0; bytes as usize];
        input
            .read_exact(&mut stream)
            .context("Truncated audio stream")?;
        output.write_all(&pcm::flac(&stream, len)?)?;
    }
    Ok(())
}
