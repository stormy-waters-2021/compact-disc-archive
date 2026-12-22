//! Independently decodable blocks. CDLA presets use FLAC for complete CUE
//! audio sectors. No sample or gap is synthesized.
use std::io::Read;

use crate::sector::SIZE;
use crate::{archive, audio, pcm};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

pub const MAX_BYTES: usize = 2048 * SIZE;
// The dictionary is fixed by CDLA, independent of encoder effort.
const LZMA2_DICTIONARY: u32 = 512 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
pub enum Kind {
    Zstd,
    Lzma2,
    Flac,
}

impl Kind {
    pub fn is_audio(self) -> bool {
        self == Self::Flac
    }
}

pub fn pack_lzma2(raw: &[u8], preset: u32) -> Result<Vec<u8>> {
    use std::io::Write;
    let mut options = lzma_rust2::Lzma2Options::with_preset(preset);
    options.lzma_options.dict_size = LZMA2_DICTIONARY;
    let mut encoder = lzma_rust2::Lzma2Writer::new(Vec::new(), options);
    encoder.write_all(raw)?;
    Ok(encoder.finish()?)
}

pub fn pack(kind: Kind, raw: &[u8]) -> Result<Vec<u8>> {
    ensure!(kind != Kind::Lzma2, "LZMA2 requires a page preset");
    if kind == Kind::Flac {
        return audio::flac::encode(raw, 8);
    }
    Ok(zstd::bulk::compress(raw, archive::COMPRESSION_LEVEL)?)
}

pub fn unpack(kind: Kind, encoded: &[u8], len: usize) -> Result<Vec<u8>> {
    if kind == Kind::Lzma2 {
        let mut decoder = lzma_rust2::Lzma2Reader::new(encoded, LZMA2_DICTIONARY, None);
        let mut bytes = Vec::with_capacity(len);
        decoder
            .by_ref()
            .take(len as u64 + 1)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() == len && decoder.into_inner().is_empty(),
            "Invalid LZMA2 extent"
        );
        return Ok(bytes);
    }
    if kind.is_audio() {
        let (size, stream) = encoded
            .split_first_chunk::<8>()
            .context("Missing audio length")?;
        ensure!(
            u64::from_le_bytes(*size) == stream.len() as u64,
            "Incorrect audio length"
        );
        return pcm::flac(stream, len);
    }
    Ok(zstd::bulk::decompress(encoded, len)?)
}
