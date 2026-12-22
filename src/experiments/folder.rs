//! Compare temporary streams for `analyze --trial`. Each stream uses the same
//! source manifest and is decoded and checked before the temporary file closes.
use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Seek, Write};
use std::path::Path;

use anyhow::{Result, ensure};
use sha2::{Digest, Sha256};

use super::audio;
use crate::archive;
use crate::sector::{Encoding, SIZE};
use crate::sector_plan::SectorPlan;

pub(crate) fn compare(
    plan: &SectorPlan,
    folder: &Path,
    names: &[String],
    report: &mut String,
    checkpoint: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    let manifest = archive::manifest_with_progress(folder, names, &mut |_| checkpoint())?;
    let mut trial =
        |plan: &SectorPlan, audio| measure(plan, folder, names, &manifest, audio, checkpoint);
    let baseline = trial(&SectorPlan::default(), false)?;
    let processed = trial(plan, false)?;
    writeln!(
        report,
        "\nTemporary Zstandard level {} trial (both restored and SHA-256 checked)",
        archive::COMPRESSION_LEVEL
    )?;
    writeln!(report, "  Original stream: {baseline} bytes")?;
    writeln!(
        report,
        "  Processed stream including tags: {processed} bytes"
    )?;
    writeln!(
        report,
        "  Bytes saved: {} ({:.2}%)",
        i128::from(baseline) - i128::from(processed),
        100.0 * (1.0 - processed as f64 / baseline as f64)
    )?;
    let sectors = names
        .iter()
        .flat_map(|name| plan.sectors(name))
        .filter(|&&t| t == Encoding::Audio)
        .count();
    if sectors == 0 {
        writeln!(
            report,
            "  Audio trial skipped: no complete CUE AUDIO sectors"
        )?;
    } else {
        let bytes = trial(plan, true)?;
        writeln!(
            report,
            "  Processed with FLAC -8 ({sectors} audio sectors, SHA-256 checked): {bytes} bytes"
        )?;
        writeln!(
            report,
            "  Additional bytes saved: {}",
            i128::from(processed) - i128::from(bytes)
        )?;
    }
    writeln!(
        report,
        "  Trial SHA-256 checks cover source files. DAT coverage is reported separately when requested."
    )?;
    Ok(())
}

// The sector-only trial must still use the original literal encoding
// for audio, including in a BIN that also has processed data sectors.
fn tags(plan: &SectorPlan, name: &str, encode_audio: bool) -> Option<Vec<Encoding>> {
    let mut tags = plan.sectors(name).to_vec();
    if !encode_audio {
        for tag in &mut tags {
            if *tag == Encoding::Audio {
                *tag = Encoding::Literal;
            }
        }
    }
    tags.iter().any(|&t| t != Encoding::Literal).then_some(tags)
}

// Poll on buffer refills so literal copies and FLAC runs can also stop mid-file.
struct TrialReader<'a, R> {
    input: R,
    checkpoint: &'a mut dyn FnMut() -> Result<()>,
}

impl<R: Read> Read for TrialReader<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        (self.checkpoint)().map_err(io::Error::other)?;
        self.input.read(buffer)
    }
}

fn measure(
    plan: &SectorPlan,
    folder: &Path,
    names: &[String],
    manifest: &str,
    include_audio: bool,
    checkpoint: &mut dyn FnMut() -> Result<()>,
) -> Result<u64> {
    checkpoint()?;
    let mut temp = tempfile::tempfile()?;
    let output = BufWriter::new(&mut temp);
    let mut encoder = zstd::Encoder::new(output, archive::COMPRESSION_LEVEL)?;
    encoder.include_checksum(true)?;
    encoder.write_all(&(manifest.len() as u64).to_le_bytes())?;
    encoder.write_all(manifest.as_bytes())?;
    for name in names {
        let file = File::open(folder.join(name))?;
        let length = file.metadata()?.len();
        let mut input = BufReader::with_capacity(
            32 * SIZE,
            TrialReader {
                input: file,
                checkpoint,
            },
        );
        let file_tags = tags(plan, name, include_audio);
        encoder.write_all(&length.to_le_bytes())?;
        encoder.write_all(&[u8::from(file_tags.is_some())])?;
        if let Some(tags) = file_tags {
            ensure!(
                tags.len() as u64 == length / SIZE as u64,
                "Changed length for {name:?}"
            );
            // Put the tag table together so long runs of a single mode compress well.
            let table: Vec<u8> = tags.iter().map(|tag| *tag as u8).collect();
            encoder.write_all(&table)?;
            let mut sector = [0; SIZE];
            for run in tags.chunk_by(|a, b| a == b) {
                let tag = run[0];
                if tag == Encoding::Audio {
                    audio::encode(&mut input, run.len() as u64 * SIZE as u64, &mut encoder)?;
                    continue;
                }
                for _ in run {
                    input.read_exact(&mut sector)?;
                    encoder.write_all(&sector[..tag.stored_len()])?;
                }
            }
        }
        // Unprocessed files and incomplete final sectors are always literal.
        io::copy(&mut input, &mut encoder)?;
    }
    encoder.finish()?.flush()?;
    let bytes = temp.metadata()?.len();
    temp.rewind()?;
    let input = zstd::Decoder::new(temp)?;
    let reader = BufReader::with_capacity(32 * SIZE, TrialReader { input, checkpoint });
    verify(reader, names, manifest, include_audio)?;
    Ok(bytes)
}

// Check the recorded tags independently of the original plan and CUE.
fn verify(
    mut input: impl Read,
    names: &[String],
    manifest: &str,
    include_audio: bool,
) -> Result<()> {
    let mut size = [0; 8];
    input.read_exact(&mut size)?;
    ensure!(
        u64::from_le_bytes(size) == manifest.len() as u64,
        "Trial manifest size changed"
    );
    let mut stored = vec![0; manifest.len()];
    input.read_exact(&mut stored)?;
    ensure!(stored == manifest.as_bytes(), "Trial manifest changed");
    let mut restored = String::new();
    for name in names {
        input.read_exact(&mut size)?;
        let mut remaining = u64::from_le_bytes(size);
        let mut flag = [0];
        input.read_exact(&mut flag)?;
        ensure!(flag[0] <= 1, "Invalid trial file flag");
        let mut hash = Sha256::new();
        if flag[0] == 1 {
            let mut tags = Vec::new();
            let count = remaining / SIZE as u64;
            (&mut input).take(count).read_to_end(&mut tags)?;
            ensure!(tags.len() as u64 == count, "Incomplete sector tags");
            let mut sector = [0; SIZE];
            for run in tags.chunk_by(|a, b| a == b) {
                let byte = run[0];
                let tag = match byte {
                    0 => Encoding::Literal,
                    1 => Encoding::Mode1,
                    2 => Encoding::Form1,
                    3 => Encoding::Form2,
                    4 if include_audio => {
                        audio::decode(&mut input, run.len() as u64 * SIZE as u64, &mut hash)?;
                        continue;
                    }
                    _ => anyhow::bail!("Unknown sector tag {byte}"),
                };
                for _ in run {
                    input.read_exact(&mut sector[..tag.stored_len()])?;
                    tag.rebuild(&mut sector);
                    hash.update(sector);
                }
            }
            remaining %= SIZE as u64;
        }
        let read = io::copy(&mut (&mut input).take(remaining), &mut hash)?;
        ensure!(read == remaining, "Truncated file {name:?}");
        writeln!(restored, "{:x} *disc/{name}", hash.finalize())?;
    }
    ensure!(input.read(&mut [0])? == 0, "Unexpected trial data");
    ensure!(
        restored == manifest,
        "Trial restoration failed SHA-256 comparison"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_tags_are_opt_in_even_in_a_shared_bin() {
        let mut plan = SectorPlan::default();
        plan.sectors_mut("a").push(Encoding::Audio);
        plan.sectors_mut("b")
            .extend([Encoding::Mode1, Encoding::Audio]);
        assert_eq!(tags(&plan, "a", false), None);
        assert_eq!(tags(&plan, "a", true), Some(vec![Encoding::Audio]));
        assert_eq!(
            tags(&plan, "b", false),
            Some(vec![Encoding::Mode1, Encoding::Literal])
        );
        assert_eq!(
            tags(&plan, "b", true),
            Some(vec![Encoding::Mode1, Encoding::Audio])
        );
        assert_eq!(plan.sectors("b"), &[Encoding::Mode1, Encoding::Audio]);
        assert_eq!(tags(&plan, "unplanned.bin", true), None);
    }

    #[test]
    fn unexpected_audio_tags_and_short_streams_fail() {
        let names = vec![String::from("sample.bin")];
        let mut bytes = Vec::from(0_u64.to_le_bytes());
        bytes.extend((SIZE as u64).to_le_bytes());
        bytes.extend([1, 4]);
        bytes.extend(10_u64.to_le_bytes());
        bytes.extend(b"short");
        let err = verify(&bytes[..], &names, "", false).unwrap_err();
        assert!(err.to_string().contains("Unknown sector tag"));
        let err = verify(&bytes[..], &names, "", true).unwrap_err();
        assert!(err.to_string().contains("Truncated audio stream"));
    }

    #[test]
    fn incorrect_tag_for_a_nonstandard_sector_fails_restoration() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let names = vec![String::from("sample.bin")];
        std::fs::write(folder.path().join(&names[0]), [0x55; SIZE])?;
        let manifest = archive::manifest_with_progress(folder.path(), &names, &mut |_| Ok(()))?;
        let mut plan = SectorPlan::default();
        plan.sectors_mut(&names[0]).push(Encoding::Form1);
        let error = measure(&plan, folder.path(), &names, &manifest, false, &mut || {
            Ok(())
        })
        .unwrap_err();
        assert!(error.to_string().contains("SHA-256"));
        Ok(())
    }

    #[test]
    fn trial_stops_during_literal_copy_and_retries() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let names = vec![String::from("raw.bin")];
        std::fs::write(folder.path().join(&names[0]), vec![42; 128 * SIZE])?;
        let manifest = archive::manifest_with_progress(folder.path(), &names, &mut |_| Ok(()))?;
        let plan = SectorPlan::default();
        let run = |check: &mut dyn FnMut() -> Result<()>| {
            measure(&plan, folder.path(), &names, &manifest, false, check)
        };
        let mut polls = 0;
        let stopped = run(&mut || {
            polls += 1;
            ensure!(polls < 3, "Analysis cancelled.");
            Ok(())
        });
        assert_eq!(stopped.unwrap_err().to_string(), "Analysis cancelled.");
        assert!(run(&mut || Ok(()))? > 0);
        Ok(())
    }

    #[test]
    fn truncated_and_unrecognized_tags_are_rejected() {
        let mut bytes = Vec::from(0_u64.to_le_bytes());
        bytes.extend((SIZE as u64).to_le_bytes());
        bytes.push(1);
        let names = vec![String::from("sample.bin")];
        assert!(verify(&bytes[..], &names, "", false).is_err());
        bytes.push(7);
        assert!(verify(&bytes[..], &names, "", false).is_err());
    }
}
