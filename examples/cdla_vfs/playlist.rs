//! Read-only mount for checking extracted CUE playlists and direct BIN/CUE playback.
//! Only names from the selected folders enter the map. Never resolve a core
//! request against the host filesystem.
use super::*;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};

static MOUNT: Mutex<Option<Playlist>> = Mutex::new(None);

struct Member {
    file: File,
    size: u64,
    bin_disc: Option<usize>,
}

struct Playlist {
    text: String,
    files: HashMap<String, Member>,
    reads: Vec<i64>,
}

impl Playlist {
    // Expose the same CUE alias and original BIN names as the CDLA bridge.
    fn single(path: &Path) -> Result<Self> {
        let path = path.canonicalize()?;
        let folder = path.parent().context("Missing source folder")?;
        let cue = path
            .file_name()
            .and_then(|n| n.to_str())
            .context("Invalid CUE name")?;
        ensure!(cue.to_ascii_lowercase().ends_with(".cue"), "Expected CUE");
        let mut files = HashMap::new();
        Self::add_disc(&mut files, folder, "", cue, 0)?;
        Ok(Self {
            text: String::new(),
            files,
            reads: vec![0],
        })
    }

    fn add_disc(
        files: &mut HashMap<String, Member>,
        folder: &Path,
        prefix: &str,
        cue: &str,
        disc: usize,
    ) -> Result<()> {
        let mut bins = 0;
        for item in fs::read_dir(folder)? {
            let item = item?;
            ensure!(item.file_type()?.is_file(), "Expected regular files");
            let name = item
                .file_name()
                .into_string()
                .ok()
                .context("Invalid filename")?;
            let bin = name.to_ascii_lowercase().ends_with(".bin");
            ensure!(
                bin || name == cue,
                "Expected only BIN files and the listed CUE"
            );
            bins += usize::from(bin);
            let file = File::open(item.path())?;
            let member = Member {
                size: file.metadata()?.len(),
                file,
                bin_disc: bin.then_some(disc),
            };
            let key = if prefix.is_empty() && !bin {
                "disc.cue".to_owned()
            } else {
                format!("{prefix}{name}")
            };
            ensure!(files.insert(key, member).is_none(), "Repeated disc");
        }
        let sheet = if prefix.is_empty() { "disc.cue" } else { cue };
        ensure!(
            bins > 0 && files.contains_key(&format!("{prefix}{sheet}")),
            "Missing CUE or BIN"
        );
        Ok(())
    }

    fn open(path: &Path, dat: &Path) -> Result<Self> {
        let root = path
            .canonicalize()?
            .parent()
            .context("Missing parent")?
            .to_owned();
        ensure!(path.metadata()?.len() <= 65536, "Playlist exceeds 64 KiB");
        let text = fs::read_to_string(path)?;
        let count = text.lines().count();
        ensure!((2..=32).contains(&count), "Expected 2 to 32 discs");
        // Match actual directory entries before opening anything. This
        // also rejects Windows aliases for an already listed directory.
        let dirs = fs::read_dir(&root)?.collect::<std::io::Result<Vec<_>>>()?;
        let mut files = HashMap::new();
        for (disc, line) in text.lines().enumerate() {
            let entry = line.strip_prefix("./").unwrap_or(line);
            let (dir, cue) = entry.split_once('/').context("Expected folder/disc.cue")?;
            ensure!(
                !dir.is_empty()
                    && !dir.ends_with([' ', '.'])
                    && !entry.contains(['\\', ':'])
                    && !cue.contains('/')
                    && cue.to_ascii_lowercase().ends_with(".cue"),
                "Invalid playlist entry"
            );
            let folder = dirs
                .iter()
                .find(|item| item.file_name() == dir)
                .context("Missing disc directory")?
                .path();
            ensure!(
                folder.symlink_metadata()?.is_dir()
                    && folder.canonicalize()?.parent() == Some(&root),
                "Expected a direct disc directory"
            );
            let matched = cda::check_dat(&folder, dat)?;
            ensure!(
                matched.unlisted.is_empty(),
                "Disc contains unverified files"
            );
            Self::add_disc(&mut files, &folder, &format!("{dir}/"), cue, disc)?;
        }
        Ok(Self {
            text,
            files,
            reads: vec![0; count],
        })
    }

    fn size(&self, name: &str) -> Option<u64> {
        if name == "discs.m3u" && !self.text.is_empty() {
            Some(self.text.len() as u64)
        } else {
            self.files.get(name).map(|m| m.size)
        }
    }

    fn read(&mut self, name: &str, offset: u64, out: &mut [u8]) -> Result<()> {
        let end = offset
            .checked_add(out.len() as u64)
            .context("Offset overflow")?;
        ensure!(
            end <= self.size(name).context("Unknown file")?,
            "Read past EOF"
        );
        if name == "discs.m3u" {
            out.copy_from_slice(&self.text.as_bytes()[offset as usize..end as usize]);
        } else {
            let member = self.files.get_mut(name).context("Unknown member")?;
            member.file.seek(SeekFrom::Start(offset))?;
            member.file.read_exact(out)?;
            if let Some(index) = member.bin_disc
                && !out.is_empty()
            {
                self.reads[index] += 1;
            }
        }
        Ok(())
    }
}

fn access(f: impl FnOnce(&mut Playlist) -> Result<i64>) -> i64 {
    let Ok(mut slot) = MOUNT.lock() else {
        return -1;
    };
    let Some(mount) = slot.as_mut() else {
        return -1;
    };
    f(mount).unwrap_or_else(|error| {
        eprintln!("{error:#}");
        -1
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn playlist_open(path: *const c_char, dat: *const c_char) -> i64 {
    let Ok(dat) = unsafe { CStr::from_ptr(dat) }.to_str() else {
        return -1;
    };
    unsafe { mount(path, |path| Playlist::open(path, Path::new(dat))) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cue_mount_playback(path: *const c_char) -> i64 {
    unsafe { mount(path, Playlist::single) }
}

unsafe fn mount(path: *const c_char, open: impl FnOnce(&Path) -> Result<Playlist>) -> i64 {
    let Ok(mut slot) = MOUNT.lock() else {
        return -1;
    };
    let Ok(path) = unsafe { CStr::from_ptr(path) }.to_str() else {
        return -1;
    };
    match open(Path::new(path)) {
        Ok(mount) => {
            let count = mount.reads.len();
            *slot = Some(mount);
            count as i64
        }
        Err(error) => {
            eprintln!("{error:#}");
            -1
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn playlist_reads(index: u32) -> i64 {
    access(|p| p.reads.get(index as usize).copied().context("Invalid disc"))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn playlist_size(name: *const c_char) -> i64 {
    access(|p| {
        let name = unsafe { CStr::from_ptr(name) }.to_str()?.replace('\\', "/");
        Ok(p.size(name.trim_start_matches("./"))
            .map_or(-1, |n| n as i64))
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn playlist_read(
    name: *const c_char,
    offset: u64,
    data: *mut u8,
    len: usize,
) -> i64 {
    access(|p| {
        let name = unsafe { CStr::from_ptr(name) }.to_str()?.replace('\\', "/");
        ensure!(
            !data.is_null() && len <= isize::MAX as usize,
            "Invalid read buffer"
        );
        let out = unsafe { std::slice::from_raw_parts_mut(data, len) };
        p.read(name.trim_start_matches("./"), offset, out)?;
        Ok(len as i64)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha1::{Digest, Sha1};

    fn fixture(root: &Path) -> Result<()> {
        let mut xml = String::from("<datafile>");
        for disc in [1u8, 2] {
            let dir = root.join(format!("Disc {disc}"));
            fs::create_dir(&dir)?;
            xml.push_str(&format!(r#"<game name="disc {disc}">"#));
            let cue = b"FILE track.bin BINARY\r\nTRACK 01 MODE2/2352\r\nINDEX 01 00:00:00\r\n";
            for (name, bytes) in [("game.cue", cue.as_slice()), ("track.bin", &[disc; 2352])] {
                fs::write(dir.join(name), bytes)?;
                xml.push_str(&format!(
                    r#"<rom name="{name}" size="{}" sha1="{:x}"/>"#,
                    bytes.len(),
                    Sha1::digest(bytes)
                ));
            }
            xml.push_str("</game>");
        }
        fs::write(root.join("test.dat"), xml + "</datafile>")?;
        Ok(())
    }

    #[test]
    fn single_cue_limits_reads_to_local_bin_and_cue_without_a_catalog() -> Result<()> {
        let dir = tempfile::tempdir()?;
        fixture(dir.path())?;
        let path = dir.path().join("Disc 1/game.cue");
        fs::remove_file(dir.path().join("test.dat"))?;
        let mut mount = Playlist::single(&path)?;
        assert_eq!(mount.size("disc.cue"), Some(path.metadata()?.len()));
        assert_eq!(mount.size("discs.m3u"), None);
        let mut bytes = [0; 2];
        mount.read("track.bin", 2350, &mut bytes)?;
        assert_eq!(bytes, [1, 1]);
        assert!(mount.read("../Disc 2/track.bin", 0, &mut bytes).is_err());
        fs::write(path.with_file_name("extra.txt"), b"unexpected")?;
        assert!(Playlist::single(&path).is_err());
        Ok(())
    }

    #[test]
    fn repeated_names_use_playlist_order_and_count_only_successful_bin_reads() -> Result<()> {
        let dir = tempfile::tempdir()?;
        fixture(dir.path())?;
        let path = dir.path().join("test.m3u");
        let text = "./Disc 2/game.cue\r\n./Disc 1/game.cue\r\n";
        fs::write(&path, text)?;
        let mut mount = Playlist::open(&path, &dir.path().join("test.dat"))?;
        let mut copy = vec![0; text.len()];
        mount.read("discs.m3u", 0, &mut copy)?;
        assert_eq!(copy, text.as_bytes());
        let mut buf = [0; 2];
        mount.read("Disc 1/game.cue", 0, &mut buf)?;
        mount.read("Disc 2/track.bin", 2350, &mut buf)?;
        assert_eq!(buf, [2; 2]);
        assert!(mount.read("Disc 1/track.bin", 2351, &mut buf).is_err());
        assert_eq!(mount.size("Disc 2/../test.dat"), None);
        assert_eq!(mount.reads, [1, 0]);
        mount.read("Disc 1/track.bin", 0, &mut buf)?;
        assert_eq!(buf, [1; 2]);
        assert_eq!(mount.reads, [1, 1]);
        Ok(())
    }

    #[test]
    fn rejects_unverified_or_ambiguous_discs() -> Result<()> {
        let dir = tempfile::tempdir()?;
        fixture(dir.path())?;
        let path = dir.path().join("test.m3u");
        let dat = dir.path().join("test.dat");
        for entry in [
            "../game.cue",
            "Disc 1/game.cue",
            "Disc 2/other.cue",
            "Disc 2/../game.cue",
        ] {
            fs::write(&path, format!("Disc 1/game.cue\n{entry}\n"))?;
            assert!(Playlist::open(&path, &dat).is_err());
        }
        fs::write(&path, "Disc 1/game.cue\nDisc 2/game.cue\n")?;
        fs::write(dir.path().join("Disc 2/track.bin"), [3; 2352])?;
        assert!(Playlist::open(&path, &dat).is_err());
        Ok(())
    }
}
