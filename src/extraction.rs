//! Verify in isolation, then publish only the files in the archive.
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result, bail, ensure};
use tempfile::{TempDir, TempPath, tempdir_in};

fn stage<T>(parent: &Path, restore: impl FnOnce(&Path) -> Result<T>) -> Result<(TempDir, T)> {
    let staging = tempdir_in(parent)?;
    match restore(staging.path()) {
        Ok(result) => Ok((staging, result)),
        Err(error) => {
            // Report failed cleanup instead of silently leaving partial files on cancellation.
            let path = staging.path().to_owned();
            staging.close().with_context(|| {
                format!(
                    "Could not remove temporary extraction folder {}",
                    path.display()
                )
            })?;
            Err(error)
        }
    }
}

pub(crate) fn refuse(files: &[PathBuf]) -> Result<()> {
    bail!(
        "Destination already contains {}. Choose a different folder or confirm replacement.",
        files[0].display()
    )
}

type Confirm<'a> = &'a mut dyn FnMut(&[PathBuf]) -> Result<()>;

pub(crate) struct Destination<'a> {
    folder: &'a Path,
    archive: &'a Path,
    dat: Option<&'a Path>,
    confirm: Confirm<'a>,
}

impl<'a> Destination<'a> {
    pub(crate) fn new(
        folder: &'a Path,
        archive: &'a Path,
        dat: Option<&'a Path>,
        confirm: Confirm<'a>,
    ) -> Self {
        Self {
            folder,
            archive,
            dat,
            confirm,
        }
    }

    pub(crate) fn restore<T>(self, restore: impl FnOnce(&Path) -> Result<T>) -> Result<T> {
        // Strip a trailing separator before checking for links or renaming.
        let folder = self.folder.components().collect::<PathBuf>();
        let Some(info) = metadata(&folder)? else {
            let (staging, result) = stage(&crate::new_output_parent(&folder)?, restore)?;
            crate::ensure_new_output(&folder)?;
            fs::rename(staging.path(), &folder)?;
            return Ok(result);
        };
        ensure!(
            info.is_dir(),
            "Choose a destination folder. {} is a file.",
            folder.display()
        );
        let (staging, result) = stage(&folder, restore)?;
        let plan = Plan::scan(staging.path(), &folder)?;
        if !plan.conflicts.is_empty() {
            let archive = self.archive.canonicalize()?;
            let dat = self.dat.map(Path::canonicalize).transpose()?;
            let mut names = Vec::new();
            for (name, _, _) in &plan.conflicts {
                let path = folder.join(name).canonicalize()?;
                ensure!(
                    path != archive && Some(&path) != dat.as_ref(),
                    "Cannot replace an input file at {}",
                    folder.join(name).display()
                );
                names.push(name.clone());
            }
            (self.confirm)(&names)?;
            ensure!(
                Plan::scan(staging.path(), &folder)? == plan,
                "Destination changed during confirmation. Extract again."
            );
        }
        plan.publish(staging.path(), &folder)?;
        Ok(result)
    }
}

fn metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    let info = match path.symlink_metadata() {
        Ok(info) => info,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const REPARSE_POINT: u32 = 0x400;
        ensure!(
            info.file_attributes() & REPARSE_POINT == 0,
            "Cannot extract through a link at {}",
            path.display()
        );
    }
    ensure!(
        info.is_dir() || info.is_file(),
        "Cannot extract through a link or special file at {}",
        path.display()
    );
    Ok(Some(info))
}

#[derive(Default, PartialEq)]
struct Plan {
    directories: Vec<PathBuf>,
    files: Vec<PathBuf>,
    conflicts: Vec<(PathBuf, u64, SystemTime)>,
}

impl Plan {
    fn scan(staging: &Path, folder: &Path) -> Result<Self> {
        let mut plan = Self::default();
        plan.visit(staging, folder, Path::new(""))?;
        plan.directories.sort();
        plan.files.sort();
        plan.conflicts.sort();
        Ok(plan)
    }

    fn visit(&mut self, staging: &Path, folder: &Path, relative: &Path) -> Result<()> {
        for entry in fs::read_dir(staging.join(relative))? {
            let entry = entry?;
            let name = relative.join(entry.file_name());
            let path = folder.join(&name);
            let existing = metadata(&path)?;
            if entry.file_type()?.is_dir() {
                // Whole sets have one subfolder per disc.
                if let Some(info) = existing {
                    ensure!(
                        info.is_dir(),
                        "A file blocks the folder at {}",
                        path.display()
                    );
                } else {
                    self.directories.push(name.clone());
                }
                self.visit(staging, folder, &name)?;
            } else {
                if let Some(info) = existing {
                    ensure!(
                        info.is_file() && !info.permissions().readonly(),
                        "Cannot replace a folder or read-only file at {}",
                        path.display()
                    );
                    self.conflicts
                        .push((name.clone(), info.len(), info.modified()?));
                }
                self.files.push(name);
            }
        }
        Ok(())
    }

    fn publish(&self, staging: &Path, folder: &Path) -> Result<()> {
        let backup = tempdir_in(folder)?;
        let mut created = Vec::new();
        let mut saved = Vec::new();
        let mut installed = Vec::new();
        let result = (|| -> Result<()> {
            for name in &self.directories {
                let path = folder.join(name);
                fs::create_dir(&path)?;
                created.push(path);
            }
            for (i, (name, _, _)) in self.conflicts.iter().enumerate() {
                let path = folder.join(name);
                let old = backup.path().join(i.to_string());
                fs::rename(&path, &old)
                    .with_context(|| format!("Cannot replace {}", path.display()))?;
                saved.push((old, path));
            }
            for name in &self.files {
                let path = folder.join(name);
                install(&staging.join(name), &path)?;
                installed.push(path);
            }
            Ok(())
        })();
        if let Err(error) = result {
            let mut incomplete = false;
            for path in installed.into_iter().rev() {
                incomplete |= fs::remove_file(path).is_err();
            }
            for (old, path) in saved.into_iter().rev() {
                incomplete |= install(&old, &path).is_err();
            }
            for path in created.into_iter().rev() {
                incomplete |= fs::remove_dir(path).is_err();
            }
            if incomplete {
                return Err(error.context(format!(
                    "Rollback incomplete. Check remaining backups in {}",
                    backup.keep().display()
                )));
            }
            return Err(error);
        }
        Ok(())
    }
}

// Never overwrite a file that appeared after the conflict check.
fn install(source: &Path, target: &Path) -> Result<()> {
    let mut file = TempPath::try_from_path(source)?;
    file.disable_cleanup(true);
    file.persist_noclobber(target)
        .with_context(|| format!("Cannot restore {}", target.display()))?;
    Ok(())
}

#[test]
fn late_collision_rolls_back_earlier_files() -> Result<()> {
    let dest = tempfile::tempdir()?;
    let staging = tempdir_in(dest.path())?;
    fs::write(dest.path().join("a"), "original")?;
    for name in ["a", "b", "c"] {
        fs::write(staging.path().join(name), "restored")?;
    }
    let plan = Plan::scan(staging.path(), dest.path())?;
    fs::write(dest.path().join("c"), "late arrival")?;
    assert!(plan.publish(staging.path(), dest.path()).is_err());
    assert_eq!(fs::read(dest.path().join("a"))?, b"original");
    assert!(!dest.path().join("b").exists());
    assert_eq!(fs::read(dest.path().join("c"))?, b"late arrival");
    Ok(())
}
