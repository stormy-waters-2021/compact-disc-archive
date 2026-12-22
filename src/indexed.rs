//! CDLA single-disc and CDLAS set readers. See docs/FORMAT.md for the byte layout.
pub(crate) mod pool;
pub(crate) mod set;

use std::fmt::Write as _;
use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::blocks::{self, Kind};

const CDLA_HEADER: &[u8; 8] = b"CDLA\x02\r\n\x1a";
const CDLAS_HEADER: &[u8; 8] = b"CDLS\x02\r\n\x1a";
const HEADER_SIZE: u64 = CDLA_HEADER.len() as u64;
const DEFAULT_CACHE_BLOCKS: usize = 4;
const MAX_INDEX: usize = 32 * 1024 * 1024;
const FOOTER: u64 = 40;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Block {
    offset: u64,
    stored: u32,
    raw: u32,
    kind: Kind,
    crc: u32,
    sha256: String,
}

#[derive(Clone, Debug, Default)]
pub struct Stats {
    pub pool: pool::PoolStats,
    pub blocks: usize,
    pub reused: usize,
    pub saved: u64,
    pub audio_blocks: usize,
    pub index_bytes: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Cdla,
    Cdlas,
    Other,
}

// Carry the detected format with its open file through verification and extraction.
pub(crate) struct Input {
    file: File,
    format: Format,
}

impl Input {
    pub(crate) fn open(path: &Path) -> Result<Self> {
        Self::new(File::open(path)?)
    }

    pub(crate) fn new(mut file: File) -> Result<Self> {
        let mut magic = [0; 8];
        file.read_exact(&mut magic)?;
        let format = detect(&magic)?;
        if format == Format::Other {
            file.rewind()?;
        }
        Ok(Self { file, format })
    }

    pub(crate) fn is_set(&self) -> bool {
        self.format == Format::Cdlas
    }

    pub(crate) fn is_indexed(&self) -> bool {
        self.format != Format::Other
    }

    pub(crate) fn into_file(self) -> File {
        self.file
    }
}

// Leave unrecognized streams to the tar.zst decoder, but never guess
// a layout for an unsupported version of a known archive family.
fn detect(magic: &[u8; 8]) -> Result<Format> {
    let (name, header, format) = match &magic[..4] {
        b"CDLA" => ("CDLA", CDLA_HEADER, Format::Cdla),
        b"CDLS" => ("CDLAS", CDLAS_HEADER, Format::Cdlas),
        b"CDLP" => anyhow::bail!("CDLAP is a protection file. Supply the archive instead"),
        _ if magic.starts_with(b"CDL") => anyhow::bail!("Unsupported archive signature"),
        _ => return Ok(Format::Other),
    };
    ensure!(magic[5..] == header[5..], "Invalid {name} header");
    ensure!(
        magic[4] == header[4],
        "Unsupported {name} version {}",
        magic[4]
    );
    Ok(format)
}

#[test]
fn only_the_current_disc_and_set_headers_are_accepted() {
    for header in [CDLA_HEADER, CDLAS_HEADER] {
        let mut input = *header;
        for version in 0..=u8::MAX {
            input[4] = version;
            assert_eq!(detect(&input).is_ok(), version == header[4]);
        }
    }
}

fn write_index(output: &mut File, value: &impl Serialize) -> Result<()> {
    let json = serde_json::to_vec(value)?;
    ensure!(json.len() <= MAX_INDEX, "Index too large");
    let index = zstd::bulk::compress(&json, crate::archive::COMPRESSION_LEVEL)?;
    ensure!(index.len() <= MAX_INDEX, "Compressed index too large");
    output.write_all(&index)?;
    output.write_all(&Sha256::digest(&index))?;
    output.write_all(&(index.len() as u64).to_le_bytes())?;
    Ok(())
}

fn read_index<T: serde::de::DeserializeOwned>(file: &mut File) -> Result<(T, u64, u64)> {
    let footer = file.seek(SeekFrom::End(-(FOOTER as i64)))?;
    let mut digest = [0; 32];
    file.read_exact(&mut digest)?;
    let mut size = [0; 8];
    file.read_exact(&mut size)?;
    let size = u64::from_le_bytes(size);
    ensure!(
        size <= MAX_INDEX as u64 && size + HEADER_SIZE <= footer,
        "Invalid index size"
    );
    let end = footer - size;
    file.seek(SeekFrom::Start(end))?;
    let mut index = vec![0; size as usize];
    file.read_exact(&mut index)?;
    ensure!(
        Sha256::digest(&index)[..] == digest,
        "Index checksum mismatch"
    );
    let json = zstd::bulk::decompress(&index, MAX_INDEX)?;
    // Avoid retaining both buffers while allocating the parsed file and block tables.
    drop(index);
    let entries = serde_json::from_slice(&json)?;
    Ok((entries, end, size + FOOTER + HEADER_SIZE))
}

// Verification and extraction hash the same decoded bytes for every indexed format.
struct RestoredFile<'a> {
    name: &'a str,
    output: Option<BufWriter<File>>,
    hash: Sha256,
}

impl<'a> RestoredFile<'a> {
    fn new(folder: Option<&Path>, name: &'a str) -> Result<Self> {
        let file = folder
            .map(|dir| File::create_new(dir.join(name)))
            .transpose()?;
        Ok(Self {
            name,
            // Batch sector-sized writes for extraction and temporary verification files.
            output: file.map(|file| BufWriter::with_capacity(256 * 1024, file)),
            hash: Sha256::new(),
        })
    }

    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        if let Some(output) = &mut self.output {
            output.write_all(bytes)?;
        }
        self.hash.update(bytes);
        Ok(())
    }

    fn finish(mut self, expected: &str, manifest: &mut String) -> Result<()> {
        if let Some(output) = &mut self.output {
            output.flush()?;
        }
        let sum = format!("{:x}", self.hash.finalize());
        ensure!(sum == expected, "File SHA-256 mismatch for {:?}", self.name);
        writeln!(manifest, "{sum} *disc/{}", self.name)?;
        Ok(())
    }
}

fn stored_bytes(file: &mut File, block: &Block) -> Result<Vec<u8>> {
    file.seek(SeekFrom::Start(block.offset))?;
    let mut stored = vec![0; block.stored as usize];
    file.read_exact(&mut stored)?;
    ensure!(
        crc32fast::hash(&stored) == block.crc,
        "Stored block CRC mismatch"
    );
    Ok(stored)
}

fn decode(file: &mut File, block: &Block) -> Result<Vec<u8>> {
    let stored = stored_bytes(file, block)?;
    decode_stored(block, &stored)
}

fn decode_stored(block: &Block, stored: &[u8]) -> Result<Vec<u8>> {
    let bytes = blocks::unpack(block.kind, stored, block.raw as usize)?;
    verify_block(block, bytes)
}

fn verify_block(block: &Block, bytes: Vec<u8>) -> Result<Vec<u8>> {
    ensure!(
        bytes.len() == block.raw as usize
            && format!("{:x}", Sha256::digest(&bytes)) == block.sha256,
        "Block SHA-256 mismatch"
    );
    Ok(bytes)
}
