use super::{PIECE, STRIPE_BYTES, fixture, fixture_with_extra_blocks};
use anyhow::Result;
use cda::Options;
use sha2::{Digest, Sha256};
use std::{fs, process::Command};
use tempfile::tempdir;

const HEADER: usize = 57;
const FULL: usize = HEADER + 64 * 32 + PIECE + 32;

#[test]
fn double_parity_cli_and_record_damage() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let (options, inputs) = fixture(root)?;
    let set = root.join("game.cdlas");
    let parity = root.join("game.cdlap");
    let damaged = root.join("damaged.cdlas");
    let restored = root.join("restored.cdlas");
    options.bundle(&inputs, &set)?;
    let original = fs::read(&set)?;
    assert_eq!(original.len().div_ceil(PIECE), 3);
    let expected = Sha256::digest(&original);
    let cli = || Command::new(env!("CARGO_BIN_EXE_cda"));
    let result = cli()
        .arg("protect")
        .arg(&set)
        .arg(&parity)
        .args(["--double-parity", "--dat"])
        .arg(root.join("test.dat"))
        .output()?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(options.protect_double(&set, &parity).is_err());
    let check = |path: &std::path::Path| {
        cli()
            .arg("check-protection")
            .arg(&set)
            .arg(path)
            .arg("--skip-dat-check")
            .output()
    };
    assert!(check(&parity)?.status.success());
    let bytes = fs::read(&parity)?;
    let width = HEADER + 3 * 32 + PIECE + 32;
    assert_eq!(bytes.len(), 2 * width);
    let (p, q) = bytes.split_at(width);
    // Compare the on-disk equations with single parity and the independent field
    // arithmetic used in the original in-memory experiments.
    let single = root.join("single.cdlap");
    options.protect(&set, &single)?;
    let single = fs::read(single)?;
    assert_eq!(&p[HEADER..width - 32], &single[16..single.len() - 32]);
    let trial = super::parity_trial::second_parity(&original, &single, 0);
    assert_eq!(&q[HEADER + 96..width - 32], trial);
    for (record, kind) in [(p, b'P'), (q, b'Q')] {
        assert_eq!(&record[..8], b"CDLP\x02\r\n\x1a");
        assert_eq!(record[8], kind);
        assert_eq!(&record[25..HEADER], &expected[..]);
        assert_eq!(
            Sha256::digest(&record[..width - 32])[..],
            record[width - 32..]
        );
    }

    let mut two = original.clone();
    two[..PIECE].fill(0);
    two[2 * PIECE..].fill(0);
    fs::write(&damaged, &two)?;
    let result = cli()
        .arg("recover")
        .arg(&damaged)
        .arg(&parity)
        .arg(&restored)
        .args(["--skip-dat-check", "--expected-sha256"])
        .arg(format!("{expected:x}"))
        .output()?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(String::from_utf8(result.stdout)?.contains("Rebuilt 2 piece"));
    assert!(options.recover(&damaged, &parity, &restored).is_err());
    assert_eq!(fs::read(&restored)?, original);
    for disc in 1..=3 {
        options.verify_members(&restored, Some(disc), Some(&root.join(disc.to_string())))?;
    }

    let scratch = root.join("scratch.cdlap");
    let failure = root.join("failed.cdlas");
    let reject = |records: &[u8]| -> Result<()> {
        fs::write(&scratch, records)?;
        assert!(options.recover(&damaged, &scratch, &failure).is_err());
        assert!(!failure.exists());
        assert_eq!(fs::read(&scratch)?, records);
        Ok(())
    };
    reject(p)?;
    reject(q)?;
    reject(&[q, p, q].concat())?;
    reject(&bytes[..bytes.len() - 1])?;
    assert!(
        options
            .recover_with_expected_sha256(&damaged, &parity, &failure, Some([0; 32]))
            .is_err()
    );
    assert!(!failure.exists());
    let mut altered = bytes.clone();
    // Even a recomputed record checksum cannot override the piece hashes.
    for offset in [25, HEADER, HEADER + 96 + PIECE - 1] {
        altered[width + offset] ^= 1;
        let end = altered.len() - 32;
        let digest = Sha256::digest(&altered[width..end]);
        altered[end..].copy_from_slice(&digest);
        reject(&altered)?;
        altered.copy_from_slice(&bytes);
    }
    assert_eq!(fs::read(&damaged)?, two);
    // A forged XOR byte beyond the tail changes only the implicit padding.
    let mut tail = original.clone();
    tail[2 * PIECE..].fill(0);
    fs::write(&damaged, tail)?;
    let mut bad_padding = p.to_vec();
    bad_padding[width - 33] ^= 1;
    let digest = Sha256::digest(&bad_padding[..width - 32]);
    bad_padding[width - 32..].copy_from_slice(&digest);
    fs::write(&scratch, bad_padding)?;
    let error = options.recover(&damaged, &scratch, &failure).unwrap_err();
    assert!(error.to_string().contains("Nonzero recovery padding"));
    assert!(!failure.exists());
    fs::write(&damaged, vec![0; original.len()])?;
    reject(&bytes)?;
    fs::write(&damaged, &two[..two.len() - 1])?;
    reject(&bytes)?;

    let mut one = original.clone();
    one[PIECE..2 * PIECE].fill(0);
    fs::write(&damaged, &one)?;
    let mut deleted = bytes.clone();
    deleted.remove(HEADER + 101);
    fs::write(&scratch, &deleted)?;
    let mismatch = check(&scratch)?;
    assert!(!mismatch.status.success());
    assert!(String::from_utf8(mismatch.stderr)?.contains("differs from freshly generated parity"));
    let mut inserted = bytes.clone();
    inserted.insert(HEADER + 101, 0xff);
    let mut lost_marker = bytes.clone();
    lost_marker[0] ^= 1;
    for (i, records) in [p, q, &deleted, &inserted, &lost_marker]
        .into_iter()
        .enumerate()
    {
        fs::write(&scratch, records)?;
        let out = root.join(format!("single-{i}.cdlas"));
        assert_eq!(options.recover(&damaged, &scratch, &out)?, 1);
        assert_eq!(fs::read(out)?, original);
    }
    assert_eq!(fs::read(&damaged)?, one);
    assert_eq!(fs::read(&set)?, original);
    assert_eq!(fs::read(&parity)?, bytes);
    Ok(())
}

#[test]
fn reordered_records_and_unprotected_stripes() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let (options, inputs) = fixture_with_extra_blocks(root, 55)?;
    let set = root.join("set.cdlas");
    let parity = root.join("set.cdlap");
    let damaged = root.join("damaged.cdlas");
    let scratch = root.join("shifted.cdlap");
    options.bundle(&inputs, &set)?;
    options.protect_double(&set, &parity)?;
    let original = fs::read(&set)?;
    assert!(original.len() > STRIPE_BYTES + PIECE);
    let bytes = fs::read(&parity)?;
    let (first, last) = bytes.split_at(2 * FULL);
    let mut broken = original.clone();
    broken[STRIPE_BYTES] ^= 1;
    *broken.last_mut().unwrap() ^= 1;
    fs::write(&damaged, &broken)?;
    fs::write(&scratch, last)?;
    let out = root.join("intact-first.cdlas");
    assert_eq!(options.recover(&damaged, &scratch, &out)?, 2);
    assert!(fs::read(out)? == original);
    broken[STRIPE_BYTES - 1] ^= 1;
    broken[0] ^= 1;
    fs::write(&damaged, &broken)?;
    let failed = root.join("failed.cdlas");
    let error = options.recover(&damaged, &scratch, &failed).unwrap_err();
    assert!(error.to_string().contains("SHA-256 mismatch"));
    assert!(!failed.exists());
    fs::write(&scratch, [last, first].concat())?;
    assert!(options.check_protection(&set, &scratch).is_err());
    let out = root.join("restored.cdlas");
    assert_eq!(options.recover(&damaged, &scratch, &out)?, 4);
    assert!(fs::read(&out)? == original);
    assert!(fs::read(damaged)? == broken);
    Ok(())
}

#[test]
fn single_disc_double_parity_requires_dat_or_skip_dat_check() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let (options, inputs) = fixture(root)?;
    let parity = root.join("single.cdlap");
    let output = root.join("new.cdla");
    options.protect_double(&inputs[0], &parity)?;
    let original = fs::read(&inputs[0])?;
    fs::write(&inputs[0], vec![0; original.len()])?;
    assert!(
        Options::default()
            .recover(&inputs[0], &parity, &output)
            .is_err()
    );
    assert!(!output.exists());
    let skip_dat_check = Options {
        skip_dat_check: true,
        ..Default::default()
    };
    assert_eq!(skip_dat_check.recover(&inputs[0], &parity, &output)?, 2);
    assert_eq!(fs::read(output)?, original);
    Ok(())
}
