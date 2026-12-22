//! Read-only Jaguar CD signature check. The header can start partway
//! into a sector. See rc_hash_jaguar_cd in RetroAchievements/rcheevos.
use crate::sector::Sector;

pub(super) fn header_order(sector: &Sector) -> Option<&'static str> {
    // Check both the repeating preamble and the marker. Require room for
    // the load address and size, but never use them to infer disc positions.
    for header in sector.windows(64 + 32 + 8) {
        let (word, order) = match &header[64..96] {
            b"ATARI APPROVED DATA HEADER ATRI " => (b"ATRI", "normal byte order"),
            b"TARA IPARPVODED TA AEHDAREA RT I" => (b"TAIR", "byte-swapped pairs"),
            _ => continue,
        };
        if header[..64]
            .as_chunks::<4>()
            .0
            .iter()
            .all(|part| part == word)
        {
            return Some(order);
        }
    }
    None
}
