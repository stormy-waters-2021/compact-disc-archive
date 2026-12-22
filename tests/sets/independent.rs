//! In-memory recovery with independent checksums per stripe.
use super::{PIECE, STRIPE_BYTES, inverse, multiply, second_parity, stripe_data};
use crate::fixture;
use anyhow::Result;
use sha2::{Digest, Sha256};
use std::fs;
use tempfile::tempdir;

#[path = "stream.rs"]
mod stream;

struct Backup {
    stripe: usize,
    length: u64,
    hashes: Vec<[u8; 32]>,
    q: Vec<u8>,
    checksum: [u8; 32],
}

impl Backup {
    fn capture(original: &[u8], sidecar: &[u8]) -> Self {
        Self::capture_stripe(original, sidecar, 0, &Sha256::digest(original).into())
    }

    fn capture_stripe(original: &[u8], sidecar: &[u8], stripe: usize, expected: &[u8; 32]) -> Self {
        assert!(original.len() <= STRIPE_BYTES);
        let mut backup = Self {
            stripe,
            length: original.len() as u64,
            hashes: stripe_data(sidecar, stripe).0.to_vec(),
            q: second_parity(original, sidecar, stripe),
            checksum: [0; 32],
        };
        backup.checksum = backup.digest(expected);
        backup
    }

    fn digest(&self, expected: &[u8; 32]) -> [u8; 32] {
        record_hash(b'Q', expected, self.stripe)
            .chain_update(self.length.to_le_bytes())
            .chain_update(self.hashes.as_flattened())
            .chain_update(&self.q)
            .finalize()
            .into()
    }

    fn valid_for(&self, length: usize, expected: &[u8; 32]) -> bool {
        length <= STRIPE_BYTES
            && length as u64 == self.length
            && length.div_ceil(PIECE) == self.hashes.len()
            && self.q.len() == length.min(PIECE)
            && self.digest(expected) == self.checksum
    }

    // Recover up to one lost piece without consulting the damaged CDLAP.
    fn repair_one(&self, damaged: &[u8], expected: &[u8; 32]) -> Option<Vec<u8>> {
        if !self.valid_for(damaged.len(), expected) {
            return None;
        }
        let mut missing = None;
        let mut residual = self.q.clone();
        for (i, (piece, hash)) in damaged.chunks(PIECE).zip(&self.hashes).enumerate() {
            if Sha256::digest(piece)[..] != *hash {
                if missing.replace(i).is_some() {
                    return None;
                }
                continue;
            }
            for (byte, &known) in residual.iter_mut().zip(piece) {
                *byte ^= multiply((i + 1) as u8, known);
            }
        }
        // Removing the known contributions leaves the missing piece
        // multiplied by its nonzero position weight.
        let Some(i) = missing else {
            return residual.iter().all(|&b| b == 0).then(|| damaged.to_vec());
        };
        let factor = inverse((i + 1) as u8);
        let start = i * PIECE;
        let length = (damaged.len() - start).min(PIECE);
        let (piece, padding) = residual.split_at_mut(length);
        if padding.iter().any(|&byte| byte != 0) {
            return None;
        }
        for byte in &mut *piece {
            *byte = multiply(factor, *byte);
        }
        if Sha256::digest(&*piece)[..] != self.hashes[i] {
            return None;
        }
        let mut restored = damaged.to_vec();
        restored[start..start + length].copy_from_slice(piece);
        Some(restored)
    }
}

fn record_hash(kind: u8, expected: &[u8; 32], stripe: usize) -> Sha256 {
    Sha256::new()
        .chain_update([kind])
        .chain_update(expected)
        .chain_update((stripe as u64).to_le_bytes())
}

fn repair_set(
    damaged: &[u8],
    sidecar: &[u8],
    xor_checksums: &[[u8; 32]],
    backups: &[Backup],
    expected: [u8; 32],
) -> Option<Vec<u8>> {
    let mut by_stripe = vec![None; damaged.len().div_ceil(STRIPE_BYTES)];
    for backup in backups {
        let slot = by_stripe.get_mut(backup.stripe)?;
        if slot.replace(backup).is_some() {
            return None;
        }
    }
    let mut restored = Vec::with_capacity(damaged.len());
    // Derive record boundaries from the candidate, never from a damaged header.
    let mut offset = 16;
    for (i, (stripe, backup)) in damaged.chunks(STRIPE_BYTES).zip(by_stripe).enumerate() {
        let hash_bytes = stripe.len().div_ceil(PIECE) * 32;
        let end = offset + hash_bytes + stripe.len().min(PIECE);
        let record = sidecar.get(offset..end).filter(|bytes| {
            let checksum = record_hash(b'P', &expected, i)
                .chain_update(bytes)
                .finalize();
            xor_checksums
                .get(i)
                .is_some_and(|hash| checksum[..] == *hash)
        });
        let repaired = if let Some(record) = record {
            let (hashes, xor) = record.split_at(hash_bytes);
            let q = if let Some(weighted) = backup.filter(|q| q.valid_for(stripe.len(), &expected))
            {
                if weighted.hashes.as_flattened() != hashes {
                    return None;
                }
                Some(weighted.q.as_slice())
            } else {
                None
            };
            super::repair_with_xor(stripe, hashes.as_chunks::<32>().0, xor, q)?
        } else {
            backup?.repair_one(stripe, &expected)?
        };
        restored.extend_from_slice(&repaired);
        offset = end;
    }
    (Sha256::digest(&restored)[..] == expected).then_some(restored)
}

#[test]
fn parity_record_identity_and_final_digest() {
    let original = [42];
    let expected = Sha256::digest(original).into();
    let mut backup = Backup {
        stripe: 0,
        length: 1,
        hashes: vec![expected],
        q: original.to_vec(),
        checksum: [0; 32],
    };
    backup.checksum = backup.digest(&expected);
    let repair =
        |record: &Backup, digest| repair_set(&[0], &[], &[], std::slice::from_ref(record), digest);
    assert_eq!(repair(&backup, expected).unwrap(), original);
    backup.stripe = 1;
    assert!(!backup.valid_for(1, &expected));
    assert!(repair(&backup, expected).is_none());
    backup.stripe = 0;

    // Even a consistent record can be labelled with the wrong archive hash.
    let wrong = [0; 32];
    backup.checksum = backup.digest(&wrong);
    assert_eq!(backup.repair_one(&[0], &wrong).unwrap(), original);
    assert!(repair(&backup, wrong).is_none());
}

#[test]
fn independent_parity_across_stripes() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let (options, inputs) = crate::fixture_with_extra_blocks(root, 112)?;
    let set = root.join("game.cdlas");
    let parity = root.join("game.cdlap");
    options.bundle(&inputs, &set)?;
    options.protect(&set, &parity)?;
    let original = fs::read(&set)?;
    let expected = Sha256::digest(&original).into();
    let sidecar = fs::read(&parity)?;
    let mut backups = Vec::new();
    let mut xor_checksums = Vec::new();
    for (i, stripe) in original.chunks(STRIPE_BYTES).enumerate() {
        let (hashes, xor) = stripe_data(&sidecar, i);
        let xor_checksum = record_hash(b'P', &expected, i)
            .chain_update(hashes.as_flattened())
            .chain_update(xor)
            .finalize()
            .into();
        xor_checksums.push(xor_checksum);
        backups.push(Backup::capture_stripe(stripe, &sidecar, i, &expected));
    }
    assert_eq!(backups.len(), 3);
    let tail = 2 * STRIPE_BYTES;
    assert!(original.len() > tail + PIECE && !original.len().is_multiple_of(PIECE));
    println!(
        "Set {}, CDLAP {}, pieces {}, stripes {}",
        original.len(),
        sidecar.len(),
        original.len().div_ceil(PIECE),
        backups.len()
    );

    // Only Q survives in the first stripe, only XOR in the second.
    // The last stripe needs both equations for the payload and short tail.
    let mut broken = sidecar.clone();
    broken[16 + super::STRIPE * 32] ^= 1;
    let mut damaged = original.clone();
    damaged[STRIPE_BYTES - PIECE..STRIPE_BYTES + PIECE].fill(0);
    damaged[tail..tail + PIECE].fill(0);
    let last = (original.len() - 1) / PIECE * PIECE;
    damaged[last..].fill(0);
    let input = root.join("damaged.cdlas");
    let corrupt = root.join("damaged.cdlap");
    let output = root.join("restored.cdlas");
    fs::write(&input, &damaged)?;
    fs::write(&corrupt, &broken)?;
    let error = options.recover(&input, &corrupt, &output).unwrap_err();
    assert!(error.to_string().contains("Recovery checksum mismatch"));
    assert!(!output.exists());

    let repair =
        |records: &[Backup]| repair_set(&damaged, &broken, &xor_checksums, records, expected);
    stream::check_shifted_records(&backups, &original, &expected, repair);

    backups[1].q[0] ^= 1;
    backups[0].q[0] ^= 1;
    assert!(repair_set(&damaged, &broken, &xor_checksums, &backups, expected).is_none());
    backups[0].q[0] ^= 1;
    backups[2].checksum[0] ^= 1;
    assert!(repair_set(&damaged, &broken, &xor_checksums, &backups, expected).is_none());
    backups[2].checksum[0] ^= 1;
    assert!(repair_set(&damaged, &broken, &xor_checksums, &backups, [0; 32]).is_none());

    assert!(repair(&backups).is_some_and(|bytes| bytes == original));
    backups[1].stripe = 0;
    assert!(repair(&backups).is_none());
    backups[1].stripe = 1;

    // Stripe two can lose Q entirely. Stripe one needs Q, and the
    // two erasures in the final stripe require both records.
    assert!(repair(&backups[1..]).is_none());
    assert!(repair(&backups[..2]).is_none());
    backups.swap(1, 2);
    let truncated = backups[1].q.pop().unwrap();
    assert!(repair(&backups[..2]).is_none());
    backups[1].q.push(truncated);
    let xor_end = sidecar.len() - 32;
    assert!(
        repair_set(
            &damaged,
            &sidecar[..xor_end - 1],
            &xor_checksums,
            &backups,
            expected
        )
        .is_none()
    );

    backups.swap(0, 1);
    let restored = repair(&backups[..2]).expect("four repairs with Q in reverse order");
    assert!(restored == original);
    fs::write(&output, restored)?;
    for disc in 1..=3 {
        options.verify_members(&output, Some(disc), Some(&root.join(disc.to_string())))?;
    }
    assert!(fs::read(&input)? == damaged);
    assert_eq!(fs::read(&corrupt)?, broken);
    assert!(fs::read(&set)? == original);
    assert_eq!(fs::read(&parity)?, sidecar);
    Ok(())
}

#[test]
fn recover_with_independent_hashes_after_xor_damage() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let (options, inputs) = fixture(root)?;
    let set = root.join("game.cdlas");
    let parity = root.join("game.cdlap");
    options.bundle(&inputs, &set)?;
    options.protect(&set, &parity)?;
    let original = fs::read(&set)?;
    let sidecar = fs::read(&parity)?;
    let (hashes, _) = stripe_data(&sidecar, 0);
    assert_eq!(hashes.len(), 3);
    let mut backup = Backup::capture(&original, &sidecar);
    let expected = Sha256::digest(&original).into();
    println!(
        "Set {}, CDLAP {}, Q {}, hashes {}, stripe, length and checksum 48",
        original.len(),
        sidecar.len(),
        backup.q.len(),
        hashes.len() * 32
    );

    let corrupt = root.join("corrupt.cdlap");
    let mut bad_sidecar = sidecar.clone();
    bad_sidecar[16 + hashes.len() * 32] ^= 1;
    fs::write(&corrupt, &bad_sidecar)?;
    for i in 0..hashes.len() {
        let mut damaged = original.clone();
        damaged.chunks_mut(PIECE).nth(i).unwrap().fill(0);
        let input = root.join(format!("damaged-{i}.cdlas"));
        let output = root.join(format!("restored-{i}.cdlas"));
        fs::write(&input, &damaged)?;
        let error = options.recover(&input, &corrupt, &output).unwrap_err();
        assert!(error.to_string().contains("Recovery checksum mismatch"));
        assert!(!output.exists());
        let restored = backup
            .repair_one(&damaged, &expected)
            .expect("one missing piece");
        assert_eq!(restored, original);
        fs::write(&output, restored)?;
        for disc in 1..=3 {
            options.verify_members(&output, Some(disc), Some(&root.join(disc.to_string())))?;
        }
        assert_eq!(fs::read(&input)?, damaged);
    }

    let mut damaged = original.clone();
    damaged[2 * PIECE..].fill(0);
    let mut two_losses = damaged.clone();
    two_losses[..PIECE].fill(0);
    assert!(backup.repair_one(&two_losses, &expected).is_none());

    backup.checksum[0] ^= 1;
    assert!(backup.repair_one(&damaged, &expected).is_none());
    backup.checksum[0] ^= 1;

    // A checksum catches accidental changes. Recompute it as well to
    // exercise the independent piece and zero-padding checks.
    backup.hashes[2] = hashes[1];
    assert!(backup.repair_one(&damaged, &expected).is_none());
    backup.checksum = backup.digest(&expected);
    assert!(backup.repair_one(&damaged, &expected).is_none());
    backup.hashes[2] = hashes[2];
    for offset in [0, PIECE - 1] {
        backup.q[offset] ^= 1;
        backup.checksum = backup.digest(&expected);
        assert!(backup.repair_one(&damaged, &expected).is_none());
        backup.q[offset] ^= 1;
    }
    assert_eq!(fs::read(&set)?, original);
    assert_eq!(fs::read(&parity)?, sidecar);
    assert_eq!(fs::read(&corrupt)?, bad_sidecar);
    Ok(())
}

#[test]
fn wrong_backup_passes_dat_but_fails_independent_set_digest() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let (options, mut inputs) = fixture(root)?;
    let set = root.join("game.cdlas");
    let parity = root.join("game.cdlap");
    options.bundle(&inputs, &set)?;
    options.protect(&set, &parity)?;
    let original = fs::read(&set)?;
    let expected = Sha256::digest(&original);
    let sidecar = fs::read(&parity)?;
    let matching = Backup::capture(&original, &sidecar);

    // The DAT covers the BIN and CUE. Change only the unlisted SBI.
    let source = root.join("3");
    let alternate = root.join("alternate");
    fs::create_dir(&alternate)?;
    for name in ["disc.bin", "disc.cue"] {
        fs::copy(source.join(name), alternate.join(name))?;
    }
    // This value keeps the compressed set index the same length.
    fs::write(alternate.join("disc.sbi"), [0xff, 10])?;
    inputs[2] = root.join("alternate.cdla");
    options.compress_manual(&alternate, &inputs[2])?;
    let other = root.join("alternate.cdlas");
    let other_parity = root.join("alternate.cdlap");
    options.bundle(&inputs, &other)?;
    options.protect(&other, &other_parity)?;
    let foreign = fs::read(&other)?;
    let other_sidecar = fs::read(&other_parity)?;
    let wrong = Backup::capture(&foreign, &other_sidecar);
    let tail = 2 * PIECE;
    assert_eq!(original.len(), foreign.len());
    assert!((tail..tail + PIECE).contains(&original.len()));
    assert!(original[..tail] == foreign[..tail]);
    assert!(original[tail..] != foreign[tail..]);

    let mut damaged = original.clone();
    damaged[tail..].fill(0);
    assert!(wrong.repair_one(&damaged, &expected.into()).is_none());
    let input = root.join("damaged.cdlas");
    fs::write(&input, &damaged)?;
    let checked = root.join("checked.cdlas");
    let recover = |protection: &std::path::Path, hash: &str| {
        std::process::Command::new(env!("CARGO_BIN_EXE_cda"))
            .arg("recover")
            .arg(&input)
            .arg(protection)
            .arg(&checked)
            .arg("--dat")
            .arg(root.join("test.dat"))
            .arg("--expected-sha256")
            .arg(hash)
            .output()
    };
    let rejected = recover(&other_parity, &format!("{expected:x}"))?;
    assert!(!rejected.status.success());
    assert!(String::from_utf8(rejected.stderr)?.contains("Recovered archive SHA-256 mismatch"));
    assert!(!checked.exists());

    let restored = recover(&parity, &format!("{expected:X}"))?;
    assert!(
        restored.status.success(),
        "{}",
        String::from_utf8_lossy(&restored.stderr)
    );
    assert_eq!(fs::read(&checked)?, original);
    assert_eq!(fs::read(&input)?, damaged);

    // Both recovery methods agree with the supplied backup. Neither
    // can identify the erased bytes from the surviving pieces alone.
    for (backup, protection, name, target, is_original) in [
        (&wrong, &other_parity, "wrong.cdlas", &foreign, false),
        (&matching, &parity, "matching.cdlas", &original, true),
    ] {
        let candidate = backup
            .repair_one(&damaged, &Sha256::digest(target).into())
            .expect("valid Q backup");
        assert_eq!(&candidate, target);
        let output = root.join(name);
        assert_eq!(options.recover(&input, protection, &output)?, 1);
        assert_eq!(fs::read(&output)?, candidate);
        assert_eq!(options.verify_members(&output, None, None)?.len(), 3);
        assert_eq!(Sha256::digest(&candidate) == expected, is_original);
        let comparison = options.verify_members(&output, Some(3), Some(&source));
        if is_original {
            comparison?;
        } else {
            assert!(comparison.is_err_and(|error| error.to_string().contains("differ")));
            options.verify_members(&output, Some(3), Some(&alternate))?;
        }
        assert_eq!(fs::read(&input)?, damaged);
    }
    assert_eq!(fs::read(&set)?, original);
    assert_eq!(fs::read(&other)?, foreign);
    assert_eq!(fs::read(&parity)?, sidecar);
    assert_eq!(fs::read(&other_parity)?, other_sidecar);
    Ok(())
}
