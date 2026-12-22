use std::fs;

use anyhow::Result;
use sha2::{Digest, Sha256};
use tempfile::tempdir;

use super::{PIECE, STRIPE_BYTES, common, fixture, fixture_with_padding, parity_trial};

#[test]
fn compare_shared_index_crossing_stripes() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let (options, inputs) = fixture_with_padding(root, 53, 215_000)?;
    let set = root.join("game.cdlas");
    let parity = root.join("game.cdlap");
    options.bundle(&inputs, &set)?;
    options.protect(&set, &parity)?;
    let original = fs::read(&set)?;
    let sidecar = fs::read(&parity)?;
    let len = original.len();
    let index = common::index_start(&original)?;
    let tail = STRIPE_BYTES - PIECE;
    println!(
        "Set {len}, CDLAP {}, index {index}, boundary {STRIPE_BYTES}, aligned backup {}",
        sidecar.len(),
        len - tail
    );
    assert!((tail..STRIPE_BYTES).contains(&index));
    assert!((STRIPE_BYTES + 41..STRIPE_BYTES + PIECE).contains(&len));
    parity_trial::compare_payload_losses(&options, &original, &parity)?;

    // Lose the first piece and the entire index, including the footer.
    // The first stripe now has two losses and the second has one.
    let mut damaged = original.clone();
    damaged[..PIECE].fill(0);
    damaged[index..].fill(0);
    let check = |candidate: &[u8], expected: Option<usize>| -> Result<()> {
        let scratch = tempdir()?;
        let input = scratch.path().join("candidate.cdlas");
        let output = scratch.path().join("restored.cdlas");
        fs::write(&input, candidate)?;
        let result = options.recover(&input, &parity, &output);
        if let Some(count) = expected {
            assert_eq!(result?, count);
            assert_eq!(fs::read(&output)?, original);
        } else {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("Multiple damaged pieces in one stripe")
            );
            assert!(!output.exists());
        }
        assert_eq!(fs::read(&input)?, candidate);
        Ok(())
    };
    check(&damaged, None)?;

    // With only one piece the weight is one, so Q duplicates P. Even
    // replacing the entire final stripe leaves the first unrecoverable.
    let q = parity_trial::second_parity(&original[STRIPE_BYTES..], &sidecar, 1);
    assert_eq!(q, original[STRIPE_BYTES..]);
    let mut candidate = damaged.clone();
    candidate[STRIPE_BYTES..].copy_from_slice(&q);
    check(&candidate, None)?;

    // Put the extra parity on the stripe with two losses instead.
    // Leave the short final piece for ordinary CDLAP recovery.
    let first_q = parity_trial::second_parity(&original[..STRIPE_BYTES], &sidecar, 0);
    let first = parity_trial::repair_stripe(&damaged[..STRIPE_BYTES], &sidecar, 0, &first_q)
        .expect("second parity should restore the first stripe");
    assert_eq!(first, original[..STRIPE_BYTES]);
    candidate.copy_from_slice(&damaged);
    candidate[..STRIPE_BYTES].copy_from_slice(&first);
    check(&candidate, Some(1))?;

    // Reject corrupt pieces independently. A good first backup piece
    // leaves at most one loss per stripe, even with a bad final copy.
    for (bad_byte, expected) in [
        (None, Some(1)),
        (Some(len - 1), Some(2)),
        (Some(index), None),
    ] {
        let mut backup = original[tail..].to_vec();
        if let Some(offset) = bad_byte {
            backup[offset - tail] ^= 1;
        }
        candidate.copy_from_slice(&damaged);
        let copied = parity_trial::apply_backup(&mut candidate, &backup, &sidecar);
        assert_eq!(copied, if bad_byte.is_some() { 1 } else { 2 });
        if let Some(offset) = bad_byte {
            let start = offset / PIECE * PIECE;
            let end = (start + PIECE).min(len);
            assert_eq!(candidate[start..end], damaged[start..end]);
        }
        check(&candidate, expected)?;
    }
    assert_eq!(fs::read(&set)?, original);
    assert_eq!(fs::read(&parity)?, sidecar);
    Ok(())
}

#[test]
fn compare_shared_index_crossing_pieces() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    // Incompressible sidecar bytes place the fourth piece boundary
    // inside the compressed index, before its checksum and length.
    let (options, inputs) = fixture_with_padding(root, 0, 445_600)?;
    let set = root.join("game.cdlas");
    let parity = root.join("game.cdlap");
    options.bundle(&inputs, &set)?;
    options.protect(&set, &parity)?;
    let original = fs::read(&set)?;
    let len = original.len();
    let index = common::index_start(&original)?;
    let tail = index / PIECE * PIECE;
    let boundary = tail + PIECE;
    assert!(tail == 3 * PIECE && len - 40 > boundary && len < boundary + PIECE);
    let backup = &original[tail..];
    let sidecar = fs::read(&parity)?;
    let q = parity_trial::second_parity(&original, &sidecar, 0);
    parity_trial::compare_payload_losses(&options, &original, &parity)?;
    println!(
        "Set {len}, CDLAP {}, index {index}, boundary {boundary}, aligned backup {}, second parity {}",
        sidecar.len(),
        backup.len(),
        q.len()
    );

    // Each row also loses piece zero. An aligned copy can replace both
    // index pieces, while a second parity piece can cover any second loss.
    for (loss, backup_ok, parity_ok) in [
        (index..len, true, false),
        (tail..len, true, false),
        (boundary..len, true, true),
        (PIECE..2 * PIECE, false, true),
    ] {
        let mut damaged = original.clone();
        damaged[..PIECE].fill(0);
        damaged[loss].fill(0);
        let mut candidate = damaged.clone();
        candidate[tail..].copy_from_slice(backup);
        let scratch = tempdir()?;
        let input = scratch.path().join("candidate.cdlas");
        let output = scratch.path().join("restored.cdlas");
        // Damage one byte of the saved final piece before trying the intact copy.
        candidate[len - 1] ^= 1;
        fs::write(&input, &candidate)?;
        let error = options.recover(&input, &parity, &output).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Multiple damaged pieces in one stripe")
        );
        assert!(!output.exists());
        assert_eq!(fs::read(&input)?, candidate);
        candidate[len - 1] ^= 1;
        fs::write(&input, &candidate)?;
        let result = options.recover(&input, &parity, &output);
        if backup_ok {
            assert_eq!(result?, 1);
            assert_eq!(fs::read(&output)?, original);
        } else {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("Multiple damaged pieces in one stripe")
            );
            assert!(!output.exists());
        }
        assert_eq!(fs::read(&input)?, candidate);

        let recovered = parity_trial::repair_stripe(&damaged, &sidecar, 0, &q);
        assert_eq!(recovered.is_some(), parity_ok);
        if let Some(bytes) = recovered {
            assert_eq!(bytes, original);
            let restored = scratch.path().join("two-parity.cdlas");
            fs::write(&restored, bytes)?;
            for disc in 1..=3 {
                options.verify_members(
                    &restored,
                    Some(disc),
                    Some(&root.join(disc.to_string())),
                )?;
            }
            let mut corrupt = q.clone();
            corrupt[PIECE - 1] ^= 1;
            assert!(parity_trial::repair_stripe(&damaged, &sidecar, 0, &corrupt).is_none());
        }
    }
    assert_eq!(fs::read(&set)?, original);
    assert_eq!(fs::read(&parity)?, sidecar);
    Ok(())
}

#[test]
fn compare_shared_index_backups_with_one_other_lost_piece() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let (options, inputs) = fixture(root)?;
    let set = root.join("game.cdlas");
    let parity = root.join("game.cdlap");
    options.bundle(&inputs, &set)?;
    options.protect(&set, &parity)?;
    let original = fs::read(&set)?;

    // Take both snapshots before damage. The stored index length excludes
    // its SHA-256 and length field, which must also survive a lost footer.
    let len = original.len();
    let index = common::index_start(&original)?;
    let tail = index / PIECE * PIECE;
    assert!(tail == 2 * PIECE && tail < index && len < 3 * PIECE);
    let metadata = &original[index..];
    let aligned = &original[tail..];
    parity_trial::compare_payload_losses(&options, &original, &parity)?;
    println!(
        "Set {len} bytes, CDLAP {} bytes, index with footer {} bytes, aligned tail {} bytes",
        fs::metadata(&parity)?.len(),
        metadata.len(),
        aligned.len()
    );

    // Each row also loses the first piece. Columns are CDLAP alone,
    // CDLAP with the index and footer, and CDLAP with the aligned tail.
    for (loss, expected) in [
        (index..len, [false, true, true]),
        (tail..len, [false, false, true]),
        (PIECE..tail, [false, false, false]),
    ] {
        let mut damaged = original.clone();
        damaged[..PIECE].fill(0);
        damaged[loss.clone()].fill(0);
        for (backup, succeeds) in [b"".as_slice(), metadata, aligned]
            .into_iter()
            .zip(expected)
        {
            let trial = tempdir()?;
            let candidate = trial.path().join("candidate.cdlas");
            let restored = trial.path().join("restored.cdlas");
            let mut bytes = damaged.clone();
            bytes[len - backup.len()..].copy_from_slice(backup);
            fs::write(&candidate, &bytes)?;
            let result = options.recover(&candidate, &parity, &restored);
            if succeeds {
                assert_eq!(result?, 1);
                assert_eq!(fs::read(&restored)?, original);
            } else {
                let error = result.unwrap_err();
                assert!(
                    error
                        .to_string()
                        .contains("Multiple damaged pieces in one stripe")
                );
                assert!(!restored.exists());
            }
            assert_eq!(fs::read(&candidate)?, bytes);
        }
    }
    Ok(())
}

#[test]
fn compare_shared_index_with_another_sets_backup() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let (options, mut inputs) = fixture(root)?;
    let set = root.join("game.cdlas");
    let foreign = root.join("reversed.cdlas");
    let parity = root.join("game.cdlap");
    options.bundle(&inputs, &set)?;
    options.protect(&set, &parity)?;
    inputs.reverse();
    options.bundle_with_report(&inputs, &foreign, true, |_, _, _| Ok(()))?;
    let original = fs::read(&set)?;
    let other = fs::read(&foreign)?;
    let sidecar = fs::read(&parity)?;
    let tail = 2 * PIECE;
    for bytes in [&original, &other] {
        let len = bytes.len();
        assert!(common::index_start(bytes)? >= tail && len < tail + PIECE);
    }
    let mut damaged = original.clone();
    damaged[..PIECE].fill(0);
    damaged[tail..].fill(0);
    let mut candidate = damaged.clone();
    // The length matches, so only the piece hash distinguishes these copies.
    let backup = &other[tail..];
    assert_eq!(backup.len(), original.len() - tail);
    assert_ne!(backup, &original[tail..]);
    assert_eq!(
        parity_trial::apply_backup(&mut candidate, backup, &sidecar),
        0
    );
    assert_eq!(candidate, damaged);
    let input = root.join("candidate.cdlas");
    let output = root.join("restored.cdlas");
    fs::write(&input, &candidate)?;
    let error = options.recover(&input, &parity, &output).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Multiple damaged pieces in one stripe")
    );
    assert!(!output.exists());
    assert_eq!(fs::read(&input)?, damaged);

    assert_eq!(
        parity_trial::apply_backup(&mut candidate, &original[tail..], &sidecar),
        1
    );
    let patched = root.join("patched.cdlas");
    fs::write(&patched, &candidate)?;
    assert_eq!(options.recover(&patched, &parity, &output)?, 1);
    assert_eq!(fs::read(&output)?, original);
    assert_eq!(fs::read(&patched)?, candidate);
    assert_eq!(fs::read(&set)?, original);
    assert_eq!(fs::read(&foreign)?, other);
    assert_eq!(fs::read(&parity)?, sidecar);
    Ok(())
}

#[test]
fn shared_index_recovery_requires_consistent_tail_parity() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let (options, inputs) = fixture(root)?;
    let set = root.join("game.cdlas");
    let parity = root.join("game.cdlap");
    options.bundle(&inputs, &set)?;
    options.protect(&set, &parity)?;
    let original = fs::read(&set)?;
    let len = original.len();
    // One stripe with full pieces and a short tail containing the index footer.
    assert!((PIECE..STRIPE_BYTES).contains(&len) && len % PIECE > 40);
    let mut damaged = original.clone();
    damaged[len - 41] ^= 1;
    fs::write(&set, &damaged)?;
    for disc in 1..=3 {
        assert!(options.verify_members(&set, Some(disc), None).is_err());
    }
    let restored = root.join("restored.cdlas");
    assert_eq!(options.recover(&set, &parity, &restored)?, 1);
    assert_eq!(fs::read(&restored)?, original);
    for disc in 1..=3 {
        options.verify_members(&restored, Some(disc), Some(&root.join(disc.to_string())))?;
    }

    // Change only the last parity byte, beyond the short piece. Recompute
    // the outer checksum so the test reaches the reconstruction check.
    let mut bytes = fs::read(&parity)?;
    let end = bytes.len() - 32;
    bytes[end - 1] ^= 1;
    let digest = Sha256::digest(&bytes[..end]);
    bytes[end..].copy_from_slice(&digest);
    let inconsistent = root.join("inconsistent.cdlap");
    fs::write(&inconsistent, bytes)?;
    let failed = root.join("failed.cdlas");
    assert!(options.recover(&set, &inconsistent, &failed).is_err());
    assert!(!failed.exists());
    assert_eq!(fs::read(&set)?, damaged);
    Ok(())
}
