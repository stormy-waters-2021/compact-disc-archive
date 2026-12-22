//! Read-only Q decoding for both common P-W packings.
//! Reference layouts in PSX-SPX, CDROM Disk Images and CDROM Subchannel Images.
use crate::disc_model::Marker;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Packing {
    Channels,
    Symbols,
}

pub(super) fn bcd(value: u8) -> Option<u8> {
    let (hi, lo) = (value >> 4, value & 15);
    (hi < 10 && lo < 10).then_some(hi * 10 + lo)
}

pub(super) fn address(bytes: &[u8]) -> Option<u64> {
    let minutes = bcd(bytes[0])?;
    let seconds = bcd(bytes[1])?;
    let frames = bcd(bytes[2])?;
    (seconds < 60 && frames < 75)
        .then_some((minutes as u64 * 60 + seconds as u64) * 75 + frames as u64)
}

pub(super) fn channel_q(input: &[u8], packing: Packing) -> [u8; 12] {
    let mut q = [0; 12];
    match packing {
        Packing::Channels => q.copy_from_slice(&input[12..24]),
        Packing::Symbols => {
            for (dest, symbols) in q.iter_mut().zip(input.as_chunks::<8>().0) {
                *dest = symbols
                    .iter()
                    .fold(0, |v, symbol| (v << 1) | ((symbol >> 6) & 1));
            }
        }
    }
    q
}

pub(super) fn valid_crc(q: &[u8; 12]) -> bool {
    let mut crc = 0_u16;
    for &byte in &q[..10] {
        crc ^= (byte as u16) << 8;
        for _ in 0..8 {
            crc = (crc << 1) ^ if crc & 0x8000 != 0 { 0x1021 } else { 0 };
        }
    }
    (!crc).to_be_bytes() == q[10..]
}

// ADR 1 for a program-area position. TOC points and lead-out need other rules.
pub(super) fn position(q: &[u8; 12]) -> Option<(u64, Marker)> {
    if q[0] & 15 != 1 || q[1] == 0 || q[6] != 0 {
        return None;
    }
    address(&q[3..6])?;
    Some((
        address(&q[7..10])?,
        Marker {
            track: bcd(q[1])?,
            index: bcd(q[2])?,
            data: q[0] & 0x40 != 0,
        },
    ))
}
