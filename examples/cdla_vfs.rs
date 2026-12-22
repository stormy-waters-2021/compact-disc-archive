//! Read-only bridge for the libretro tools. The frontend supplies
//! trusted UTF-8 strings and owns the output buffers for the duration of a call.
use anyhow::{Context, Result, ensure};
use cda::{DiscReader, PooledArchive, SectorSource};
use std::collections::HashMap;
use std::ffi::{CStr, c_char};
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[path = "cdla_vfs/playlist.rs"]
mod playlist;

const SECTOR: u64 = 2352;
const MAX_REQUESTS: usize = 1_000_000;
static DISC: Mutex<Option<Disc>> = Mutex::new(None);

// The Windows comparison host supplies one active video row or interleaved
// stereo batch at a time. No pitch padding or callback pointers are retained.
#[unsafe(no_mangle)]
unsafe extern "C" fn core_crc32(previous: u32, data: *const u8, len: usize) -> u32 {
    let mut hash = crc32fast::Hasher::new_with_initial(previous);
    hash.update(unsafe { std::slice::from_raw_parts(data, len) });
    hash.finalize()
}

struct Disc {
    archive: PooledArchive,
    cue: String,
    // BIN name -> (first disc LBA, file length)
    bins: HashMap<String, (i64, u64)>,
    trace: Option<Trace>,
    failed: bool,
}

#[derive(Default)]
struct Trace {
    lbas: Vec<i64>,
    reads: usize,
    read_time: Duration,
    worst: (Duration, i64),
}

impl Disc {
    fn open(path: &Path, capture: bool) -> Result<Self> {
        // The bridge exposes a single CUE and has no way to select another disc.
        let reader = DiscReader::from_archive(PooledArchive::open(path)?)?;
        let mut bins = HashMap::new();
        for span in reader.spans() {
            let SectorSource::Bin { name, first_sector } = &span.source else {
                anyhow::bail!("The virtual disc needs a fully stored timeline");
            };
            let start = span.start - i64::try_from(*first_sector)?;
            let (base, length) = bins.entry(name.clone()).or_insert((start, 0));
            ensure!(
                *base == start && *length == first_sector * SECTOR,
                "Ambiguous BIN mapping"
            );
            *length += u64::try_from(span.end - span.start)? * SECTOR;
        }
        let cue = reader.cue().to_owned();
        let archive = reader.into_archive();
        // The core gets a virtual CUE alias. It cannot discover sidecars
        // under that alias, so refuse such discs instead of dropping files.
        ensure!(
            archive.members().count() == bins.len() + 1,
            "Expected BIN/CUE only"
        );
        Ok(Self {
            archive,
            cue,
            bins,
            trace: capture.then(Trace::default),
            failed: false,
        })
    }

    fn size(&self, name: &str) -> Option<u64> {
        if name == "disc.cue" {
            return Some(self.cue.len() as u64);
        }
        self.bins.get(name).map(|&(_, length)| length)
    }

    fn read(&mut self, name: &str, offset: u64, out: &mut [u8]) -> Result<()> {
        let end = offset
            .checked_add(out.len() as u64)
            .context("Offset overflow")?;
        ensure!(
            end <= self.size(name).context("Unknown file")?,
            "Read past EOF"
        );
        if name == "disc.cue" {
            out.copy_from_slice(&self.cue.as_bytes()[offset as usize..end as usize]);
        } else if !out.is_empty() {
            let Some(trace) = &mut self.trace else {
                return self.archive.read_range(name, offset, out);
            };
            // Record every touched sector, including repeated and partial reads.
            let base = self.bins[name].0;
            let first = base + (offset / SECTOR) as i64;
            let stop = base + end.div_ceil(SECTOR) as i64;
            ensure!(
                stop - first <= (MAX_REQUESTS - trace.lbas.len()) as i64,
                "Trace full"
            );
            let now = Instant::now();
            self.archive.read_range(name, offset, out)?;
            let elapsed = now.elapsed();
            trace.worst = trace.worst.max((elapsed, first));
            trace.read_time += elapsed;
            trace.reads += 1;
            trace.lbas.extend(first..stop);
        }
        Ok(())
    }

    fn save(self, path: &Path) -> Result<()> {
        let trace = self.trace.context("Trace capture is disabled")?;
        ensure!(
            !self.failed && !trace.lbas.is_empty(),
            "Failed or empty capture"
        );
        let mut file = tempfile::NamedTempFile::new_in(path.parent().context("Invalid path")?)?;
        {
            let mut out = BufWriter::new(&mut file);
            for lba in &trace.lbas {
                writeln!(out, "{lba}")?;
            }
            out.flush()?;
        }
        file.persist_noclobber(path)?;
        eprintln!(
            "{} BIN calls, {} sectors, slowest read {:?} at LBA {}",
            trace.reads,
            trace.lbas.len(),
            trace.worst.0,
            trace.worst.1
        );
        Ok(())
    }
}

// Serialize callbacks, including core worker threads. No borrowed data
// survives the call. All foreign pointers must be valid for the given sizes.
fn call(f: impl FnOnce(&mut Option<Disc>) -> Result<i64>) -> i64 {
    let Ok(mut disc) = DISC.lock() else { return -1 };
    match f(&mut disc) {
        Ok(value) => value,
        Err(error) => {
            if let Some(disc) = disc.as_mut() {
                disc.failed = true;
            }
            eprintln!("{error:#}");
            -1
        }
    }
}

unsafe fn open(path: *const c_char, capture: bool) -> i64 {
    call(|slot| {
        ensure!(slot.is_none(), "Already open");
        let path = unsafe { CStr::from_ptr(path) }.to_str()?;
        *slot = Some(Disc::open(Path::new(path), capture)?);
        Ok(0)
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cdla_mount_trace(path: *const c_char) -> i64 {
    unsafe { open(path, true) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cdla_mount_playback(path: *const c_char) -> i64 {
    unsafe { open(path, false) }
}

#[unsafe(no_mangle)]
extern "C" fn cdla_close() -> i64 {
    call(|slot| {
        let disc = slot.take().context("No disc")?;
        ensure!(!disc.failed, "Virtual disc access failed");
        Ok(0)
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cdla_size(name: *const c_char) -> i64 {
    call(|slot| {
        let name = unsafe { CStr::from_ptr(name) }.to_str()?;
        let size = slot.as_ref().context("No disc")?.size(name);
        Ok(size.map_or(-1, |n| n as i64))
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cdla_read(name: *const c_char, offset: u64, data: *mut u8, len: usize) -> i64 {
    call(|slot| unsafe { read_into(slot.as_mut().context("No disc")?, name, offset, data, len) })
}

unsafe fn read_into(
    disc: &mut Disc,
    name: *const c_char,
    offset: u64,
    data: *mut u8,
    len: usize,
) -> Result<i64> {
    let name = unsafe { CStr::from_ptr(name) }.to_str()?;
    ensure!(
        !data.is_null() && len <= isize::MAX as usize,
        "Invalid read buffer"
    );
    let out = unsafe { std::slice::from_raw_parts_mut(data, len) };
    disc.read(name, offset, out)?;
    Ok(len as i64)
}

// Snapshot the exclusive LBA trace offset and BIN range-read time together. Reads
// outside these snapshots can still appear in the order-only trace.
#[unsafe(no_mangle)]
unsafe extern "C" fn cdla_read_stats(elapsed_ns: *mut u64) -> i64 {
    call(|slot| {
        ensure!(!elapsed_ns.is_null(), "Missing read time output");
        let disc = slot.as_ref().context("No disc")?;
        let trace = disc.trace.as_ref().context("Trace capture is disabled")?;
        let elapsed = trace.read_time.as_nanos().try_into()?;
        unsafe { elapsed_ns.write(elapsed) };
        Ok(trace.lbas.len().try_into()?)
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cdla_finish(path: *const c_char) -> i64 {
    call(|slot| {
        let path = unsafe { CStr::from_ptr(path) }.to_str()?;
        slot.take().context("No disc")?.save(Path::new(path))?;
        Ok(0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cda::Options;
    use sha1::{Digest, Sha1};
    use std::fs;

    const CUE: &str = concat!(
        "FILE \"z.bin\" BINARY\r\nTRACK 01 MODE2/2352\r\n",
        "INDEX 00 00:00:00\r\nINDEX 01 00:00:01\r\n",
        "FILE a.bin BINARY\r\nTRACK 02 AUDIO\r\nINDEX 01 00:00:00\r\n"
    );

    fn fixture(root: &Path, cue: &str, sidecar: bool, capture: bool) -> Result<Disc> {
        let folder = root.join("input");
        fs::create_dir(&folder)?;
        let dat = root.join("catalog.dat");
        let archive = root.join("test.cdla");
        let mut xml = String::from(r#"<datafile><game name="synthetic">"#);
        let mut add = |name: &str, data: &[u8]| -> Result<()> {
            fs::write(folder.join(name), data)?;
            xml.push_str(&format!(
                r#"<rom name="{name}" size="{}" sha1="{:x}"/>"#,
                data.len(),
                Sha1::digest(data)
            ));
            Ok(())
        };
        add("original.cue", cue.as_bytes())?;
        add("z.bin", &[[1; 2352], [2; 2352]].concat())?;
        add("a.bin", &[3; 2352])?;
        if sidecar {
            add("original.sbi", b"SBI\0")?;
        }
        fs::write(&dat, xml + "</game></datafile>")?;
        Options {
            dat: Some(dat.clone()),
            ..Default::default()
        }
        .compress_manual(&folder, &archive)?;
        fs::remove_file(dat)?;
        Disc::open(&archive, capture)
    }

    #[test]
    fn playback_and_capture_reject_sets_even_with_a_playable_first_disc() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("renamed.cdla");
        fs::copy("tests/fixtures/playback.cdlas", &path)?;
        assert_eq!(DiscReader::open(&path)?.disc_count(), 3);
        for capture in [false, true] {
            assert!(Disc::open(&path, capture).is_err());
        }
        Ok(())
    }

    #[test]
    fn playback_rejects_a_damaged_payload_when_requested() -> Result<()> {
        let dir = tempfile::tempdir()?;
        fixture(dir.path(), CUE, false, false)?;
        let path = dir.path().join("test.cdla");
        let mut bytes = fs::read(&path)?;
        // The fixture's first stored block follows the eight-byte magic.
        bytes[8] ^= 1;
        fs::write(&path, bytes)?;
        let mut disc = Disc::open(&path, false)?;
        let mut out = [0; 2];
        assert!(disc.read("a.bin", 0, &mut out).is_err());
        assert!(disc.read("a.bin", 0, &mut out).is_err());
        disc.read("z.bin", 2351, &mut out)?;
        assert_eq!(out, [1, 2]);
        Ok(())
    }

    #[test]
    fn partial_reads_preserve_cue_bytes_and_map_bin_offsets_in_disc_order() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut disc = fixture(dir.path(), CUE, false, true)?;
        let mut cue = vec![0; CUE.len()];
        disc.read("disc.cue", 0, &mut cue)?;
        assert_eq!(cue, CUE.as_bytes());
        assert_eq!(disc.size("../a.bin"), None);
        assert!(disc.read("z.bin", u64::MAX, &mut [0]).is_err());
        assert!(disc.read("a.bin", 2352, &mut [0]).is_err());
        let mut pair = [0; 2];
        disc.read("z.bin", 2351, &mut pair)?;
        assert_eq!(pair, [1, 2]);
        disc.read("a.bin", 0, &mut pair)?;
        assert_eq!(pair, [3, 3]);
        disc.read("a.bin", 2350, &mut pair)?;
        let trace = dir.path().join("trace");
        disc.save(&trace)?;
        assert_eq!(fs::read_to_string(trace)?, "-1\n0\n1\n1\n");
        Ok(())
    }

    #[test]
    fn playback_reads_without_retaining_a_trace() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut disc = fixture(dir.path(), CUE, false, false)?;
        let mut bytes = [0; 2];
        disc.read("z.bin", 2351, &mut bytes)?;
        assert_eq!(bytes, [1, 2]);
        assert!(disc.read("a.bin", 2352, &mut bytes).is_err());
        assert!(disc.trace.is_none());
        let trace = dir.path().join("trace");
        assert!(disc.save(&trace).is_err());
        assert!(!trace.exists());
        Ok(())
    }

    #[test]
    fn capture_refuses_sidecars_gaps_and_overwriting_traces() -> Result<()> {
        let dir = tempfile::tempdir()?;
        assert!(
            fixture(dir.path(), CUE, true, true)
                .err()
                .unwrap()
                .to_string()
                .contains("BIN/CUE only")
        );
        let dir = tempfile::tempdir()?;
        let gap = CUE.replace("TRACK 02 AUDIO", "TRACK 02 AUDIO\r\nPREGAP 00:02:00");
        assert!(
            fixture(dir.path(), &gap, false, true)
                .err()
                .unwrap()
                .to_string()
                .contains("fully stored")
        );
        let dir = tempfile::tempdir()?;
        let mut disc = fixture(dir.path(), CUE, false, true)?;
        disc.read("a.bin", 0, &mut [0])?;
        let trace = dir.path().join("trace");
        fs::write(&trace, "keep")?;
        assert!(disc.save(&trace).is_err());
        assert_eq!(fs::read_to_string(trace)?, "keep");
        Ok(())
    }
}
