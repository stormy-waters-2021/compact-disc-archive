//! Decode one independent CDLA audio stream directly into original CD bytes.
//! Reject format changes before decoding. No resampling or channel conversion.
use anyhow::{Result, ensure};

pub(crate) fn flac(stream: &[u8], len: usize) -> Result<Vec<u8>> {
    let mut decoder = rusty_flac::Decoder::new(stream)?;
    let info = decoder.streaminfo();
    ensure!(
        info.channels == 2 && info.sample_rate == 44100 && info.bits_per_sample == 16,
        "Expected 16-bit stereo CD audio in FLAC"
    );
    ensure!(
        info.total_samples == 0 || info.total_samples == (len / 4) as u64,
        "FLAC frame count differs from index"
    );
    let mut frame = Vec::<i16>::new();
    let mut pcm = Vec::with_capacity(len);
    while decoder.next_frame_interleaved(&mut frame)?.is_some() {
        ensure!(pcm.len() + frame.len() * 2 <= len, "Excess FLAC samples");
        pcm.extend(frame.iter().flat_map(|sample| sample.to_le_bytes()));
        frame.clear();
    }
    ensure!(pcm.len() == len, "Short FLAC stream");
    Ok(pcm)
}

#[cfg(test)]
mod tests {
    use crate::blocks::{Kind, unpack};
    use crate::sector::SIZE;

    // One synthetic sector of alternating i16::MIN and i16::MAX channels,
    // encoded independently by FLAC 1.5.0 -8.
    const FLAC: &[u8] = &[
        102, 76, 97, 67, 0, 0, 0, 34, 16, 0, 16, 0, 0, 0, 16, 0, 0, 16, 10, 196, 66, 240, 0, 0, 2,
        76, 250, 60, 82, 202, 154, 156, 222, 62, 122, 112, 247, 6, 222, 7, 97, 109, 132, 0, 0, 40,
        32, 0, 0, 0, 114, 101, 102, 101, 114, 101, 110, 99, 101, 32, 108, 105, 98, 70, 76, 65, 67,
        32, 49, 46, 53, 46, 48, 32, 50, 48, 50, 53, 48, 50, 49, 49, 0, 0, 0, 0, 255, 248, 121, 24,
        0, 2, 75, 218, 1, 0, 3, 0, 127, 255, 175, 175,
    ];
    #[test]
    fn decode_reference_audio_and_reject_invalid_lengths() {
        let mut stored = (FLAC.len() as u64).to_le_bytes().to_vec();
        stored.extend_from_slice(FLAC);
        let raw = unpack(Kind::Flac, &stored, SIZE).unwrap();
        assert_eq!(raw, [0, 128, 255, 127].repeat(588));
        assert!(unpack(Kind::Flac, &stored, 2 * SIZE).is_err());
        assert!(unpack(Kind::Flac, &stored[..7], SIZE).is_err());
        stored.pop();
        assert!(unpack(Kind::Flac, &stored, SIZE).is_err());
        stored[..8].copy_from_slice(&((FLAC.len() - 1) as u64).to_le_bytes());
        assert!(unpack(Kind::Flac, &stored, SIZE).is_err());
    }
}
