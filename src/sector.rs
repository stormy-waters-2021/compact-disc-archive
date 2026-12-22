//! CD-ROM error detection and parity. See ECMA-130 Annex A and PSX-SPX
//! "CDROM Sector Encoding" for the XA layout and parity interleaving.

pub(crate) const SIZE: usize = 2352;
pub(crate) const SYNC: [u8; 12] = [0, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 0];
pub(crate) type Sector = [u8; SIZE];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Encoding {
    Literal = 0,
    Mode1 = 1,
    Form1 = 2,
    Form2 = 3,
    Audio = 4,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Check {
    Exact,
    ZeroForm2,
    EdcMismatch,
    ReservedMismatch,
    EccMismatch,
}

impl Encoding {
    pub fn header_len(self) -> usize {
        match self {
            Self::Mode1 => 16,
            Self::Form1 | Self::Form2 => 24,
            // Keep unknown sectors whole, including any bad parity.
            Self::Literal | Self::Audio => 0,
        }
    }

    pub fn stored_len(self) -> usize {
        match self {
            Self::Literal | Self::Audio => SIZE,
            Self::Mode1 => 2064,
            Self::Form1 => 2072,
            Self::Form2 => 2348,
        }
    }

    // Rebuild from the stored prefix exactly as the decoder will. The entire
    // sector must match, including the Mode 1 reserved bytes, to omit the suffix.
    pub fn check(self, original: &Sector) -> Check {
        let end = self.stored_len();
        // A zero Form 2 field can be intentional. Keep it even when the
        // computed checksum happens to be zero as well.
        if self == Self::Form2 && original[end..] == [0; 4] {
            return Check::ZeroForm2;
        }
        let mut rebuilt = [0; SIZE];
        rebuilt[..end].copy_from_slice(&original[..end]);
        self.rebuild(&mut rebuilt);
        if rebuilt == *original {
            Check::Exact
        } else if original[end..end + 4] != rebuilt[end..end + 4] {
            Check::EdcMismatch
        } else if self == Self::Mode1 && original[2068..2076] != [0; 8] {
            Check::ReservedMismatch
        } else {
            Check::EccMismatch
        }
    }

    pub fn rebuild(self, sector: &mut Sector) {
        if matches!(self, Self::Literal | Self::Audio) {
            return;
        }
        let start = if self == Self::Mode1 { 0 } else { 16 };
        let end = self.stored_len();
        let edc = checksum(&sector[start..end]);
        sector[end..end + 4].copy_from_slice(&edc.to_le_bytes());
        if self == Self::Form2 {
            return;
        }

        // XA parity treats the address and mode as zero, but the original
        // header is part of the preserved sector, even for unusual addresses.
        let header = [sector[12], sector[13], sector[14], sector[15]];
        if self == Self::Form1 {
            sector[12..16].fill(0);
        } else {
            sector[2068..2076].fill(0);
        }
        // P covers 2064 bytes. Q also covers the 172 P bytes just computed.
        parity(&mut sector[12..2248], 86, 24, 2, 86);
        parity(&mut sector[12..], 52, 43, 86, 88);
        sector[12..16].copy_from_slice(&header);
    }
}

// Slicing by eight. Row n is the contribution of one byte followed
// by n zero bytes, using the reflected CD-ROM EDC polynomial.
const EDC: [[u32; 256]; 8] = {
    let mut table = [[0; 256]; 8];
    let mut i = 0;
    while i < 256 {
        let mut x = i as u32;
        let mut bit = 0;
        while bit < 8 {
            x = (x >> 1) ^ if x & 1 == 1 { 0xd801_8001 } else { 0 };
            bit += 1;
        }
        table[0][i] = x;
        i += 1;
    }
    let mut n = 1;
    while n < table.len() {
        i = 0;
        while i < 256 {
            let x = table[n - 1][i];
            table[n][i] = (x >> 8) ^ table[0][x as u8 as usize];
            i += 1;
        }
        n += 1;
    }
    table
};

fn checksum(bytes: &[u8]) -> u32 {
    let (chunks, tail) = bytes.as_chunks::<8>();
    let mut edc = 0u32;
    for &[a, b, c, d, e, f, g, h] in chunks {
        let [a, b, c, d] = (edc ^ u32::from_le_bytes([a, b, c, d])).to_le_bytes();
        edc = EDC[7][a as usize]
            ^ EDC[6][b as usize]
            ^ EDC[5][c as usize]
            ^ EDC[4][d as usize]
            ^ EDC[3][e as usize]
            ^ EDC[2][f as usize]
            ^ EDC[1][g as usize]
            ^ EDC[0][h as usize];
    }
    // Form 2 has four more bytes after the last complete chunk.
    for &byte in tail {
        edc = (edc >> 8) ^ EDC[0][(edc as u8 ^ byte) as usize];
    }
    edc
}

// GF(256) with primitive polynomial x^8 + x^4 + x^3 + x^2 + 1.
// Invert multiplication by 3 using 3x = 2x XOR x.
const fn double(x: u8) -> u8 {
    (x << 1) ^ if x & 0x80 != 0 { 0x1d } else { 0 }
}

const DIVIDE_BY_THREE: [u8; 256] = {
    let mut table = [0; 256];
    let mut i = 0;
    while i < 256 {
        let x = i as u8;
        table[(double(x) ^ x) as usize] = x;
        i += 1;
    }
    table
};

fn parity(block: &mut [u8], words: usize, symbols: usize, row_stride: usize, step: usize) {
    let (data, codes) = block.split_at_mut(words * symbols);
    for word in 0..words {
        // Alternate the two byte lanes within each 16-bit symbol pair.
        let mut index = (word / 2) * row_stride + word % 2;
        let mut sum = 0;
        let mut weighted = 0;
        for _ in 0..symbols {
            let byte = data[index];
            sum ^= byte;
            weighted = double(weighted ^ byte);
            index += step;
            if index >= data.len() {
                index -= data.len();
            }
        }
        let first = DIVIDE_BY_THREE[(double(weighted) ^ sum) as usize];
        codes[word] = first;
        codes[word + words] = first ^ sum;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn sample(kind: Encoding) -> Sector {
        let mut data = [0; SIZE];
        data[1..11].fill(255);
        data[12..15].copy_from_slice(&[0x12, 0x34, 0x56]);
        let start = if kind == Encoding::Mode1 {
            data[15] = 1;
            16
        } else {
            data[15] = 2;
            let submode = if kind == Encoding::Form1 { 8 } else { 0x24 };
            data[16..20].copy_from_slice(&[1, 2, submode, 4]);
            data.copy_within(16..20, 20);
            24
        };
        for (i, byte) in data[..kind.stored_len()].iter_mut().enumerate().skip(start) {
            *byte = (i * 37 + 13) as u8;
        }
        kind.rebuild(&mut data);
        data
    }

    #[test]
    fn chunked_edc_matches_bitwise_crc_for_every_tail_length() {
        let mut bytes = [0; SIZE];
        let mut state = 42_u32;
        let mut expected = 0;
        for i in 0..SIZE {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            bytes[i] = (state >> 24) as u8;
            expected ^= u32::from(bytes[i]);
            for _ in 0..8 {
                expected = (expected >> 1) ^ if expected & 1 == 1 { 0xd801_8001 } else { 0 };
            }
            assert_eq!(checksum(&bytes[..=i]), expected);
        }
    }

    #[test]
    fn independent_suffix_vectors() {
        // Computed independently with bitwise CRC and direct GF(256)
        // syndrome equations. Cover every byte of both parity layers.
        for (kind, digest) in [
            (
                Encoding::Mode1,
                "5c345561f8cfb5a34bd927c0fbfa09dd39b96a803cf5048dc1011b2ca2cac498",
            ),
            (
                Encoding::Form1,
                "e8079e23c531305124ee09a4b90f477a0d23aa2e6b90aaa09d917749ad902d61",
            ),
            (
                Encoding::Form2,
                "78867e4fb73193be54cf9fef04b62c03b900b18d9bca4cead622500c0c605149",
            ),
        ] {
            let data = sample(kind);
            let hash = Sha256::digest(&data[kind.stored_len()..]);
            assert_eq!(format!("{hash:x}"), digest);
            assert_eq!(kind.check(&data), Check::Exact);
            assert_eq!(data[12..15], [0x12, 0x34, 0x56]);
        }
    }

    #[test]
    fn changes_outside_the_payload_prevent_omission() {
        for (kind, offset, expected) in [
            (Encoding::Mode1, 2068, Check::ReservedMismatch),
            (Encoding::Mode1, 12, Check::EdcMismatch),
            (Encoding::Form1, 2072, Check::EdcMismatch),
            (Encoding::Form1, 2076, Check::EccMismatch),
            (Encoding::Form1, 2351, Check::EccMismatch),
            (Encoding::Form2, 2348, Check::EdcMismatch),
        ] {
            let mut data = sample(kind);
            data[offset] ^= 1;
            assert_eq!(kind.check(&data), expected);
        }
        let mut xa = sample(Encoding::Form1);
        xa[12] = 0x31;
        assert_eq!(Encoding::Form1.check(&xa), Check::Exact);
    }

    #[test]
    fn trial_restores_mixed_encodings_and_exceptions() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let folder = root.path();
        std::fs::write(
            folder.join("disc.cue"),
            concat!(
                "FILE disc.bin BINARY\nTRACK 01 MODE1/2352\nINDEX 01 00:00:00\n",
                "TRACK 02 MODE2/2352\nINDEX 01 00:00:02\n",
                "TRACK 03 AUDIO\nINDEX 01 00:00:08\n",
            ),
        )?;
        let mode1 = sample(Encoding::Mode1);
        let mut reserved = mode1;
        reserved[2068] = 5;
        let form1 = sample(Encoding::Form1);
        let mut bad = form1;
        bad[2351] ^= 1;
        let form2 = sample(Encoding::Form2);
        let mut zero = form2;
        zero[2348..].fill(0);
        let mut different = form2;
        different[2351] ^= 1;
        let mut ambiguous = form1;
        ambiguous[20] ^= 1;
        let mut bytes = [
            mode1, reserved, form1, bad, form2, zero, different, ambiguous, form1,
        ]
        .concat();
        bytes.extend([7, 11, 22]);
        std::fs::write(folder.join("disc.bin"), &bytes)?;
        std::fs::write(folder.join("disc.sbi"), [0xff, 3])?;
        let report = crate::analyze_with_trial(folder)?;
        for line in [
            "Exact matches: 3",
            "Reconstructable bytes before compression: 572",
            "Zero Form 2 EDC (kept): 1",
            "EDC mismatch (kept): 1",
            "Mode 1 reserved bytes differ (kept): 1",
            "Sector 3 — Error correction data differs from the calculated value. Original sector preserved unchanged.",
            "Unknown: 1",
            "Audio: 1",
            "Bytes in incomplete sector: 3",
            "both restored and SHA-256 checked",
        ] {
            assert!(report.contains(line), "Missing {line} in {report}");
        }
        // Check the actual archive path with exceptions, audio and a short tail.
        let names = crate::disc::files(folder)?;
        let mut archive = tempfile::tempfile()?;
        crate::indexed::pool::write(
            &mut archive,
            folder,
            &names,
            crate::compression::Profile::Manual {
                data: 2,
                audio: 256,
            },
            &crate::Options {
                lzma_effort: Some(6),
                ..Default::default()
            },
            &mut |_, _, _| Ok(()),
        )?;
        use std::io::Seek;
        archive.rewind()?;
        let mut pooled = crate::PooledArchive::load(crate::indexed::Input::new(archive)?)?;
        let mut actual = vec![0; bytes.len()];
        pooled.read_range("disc.bin", 0, &mut actual)?;
        assert_eq!(actual, bytes);
        assert_eq!(std::fs::read(folder.join("disc.bin"))?, bytes);
        assert_eq!(std::fs::read_dir(folder)?.count(), 3);
        Ok(())
    }
}
