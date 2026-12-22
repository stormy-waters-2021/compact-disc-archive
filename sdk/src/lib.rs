//! C ABI. Pointer ownership and buffer sizes are specified in include/cdla.h.
use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::ptr;

use anyhow::{Context, Result, ensure};
use archive::{DiscReader, DiscSpan, SectorSource, TrackMode};

thread_local! {
    static ERROR: RefCell<CString> = RefCell::default();
}

// Preserve the last failure until the next failure on this thread.
fn call<T: Default>(operation: impl FnOnce() -> Result<T>) -> T {
    let message = match catch_unwind(AssertUnwindSafe(operation)) {
        Ok(Ok(value)) => return value,
        Ok(Err(error)) => format!("{error:#}"),
        Err(_) => "Internal playback panic. Close this handle.".to_owned(),
    };
    ERROR.with(|slot| slot.replace(CString::new(message.replace('\0', "?")).unwrap()));
    T::default()
}

#[unsafe(no_mangle)]
extern "C" fn cdla_last_error() -> *const c_char {
    ERROR.with(|slot| slot.borrow().as_ptr())
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cdla_open(path: *const c_char) -> *mut DiscReader {
    call(|| {
        ensure!(!path.is_null(), "Null path");
        let path = unsafe { CStr::from_ptr(path) }.to_str()?;
        Ok(Box::into_raw(Box::new(DiscReader::open(Path::new(path))?)))
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cdla_close(handle: *mut DiscReader) {
    if !handle.is_null() {
        call(|| {
            drop(unsafe { Box::from_raw(handle) });
            Ok(())
        });
    }
}

unsafe fn with_disc<T: Default>(
    handle: *mut DiscReader,
    f: impl FnOnce(&mut DiscReader) -> Result<T>,
) -> T {
    call(|| f(unsafe { handle.as_mut() }.context("Null disc handle")?))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cdla_disc_count(handle: *mut DiscReader) -> usize {
    unsafe { with_disc(handle, |disc| Ok(disc.disc_count())) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cdla_current_disc(handle: *mut DiscReader) -> usize {
    unsafe { with_disc(handle, |disc| Ok(disc.current_disc())) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cdla_select_disc(handle: *mut DiscReader, number: usize) -> i32 {
    unsafe {
        with_disc(handle, |disc| {
            disc.select_disc(number)?;
            Ok(1)
        })
    }
}

#[repr(C)]
struct Position {
    start: i64,
    end: i64,
    track: i32,
    index: i32,
    mode: i32,
    source: i32,
}

impl From<&DiscSpan> for Position {
    fn from(span: &DiscSpan) -> Self {
        Self {
            start: span.start,
            end: span.end,
            track: span.track.into(),
            index: span.index.map_or(-1, i32::from),
            mode: match span.mode {
                TrackMode::Audio => 0,
                TrackMode::Mode1 => 1,
                TrackMode::Mode2 => 2,
            },
            source: match span.source {
                SectorSource::Bin { .. } => 0,
                SectorSource::DeclaredPregap => 1,
                SectorSource::DeclaredPostgap => 2,
            },
        }
    }
}

#[repr(C)]
struct Track {
    start: i64,
    index01: i64,
    end: i64,
    mode: i32,
    number: i32,
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cdla_track_count(handle: *mut DiscReader) -> usize {
    unsafe {
        with_disc(handle, |disc| {
            Ok(disc.spans().last().context("Empty disc")?.track.into())
        })
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cdla_track_info(
    handle: *mut DiscReader,
    number: usize,
    out: *mut Track,
) -> i32 {
    unsafe {
        with_disc(handle, |disc| {
            ensure!(!out.is_null(), "Null track output");
            let spans = disc.spans();
            let first = spans.partition_point(|s| usize::from(s.track) < number);
            let end = spans.partition_point(|s| usize::from(s.track) <= number);
            let track = &spans[first..end];
            let first = track.first().context("Invalid track number")?;
            let index = track
                .iter()
                .find(|s| s.index == Some(1))
                .context("Missing INDEX 01")?;
            out.write(Track {
                start: first.start,
                index01: index.start,
                end: track.last().unwrap().end,
                mode: Position::from(first).mode,
                number: first.track.into(),
            });
            Ok(1)
        })
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cdla_position(handle: *mut DiscReader, lba: i64, out: *mut Position) -> i32 {
    unsafe {
        with_disc(handle, |disc| {
            ensure!(!out.is_null(), "Null position output");
            out.write(disc.position(lba)?.into());
            Ok(1)
        })
    }
}

// C may supply uninitialized storage. Only write complete successful reads.
unsafe fn copy_bytes(out: *mut u8, bytes: &[u8]) -> Result<i32> {
    ensure!(!out.is_null(), "Null byte output");
    unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), out, bytes.len()) };
    Ok(1)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cdla_read_sector(handle: *mut DiscReader, lba: i64, out: *mut u8) -> i32 {
    unsafe {
        with_disc(handle, |disc| {
            let mut sector = [0; 2352];
            disc.read_sector(lba, &mut sector)?;
            copy_bytes(out, &sector)
        })
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cdla_read_audio(
    handle: *mut DiscReader,
    lba: i64,
    out: *mut u8,
    capacity: usize,
) -> usize {
    unsafe {
        with_disc(handle, |disc| {
            ensure!(capacity > 0, "Empty audio buffer");
            let mut sectors = vec![[0; 2352]; capacity.min(256)];
            let count = disc.read_audio(lba, &mut sectors)?;
            copy_bytes(out, sectors[..count].as_flattened())?;
            Ok(count)
        })
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cdla_read_subchannel(handle: *mut DiscReader, lba: i64, out: *mut u8) -> i32 {
    unsafe {
        with_disc(handle, |disc| {
            let mut bytes = [0; 96];
            disc.read_subchannel(lba, &mut bytes)?;
            copy_bytes(out, &bytes)
        })
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cdla_sbi_size(handle: *mut DiscReader) -> u64 {
    unsafe {
        with_disc(handle, |disc| {
            let size = disc.sbi_size()?;
            ensure!(size > 0, "Empty SBI sidecar");
            Ok(size)
        })
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cdla_read_sbi(
    handle: *mut DiscReader,
    offset: u64,
    out: *mut u8,
    len: usize,
) -> i32 {
    unsafe {
        with_disc(handle, |disc| {
            ensure!(
                (1..=1048576).contains(&len),
                "Expected 1 to 1048576 SBI bytes"
            );
            let mut bytes = vec![0; len];
            disc.read_sbi(offset, &mut bytes)?;
            copy_bytes(out, &bytes)
        })
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cdla_cue(handle: *mut DiscReader, out: *mut u8, capacity: usize) -> usize {
    unsafe {
        with_disc(handle, |disc| {
            let bytes = disc.cue().as_bytes();
            if !out.is_null() {
                ensure!(capacity >= bytes.len(), "CUE buffer too small");
                copy_bytes(out, bytes)?;
            }
            Ok(bytes.len())
        })
    }
}
