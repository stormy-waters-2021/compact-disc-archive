//! Test-only two-parity experiment using single-parity CDLAP as the baseline.
//! Assume the existing per-piece hashes identify which pieces are unusable.
//! This is a different generator matrix from AaruFormat's Vandermonde code.
use super::{Options, PIECE, STRIPE_BYTES, fs, tempdir};
use anyhow::Result;
use sha2::{Digest, Sha256};
use std::path::Path;

const STRIPE: usize = STRIPE_BYTES / PIECE;

#[path = "independent.rs"]
mod independent;

// Each complete stripe stores 64 hashes followed by one XOR piece.
// A final stripe shorter than a piece stores only its actual bytes.
fn stripe_data(sidecar: &[u8], stripe: usize) -> (&[[u8; 32]], &[u8]) {
    let end = sidecar.len() - 32;
    assert_eq!(Sha256::digest(&sidecar[..end])[..], sidecar[end..]);
    assert_eq!(&sidecar[..8], b"CDLP\x01\r\n\x1a");
    let total = usize::try_from(u64::from_le_bytes(sidecar[8..16].try_into().unwrap())).unwrap();
    let length = (total - stripe * STRIPE_BYTES).min(STRIPE_BYTES);
    let start = 16 + stripe * (STRIPE * 32 + PIECE);
    let (hashes, rest) = sidecar[start..end].split_at(length.div_ceil(PIECE) * 32);
    let (p, remaining) = rest.split_at(length.min(PIECE));
    assert_eq!(remaining.is_empty(), total <= (stripe + 1) * STRIPE_BYTES);
    (hashes.as_chunks::<32>().0, p)
}

pub(super) fn apply_backup(candidate: &mut [u8], backup: &[u8], sidecar: &[u8]) -> usize {
    let start = candidate.len() - backup.len();
    assert!(start.is_multiple_of(PIECE));
    let mut copied = 0;
    for (i, piece) in backup.chunks(PIECE).enumerate() {
        let offset = start + i * PIECE;
        let (hashes, _) = stripe_data(sidecar, offset / STRIPE_BYTES);
        if Sha256::digest(piece)[..] == hashes[offset / PIECE % STRIPE] {
            candidate[offset..offset + piece.len()].copy_from_slice(piece);
            copied += 1;
        }
    }
    copied
}

// Compare the same two payload losses with the index in different places.
// Generate Q only for stripes containing the compressed index or its footer.
pub(super) fn compare_payload_losses(
    options: &Options,
    original: &[u8],
    parity: &Path,
) -> Result<()> {
    let sidecar = fs::read(parity)?;
    let len = original.len();
    let compressed = u64::from_le_bytes(original[len - 8..].try_into()?);
    let index = len - 40 - usize::try_from(compressed)?;
    let backup = &original[index / PIECE * PIECE..];
    assert!(index >= 2 * PIECE);
    let mut damaged = original.to_vec();
    damaged[..2 * PIECE].fill(0);
    let mut candidate = damaged.clone();
    assert_eq!(
        apply_backup(&mut candidate, backup, &sidecar),
        backup.len().div_ceil(PIECE)
    );
    assert_eq!(candidate, damaged);

    let scratch = tempdir()?;
    let input = scratch.path().join("candidate.cdlas");
    let output = scratch.path().join("restored.cdlas");
    fs::write(&input, &candidate)?;
    let error = options.recover(&input, parity, &output).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Multiple damaged pieces in one stripe")
    );
    assert!(!output.exists());
    assert_eq!(fs::read(&input)?, damaged);

    let mut cost = 0;
    for (stripe, q) in parity_from(original, &sidecar, index / STRIPE_BYTES) {
        cost += q.len();
        if stripe == 0 {
            let end = len.min(STRIPE_BYTES);
            let repaired = repair_stripe(&damaged[..end], &sidecar, stripe, &q)
                .expect("Q should cover two payload losses in a protected stripe");
            candidate[..end].copy_from_slice(&repaired);
        }
    }
    if (1..=PIECE).contains(&(len % STRIPE_BYTES)) {
        assert_eq!(cost, (len / STRIPE_BYTES - index / STRIPE_BYTES) * PIECE);
    }
    println!(
        "Set {len}, index {index}, aligned backup {}, index-stripe Q {cost}",
        backup.len()
    );
    if index < STRIPE_BYTES {
        assert_eq!(candidate, original);
        fs::write(&output, candidate)?;
        options.verify_members(&output, None, None)?;
    } else {
        // Both policies leave the same failed CDLAP input in this case.
        assert_eq!(candidate, damaged);
        assert!(!output.exists());
    }
    assert_eq!(fs::read(parity)?, sidecar);
    Ok(())
}

fn parity_from<'a>(
    original: &'a [u8],
    sidecar: &'a [u8],
    first: usize,
) -> impl Iterator<Item = (usize, Vec<u8>)> + 'a {
    original
        .chunks(STRIPE_BYTES)
        .enumerate()
        .skip(first)
        // A lone piece has weight one, so Q would duplicate CDLAP's XOR.
        .filter(|(_, data)| data.len() > PIECE)
        .map(|(stripe, data)| (stripe, second_parity(data, sidecar, stripe)))
}

#[test]
fn compare_full_and_selective_parity() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let (options, inputs) = super::fixture_with_extra_blocks(root, 168)?;
    let set = root.join("game.cdlas");
    let parity = root.join("game.cdlap");
    options.bundle(&inputs, &set)?;
    options.protect(&set, &parity)?;
    let original = fs::read(&set)?;
    let sidecar = fs::read(&parity)?;
    let len = original.len();
    let compressed = u64::from_le_bytes(original[len - 8..].try_into()?);
    let index = len - 40 - usize::try_from(compressed)?;
    let tail = 3 * STRIPE_BYTES;
    assert!((tail + PIECE..tail + STRIPE_BYTES).contains(&index));
    assert!(len < tail + STRIPE_BYTES);
    assert_eq!(index / PIECE, (len - 1) / PIECE);
    let full: Vec<_> = parity_from(&original, &sidecar, 0).collect();
    let selective: Vec<_> = parity_from(&original, &sidecar, index / STRIPE_BYTES).collect();
    assert_eq!(full.len(), 4);
    assert_eq!(selective, full[3..]);
    let cost = full.iter().map(|(_, q)| q.len()).sum::<usize>();
    println!(
        "Set {len}, index {index}, CDLAP {}, selective Q {}, full Q {cost}",
        sidecar.len(),
        selective[0].1.len()
    );

    // One loss in each full stripe, plus payload and index in the last.
    let mut candidate = original.clone();
    for stripe in candidate.chunks_mut(STRIPE_BYTES) {
        stripe[..PIECE].fill(0);
    }
    candidate[index..].fill(0);
    let (stripe, q) = &selective[0];
    let mut bad_q = q.clone();
    bad_q[0] ^= 1;
    assert!(repair_stripe(&candidate[tail..], &sidecar, *stripe, &bad_q).is_none());
    let repaired = repair_stripe(&candidate[tail..], &sidecar, *stripe, q).unwrap();
    assert_eq!(repaired, original[tail..]);
    candidate[tail..].copy_from_slice(&repaired);

    // Leave single losses to ordinary CDLAP. Always check the complete set
    // after the in-memory repairs and preserve the scratch input.
    let check = |bytes: &[u8], protection: &Path, expected: Result<usize, &str>| -> Result<()> {
        let scratch = tempdir()?;
        let input = scratch.path().join("candidate.cdlas");
        let output = scratch.path().join("restored.cdlas");
        fs::write(&input, bytes)?;
        let result = options.recover(&input, protection, &output);
        match expected {
            Ok(count) => {
                assert_eq!(result?, count);
                assert_eq!(fs::read(&output)?, original);
            }
            Err(message) => {
                assert!(result.unwrap_err().to_string().contains(message));
                assert!(!output.exists());
            }
        }
        assert_eq!(fs::read(&input)?, bytes);
        Ok(())
    };
    check(&candidate, &parity, Ok(3))?;

    // A second loss in the middle stripe exceeds selective coverage.
    let middle = STRIPE_BYTES..2 * STRIPE_BYTES;
    candidate[middle.end - PIECE..middle.end].fill(0);
    check(
        &candidate,
        &parity,
        Err("Multiple damaged pieces in one stripe"),
    )?;
    let (stripe, q) = &full[1];
    let repaired = repair_stripe(&candidate[middle.clone()], &sidecar, *stripe, q).unwrap();
    assert_eq!(repaired, original[middle.clone()]);
    candidate[middle].copy_from_slice(&repaired);
    check(&candidate, &parity, Ok(2))?;

    let corrupt = root.join("corrupt.cdlap");
    let mut bad_sidecar = sidecar.clone();
    bad_sidecar[16 + STRIPE * 32] ^= 1;
    fs::write(&corrupt, &bad_sidecar)?;
    check(&candidate, &corrupt, Err("Recovery checksum mismatch"))?;
    assert_eq!(fs::read(&corrupt)?, bad_sidecar);
    assert_eq!(fs::read(&set)?, original);
    assert_eq!(fs::read(&parity)?, sidecar);
    Ok(())
}

pub(super) fn second_parity(original: &[u8], sidecar: &[u8], stripe: usize) -> Vec<u8> {
    let mut p = vec![0; original.len().min(PIECE)];
    let mut q = vec![0; p.len()];
    for (i, piece) in original.chunks(PIECE).enumerate() {
        add_piece(&mut p, &mut q, i, piece);
    }
    assert_eq!(p, stripe_data(sidecar, stripe).1);
    q
}

pub(super) fn repair_stripe(
    damaged: &[u8],
    sidecar: &[u8],
    stripe: usize,
    q: &[u8],
) -> Option<Vec<u8>> {
    let (hashes, p) = stripe_data(sidecar, stripe);
    repair_with_xor(damaged, hashes, p, Some(q))
}

fn repair_with_xor(
    damaged: &[u8],
    hashes: &[[u8; 32]],
    p: &[u8],
    q: Option<&[u8]>,
) -> Option<Vec<u8>> {
    assert_eq!(damaged.len().div_ceil(PIECE), hashes.len());
    assert!(q.is_none_or(|q| p.len() == q.len()));
    let mut missing = Vec::new();
    let mut pieces = Vec::new();
    for (i, (piece, hash)) in damaged.chunks(PIECE).zip(hashes).enumerate() {
        if Sha256::digest(piece)[..] != *hash {
            missing.push(i);
        }
        let mut padded = piece.to_vec();
        padded.resize(p.len(), 0);
        pieces.push(padded);
    }
    if let Some(q) = q {
        if !recover(&mut pieces, p.to_vec(), q.to_vec(), &missing) {
            return None;
        }
    } else {
        let mut residual = p.to_vec();
        for (i, piece) in pieces.iter().enumerate() {
            if !missing.contains(&i) {
                for (byte, known) in residual.iter_mut().zip(piece) {
                    *byte ^= known;
                }
            }
        }
        match missing.as_slice() {
            [] if residual.iter().all(|&byte| byte == 0) => (),
            &[i] => pieces[i] = residual,
            _ => return None,
        }
    }
    let mut bytes = pieces.concat();
    if bytes[damaged.len()..].iter().any(|&byte| byte != 0) {
        return None;
    }
    bytes.truncate(damaged.len());
    for (piece, hash) in bytes.chunks(PIECE).zip(hashes) {
        if Sha256::digest(piece)[..] != *hash {
            return None;
        }
    }
    Some(bytes)
}

fn multiply(mut a: u8, mut b: u8) -> u8 {
    let mut result = 0;
    while b != 0 {
        if b & 1 != 0 {
            result ^= a;
        }
        // Reduce modulo x^8 + x^4 + x^3 + x^2 + 1.
        a = (a << 1) ^ if a & 0x80 == 0 { 0 } else { 0x1d };
        b >>= 1;
    }
    result
}

fn inverse(weight: u8) -> u8 {
    (1..=255).find(|&v| multiply(weight, v) == 1).unwrap()
}

fn add_piece(p: &mut [u8], q: &mut [u8], index: usize, piece: &[u8]) {
    for ((left, right), &byte) in p.iter_mut().zip(q).zip(piece) {
        *left ^= byte;
        *right ^= multiply((index + 1) as u8, byte);
    }
}

fn recover(pieces: &mut [Vec<u8>], mut p: Vec<u8>, mut q: Vec<u8>, missing: &[usize]) -> bool {
    if missing.len() > 2 {
        return false;
    }
    for (i, data) in pieces.iter().enumerate() {
        if !missing.contains(&i) {
            add_piece(&mut p, &mut q, i, data);
        }
    }
    if let [i, j] = *missing {
        // p = x + y and q = a*x + b*y, where + is XOR. Distinct
        // coefficients mean a + b always has a multiplicative inverse.
        let a = (i + 1) as u8;
        let b = (j + 1) as u8;
        let inverse = inverse(a ^ b);
        for k in 0..p.len() {
            let x = multiply(q[k] ^ multiply(b, p[k]), inverse);
            pieces[i][k] = x;
            pieces[j][k] = p[k] ^ x;
        }
    } else if let [i] = *missing {
        pieces[i] = p;
    }
    true
}

#[test]
fn every_pair_of_two_lost_data_pieces_in_one_stripe() {
    const N: usize = 17;
    let original: [Vec<u8>; STRIPE] =
        std::array::from_fn(|i| (0..N).map(|j| (i * 19 + j * 53 + i * j) as u8).collect());
    let mut p = vec![0; N];
    let mut q = vec![0; N];
    for (i, piece) in original.iter().enumerate() {
        add_piece(&mut p, &mut q, i, piece);
    }
    for i in 0..STRIPE {
        let mut damaged = original.clone();
        damaged[i].fill(0);
        assert!(recover(&mut damaged, p.clone(), q.clone(), &[i]));
        assert_eq!(damaged, original);
        for j in i + 1..STRIPE {
            let mut damaged = original.clone();
            damaged[i].fill(0);
            damaged[j].fill(0);
            assert!(recover(&mut damaged, p.clone(), q.clone(), &[i, j]));
            assert_eq!(damaged, original);
        }
    }
    let mut damaged = original;
    assert!(!recover(&mut damaged, p, q, &[1, 2, 3]));
}
