//! Independent recovery data. Repair always writes a new copy.
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use anyhow::{Result, ensure};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use crate::{ArchiveStage, Options, new_output_parent};

use ArchiveStage::{
    CheckingProtection, ComputingParity, HashingArchive, Publishing, Rebuilding, VerifyingArchive,
};

mod double;

type Progress<'a> = dyn FnMut(ArchiveStage, u64, u64) -> Result<()> + 'a;

const PIECE: usize = 256 * 1024;
const STRIPE: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProtectionLevel {
    Single = 1,
    Double = 2,
}

impl ProtectionLevel {
    // Byte 4 counts parity pieces per stripe. Double parity repeats this
    // header on each record so a surviving record can stand alone.
    const fn header(self) -> [u8; 8] {
        let mut bytes = *b"CDLP\0\r\n\x1a";
        bytes[4] = self as u8;
        bytes
    }

    fn read(source: &mut File) -> Result<Option<Self>> {
        let mut header = [0; 8];
        source.read_exact(&mut header)?;
        Ok([Self::Single, Self::Double]
            .into_iter()
            .find(|level| level.header() == header))
    }

    fn write(
        self,
        source: &mut File,
        dest: &mut impl Write,
        progress: &mut Progress<'_>,
    ) -> Result<()> {
        match self {
            Self::Single => write_single(source, dest, progress),
            Self::Double => double::write(source, dest, progress),
        }
    }
}

fn xor(target: &mut [u8], piece: &[u8]) {
    for (dest, byte) in target.iter_mut().zip(piece) {
        *dest ^= byte;
    }
}

fn checksum(
    file: &mut File,
    length: u64,
    stage: ArchiveStage,
    progress: &mut Progress<'_>,
) -> Result<[u8; 32]> {
    file.rewind()?;
    let mut hash = Sha256::new();
    progress(stage, 0, length)?;
    let mut buffer = vec![0; PIECE];
    let mut done = 0;
    while done < length {
        let n = (length - done).min(PIECE as u64) as usize;
        file.read_exact(&mut buffer[..n])?;
        hash.update(&buffer[..n]);
        done += n as u64;
        progress(stage, done, length)?;
    }
    Ok(hash.finalize().into())
}

fn write_single(
    source: &mut File,
    dest: &mut impl Write,
    progress: &mut Progress<'_>,
) -> Result<()> {
    let length = source.metadata()?.len();
    let mut hash = Sha256::new();
    let mut emit = |bytes: &[u8]| {
        hash.update(bytes);
        dest.write_all(bytes)
    };
    emit(&ProtectionLevel::Single.header())?;
    emit(&length.to_le_bytes())?;
    let mut buffer = vec![0; PIECE];
    let mut remaining = length;
    progress(ComputingParity, 0, length)?;
    while remaining > 0 {
        let mut parity = vec![0; remaining.min(PIECE as u64) as usize];
        for _ in 0..STRIPE {
            if remaining == 0 {
                break;
            }
            let n = remaining.min(PIECE as u64) as usize;
            let piece = &mut buffer[..n];
            source.read_exact(piece)?;
            emit(&Sha256::digest(&*piece))?;
            xor(&mut parity, piece);
            remaining -= n as u64;
            progress(ComputingParity, length - remaining, length)?;
        }
        emit(&parity)?;
    }
    dest.write_all(&hash.finalize())?;
    Ok(())
}

impl Options {
    /// Keep the original unchanged during verification and parity creation.
    pub fn protect(&self, input: &Path, output: &Path) -> Result<()> {
        self.protect_cancellable(input, output, ProtectionLevel::Single, |_, _, _| Ok(()))
    }

    /// Write independent XOR and weighted parity records for each stripe.
    pub fn protect_double(&self, input: &Path, output: &Path) -> Result<()> {
        self.protect_cancellable(input, output, ProtectionLevel::Double, |_, _, _| Ok(()))
    }

    /// Progress counts bytes per stage and verification restarts for each disc.
    /// Return an error through Publishing to discard the staged output.
    pub fn protect_cancellable(
        &self,
        input: &Path,
        output: &Path,
        level: ProtectionLevel,
        mut progress: impl FnMut(ArchiveStage, u64, u64) -> Result<()>,
    ) -> Result<()> {
        ensure!(
            output
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("cdlap")),
            "Choose a new .cdlap file."
        );
        let mut temporary = NamedTempFile::new_in(new_output_parent(output)?)?;
        self.verify_for_protection(input, &mut |done, total| {
            progress(VerifyingArchive, done, total)
        })?;
        level.write(
            &mut File::open(input)?,
            temporary.as_file_mut(),
            &mut progress,
        )?;
        progress(Publishing, 0, 0)?;
        temporary.persist_noclobber(output)?;
        Ok(())
    }

    /// Verify the archive and compare the whole sidecar to freshly generated parity.
    pub fn check_protection(&self, input: &Path, protection: &Path) -> Result<()> {
        self.check_protection_cancellable(input, protection, |_, _, _| Ok(()))
    }

    pub fn check_protection_cancellable(
        &self,
        input: &Path,
        protection: &Path,
        mut progress: impl FnMut(ArchiveStage, u64, u64) -> Result<()>,
    ) -> Result<()> {
        let mut sidecar = File::open(protection)?;
        let level = ProtectionLevel::read(&mut sidecar)?
            .ok_or_else(|| anyhow::anyhow!("Invalid CDLAP header or protection level"))?;
        self.verify_for_protection(input, &mut |done, total| {
            progress(VerifyingArchive, done, total)
        })?;
        let mut source = File::open(input)?;
        // Stream the canonical encoding into SHA-256 without writing another sidecar.
        let mut expected = Sha256::new();
        level.write(&mut source, &mut expected, &mut progress)?;
        let length = sidecar.metadata()?.len();
        ensure!(
            checksum(&mut sidecar, length, CheckingProtection, &mut progress)?
                == expected.finalize()[..],
            "Protection file differs from freshly generated parity"
        );
        Ok(())
    }

    /// Reconstruct damaged pieces using single or double parity, then verify all discs.
    pub fn recover(&self, input: &Path, protection: &Path, output: &Path) -> Result<usize> {
        self.recover_with_expected_sha256(input, protection, output, None)
    }

    /// Optionally check the complete reconstructed archive against an independently
    /// saved SHA-256 before publishing the verified copy.
    pub fn recover_with_expected_sha256(
        &self,
        input: &Path,
        protection: &Path,
        output: &Path,
        expected_sha256: Option<[u8; 32]>,
    ) -> Result<usize> {
        self.recover_cancellable(input, protection, output, expected_sha256, |_, _, _| Ok(()))
    }

    /// Cancellation remains available during verification of the rebuilt copy.
    pub fn recover_cancellable(
        &self,
        input: &Path,
        protection: &Path,
        output: &Path,
        expected_sha256: Option<[u8; 32]>,
        mut progress: impl FnMut(ArchiveStage, u64, u64) -> Result<()>,
    ) -> Result<usize> {
        let mut temporary = NamedTempFile::new_in(new_output_parent(output)?)?;
        let mut source = File::open(input)?;
        let mut sidecar = File::open(protection)?;
        let level = ProtectionLevel::read(&mut sidecar)?;
        let dest = temporary.as_file_mut();
        let repaired = if level == Some(ProtectionLevel::Single) {
            recover_single(
                &mut source,
                &mut sidecar,
                dest,
                expected_sha256,
                &mut progress,
            )?
        } else {
            // Even if the first header is damaged, a later record may survive.
            double::recover(
                &mut source,
                &mut sidecar,
                dest,
                expected_sha256,
                &mut progress,
            )?
        };
        self.verify_for_protection(temporary.path(), &mut |done, total| {
            progress(VerifyingArchive, done, total)
        })?;
        progress(Publishing, 0, 0)?;
        temporary.persist_noclobber(output)?;
        Ok(repaired)
    }
}

fn recover_single(
    source: &mut File,
    sidecar: &mut File,
    dest: &mut File,
    expected_sha256: Option<[u8; 32]>,
    progress: &mut Progress<'_>,
) -> Result<usize> {
    let end = sidecar.seek(SeekFrom::End(-32))?;
    let actual = checksum(sidecar, end, CheckingProtection, progress)?;
    let mut digest = [0; 32];
    sidecar.read_exact(&mut digest)?;
    ensure!(actual == digest, "Recovery checksum mismatch");
    sidecar.rewind()?;
    ensure!(
        ProtectionLevel::read(sidecar)? == Some(ProtectionLevel::Single),
        "Expected a single-parity CDLAP file"
    );
    let mut field = [0; 8];
    sidecar.read_exact(&mut field)?;
    let length = u64::from_le_bytes(field);
    ensure!(
        source.metadata()?.len() == length,
        "Archive length mismatch"
    );
    let mut repaired = 0;
    let mut position = 0;
    let mut buffer = vec![0; PIECE];
    progress(Rebuilding, 0, length)?;
    while position < length {
        let mut parity = vec![0; (length - position).min(PIECE as u64) as usize];
        let mut missing = None;
        for _ in 0..STRIPE {
            if position == length {
                break;
            }
            let n = (length - position).min(PIECE as u64) as usize;
            let piece = &mut buffer[..n];
            source.read_exact(piece)?;
            sidecar.read_exact(&mut digest)?;
            if Sha256::digest(&*piece)[..] == digest {
                xor(&mut parity, piece);
            } else {
                ensure!(missing.is_none(), "Multiple damaged pieces in one stripe");
                missing = Some((position, n, digest));
            }
            dest.write_all(piece)?;
            position += n as u64;
            progress(Rebuilding, position, length)?;
        }
        sidecar.read_exact(&mut buffer[..parity.len()])?;
        xor(&mut parity, &buffer);
        if let Some((offset, n, expected)) = missing {
            let (piece, padding) = parity.split_at(n);
            ensure!(padding.iter().all(|&b| b == 0), "Nonzero recovery padding");
            ensure!(
                Sha256::digest(piece)[..] == expected,
                "Reconstruction failed"
            );
            dest.seek(SeekFrom::Start(offset))?;
            dest.write_all(piece)?;
            dest.seek(SeekFrom::Start(position))?;
            repaired += 1;
        } else {
            ensure!(parity.iter().all(|b| *b == 0), "Parity mismatch");
        }
    }
    ensure!(
        sidecar.stream_position()? == end,
        "Unexpected recovery data"
    );
    if let Some(expected) = expected_sha256 {
        // Repaired pieces were written out of order. Hash the finished copy.
        ensure!(
            checksum(dest, length, HashingArchive, progress)? == expected,
            "Recovered archive SHA-256 mismatch"
        );
    }
    Ok(repaired)
}
