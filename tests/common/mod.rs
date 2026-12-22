//! Edit synthetic indexes independently of the archive writer.
use anyhow::Result;
use serde_json::Value;
use sha2::{Digest, Sha256};

pub fn index_start(archive: &[u8]) -> Result<usize> {
    let footer = archive.len() - 40;
    let size = u64::from_le_bytes(archive[footer + 32..].try_into()?) as usize;
    Ok(footer - size)
}

pub fn split_index(archive: &[u8]) -> Result<(&[u8], Value)> {
    let start = index_start(archive)?;
    let json = zstd::decode_all(&archive[start..archive.len() - 40])?;
    Ok((&archive[..start], serde_json::from_slice(&json)?))
}

// A valid footer makes the reader check the changed fields inside the index.
pub fn with_index(prefix: &[u8], value: &Value) -> Result<Vec<u8>> {
    let index = zstd::bulk::compress(&serde_json::to_vec(value)?, 1)?;
    let mut bytes = prefix.to_vec();
    bytes.extend_from_slice(&index);
    bytes.extend_from_slice(&Sha256::digest(&index));
    bytes.extend_from_slice(&(index.len() as u64).to_le_bytes());
    Ok(bytes)
}
