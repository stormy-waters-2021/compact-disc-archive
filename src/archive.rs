//! The archive contains sorted disc/<filename> entries followed by SHA256SUMS.
//! Ordinary tar, zstd and sha256sum can recover and check the data independently.
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};

use crate::disc;

pub(crate) const COMPRESSION_LEVEL: i32 = 6;
const CHECKSUMS: &str = "SHA256SUMS";

pub(crate) fn manifest_with_progress(
    folder: &Path,
    names: &[String],
    advance: &mut dyn FnMut(u64) -> Result<()>,
) -> Result<String> {
    let mut manifest = String::new();
    for name in names {
        let file = File::open(folder.join(name))?;
        manifest.push_str(&checksum_line(name, file, io::sink(), advance)?);
    }
    Ok(manifest)
}

// Hash the exact bytes we send to the destination. Verification uses io::sink().
fn checksum_line(
    name: &str,
    mut reader: impl Read,
    mut destination: impl Write,
    advance: &mut dyn FnMut(u64) -> Result<()>,
) -> Result<String> {
    let mut hash = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let size = reader.read(&mut buffer)?;
        if size == 0 {
            break;
        }
        destination.write_all(&buffer[..size])?;
        hash.update(&buffer[..size]);
        advance(size as u64)?;
    }
    Ok(format!("{:x} *disc/{name}\n", hash.finalize()))
}

pub fn write(output: impl Write, folder: &Path, names: &[String], manifest: &str) -> Result<()> {
    let mut encoder = zstd::Encoder::new(output, COMPRESSION_LEVEL)?;
    encoder.include_checksum(true)?;
    let mut tar = tar::Builder::new(encoder);
    for name in names {
        let file = File::open(folder.join(name))?;
        let size = file.metadata()?.len();
        tar.append_data(&mut header(size), format!("disc/{name}"), file)?;
    }
    tar.append_data(
        &mut header(manifest.len() as u64),
        CHECKSUMS,
        manifest.as_bytes(),
    )?;
    tar.into_inner()?.finish()?;
    Ok(())
}

fn header(size: u64) -> tar::Header {
    let mut header = tar::Header::new_gnu();
    header.set_mode(0o644);
    header.set_size(size);
    header
}

/// Only accept the simple layout we write. Never delegate path creation to tar.
pub fn read(
    input: impl Read,
    destination: Option<&Path>,
    advance: &mut dyn FnMut(u64) -> Result<()>,
) -> Result<String> {
    let decoder = zstd::Decoder::new(input)?;
    let mut tar = tar::Archive::new(decoder);
    let mut manifest = String::new();
    let mut last_name = String::new();
    let mut verified = false;

    for entry in tar.entries()? {
        let mut entry = entry?;
        ensure!(!verified, "Unexpected entry after checksums");
        ensure!(
            entry.header().entry_type().is_file(),
            "Expected regular files only"
        );
        let path = String::from_utf8(entry.path_bytes().into_owned())?;
        if path == CHECKSUMS {
            ensure!(!manifest.is_empty(), "Missing disc files");
            ensure!(
                entry.size() == manifest.len() as u64,
                "Wrong checksum list size"
            );
            let mut stored = String::new();
            entry.read_to_string(&mut stored)?;
            ensure!(stored == manifest, "SHA-256 verification failed");
            verified = true;
            continue;
        }

        let name = path
            .strip_prefix("disc/")
            .context("Unexpected archive path")?;
        disc::validate_name(name)?;
        ensure!(
            name > last_name.as_str(),
            "Duplicate or out-of-order file {name:?}"
        );
        let line = match destination {
            Some(folder) => {
                checksum_line(name, entry, File::create_new(folder.join(name))?, advance)?
            }
            None => checksum_line(name, entry, io::sink(), advance)?,
        };
        manifest.push_str(&line);
        last_name = name.to_owned();
    }
    ensure!(verified, "Missing SHA256SUMS");

    // tar stops at the first zero block. Consume the second and reach the
    // end of the Zstandard frame so even a truncated checksum is detected.
    let mut decoder = tar.into_inner();
    let mut end = [0; 512];
    decoder.read_exact(&mut end)?;
    ensure!(
        end == [0; 512] && decoder.read(&mut [0])? == 0,
        "Invalid archive ending"
    );
    Ok(manifest)
}
