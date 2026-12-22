//! Double parity protects the same piece boundaries as single parity with two equations.
#[cfg(test)]
mod playback_trial;
mod records;

use super::{
    CheckingProtection, ComputingParity, HashingArchive, PIECE, Progress, Rebuilding, STRIPE,
    checksum, xor,
};
use anyhow::{Result, ensure};
use records::{Hash, Index, Record};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::LazyLock;

const STRIPE_BYTES: u64 = (PIECE * STRIPE) as u64;

fn stripe_len(length: u64, stripe: u64) -> usize {
    (length - stripe * STRIPE_BYTES).min(STRIPE_BYTES) as usize
}

// GF(256) with reduction polynomial x^8 + x^4 + x^3 + x^2 + 1.
// The inner loops use one 256-byte row per coefficient.
static PRODUCTS: LazyLock<[[u8; 256]; 256]> = LazyLock::new(|| {
    let mut products = [[0; 256]; 256];
    for (factor, row) in products.iter_mut().enumerate() {
        for i in 1..256 {
            let half = row[i / 2];
            let doubled = (half << 1) ^ if half & 128 != 0 { 0x1d } else { 0 };
            row[i] = doubled ^ if i % 2 == 0 { 0 } else { factor as u8 };
        }
    }
    products
});

fn inverse(value: usize) -> usize {
    PRODUCTS[value]
        .iter()
        .position(|&x| x == 1)
        .expect("nonzero field element")
}

fn weighted_xor(target: &mut [u8], piece: &[u8], weight: usize) {
    let row = &PRODUCTS[weight];
    for (dest, &byte) in target.iter_mut().zip(piece) {
        *dest ^= row[byte as usize];
    }
}

pub(super) fn write(
    source: &mut File,
    dest: &mut impl Write,
    progress: &mut Progress<'_>,
) -> Result<()> {
    let length = source.metadata()?.len();
    let hash = checksum(source, length, HashingArchive, progress)?;
    source.rewind()?;
    progress(ComputingParity, 0, length)?;
    let mut observed = Sha256::new();
    let mut buffer = vec![0; PIECE];
    for stripe in 0..length.div_ceil(STRIPE_BYTES) {
        let size = stripe_len(length, stripe);
        let mut p = vec![0; size.min(PIECE)];
        let mut q = vec![0; p.len()];
        let mut hashes = Vec::with_capacity(STRIPE);
        for i in 0..size.div_ceil(PIECE) {
            let bytes = &mut buffer[..PIECE.min(size - i * PIECE)];
            source.read_exact(bytes)?;
            observed.update(&*bytes);
            hashes.push(Sha256::digest(&*bytes).into());
            xor(&mut p, bytes);
            weighted_xor(&mut q, bytes, i + 1);
            progress(
                ComputingParity,
                stripe * STRIPE_BYTES + (i * PIECE + bytes.len()) as u64,
                length,
            )?;
        }
        Record {
            hashes: hashes.clone(),
            parity: p,
        }
        .write(dest, b'P', stripe, length, hash)?;
        Record { hashes, parity: q }.write(dest, b'Q', stripe, length, hash)?;
    }
    ensure!(
        source.metadata()?.len() == length && observed.finalize()[..] == hash,
        "Archive changed during parity creation"
    );
    Ok(())
}

// After removing all known contributions, solve P = x + y and
// Q = a*x + b*y. Addition and subtraction are both XOR.
fn solve(p: Option<Vec<u8>>, q: Option<Vec<u8>>, missing: &[usize]) -> Result<Vec<Vec<u8>>> {
    match (missing, p, q) {
        ([], p, q) => {
            ensure!(
                p.iter().chain(&q).flatten().all(|&b| b == 0),
                "Parity mismatch"
            );
            Ok(Vec::new())
        }
        (&[i], Some(piece), q) => {
            if let Some(mut check) = q {
                weighted_xor(&mut check, &piece, i + 1);
                ensure!(check.iter().all(|&b| b == 0), "Weighted parity mismatch");
            }
            Ok(vec![piece])
        }
        (&[i], None, Some(mut piece)) => {
            let row = &PRODUCTS[inverse(i + 1)];
            for byte in &mut piece {
                *byte = row[*byte as usize];
            }
            Ok(vec![piece])
        }
        (&[i, j], Some(mut y), Some(mut x)) => {
            weighted_xor(&mut x, &y, j + 1);
            let row = &PRODUCTS[inverse((i + 1) ^ (j + 1))];
            for byte in &mut x {
                *byte = row[*byte as usize];
            }
            xor(&mut y, &x);
            Ok(vec![x, y])
        }
        _ => anyhow::bail!("Insufficient parity for {} damaged pieces", missing.len()),
    }
}

pub(super) fn recover(
    source: &mut File,
    sidecar: &mut File,
    dest: &mut File,
    expected: Option<Hash>,
    progress: &mut Progress<'_>,
) -> Result<usize> {
    let length = source.metadata()?.len();
    let mut index = Index::scan(sidecar, length, expected, &mut |done, total| {
        progress(CheckingProtection, done, total)
    })?;
    progress(Rebuilding, 0, length)?;
    let mut repaired = 0;
    let mut buffer = vec![0; PIECE];
    for stripe in 0..length.div_ceil(STRIPE_BYTES) {
        let size = stripe_len(length, stripe);
        let p = index.read(sidecar, stripe, b'P')?;
        let q = index.read(sidecar, stripe, b'Q')?;
        let pieces = reconstruct(source, dest, &mut buffer, stripe, size, p, q)?;
        let start = stripe * STRIPE_BYTES;
        for (i, bytes) in pieces {
            dest.seek(SeekFrom::Start(start + (i * PIECE) as u64))?;
            dest.write_all(&bytes)?;
            repaired += 1;
        }
        dest.seek(SeekFrom::Start(start + size as u64))?;
        progress(Rebuilding, start + size as u64, length)?;
    }
    ensure!(
        checksum(dest, length, HashingArchive, progress)? == index.hash,
        "Recovered archive SHA-256 mismatch"
    );
    Ok(repaired)
}

// Copy the input stripe sequentially and return only verified replacements.
// The playback trial discards the sequential copy to time a single stripe.
fn reconstruct(
    source: &mut File,
    dest: &mut impl Write,
    buffer: &mut [u8],
    stripe: u64,
    size: usize,
    mut p: Option<Record>,
    mut q: Option<Record>,
) -> Result<Vec<(usize, Vec<u8>)>> {
    if let (Some(left), Some(right)) = (&p, &q) {
        ensure!(
            left.hashes == right.hashes,
            "Conflicting piece hashes in stripe {stripe}"
        );
    }
    let Some(record) = p.as_ref().or(q.as_ref()) else {
        // Both records lost. The final archive digest still checks this stripe.
        let copied = std::io::copy(&mut source.take(size as u64), dest)?;
        ensure!(copied == size as u64, "Incomplete archive stripe");
        return Ok(Vec::new());
    };
    let hashes = record.hashes.clone();
    let mut missing = Vec::new();
    for (i, hash) in hashes.iter().enumerate() {
        let piece = &mut buffer[..PIECE.min(size - i * PIECE)];
        source.read_exact(piece)?;
        dest.write_all(piece)?;
        if Sha256::digest(&*piece)[..] != *hash {
            missing.push(i);
            continue;
        }
        if let Some(record) = &mut p {
            xor(&mut record.parity, piece);
        }
        if let Some(record) = &mut q {
            weighted_xor(&mut record.parity, piece, i + 1);
        }
    }
    let pieces = solve(p.map(|r| r.parity), q.map(|r| r.parity), &missing)?;
    let mut replacements = Vec::with_capacity(missing.len());
    for (i, mut bytes) in missing.into_iter().zip(pieces) {
        let (piece, padding) = bytes.split_at(PIECE.min(size - i * PIECE));
        ensure!(padding.iter().all(|&b| b == 0), "Nonzero recovery padding");
        ensure!(
            Sha256::digest(piece)[..] == hashes[i],
            "Reconstruction failed in stripe {stripe}"
        );
        bytes.truncate(piece.len());
        replacements.push((i, bytes));
    }
    Ok(replacements)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_single_and_double_erasures() -> Result<()> {
        let x: Vec<u8> = (0..=255).collect();
        let y: Vec<u8> = x.iter().map(|v| v.rotate_left(3) ^ 0xac).collect();
        for i in 0..STRIPE {
            let mut q = vec![0; x.len()];
            weighted_xor(&mut q, &x, i + 1);
            assert_eq!(solve(None, Some(q.clone()), &[i])?[0], x);
            for j in i + 1..STRIPE {
                let mut p = x.clone();
                xor(&mut p, &y);
                let mut both = q.clone();
                weighted_xor(&mut both, &y, j + 1);
                let pieces = solve(Some(p), Some(both), &[i, j])?;
                assert_eq!(pieces[0], x);
                assert_eq!(pieces[1], y);
            }
        }
        Ok(())
    }
}
