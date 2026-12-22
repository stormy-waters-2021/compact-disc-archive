//! Read back the completed set before publishing it.
use std::io;
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::thread;

use anyhow::{Context, Result, anyhow, ensure};
use tempfile::TempDir;

use super::{ArchiveStage, Catalog, SetArchive};
use crate::disc;

type Progress<'a> = dyn FnMut(ArchiveStage, u64, u64) -> Result<()> + 'a;

struct Restored {
    folder: TempDir,
    release: String,
    manifest: String,
    size: u64,
}

fn restore(
    set: &mut SetArchive,
    number: usize,
    expected: &str,
    mut progress: impl FnMut(u64, u64) -> Result<()>,
) -> Result<Restored> {
    set.select_disc(number)?;
    let folder = tempfile::tempdir()?;
    let mut size = 0;
    let manifest = set
        .reader
        .restore_with_progress(Some(folder.path()), &mut |done, total| {
            size = total;
            progress(done, total)
        })?;
    ensure!(manifest == expected, "Set differs from input disc {number}");
    Ok(Restored {
        folder,
        release: set.release().to_owned(),
        manifest,
        size,
    })
}

impl Restored {
    fn check(self, catalog: &Catalog<'_>, progress: &mut Progress<'_>) -> Result<()> {
        let total = 2 * self.size;
        let mut done = self.size;
        let mut reported = done;
        let names = disc::files(self.folder.path())?;
        let mut advance = |bytes| {
            done += bytes;
            // Poll during catalog searches, but reserve 100% for a verified release.
            if bytes == 0 {
                return progress(ArchiveStage::VerifyingSet, reported, total);
            }
            if done - reported >= 1024 * 1024 && done < total {
                reported = done;
                progress(ArchiveStage::VerifyingSet, done, total)?;
            }
            Ok(())
        };
        let found = catalog
            .check_files(
                self.folder.path(),
                &names,
                Some(&self.manifest),
                &mut advance,
            )
            .context("Checking decompressed files against the Redump DAT")?;
        ensure!(found.release == self.release, "Unexpected DAT release");
        self.folder
            .close()
            .context("Could not remove temporary verification files")?;
        progress(ArchiveStage::VerifyingSet, total, total)
    }
}

// The caller may still be checking the previous disc. Coalesce updates
// until it catches up, but always deliver the end of restoration.
fn report_restore(sender: &SyncSender<(u64, u64)>, done: u64, size: u64) -> Result<()> {
    let update = (done, size);
    if done == size {
        return sender.send(update).context("Verification stopped");
    }
    match sender.try_send(update) {
        Ok(()) | Err(TrySendError::Full(_)) => Ok(()),
        Err(TrySendError::Disconnected(_)) => Err(anyhow!("Verification stopped")),
    }
}

fn storage_full(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<io::Error>()
        .is_some_and(|err| err.kind() == io::ErrorKind::StorageFull)
}

pub(super) fn verify(
    set: &mut SetArchive,
    expected: &[String],
    catalog: &Catalog<'_>,
    progress: &mut Progress<'_>,
) -> Result<()> {
    let overlap = thread::available_parallelism().is_ok_and(|n| n.get() >= 2);
    let mut previous: Option<Restored> = None;
    for (index, manifest) in expected.iter().enumerate() {
        let number = index + 1;
        let mut reported = 0;
        let next = thread::scope(|scope| -> Result<Option<Restored>> {
            // One reader and at most two temporary folders. Only the caller
            // reports progress, in disc order, even if restoration gets ahead.
            let (sender, receiver) = mpsc::sync_channel(1);
            let worker = if overlap && previous.is_some() {
                let reader = &mut *set;
                thread::Builder::new()
                    .spawn_scoped(scope, move || {
                        restore(reader, number, manifest, |done, size| {
                            report_restore(&sender, done, size)
                        })
                    })
                    .ok()
            } else {
                None
            };
            if let Some(disc) = previous.take() {
                disc.check(catalog, progress)
                    .with_context(|| format!("Checking bundled disc {index}"))?;
            }
            progress(
                ArchiveStage::SelectingDisc,
                number as u64,
                expected.len() as u64,
            )?;
            let Some(worker) = worker else {
                return Ok(None);
            };
            for (done, size) in receiver {
                progress(ArchiveStage::VerifyingSet, done, 2 * size)?;
                reported = done;
            }
            let result = worker
                .join()
                .map_err(|_| anyhow!("Disc restoration panicked"))?;
            match result {
                // Retry after removing the previous folder if both did not fit.
                Err(e) if storage_full(&e) => Ok(None),
                other => other
                    .map(Some)
                    .with_context(|| format!("Checking bundled disc {number}")),
            }
        })?;
        previous = Some(match next {
            Some(disc) => disc,
            None => restore(set, number, manifest, |done, size| {
                progress(ArchiveStage::VerifyingSet, done.max(reported), 2 * size)
            })
            .with_context(|| format!("Checking bundled disc {number}"))?,
        });
    }
    previous
        .context("Missing bundled disc")?
        .check(catalog, progress)
        .with_context(|| format!("Checking bundled disc {}", expected.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha1::{Digest, Sha1};
    use sha2::Sha256;
    use std::fs;

    #[test]
    fn readback_checks_all_digests_sidecars_and_release_before_completion() -> Result<()> {
        let bytes = vec![31; 1024 * 1024 + 17];
        let xml = format!(
            r#"<datafile><game name="Game"><rom name="track.bin" size="{}" sha1="{:x}" md5="{:x}" crc="{:08x}"/></game></datafile>"#,
            bytes.len(),
            Sha1::digest(&bytes),
            md5::Md5::digest(&bytes),
            crc32fast::hash(&bytes)
        );
        let manifest = format!(
            "{:x} *disc/extra.sbi\n{:x} *disc/track.bin\n",
            Sha256::digest([1]),
            Sha256::digest(&bytes)
        );
        let check = |xml: &str, sidecar: u8, release: &str| -> Result<()> {
            let folder = tempfile::tempdir()?;
            fs::write(folder.path().join("track.bin"), &bytes)?;
            fs::write(folder.path().join("extra.sbi"), [sidecar])?;
            let disc = Restored {
                folder,
                release: release.to_owned(),
                manifest: manifest.clone(),
                size: bytes.len() as u64 + 1,
            };
            let mut finished = false;
            let result = disc.check(&Catalog::parse(xml)?, &mut |_, done, total| {
                finished |= done == total;
                Ok(())
            });
            assert_eq!(finished, result.is_ok());
            result
        };
        check(&xml, 1, "Game")?;
        for field in ["sha1", "md5", "crc"] {
            let bad = xml.replace(&format!("{field}=\""), &format!("{field}=\"0"));
            assert!(check(&bad, 1, "Game").is_err());
        }
        assert!(check(&xml, 2, "Game").is_err());
        assert!(check(&xml, 1, "Other").is_err());
        Ok(())
    }
}
