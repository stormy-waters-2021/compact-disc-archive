//! Time only the final verification of a synthetic three-disc Balanced set.
use std::fs;
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use cda::{ArchiveStage, Options};
use sha1::{Digest, Sha1};
use sha2::Sha256;

fn main() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let dat = dir.path().join("fixture.dat");
    let options = Options {
        dat: Some(dat.clone()),
        ..Default::default()
    };
    let mut xml = String::from("<datafile>");
    let mut inputs = Vec::new();
    // Incompressible prefixes and zero padding, with the first half shared.
    let mut bin = vec![0u8; 2352 * 49_152];
    let mut seed = 23u32;
    for (i, sector) in bin.as_chunks_mut::<2352>().0.iter_mut().enumerate() {
        for byte in &mut sector[..384] {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            *byte = seed as u8;
        }
        sector[384..388].copy_from_slice(&(i as u32).to_le_bytes());
    }
    for disc in 1..=3 {
        let folder = dir.path().join(format!("Disc {disc}"));
        fs::create_dir(&folder)?;
        for sector in bin.as_chunks_mut::<2352>().0.iter_mut().skip(24_576) {
            sector[400] = disc;
        }
        fs::write(folder.join("disc.bin"), &bin)?;
        fs::write(
            folder.join("disc.cue"),
            "FILE disc.bin BINARY\r\nTRACK 01 MODE2/2352\r\nINDEX 01 00:00:00\r\n",
        )?;
        xml.push_str(&format!(
            r#"<game name="Disc {disc}"><rom name="disc.bin" size="{}" sha1="{:x}" md5="{:x}" crc="{:08x}"/></game>"#,
            bin.len(), Sha1::digest(&bin), md5::Md5::digest(&bin), crc32fast::hash(&bin)
        ));
        inputs.push(folder);
    }
    drop(bin);
    fs::write(dat, xml + "</datafile>")?;
    for (i, path) in inputs.iter_mut().enumerate() {
        let archive = dir.path().join(format!("{i}.cdla"));
        options.compress_balanced(path, &archive)?;
        *path = archive;
    }
    let mut timings = Vec::new();
    for run in 0..4 {
        let output = dir.path().join(format!("{run}.cdlas"));
        let mut start = None;
        let mut elapsed = None;
        options.bundle_cancellable(&inputs, &output, |stage, _, _| {
            if stage == ArchiveStage::VerifyingSet {
                start.get_or_insert_with(Instant::now);
            } else if stage == ArchiveStage::Publishing {
                elapsed = start.map(|t| t.elapsed());
            }
            Ok(())
        })?;
        let elapsed = elapsed.context("Missing Bundle verification progress")?;
        let bytes = fs::read(&output)?;
        if run == 0 {
            println!(
                "Warm-up {elapsed:?}, CDLAS SHA-256 {:x}",
                Sha256::digest(bytes)
            );
        } else {
            ensure!(
                bytes == fs::read(dir.path().join("0.cdlas"))?,
                "Different set bytes"
            );
            println!("Run {run} {elapsed:?}");
            timings.push(elapsed);
        }
    }
    timings.sort_unstable();
    println!("Median {:?}", timings[1]);
    Ok(())
}
