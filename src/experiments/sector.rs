//! Compare reversible layouts for non-audio sectors in `sector-trial`.
use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, ensure};

use crate::sector::{Encoding, SIZE, Sector};
use crate::{analysis, archive, disc};

const BLOCK: usize = 128;
const MAX_WINDOW: usize = u16::MAX as usize + 1;
const REFERENCE: u8 = 0x80;

#[derive(Default)]
struct Window {
    // HashMap's slice equality compares all payload bytes, including on collisions.
    seen: HashMap<Vec<u8>, u16>,
    // The decoder has its own dictionary populated entirely from decoded data.
    decoded: Vec<Vec<u8>>,
}

impl Window {
    fn encode(&mut self, tags: &[Encoding], raw: &[u8]) -> (Vec<u8>, usize) {
        let mut records = Vec::new();
        let mut bodies = Vec::new();
        let mut reused = 0;
        for (&tag, sector) in tags.iter().zip(raw.as_chunks::<SIZE>().0) {
            let (prefix, body) = sector[..tag.stored_len()].split_at(tag.header_len());
            let id = self.seen.get(body);
            records.push(tag as u8 | if id.is_some() { REFERENCE } else { 0 });
            records.extend_from_slice(prefix);
            if let Some(number) = id {
                records.extend_from_slice(&number.to_le_bytes());
                reused += 1;
            } else {
                self.seen.insert(body.to_vec(), self.seen.len() as u16);
                bodies.extend_from_slice(body);
            }
        }
        records.extend(bodies);
        (records, reused)
    }

    fn decode(&mut self, mut encoded: &[u8], count: usize) -> Result<Vec<u8>> {
        let mut table = Vec::with_capacity(count);
        for _ in 0..count {
            let mut byte = [0];
            encoded.read_exact(&mut byte)?;
            let tag = match byte[0] & !REFERENCE {
                0 => Encoding::Literal,
                1 => Encoding::Mode1,
                2 => Encoding::Form1,
                3 => Encoding::Form2,
                _ => anyhow::bail!("Unknown sector trial tag"),
            };
            let (header, rest) = encoded
                .split_at_checked(tag.header_len())
                .context("Short header")?;
            encoded = rest;
            let reference = if byte[0] & REFERENCE != 0 {
                let mut id = [0; 2];
                encoded.read_exact(&mut id)?;
                Some(u16::from_le_bytes(id))
            } else {
                None
            };
            table.push((tag, header, reference));
        }
        let mut output = Vec::with_capacity(count * SIZE);
        for (tag, header, reference) in table {
            let mut sector: Sector = [0; SIZE];
            sector[..header.len()].copy_from_slice(header);
            let body = &mut sector[header.len()..tag.stored_len()];
            if let Some(id) = reference {
                let prior = self.decoded.get(id as usize).context("Unknown reference")?;
                ensure!(prior.len() == body.len(), "Wrong reference length");
                body.copy_from_slice(prior);
            } else {
                encoded.read_exact(body)?;
                self.decoded.push(body.to_vec());
            }
            tag.rebuild(&mut sector);
            output.extend_from_slice(&sector);
        }
        ensure!(encoded.is_empty(), "Trailing sector trial bytes");
        Ok(output)
    }
}

fn compressed(bytes: &[u8]) -> Result<(usize, Vec<u8>)> {
    let stored = zstd::bulk::compress(bytes, archive::COMPRESSION_LEVEL)?;
    let decoded = zstd::bulk::decompress(&stored, bytes.len())?;
    ensure!(decoded == bytes, "Zstandard trial mismatch");
    Ok((stored.len(), decoded))
}

#[derive(Default)]
struct Totals {
    sectors: u64,
    reused: u64,
    blocks: usize,
    baseline: u64,
    split: u64,
    shared: u64,
    sample: Vec<u8>,
}

impl Totals {
    fn measure(
        &mut self,
        tags: &[Encoding],
        raw: &[u8],
        window: &mut Window,
        sample: bool,
    ) -> Result<()> {
        let mut plain: Vec<u8> = tags.iter().map(|tag| *tag as u8).collect();
        let mut headers = plain.clone();
        let mut bodies = Vec::new();
        for (&tag, sector) in tags.iter().zip(raw.as_chunks::<SIZE>().0) {
            let prefix = &sector[..tag.stored_len()];
            let (header, body) = prefix.split_at(tag.header_len());
            headers.extend_from_slice(header);
            bodies.extend_from_slice(body);
            plain.extend_from_slice(prefix);
        }
        headers.extend(bodies);
        let (shared, reused) = window.encode(tags, raw);
        let (size, decoded) = compressed(&shared)?;
        ensure!(
            window.decode(&decoded, tags.len())? == raw,
            "Reconstructed sector differs"
        );
        self.shared += size as u64;
        self.baseline += compressed(&plain)?.0 as u64;
        self.split += compressed(&headers)?.0 as u64;
        if sample && self.blocks.is_multiple_of(64) && self.blocks / 64 < 32 {
            self.sample.extend_from_slice(&plain);
        }
        self.sectors += tags.len() as u64;
        self.reused += reused as u64;
        self.blocks += 1;
        Ok(())
    }
}

// Use one trusted external tool only when explicitly requested. The XZ
// container carries a single LZMA2 stream and no original file name.
fn lzma2(tool: &Path, sample: &[u8]) -> Result<usize> {
    let tool = tool.canonicalize()?;
    let scratch = tempfile::tempdir()?;
    fs::write(scratch.path().join("sample.bin"), sample)?;
    let status = Command::new(&tool)
        .current_dir(scratch.path())
        .args(["a", "-txz", "-mx=5", "-mmt=1", "sample.xz", "sample.bin"])
        .output()?;
    ensure!(
        status.status.success(),
        "7-Zip failed to write the XZ sample"
    );
    let restored = Command::new(tool)
        .current_dir(scratch.path())
        .args(["x", "-so", "sample.xz"])
        .output()?;
    ensure!(
        restored.status.success() && restored.stdout == sample,
        "LZMA2 trial mismatch"
    );
    Ok(fs::metadata(scratch.path().join("sample.xz"))?.len() as usize)
}

/// Compare only complete, planned non-audio sectors. All sizes exclude
/// archive framing, file metadata and indexes. Never publish trial bytes.
pub fn sector_trial(
    folder: &Path,
    window_sectors: usize,
    seven_zip: Option<&Path>,
) -> Result<String> {
    ensure!(
        (1..=MAX_WINDOW).contains(&window_sectors) && window_sectors.is_multiple_of(BLOCK),
        "Choose a multiple of 128 from 128 through 65536 sectors"
    );
    let names = disc::files(folder)?;
    let plan = analysis::sector_plan(folder, &names, &mut || Ok(()))?;
    let mut totals = Totals::default();
    let mut buffer = vec![0; BLOCK * SIZE];
    for name in names {
        let tags = plan.sectors(&name);
        if tags.is_empty() {
            continue;
        }
        let mut input = BufReader::with_capacity(BLOCK * SIZE, File::open(folder.join(name))?);
        for run in tags.chunk_by(|a, b| (*a == Encoding::Audio) == (*b == Encoding::Audio)) {
            if run[0] == Encoding::Audio {
                input.seek(SeekFrom::Current((run.len() * SIZE) as i64))?;
                continue;
            }
            for group in run.chunks(window_sectors) {
                let mut window = Window::default();
                for block in group.chunks(BLOCK) {
                    let raw = &mut buffer[..block.len() * SIZE];
                    input.read_exact(raw)?;
                    totals.measure(block, raw, &mut window, seven_zip.is_some())?;
                }
            }
        }
    }
    ensure!(totals.sectors > 0, "No complete planned non-audio sectors");
    let mut report = format!(
        "Non-audio sectors: {}, reused payloads: {}, blocks: {}\nZstd bytes (128 sectors per block, no archive framing): regular {}, split {}, split with references {}\nReference window: {window_sectors} sectors. Reconstructed sectors matched input bytes.\n",
        totals.sectors, totals.reused, totals.blocks, totals.baseline, totals.split, totals.shared
    );
    if let Some(tool) = seven_zip {
        let sample = &totals.sample;
        writeln!(
            report,
            "Sample bytes: {}, Zstd {}, LZMA2/XZ {} (both byte-checked)",
            sample.len(),
            compressed(sample)?.0,
            lzma2(tool, sample)?
        )?;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn decoder_rejects_missing_wrong_size_and_truncated_references() {
        let mut window = Window::default();
        assert!(window.decode(&[REFERENCE, 0, 0], 1).is_err());
        window.decoded.push(vec![0; 2048]);
        assert!(window.decode(&[REFERENCE, 0, 0], 1).is_err());
        assert!(window.decode(&[REFERENCE, 0], 1).is_err());
        assert!(window.decode(&[1, 0], 1).is_err());
        assert!(window.decode(&[0, 1], 1).is_err());
    }

    #[test]
    fn same_body_different_headers_and_literal_exceptions_round_trip() -> Result<()> {
        let mut first = [0x11; SIZE];
        first[15] = 1;
        Encoding::Mode1.rebuild(&mut first);
        let mut next = first;
        next[14] ^= 1;
        Encoding::Mode1.rebuild(&mut next);
        let mut damaged = first;
        damaged[2200] ^= 1;
        let mut window = Window::default();
        let (a, _) = window.encode(&[Encoding::Mode1], &first);
        assert_eq!(window.decode(&a, 1)?, first);
        let raw = [next, damaged, damaged].concat();
        let (b, hits) = window.encode(
            &[Encoding::Mode1, Encoding::Literal, Encoding::Literal],
            &raw,
        );
        assert_eq!(hits, 2);
        assert_eq!(window.decode(&b, 3)?, raw);
        Ok(())
    }
}
