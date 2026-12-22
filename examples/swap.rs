//! Switch between discs and compare random sectors with original BINs.
//! Supply one source BIN per disc in the saved set order.
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use cda::SetArchive;
use clap::Parser;

#[derive(Parser)]
struct Args {
    archive: PathBuf,
    #[arg(required = true, num_args = 2..)]
    bins: Vec<PathBuf>,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let mut set = SetArchive::open(&args.archive)?;
    ensure!(
        args.bins.len() == set.disc_count(),
        "Supply one original BIN per disc"
    );
    // Keep the original files open across switches so the sample loop
    // measures reads without repeatedly opening and inspecting each BIN.
    let mut sources = Vec::with_capacity(args.bins.len());
    for path in &args.bins {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .context("Expected a BIN filename")?;
        let source = File::open(path)?;
        let sectors = source.metadata()?.len() / 2352;
        ensure!(sectors > 0, "No complete sectors");
        sources.push((name, source, sectors));
    }
    let mut state = 12345_u64;
    let mut reads = 0;
    for _ in 0..64 {
        for (index, (name, source, sectors)) in sources.iter_mut().enumerate() {
            set.select_disc(index + 1)?;
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            let offset = state % *sectors * 2352;
            let mut actual = [0; 2352];
            let mut expected = [0; 2352];
            set.read_range(name, offset, &mut actual)?;
            source.seek(SeekFrom::Start(offset))?;
            source.read_exact(&mut expected)?;
            ensure!(
                actual == expected,
                "Different bytes on disc {} at offset {offset}",
                index + 1
            );
            reads += 1;
        }
    }
    println!(
        "{reads} sector reads matched across {} discs.",
        set.disc_count()
    );
    Ok(())
}
