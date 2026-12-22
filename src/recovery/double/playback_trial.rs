//! Time a synchronous sector retry on a disposable synthetic CDLA copy.
use super::*;
use crate::{Options, PooledArchive};
use sha1::Sha1;
use std::fs;
use std::time::{Duration, Instant};

const SECTOR: usize = 2352;
const PASSES: usize = 21;

fn rom(name: &str, bytes: &[u8]) -> String {
    format!(
        r#"<rom name="{name}" size="{}" sha1="{:x}"/>"#,
        bytes.len(),
        Sha1::digest(bytes)
    )
}

fn report(label: &str, samples: &mut [Duration]) {
    samples.sort_unstable();
    let ms = |t: Duration| t.as_secs_f64() * 1000.0;
    let over = samples.iter().filter(|&&t| ms(t) > 1000.0 / 60.0).count();
    println!(
        "{label}: median {:.3} ms, p95 {:.3} ms, over 1/60 s {over}/{}",
        ms(samples[samples.len() / 2]),
        ms(samples[(samples.len() * 95).div_ceil(100) - 1]),
        samples.len()
    );
}

#[test]
#[ignore = "release timing trial with a synthetic full stripe"]
fn damaged_sector_stalls() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let disc = root.join("disc");
    fs::create_dir(&disc)?;
    let mut seed = 17_u32;
    let bin: Vec<u8> = (0..8192 * SECTOR)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as u8
        })
        .collect();
    let cue = b"FILE disc.bin BINARY\nTRACK 01 MODE2/2352\nINDEX 01 00:00:00\n";
    fs::write(disc.join("disc.bin"), &bin)?;
    fs::write(disc.join("disc.cue"), cue)?;
    let dat = root.join("fixture.dat");
    fs::write(
        &dat,
        format!(
            r#"<datafile><game name="trial">{}{}</game></datafile>"#,
            rom("disc.bin", &bin),
            rom("disc.cue", cue)
        ),
    )?;
    let options = Options {
        dat: Some(dat),
        ..Default::default()
    };
    let archive = root.join("healthy.cdla");
    let parity = root.join("double.cdlap");
    let scratch = root.join("scratch.cdla");
    options.compress_manual(&disc, &archive)?;
    options.protect_double(&archive, &parity)?;
    let length = fs::copy(&archive, &scratch)?;
    assert!(length > STRIPE_BYTES);
    let expected = checksum(
        &mut File::open(&archive)?,
        length,
        HashingArchive,
        &mut |_, _, _| Ok(()),
    )?;
    let mut copy = File::options().read(true).write(true).open(&scratch)?;
    let mut healthy = Vec::new();
    let mut scans = Vec::new();
    let mut retries = Vec::new();
    let mut totals: [Vec<Duration>; 6] = std::array::from_fn(|_| Vec::with_capacity(PASSES));
    let mut prepared_file = File::open(&parity)?;
    let mut prepared = Index::scan(&mut prepared_file, length, Some(expected), &mut |_, _| {
        Ok(())
    })?;
    for pass in 0..PASSES {
        let mut sector = [0; SECTOR];
        let mut reader = PooledArchive::open(&scratch)?;
        let start = Instant::now();
        reader.read_sector("disc.bin", 0, &mut sector)?;
        healthy.push(start.elapsed());
        assert_eq!(sector, bin[..SECTOR]);

        for step in 0..totals.len() {
            // Rotate P only, both equations, and two losses with both equations.
            let variant = (pass + step) % totals.len();
            let case = variant % 3;
            let losses = if case == 2 { 2 } else { 1 };
            for offset in [8, STRIPE_BYTES - 1].into_iter().take(losses) {
                copy.seek(SeekFrom::Start(offset))?;
                let mut byte = [0];
                copy.read_exact(&mut byte)?;
                copy.seek(SeekFrom::Start(offset))?;
                copy.write_all(&[byte[0] ^ 1])?;
            }
            let mut reader = PooledArchive::open(&scratch)?;
            let start = Instant::now();
            assert!(reader.read_sector("disc.bin", 0, &mut sector).is_err());
            let (mut fresh_file, mut fresh_index);
            let (sidecar, index) = if variant < 3 {
                let scan = Instant::now();
                fresh_file = File::open(&parity)?;
                fresh_index =
                    Index::scan(&mut fresh_file, length, Some(expected), &mut |_, _| Ok(()))?;
                scans.push(scan.elapsed());
                (&mut fresh_file, &mut fresh_index)
            } else {
                (&mut prepared_file, &mut prepared)
            };
            let p = index.read(sidecar, 0, b'P')?;
            let q = if case == 0 {
                None
            } else {
                index.read(sidecar, 0, b'Q')?
            };
            copy.rewind()?;
            let pieces = reconstruct(
                &mut copy,
                &mut std::io::sink(),
                &mut vec![0; PIECE],
                0,
                STRIPE_BYTES as usize,
                p,
                q,
            )?;
            assert_eq!(pieces.len(), losses);
            for (i, bytes) in pieces {
                copy.seek(SeekFrom::Start((i * PIECE) as u64))?;
                copy.write_all(&bytes)?;
            }
            sector.fill(0);
            let retry = Instant::now();
            reader.read_sector("disc.bin", 0, &mut sector)?;
            retries.push(retry.elapsed());
            totals[variant].push(start.elapsed());
            assert_eq!(sector, bin[..SECTOR]);
            // Exclude the independent whole-archive check from the retry latency.
            assert_eq!(
                checksum(&mut copy, length, HashingArchive, &mut |_, _, _| Ok(()))?,
                expected
            );
        }
    }
    options.verify(&scratch, Some(&disc))?;
    options.check_protection(&archive, &parity)?;
    println!(
        "Archive {length} bytes, sidecar {} bytes",
        fs::metadata(parity)?.len()
    );
    report("Healthy first read", &mut healthy);
    report("Sidecar scan", &mut scans);
    report("Retry alone", &mut retries);
    for (label, samples) in [
        "Scan P, one loss",
        "Scan P+Q, one loss",
        "Scan P+Q, two losses",
        "Prepared P, one loss",
        "Prepared P+Q, one loss",
        "Prepared P+Q, two losses",
    ]
    .into_iter()
    .zip(&mut totals)
    {
        report(label, samples);
    }
    Ok(())
}
