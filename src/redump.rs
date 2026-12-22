//! Match a complete release in a caller-supplied Redump Logiqx XML DAT.
//! Catalog names are lookup keys only. Never open a path from the XML.
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::sync::mpsc;
use std::thread;

use anyhow::{Context, Result, ensure};
use md5::Md5;
use roxmltree::{Document, Node, ParsingOptions};
use sha1::{Digest, Sha1};
use sha2::Sha256;

#[derive(Debug, PartialEq, Eq)]
pub struct Match {
    pub release: String,
    pub covered: usize,
    pub unlisted: Vec<String>,
}

struct Checksums {
    size: u64,
    sha1: String,
    md5: String,
    crc: String,
}

impl Checksums {
    fn read(
        path: &Path,
        mut sha256: Option<&mut Sha256>,
        advance: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<Self> {
        let mut file = File::open(path)?;
        let parallel = sha256.is_some()
            && file.metadata()?.len() >= 1024 * 1024
            && thread::available_parallelism().is_ok_and(|n| n.get() >= 3);
        let mut sha1 = Sha1::new();
        let mut md5 = Md5::new();
        let mut crc = crc32fast::Hasher::new();
        let mut size = 0;
        let mut consume = |bytes: &[u8]| {
            size += bytes.len() as u64;
            sha1.update(bytes);
            crc.update(bytes);
            if let Some(hash) = &mut sha256 {
                hash.update(bytes);
            }
            advance(bytes.len() as u64)
        };
        if !parallel || !parallel_md5(&mut file, &mut md5, &mut consume)? {
            let mut buffer = [0; 65536];
            loop {
                let n = file.read(&mut buffer)?;
                if n == 0 {
                    break;
                }
                md5.update(&buffer[..n]);
                consume(&buffer[..n])?;
            }
        }
        Ok(Self {
            size,
            sha1: format!("{:x}", sha1.finalize()),
            md5: format!("{:x}", md5.finalize()),
            crc: format!("{:08x}", crc.finalize()),
        })
    }

    fn check(&self, rom: Node<'_, '_>) -> Result<()> {
        ensure!(
            rom.attribute("size")
                .context("No DAT size")?
                .parse::<u64>()?
                == self.size,
            "Size differs"
        );
        ensure!(
            rom.attribute("sha1")
                .context("No DAT SHA-1")?
                .eq_ignore_ascii_case(&self.sha1),
            "SHA-1 differs"
        );
        for (field, expected) in [("md5", &self.md5), ("crc", &self.crc)] {
            if let Some(value) = rom.attribute(field) {
                ensure!(value.eq_ignore_ascii_case(expected), "DAT {field} differs");
            }
        }
        Ok(())
    }
}

// Circulate two buffers so MD5 can run on the previous chunk without
// copying the file or letting the reader get arbitrarily far ahead.
fn parallel_md5(
    file: &mut File,
    md5: &mut Md5,
    consume: &mut dyn FnMut(&[u8]) -> Result<()>,
) -> Result<bool> {
    thread::scope(|scope| {
        let (send, chunks) = mpsc::channel::<(Vec<u8>, usize)>();
        let (recycle, buffers) = mpsc::channel();
        for _ in 0..2 {
            recycle.send(vec![0; 256 * 1024])?;
        }
        let worker = thread::Builder::new().spawn_scoped(scope, move || {
            for (buffer, len) in chunks {
                md5.update(&buffer[..len]);
                // At EOF the caller no longer needs the final buffer.
                let _ = recycle.send(buffer);
            }
        });
        let Ok(worker) = worker else {
            return Ok(false);
        };
        loop {
            let mut buffer = buffers.recv()?;
            let n = file.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            consume(&buffer[..n])?;
            send.send((buffer, n)).context("MD5 worker stopped")?;
        }
        drop(send);
        worker
            .join()
            .map_err(|_| anyhow::anyhow!("MD5 worker panicked"))?;
        Ok(true)
    })
}

fn is_bin_track(name: &str) -> bool {
    Path::new(name)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("bin"))
}

fn check_entry(game: Node<'_, '_>, files: &BTreeMap<&str, Checksums>) -> Result<Match> {
    let release = game.attribute("name").context("Missing release name")?;
    let mut remaining = files
        .keys()
        .copied()
        .collect::<std::collections::BTreeSet<_>>();
    let mut covered = 0;
    for rom in game.children().filter(|n| n.has_tag_name("rom")) {
        let name = rom.attribute("name").context("Missing ROM name")?;
        ensure!(
            remaining.remove(name),
            "Missing or repeated DAT file {name:?}"
        );
        ensure!(
            matches!(rom.attribute("status"), None | Some("good" | "verified")),
            "Unverified DAT status for {name:?}"
        );
        files[name]
            .check(rom)
            .with_context(|| format!("Checking {name:?}"))?;
        covered += 1;
    }
    for name in &remaining {
        ensure!(!is_bin_track(name), "Track absent from release: {name:?}");
    }
    Ok(Match {
        release: release.to_owned(),
        covered,
        unlisted: remaining.into_iter().map(str::to_owned).collect(),
    })
}

// The document borrows the XML for one operation. Never reuse file checksums
// across discs or between a source check and its restored copy.
pub(crate) struct Catalog<'a>(Document<'a>);

pub(crate) fn read(path: &Path) -> Result<String> {
    fs::read_to_string(path).context("Read the extracted Redump XML DAT")
}

impl<'a> Catalog<'a> {
    pub(crate) fn parse(text: &'a str) -> Result<Self> {
        // Redump declares the Logiqx external DTD. roxmltree never fetches it.
        let doc = Document::parse_with_options(
            text,
            ParsingOptions {
                allow_dtd: true,
                ..Default::default()
            },
        )
        .context("Invalid Redump XML DAT")?;
        ensure!(
            doc.root_element().has_tag_name("datafile"),
            "Expected a Redump datafile"
        );
        Ok(Self(doc))
    }

    pub(crate) fn check(&self, folder: &Path, names: &[String]) -> Result<Match> {
        self.check_with_progress(folder, names, &mut |_| Ok(()))
    }

    pub(crate) fn check_with_progress(
        &self,
        folder: &Path,
        names: &[String],
        advance: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<Match> {
        self.check_files(folder, names, None, advance)
    }

    // The final Bundle pass needs both sets of checksums from the same
    // restored files. Keep the independent SHA-256 check during decoding.
    pub(crate) fn check_files(
        &self,
        folder: &Path,
        names: &[String],
        expected_manifest: Option<&str>,
        advance: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<Match> {
        let first = names
            .iter()
            .find(|n| is_bin_track(n))
            .context("The Redump DAT check requires at least one BIN track.")?;
        let mut files = BTreeMap::new();
        let mut manifest = String::new();
        for name in names {
            let mut sha256 = expected_manifest.map(|_| Sha256::new());
            let sums = Checksums::read(&folder.join(name), sha256.as_mut(), advance)?;
            if let Some(hash) = sha256 {
                manifest.push_str(&format!("{:x} *disc/{name}\n", hash.finalize()));
            }
            files.insert(name.as_str(), sums);
        }
        if let Some(expected) = expected_manifest {
            ensure!(
                manifest == expected,
                "File names or contents differ from {}",
                folder.display()
            );
        }
        let root = self.0.root_element();
        let mut failure = None;
        for (index, game) in root
            .children()
            .filter(|n| n.has_tag_name("game") || n.has_tag_name("machine"))
            .enumerate()
        {
            // Poll for cancellation while searching large catalogs, without adding bytes.
            if index > 0 && index % 1024 == 0 {
                advance(0)?;
            }
            if !game
                .children()
                .any(|n| n.has_tag_name("rom") && n.attribute("name") == Some(first.as_str()))
            {
                continue;
            }
            match check_entry(game, &files) {
                Ok(found) => return Ok(found),
                Err(error) => failure = Some(error),
            }
        }
        if let Some(error) = failure {
            return Err(error).context("Redump DAT mismatch");
        }
        anyhow::bail!(
            "No Redump DAT release contains {first:?}. Check the edition and exact filenames."
        )
    }
}
