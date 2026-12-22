//! Encode one independent CDLA audio block with the statically linked libFLAC.
use std::ffi::c_void;
use std::io::{Cursor, Write};
use std::ptr::NonNull;

use anyhow::{Context, Result, ensure};
use libflac_sys as flac;

use crate::{blocks, sector};

struct Encoder(NonNull<flac::FLAC__StreamEncoder>);

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: We own this encoder and its callback target is still alive.
        unsafe { flac::FLAC__stream_encoder_delete(self.0.as_ptr()) }
    }
}

// Keep the CDLA length prefix outside the offsets libFLAC sees. Seeking
// lets finish() fill in STREAMINFO, including the checksum of the PCM.
const PREFIX: usize = 8;
type Output = Cursor<Vec<u8>>;

unsafe extern "C" fn write(
    _: *const flac::FLAC__StreamEncoder,
    data: *const u8,
    len: usize,
    _: u32,
    _: u32,
    client: *mut c_void,
) -> flac::FLAC__StreamEncoderWriteStatus {
    // SAFETY: libFLAC supplies a readable buffer for this synchronous call.
    // The encoder has exclusive access to the cursor until it is deleted.
    let output = unsafe { &mut *client.cast::<Output>() };
    let bytes = unsafe { std::slice::from_raw_parts(data, len) };
    if output.write_all(bytes).is_ok() {
        flac::FLAC__STREAM_ENCODER_WRITE_STATUS_OK
    } else {
        flac::FLAC__STREAM_ENCODER_WRITE_STATUS_FATAL_ERROR
    }
}

unsafe extern "C" fn seek(
    _: *const flac::FLAC__StreamEncoder,
    offset: u64,
    client: *mut c_void,
) -> flac::FLAC__StreamEncoderSeekStatus {
    // SAFETY: Same cursor and exclusive access as in write().
    let output = unsafe { &mut *client.cast::<Output>() };
    if offset > (output.get_ref().len() - PREFIX) as u64 {
        return flac::FLAC__STREAM_ENCODER_SEEK_STATUS_ERROR;
    }
    output.set_position(PREFIX as u64 + offset);
    flac::FLAC__STREAM_ENCODER_SEEK_STATUS_OK
}

unsafe extern "C" fn tell(
    _: *const flac::FLAC__StreamEncoder,
    offset: *mut u64,
    client: *mut c_void,
) -> flac::FLAC__StreamEncoderTellStatus {
    // SAFETY: libFLAC supplies a writable offset and the same cursor as in write().
    unsafe { *offset = (*client.cast::<Output>()).position() - PREFIX as u64 };
    flac::FLAC__STREAM_ENCODER_TELL_STATUS_OK
}

pub(crate) fn encode(raw: &[u8], level: u32) -> Result<Vec<u8>> {
    ensure!(
        !raw.is_empty() && raw.len() <= blocks::MAX_BYTES && raw.len().is_multiple_of(sector::SIZE),
        "FLAC requires a bounded block of complete CD sectors"
    );
    let mut output = Cursor::new(vec![0; PREFIX]);
    output.set_position(PREFIX as u64);
    // SAFETY: The cursor outlives the encoder, including on error. libFLAC
    // calls the callbacks synchronously on this thread. Each input chunk
    // contains exactly two sign-extended samples per stereo frame.
    unsafe {
        let encoder = Encoder(
            NonNull::new(flac::FLAC__stream_encoder_new()).context("Allocating FLAC encoder")?,
        );
        let ptr = encoder.0.as_ptr();
        ensure!(
            flac::FLAC__stream_encoder_set_channels(ptr, 2) != 0
                && flac::FLAC__stream_encoder_set_bits_per_sample(ptr, 16) != 0
                && flac::FLAC__stream_encoder_set_sample_rate(ptr, 44_100) != 0
                && flac::FLAC__stream_encoder_set_compression_level(ptr, level) != 0
                && flac::FLAC__stream_encoder_set_total_samples_estimate(
                    ptr,
                    (raw.len() / 4) as u64
                ) != 0,
            "Configuring FLAC encoder"
        );
        let status = flac::FLAC__stream_encoder_init_stream(
            ptr,
            Some(write),
            Some(seek),
            Some(tell),
            None,
            std::ptr::from_mut(&mut output).cast(),
        );
        ensure!(
            status == flac::FLAC__STREAM_ENCODER_INIT_STATUS_OK,
            "Initializing FLAC encoder: {status}"
        );
        let mut samples = Vec::with_capacity(8192);
        for chunk in raw.chunks(4096 * 4) {
            samples.clear();
            samples.extend(
                chunk
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&b| i32::from(i16::from_le_bytes(b))),
            );
            ensure!(
                flac::FLAC__stream_encoder_process_interleaved(
                    ptr,
                    samples.as_ptr(),
                    (samples.len() / 2) as u32
                ) != 0,
                "Encoding FLAC samples"
            );
        }
        ensure!(
            flac::FLAC__stream_encoder_finish(ptr) != 0,
            "Finishing FLAC stream"
        );
    }
    let mut bytes = output.into_inner();
    let size = (bytes.len() - PREFIX) as u64;
    bytes[..PREFIX].copy_from_slice(&size.to_le_bytes());
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use md5::{Digest, Md5};

    #[test]
    fn independent_stream_has_final_metadata_and_exact_stereo_samples() -> Result<()> {
        // Cross the encoder's input chunk boundary with an incomplete last frame.
        let pcm: Vec<_> = (0..(9 * sector::SIZE / 4) as u32)
            .flat_map(|n| n.wrapping_mul(0x8001_ffff).to_le_bytes())
            .collect();
        let block = encode(&pcm, 8)?;
        let (size, stream) = block.split_first_chunk::<8>().unwrap();
        assert_eq!(u64::from_le_bytes(*size), stream.len() as u64);
        assert_eq!(&stream[..4], b"fLaC");
        // The final 16 bytes of STREAMINFO hold the original PCM checksum.
        assert_eq!(&stream[26..42], &Md5::digest(&pcm)[..]);
        assert_eq!(crate::pcm::flac(stream, pcm.len())?, pcm);
        Ok(())
    }

    #[test]
    fn rejects_empty_partial_and_oversized_blocks() {
        assert!(encode(&[], 8).is_err());
        assert!(encode(&[0; sector::SIZE - 1], 8).is_err());
        assert!(encode(&vec![0; blocks::MAX_BYTES + sector::SIZE], 8).is_err());
    }
}
