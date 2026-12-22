use std::fs;
use std::path::Path;

use anyhow::Result;
use cda::{Options, analyze, analyze_with_trial};
use sha1::{Digest, Sha1};
use tempfile::tempdir;

// Independent polynomial division of the ten message bytes times x^16,
// followed by complement. Each position advances one frame.
const Q: [[u8; 12]; 4] = [
    [1, 1, 1, 0, 0, 0, 0, 0, 2, 0, 0x5a, 0x28],
    [1, 1, 1, 0, 0, 1, 0, 0, 2, 1, 0xe0, 0x58],
    [1, 1, 3, 0, 0, 2, 0, 0, 2, 2, 0xb1, 0x4f],
    [1, 1, 1, 0, 0, 3, 0, 0, 2, 3, 0x84, 0x99],
];
const SHEET: &str =
    "FILE disc.bin BINARY\r\nTRACK 01 AUDIO\r\nINDEX 01 00:00:00\r\nINDEX 03 00:00:02\r\n";

fn grouped(q: &[u8; 12]) -> [u8; 96] {
    let mut channels = [0x9a; 96];
    channels[12..24].copy_from_slice(q);
    channels
}

fn symbols(q: &[u8; 12]) -> [u8; 96] {
    let mut raw = [0x83; 96];
    for (i, byte) in raw.iter_mut().enumerate() {
        *byte |= (q[i / 8] >> (7 - i % 8) & 1) << 6;
    }
    raw
}

// One minute of synthetic audio positions, crossing a trial block boundary.
// Create the Q checksum independently by dividing a 96-bit polynomial.
#[test]
fn one_minute_subchannel_trial() -> Result<()> {
    let dir = tempdir()?;
    let bcd = |n: u8| ((n / 10) << 4) | (n % 10);
    let time = |frame: usize| {
        [
            bcd((frame / 4500) as u8),
            bcd((frame / 75 % 60) as u8),
            bcd((frame % 75) as u8),
        ]
    };
    for packing in ["Channels", "Symbols"] {
        let mut bytes = Vec::new();
        for frame in 0..4500 {
            let mut q = [0; 12];
            q[..3].copy_from_slice(&[1, 1, 1]);
            q[3..6].copy_from_slice(&time(frame));
            q[7..10].copy_from_slice(&time(frame + 150));
            let mut value = q.iter().fold(0_u128, |v, b| (v << 8) | u128::from(*b));
            for shift in (0..80).rev() {
                if value & (1 << (shift + 16)) != 0 {
                    value ^= 0x11021 << shift;
                }
            }
            q[10..].copy_from_slice(&(!(value as u16)).to_be_bytes());
            let mut record = [0; 96];
            if packing == "Channels" {
                record[12..24].copy_from_slice(&q);
            } else {
                record = symbols(&q).map(|v| v & 0x40);
            }
            bytes.extend(record);
        }
        fs::write(dir.path().join("minute.sub"), &bytes)?;
        let report = analyze_with_trial(dir.path())?;
        assert!(
            report.contains("Q positions: 4500, CRC mismatches: 0"),
            "{report}"
        );
        assert!(report.contains("[0, 4500, 0, 0, 0, 0, 0, 0]"));
        assert!(report.contains("byte-checked): 432000 bytes"));
        println!("{packing} {report}");
    }
    Ok(())
}

fn indexed_roundtrip(root: &Path) -> Result<()> {
    let source = root.join("in");
    let mut xml = String::from("<datafile><game name=\"Test\">");
    for name in ["disc.bin", "disc.cue"] {
        let bytes = fs::read(source.join(name))?;
        xml.push_str(&format!(
            r#"<rom name="{name}" size="{}" sha1="{:x}"/>"#,
            bytes.len(),
            Sha1::digest(bytes)
        ));
    }
    let dat = root.join("reference.dat");
    fs::write(&dat, xml + "</game></datafile>")?;
    let options = Options {
        dat: Some(dat),
        ..Default::default()
    };
    let path = root.join("test.cdla");
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_cda"))
        .arg("analyze")
        .arg(&source)
        .arg("--dat")
        .arg(options.dat.as_ref().unwrap())
        .output()?;
    assert!(result.status.success());
    let text = String::from_utf8(result.stdout)?;
    assert!(text.contains("Redump DAT matched 2 files"));
    let report = options.compress(&source, &path)?;
    let found = report.reference.unwrap();
    assert_eq!(found.covered, 2);
    assert_eq!(found.unlisted.len(), report.files - 2);
    for name in found.unlisted {
        assert!(text.contains(&format!("Outside DAT coverage: {name}")));
    }
    let restored = root.join("out");
    options.extract(&path, &restored)?;
    options.verify(&path, Some(&source))?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        assert_eq!(
            fs::read(entry.path())?,
            fs::read(restored.join(entry.file_name()))?
        );
    }
    Ok(())
}

#[test]
fn separate_channels_compare_by_address_preserve_disagreement_and_invalid_crc() -> Result<()> {
    let dir = tempdir()?;
    let folder = dir.path().join("in");
    fs::create_dir(&folder)?;
    fs::write(folder.join("disc.cue"), SHEET)?;
    fs::write(folder.join("disc.bin"), [0; 2352 * 4])?;
    // Start one frame late. Q at frame 2 agrees with INDEX 03. Q at
    // frame 3 deliberately returns to INDEX 01. Last Q has a bad CRC.
    let mut bytes = [
        grouped(&Q[1]),
        grouped(&Q[2]),
        grouped(&Q[3]),
        grouped(&Q[0]),
    ]
    .concat();
    bytes[3 * 96 + 22] ^= 1;
    bytes.push(0x55);
    fs::write(folder.join("disc.SUB"), &bytes)?;
    fs::write(folder.join("disc.sbi"), b"SBI\0\x00\x02\x00\x01short")?;
    let report = analyze_with_trial(&folder)?;
    for expected in [
        "Inferred P-W packing: Channels",
        "4 complete records, 1 trailing bytes",
        "CRC mismatches: 1",
        "Q/CUE comparisons: 3, differences: 1",
        "Difference at absolute frame 153",
        "P-W trial (complete records, byte-checked): 384 bytes",
        "unparsed",
    ] {
        assert!(report.contains(expected), "{report}");
    }
    indexed_roundtrip(dir.path())
}

#[test]
fn recognizes_combined_symbols_and_preserves_main_and_sub_bytes() -> Result<()> {
    let dir = tempdir()?;
    let folder = dir.path().join("in");
    fs::create_dir(&folder)?;
    fs::write(folder.join("disc.cue"), SHEET)?;
    let mut bytes = Vec::new();
    for q in &Q[..3] {
        bytes.extend([0xfe; 2352]);
        bytes.extend(symbols(q));
    }
    fs::write(folder.join("disc.bin"), &bytes)?;
    let report = analyze_with_trial(&folder)?;
    assert!(report.contains("2448-byte candidate"));
    assert!(report.contains("Inferred P-W packing: Symbols"));
    assert!(report.contains("Q/CUE comparisons: 3, differences: 0"));
    assert!(report.contains("Raw sectors (2352 bytes each): 0"));
    indexed_roundtrip(dir.path())
}

#[test]
fn malformed_sparse_sidecars_never_change_the_dump() -> Result<()> {
    let dir = tempdir()?;
    let folder = dir.path();
    let path = folder.join("disc.sbi");
    let mut records = b"SBI\0".to_vec();
    for (n, kind) in [(1, 1), (2, 2), (2, 3), (0x7a, 3)] {
        records.extend([0, 2, n, kind]);
        records.extend(vec![42; if kind == 1 { 10 } else { 3 }]);
    }
    records.extend([0, 2, 5, 4]);
    fs::write(&path, &records)?;
    let report = analyze(folder)?;
    for expected in [
        "SBI records: 4 (types 1/2/3: 1/1/2)",
        "invalid addresses: 1",
        "nonascending: 1",
        "Unknown SBI type 4",
        "No 96-byte P-W source",
    ] {
        assert!(report.contains(expected), "{report}");
    }
    assert_eq!(records, fs::read(&path)?);
    for (input, expected) in [
        ("S", "Truncated SBI header"),
        ("Bad!", "Unrecognized SBI signature"),
    ] {
        fs::write(&path, input)?;
        assert!(analyze(folder)?.contains(expected));
    }
    Ok(())
}

#[test]
fn clonecd_and_empty_sub_are_preserved_without_inventing_a_layout() -> Result<()> {
    let dir = tempdir()?;
    let folder = dir.path().join("in");
    fs::create_dir(&folder)?;
    fs::write(folder.join("Disc.ccd"), "[CloneCD]\nVersion=3\n")?;
    fs::write(folder.join("Disc.img"), [0; 2352])?;
    assert!(analyze(&folder)?.contains("Missing matching .sub"));
    fs::write(folder.join("Disc.sub"), [0; 96])?;
    let report = analyze(&folder)?;
    assert!(report.contains("P-W packing uncertain"));
    assert!(report.contains("Nonzero P-W records: 0/1"));
    assert!(report.contains("IMG/SUB lengths consistent"));
    assert!(!report.contains("Missing matching"));
    fs::write(folder.join("Disc.sub"), [])?;
    assert!(analyze(&folder)?.contains("IMG/SUB lengths inconsistent"));
    let path = dir.path().join("disc.tar.zst");
    cda::compress(&folder, &path)?;
    cda::verify(&path, Some(&folder))?;
    Ok(())
}

#[test]
fn length_only_cannot_identify_packing_and_declared_gaps_disable_comparison() -> Result<()> {
    let dir = tempdir()?;
    let folder = dir.path();
    fs::write(folder.join("disc.bin"), vec![0; 51 * 2352])?; // also 49 * 2448
    fs::write(folder.join("disc.cue"), SHEET)?;
    fs::write(folder.join("disc.sub"), Q.map(|q| symbols(&q)).concat())?;
    let report = analyze(folder)?;
    assert!(!report.contains("2448-byte candidate"));
    assert!(report.contains("Length differs"));
    for prefix in ["REM SESSION 01\n", ""] {
        let sheet = if prefix.is_empty() {
            SHEET.replace("INDEX 01", "PREGAP 00:02:00\nINDEX 01")
        } else {
            format!("{prefix}{SHEET}")
        };
        fs::write(folder.join("disc.cue"), sheet)?;
        let report = analyze(folder)?;
        assert!(report.contains("comparison unavailable"));
        assert!(report.contains("Q/CUE comparisons: 0"));
    }
    Ok(())
}

#[test]
fn two_declared_sessions_preserve_nonzero_channels_without_guessing_timing() -> Result<()> {
    let dir = tempdir()?;
    let folder = dir.path().join("in");
    fs::create_dir(&folder)?;
    let cue = concat!(
        "REM SESSION 01\r\nFILE disc.bin BINARY\r\n",
        "TRACK 01 AUDIO\r\nINDEX 01 00:00:00\r\n",
        "REM SESSION 02\r\nTRACK 02 AUDIO\r\n",
        "INDEX 00 00:00:02\r\nINDEX 01 00:00:03\r\n"
    );
    fs::write(folder.join("disc.cue"), cue)?;
    fs::write(folder.join("disc.bin"), [0x33; 4 * 2352])?;
    for raw in [false, true] {
        let mut pw = Vec::new();
        for (frame, q) in Q.iter().enumerate() {
            let mut record = if raw { symbols(q) } else { grouped(q) };
            for (column, byte) in record.iter_mut().enumerate() {
                // Exercise distinct P and R-W bits without altering Q.
                if raw {
                    *byte ^= (frame * 31 + column) as u8 & 0xbf;
                } else if !(12..24).contains(&column) {
                    *byte ^= (frame * 31 + column) as u8;
                }
            }
            pw.extend(record);
        }
        fs::write(folder.join("disc.sub"), &pw)?;
        let report = analyze_with_trial(&folder)?;
        assert!(report.contains("REM SESSION 02"));
        assert!(report.contains("session declarations require a separate timeline"));
        assert!(report.contains("Separate P-W channel streams with Zstd"));
        assert!(report.contains("Q/CUE comparisons: 0"));
    }
    indexed_roundtrip(dir.path())
}
