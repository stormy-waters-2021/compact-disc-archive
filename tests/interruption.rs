//! Exercise the real CLI without adding fault injection to the archive engine.
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use sha1::{Digest, Sha1};
use tempfile::tempdir;

fn interrupt_and_retry(
    root: &Path,
    operation: &str,
    inputs: &[&Path],
    output: &Path,
) -> Result<()> {
    let parent = output.parent().unwrap();
    fs::create_dir(parent)?;
    let unrelated = parent.join(".tmp-keep");
    fs::write(&unrelated, b"unrelated")?;
    let mut command = Command::new(env!("CARGO_BIN_EXE_cda"));
    command
        .arg(operation)
        .args(inputs)
        .arg(output)
        .arg("--dat")
        .arg(root.join("disc.dat"))
        .env("TMP", root)
        .env("TEMP", root)
        .env("TMPDIR", root);

    let mut child = command.spawn()?;
    // Wait for actual data in the staging area, independent of startup time
    // and tempfile's choice of names. Always reap the child before retrying.
    let deadline = Instant::now() + Duration::from_secs(60);
    let observed = (|| -> Result<_> {
        loop {
            if let Some(status) = child.try_wait()? {
                anyhow::bail!("{operation} exited before interruption ({status})");
            }
            for entry in fs::read_dir(parent)? {
                let path = entry?.path();
                if path == unrelated || path == output {
                    continue;
                }
                let staged = if operation == "extract" {
                    path.join("disc.bin")
                } else {
                    path
                };
                if fs::File::open(&staged)
                    .is_ok_and(|file| file.metadata().is_ok_and(|meta| meta.len() > 0))
                {
                    return Ok(staged);
                }
            }
            ensure!(Instant::now() < deadline, "{operation} staging timed out");
            std::thread::sleep(Duration::from_millis(2));
        }
    })();
    let killed = child.kill();
    let status = child.wait()?;
    let staged = observed?;
    killed?;
    assert!(!status.success());
    assert!(!output.try_exists()?);
    assert_eq!(fs::read(&unrelated)?, b"unrelated");
    let leftover = fs::read(&staged)?;
    assert!(!leftover.is_empty());

    let retry = command.output()?;
    ensure!(
        retry.status.success(),
        "{operation} retry failed: {}",
        String::from_utf8_lossy(&retry.stderr)
    );
    assert_eq!(fs::read(staged)?, leftover);
    assert_eq!(fs::read(unrelated)?, b"unrelated");
    Ok(())
}

#[test]
fn interrupted_writes_leave_final_paths_free_for_verified_retry() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    let source = root.join("source");
    fs::create_dir(&source)?;
    // Keep multiple blocks busy even when compression is fast.
    let mut bytes = vec![0; 4 * 1024 * 1024];
    let mut state = 42u32;
    for word in bytes.as_chunks_mut::<4>().0 {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        *word = state.to_le_bytes();
    }
    fs::write(source.join("disc.bin"), &bytes)?;
    let dat = root.join("disc.dat");
    fs::write(
        &dat,
        format!(
            r#"<datafile><game name="Test"><rom name="disc.bin" size="{}" sha1="{:x}"/></game></datafile>"#,
            bytes.len(),
            Sha1::digest(&bytes)
        ),
    )?;
    let opts = cda::Options {
        dat: Some(dat),
        ..Default::default()
    };
    let archive = root.join("create/disc.cdla");
    interrupt_and_retry(root, "archive", &[&source], &archive)?;
    opts.verify(&archive, Some(&source))?;
    let original = fs::read(&archive)?;
    let restored = root.join("extract/restored");
    interrupt_and_retry(root, "extract", &[&archive], &restored)?;
    assert_eq!(fs::read(restored.join("disc.bin"))?, bytes);

    let parity = root.join("protect/disc.cdlap");
    interrupt_and_retry(root, "protect", &[&archive], &parity)?;
    opts.check_protection(&archive, &parity)?;
    let damaged = root.join("damaged.cdla");
    let mut broken = original.clone();
    broken[8] ^= 1;
    fs::write(&damaged, &broken)?;
    let repaired = root.join("recover/repaired.cdla");
    interrupt_and_retry(root, "recover", &[&damaged, &parity], &repaired)?;
    assert_eq!(fs::read(&repaired)?, original);
    opts.verify(&repaired, Some(&source))?;
    opts.check_protection(&archive, &parity)?;
    assert_eq!(fs::read(archive)?, original);
    assert_eq!(fs::read(damaged)?, broken);
    assert_eq!(fs::read(source.join("disc.bin"))?, bytes);
    Ok(())
}
