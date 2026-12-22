//! Sparse Q overrides have addresses and partial data, no captured Q CRC.
use std::fmt::Write;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use anyhow::Result;

use super::q::address;

pub(super) fn inspect(
    path: &Path,
    report: &mut String,
    checkpoint: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    let mut file = BufReader::new(File::open(path)?);
    let mut bytes = file.get_ref().metadata()?.len();
    let mut header = [0; 4];
    if bytes < 4 {
        writeln!(report, "  Truncated SBI header")?;
        return Ok(());
    }
    file.read_exact(&mut header)?;
    if &header != b"SBI\0" {
        writeln!(report, "  Unrecognized SBI signature")?;
        return Ok(());
    }
    bytes -= 4;
    let mut payload = [0; 10];
    let mut types = [0_u64; 3];
    let mut invalid = 0;
    let mut unordered = 0;
    let mut previous = None;
    let mut records = 0;
    while bytes >= 4 {
        if records % 4096 == 0 {
            checkpoint()?;
        }
        records += 1;
        file.read_exact(&mut header)?;
        let kind = header[3];
        let size = match kind {
            1 => 10,
            2 | 3 => 3,
            _ => {
                writeln!(
                    report,
                    "  Unknown SBI type {kind}, stopped before this record"
                )?;
                break;
            }
        };
        if bytes < 4 + size {
            break;
        }
        file.read_exact(&mut payload[..size as usize])?;
        bytes -= 4 + size;
        types[kind as usize - 1] += 1;
        if let Some(frame) = address(&header) {
            if previous.is_some_and(|prev| prev >= frame) {
                unordered += 1;
            }
            previous = Some(frame);
        } else {
            invalid += 1;
        }
    }
    writeln!(
        report,
        "  SBI records: {} (types 1/2/3: {}/{}/{}), invalid addresses: {invalid}, nonascending: {unordered}",
        types.iter().sum::<u64>(),
        types[0],
        types[1],
        types[2]
    )?;
    if bytes > 0 {
        writeln!(
            report,
            "  Incomplete or unsupported SBI data: {bytes} bytes unparsed"
        )?;
    }
    Ok(())
}
