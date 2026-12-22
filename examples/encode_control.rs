//! Serial encoder for controlled benchmark comparisons outside the user CLI.
use std::path::PathBuf;

use anyhow::Result;
use cda::Options;
use clap::Parser;

#[derive(clap::ValueEnum, Clone, Copy)]
enum Study {
    Data128,
    Data2048,
    Lzma128,
    Lzma2048,
    Audio16,
    Audio32,
    Audio256,
    Storage32,
    Storage256,
}

#[derive(Parser)]
struct Control {
    folder: PathBuf,
    archive: PathBuf,
    study: Study,
    #[arg(long)]
    dat: PathBuf,
}

fn main() -> Result<()> {
    use Study::*;
    let control = Control::parse();
    let (pages, audio) = match control.study {
        Data128 | Lzma128 => (128, 256),
        Data2048 | Lzma2048 | Storage256 => (2048, 256),
        Storage32 => (2048, 32),
        Audio16 => (32, 16),
        Audio32 => (32, 32),
        Audio256 => (32, 256),
    };
    let storage = matches!(control.study, Storage32 | Storage256);
    let use_lzma = storage || matches!(control.study, Lzma128 | Lzma2048);
    let options = Options {
        dat: Some(control.dat),
        page_payloads: Some(pages),
        audio_sectors: Some(audio),
        flac_reuse: storage.then_some(true),
        // Reproduce the historical serial comparison with the same effort.
        lzma_effort: use_lzma.then_some(1),
        ..Default::default()
    };
    let report = options.compress_manual(&control.folder, &control.archive)?;
    if let Some(stats) = report.indexed {
        let suffix = if stats.reused == 1 { "" } else { "s" };
        println!("{} shared FLAC reference{suffix}", stats.reused);
    }
    Ok(())
}
