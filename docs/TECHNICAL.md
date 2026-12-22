# Technical walkthrough

[User guide](GUIDE.md) · [How it works](GUIDE.md#how-it-works) ·
[Build from source](#build-from-source) · [Run the tests](#run-the-tests) · [Windows desktop interface](#windows-desktop-interface) ·
[Source and test map](#source-and-test-map)

Follow the default **Balanced** path for a CUE, two BIN tracks and an SBI.
The first track contains data and the second contains audio. The same
engine handles other layouts. The [format specification](FORMAT.md)
gives field sizes, limits and validation rules.

## Application and format names

Compact Disc Archive (CDA) is the application. The Linux package ships
Cargo's `cda` executable. The Rust library is also named `cda`. On Windows,
`Compact Disc Archive.exe` calls `cda_desktop.dll` from the `cda-desktop` package.

CDLA identifies the single-disc archive format. CDLAS identifies a set
and CDLAP identifies a protection file. The separate [emulator SDK](../sdk/README.md)
uses `cdla.dll` on Windows to read CDLA and CDLAS files. Only emulator
clients need that DLL. The `cdla_vfs` example is also a format reader.

## 1. Turn the request into an archive operation

The [CLI](../src/main.rs) parses `archive Original Game.cdla --dat catalog.dat`.
The [Windows desktop application](../desktop/Bridge.cs) sends the equivalent
request through the [Rust bridge](../desktop/bridge/src/lib.rs). Both call
the [library](../src/lib.rs). The bridge also carries progress, cancellation
and replacement decisions.

The engine validates the output path and preset before writing. A single
`.cdla` uses the indexed writer. The CLI's [tar.zst path](GUIDE.md#without-a-dat)
uses a separate streaming writer. To recompress a CDLA, the engine first
restores and verifies the input in a temporary folder.

## 2. Establish the source file list

[Folder validation](../src/disc.rs) checks names, file types and CUE
references. [Catalog matching](../src/redump.rs) requires the files from
one Redump release. It compares sizes and SHA-1, plus MD5 and CRC when
present in the DAT. An extra BIN invalidates the match. Other unlisted
files are reported.

The engine independently builds a manifest of filenames and SHA-256
checksums. It covers all four files even if the DAT lists only the BINs.
The catalog XML can be reused during an operation. The engine calculates
checksums again from the decompressed files.

## 3. Plan sectors before choosing codecs

The [CUE parser](../src/cue.rs) identifies tracks, indexes and gaps.
[Analysis](../src/analysis.rs) builds a [sector plan](../src/sector_plan.rs)
for the writer. A stored INDEX 00 occupies file bytes. A declared PREGAP
doesn't add bytes to the original file. The writer preserves the CUE itself.

For each candidate 2,352-byte data sector, [sector validation](../src/sector.rs)
reconstructs the proposed suffix and compares all 2,352 bytes.
For example, a Mode 1 sector has a 16-byte header and 2,048 bytes of data.
The remaining 288 bytes can be omitted only if the error detection,
reserved bytes and error correction reproduce the original exactly.
A mismatch keeps the full sector. A zero Mode 2 Form 2 error detection
field also stays literal.

[Subchannel analysis](../src/subchannel.rs) can examine supplied evidence.
It never manufactures missing channels or applies SBI records to the BIN.
The optional `analyze --trial` comparisons do not change the archive.

## 4. Encode the data, audio and sidecars

The [writer](../src/indexed/pool/writer.rs) records each file as an ordered
sequence of sector runs and direct byte runs.

| Input | Stored representation | How the reader restores it |
| --- | --- | --- |
| Data sectors | Layout records plus compressed pages of unique payloads | Read the original header, resolve the payload and rebuild the validated suffix. |
| Repeated payload | Reference to a previously stored payload after a byte comparison | Use the referenced bytes with this sector's header. |
| Complete audio | [FLAC blocks](../src/indexed/pool/writer/flac.rs) encoded at level 8 | Decode the original interleaved audio bytes. |
| CUE, SBI and unplanned files | Direct Zstandard blocks | Append decoded bytes without interpreting the file. |

For the mixed disc in this example, Balanced groups up to 32 unique
payloads per data page. It tries Zstandard levels 6 and 16 and keeps
the smaller result. Audio blocks hold up to 32 sectors, or 75,264 bytes.
The writer uses a SHA-256 lookup to find duplicate audio candidates and
compares the PCM bytes before sharing a block. [Preset settings](FORMAT.md#writer-settings)
change the page sizes and codec candidates.

## 5. Finish and verify the temporary archive

```text
8-byte header | compressed blocks | compressed JSON index | index SHA-256 | index size
```

The last 40 bytes hold the SHA-256 of the compressed index and its size. The reader
checks its bounds and SHA-256 before decompressing it. The index describes
pages, layout records, filenames, file hashes and runs. A shared block
can appear in several places, and every occurrence contributes to its
file's checksum.

The engine reads back the staged archive, verifies the restored manifest
against the source and repeats the DAT comparison. It publishes the
archive only after the checks pass. The **Publishing** stage is the last
cancellation checkpoint before saving.

## 6. Verify, extract or read a range

The [reader](../src/indexed/pool.rs) validates the block descriptors and
[sector layout](../src/indexed/pool/layout.rs). It checks decoded blocks
before returning their bytes. Full restoration can [decode upcoming LZMA2
pages in parallel](../src/indexed/pool/parallel.rs) when enough pages and
workers are available.

- **Verify** reconstructs the files and checks whole-file SHA-256 values.
  The DAT check uses restored files. The CLI can also compare the result
  with a supplied folder using `--against`.
- **Extract** uses a [staging directory](../src/extraction.rs). It checks
  the files and resolves replacement decisions before moving them to
  the destination. Indexed restoration follows the index. The folder check
  also reads any CUE sheets as UTF-8 and validates their file references.
- **Playback** maps a supported single-session layout to sector addresses
  and checks the blocks requested. A range read cannot establish the
  integrity of the rest of the archive. Multi-session archives can still
  be restored when the [playback reader](../src/indexed/pool/playback.rs)
  cannot establish the timeline.

## 7. Sets, batches and recovery

[Bundle](../src/indexed/set.rs) rebuilds the input discs with the selected
preset in the Windows application and CLI. It uses verified release numbers
and input names to [determine order](../src/disc_order.rs) unless the
user keeps input order. Each disc retains its own index. The set writer
compares stored bytes before sharing blocks and verifies every member.
The [final Bundle check](../src/indexed/set/verify_bundle.rs) reads the
temporary CDLAS in disc order. It checks SHA-256 during decompression
and compares the manifest with the verified input. One read of the restored
files checks SHA-256 again alongside the Redump DAT checksums. The matched
release must agree with the set index. Only then does progress reach 100%.

With at least two logical processors, one reader can restore the next
disc while the caller checks the previous folder. If both folders do
not fit, the reader retries after the previous folder is removed. With
at least three logical processors, files of 1 MiB or more use a separate
MD5 worker with two 256 KiB buffers. Both optimizations fall back to
serial work if a helper cannot start. Progress and cancellation stay on
the calling thread. VerifyingSet counts two passes per disc and can
advance quickly when restoration has already finished.

[Batch](../src/batch.rs) instead runs independent operations in input order.

[Protect](../src/recovery.rs) works on the bytes of a verified archive,
including its index. Each 16 MiB group contains up to 64 pieces of 256 KiB.
Single parity stores an XOR parity piece. Double parity adds a weighted
parity piece. Recover validates the protection data, reconstructs damaged
pieces within the [repair limits](FORMAT.md#recovery-limits), checks the
rebuilt archive and saves a separate copy. An independently recorded
archive SHA-256 can identify the exact version to recover.

## Build from source

For packaged apps, see [Windows setup](GUIDE.md#windows-desktop-setup)
or [Linux setup](GUIDE.md#linux-terminal-setup). The commands below are
for contributors working from the repository root.

### Windows build prerequisites

Install [Visual Studio Build Tools](https://visualstudio.microsoft.com/downloads/)
with **Desktop development with C++**, MSVC and the Windows SDK.
Install [stable Rust](https://rustup.rs/) with the MSVC toolchain and put
[CMake](https://cmake.org/download/) on your PATH for embedded FLAC.
Restart VS Code after installation.

For the desktop app, also install the .NET 10 x64 SDK.
[global.json](../global.json) selects the latest installed stable 10.0 SDK.
The build script prefers `target\dotnet\dotnet.exe` when present.

### Build and launch in VS Code

Open the repository folder in VS Code. Save your edits, close the previous
debug window and press **F5**. If prompted, choose **Build and launch
Compact Disc Archive** in **Run and Debug**. This uses VS Code’s built-in
terminal launcher and builds Debug. It does not attach a C# or Rust debugger.

For a Release build with smoke tests, run this from the project root.
The execution policy applies only to the PowerShell process running the script.

```powershell
powershell.exe -NoProfile -ExecutionPolicy RemoteSigned -File .\desktop\build.ps1 -Release -Test -Run
```

The unpackaged build includes Windows App SDK libraries and the Rust DLL.
Keep the whole output folder together. Close the app before rebuilding.
The [desktop project](../desktop/CompactDiscArchive.csproj) embeds four
[synthetic samples](../tests/fixtures/README.md) for the [smoke test](../desktop/Smoke.cs).
The test writes fresh copies to a temporary folder, so it can run without
a checkout or an external DAT.
Its [field validation tests](../desktop/Smoke.Validation.cs) submit invalid
forms, check the displayed errors and confirm that controls are usable again.
After each rejection they compare file names and contents and check for
unexpected output. The tests also retry Verify, Extract, Check Protection
and Recover with the DAT check skipped.

The [confirmation tests](../desktop/Smoke.Confirmations.cs) inspect the
WinUI prompts and simulate Cancel and Replace before display. They check
that Cancel is the default, declined replacements preserve existing files,
and approved replacements restore the expected data. They also cover a
non-archive with a .cdla extension and conflicts in a multi-disc set.
Check native file pickers, dialog layout and keyboard or mouse input manually.

### Build a portable ZIP locally

Packaging uses Rust's standard library notices. If your toolchain
uses the minimal profile, run `rustup component add rust-docs`.

With the Visual Studio C++ x64 tools and redistributable installed, run
this from the repository root.

```powershell
powershell.exe -NoProfile -ExecutionPolicy RemoteSigned -File .\desktop\build.ps1 -Package
```

This builds Release, tests a fresh extraction and prints the tested ZIP
path under `target\windows-dev`. Add `-Run` to open that extracted copy.
Packaging checks the four root entries, compares the extracted files
with the originals by SHA-256 and runs the app from the extracted folder
with a fresh bundle cache.
It remaps local Rust source paths, checks the bridge for build paths,
compares the bundled bridge with Cargo's Release DLL by SHA-256,
checks for the Visual C++ runtime and rejects stray build files.

The ZIP contains `Compact Disc Archive.exe`, `README.txt`, `LICENSE.txt`
and `Licenses/`. The last folder contains FLAC, Rust, .NET and Windows
package notices. The [Windows workflow](../.github/workflows/windows-dev.yml)
uses the same packaging script.

To repeat the check on another Windows 11 x64 PC, open PowerShell in the
extracted folder and run

```powershell
& '.\Compact Disc Archive.exe' --smoke-test | Out-Host
$LASTEXITCODE
```

Expect `Desktop smoke tests passed` and exit code 0. Open the app normally
to check the version under **Settings → About**.

### Build the Linux CLI

Use Bash. To build from source, install a C/C++ compiler, Make, CMake and
[current stable Rust with Cargo](https://rustup.rs/). CMake builds the
embedded FLAC library. On Ubuntu or Debian, install the native build tools
and the optional `zstd` utility for independent tar extraction with

```bash
sudo apt update
sudo apt install build-essential cmake zstd
```

From the repository folder containing `Cargo.toml`, build the CLI and
add Cargo's default release directory to this Bash session.
The version check prints `Compact Disc Archive` followed by the version number.

```bash
cargo build --release --locked --bin cda &&
  export PATH="$PWD/target/release:$PATH"
cda --version
cda --help
```

To package a development build on x86-64 Linux, run
`python3 linux/package.py` from the repository with Python 3.12 or newer,
Bash and Rust library notices installed (`rustup component add rust-docs`
for rustup). The script remaps local Rust source paths and omits local owner
names from tar headers. It sets directories and the app to mode 755 and
text and license files to 644. It compares the extracted files and tests
the extracted app before saving `Compact-Disc-Archive-<version>-linux-x86_64.tar.gz`
and `SHA256SUMS` in a new folder under `target/linux-dev/`.

## Run the tests

Run these commands from the repository root with Rust and CMake on PATH.
The [test workflow](../.github/workflows/test.yml) also builds the
[SDK and its installed examples](../sdk/README.md#build-the-sdk-from-the-repository).

```text
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked
cargo test --locked --example cdla_vfs
```

The tests use [synthetic fixtures](../tests/fixtures/README.md). Keep the
fixed archives unchanged when updating the writer. The optional
`cargo test --locked --features chd-bench --example compare` checks the
CHD comparison tools. Only the `compare` and `scan` examples need
`libchdman-rs`. The feature keeps its C++ build out of normal tests and
both packaged apps.

## Windows desktop interface

The C# application uses WinUI 3, Windows App SDK 2.0
and .NET 10 on Windows 11 x64. The [Rust bridge](../desktop/bridge/src/lib.rs)
is a separate Cargo workspace package with no Windows dependencies.
`desktop/build.ps1` builds it with `cargo build --locked --package cda-desktop --target-dir target`.
The app loads `cda_desktop.dll` from its own runtime directory.

[Bridge.cs](../desktop/Bridge.cs) calls `cda_run_v4` on a worker thread.
It passes a UTF-8 JSON request and receives a synchronous reply through a
callback. Return codes are 0 for success, 1 for failure and 2 for cancellation.

The confirmation callback receives a JSON array of relative paths for
extraction or one destination path for Batch Archive. Only a return value
of 1 authorizes replacing the listed files.

| Request | Inputs and results |
| --- | --- |
| `verify`, `extract` | Optional one-based `disc` number. A whole set returns an ordered `discs` array. |
| `bundle` | Ordered `archives` array, one `preset` and optional `keep_input_order`. Returns zero-based input positions in `order`. |
| `preview-order` | Paths only. Returns zero-based input positions in `order`. |
| `batch-archive`, `batch-verify`, `batch-extract` | Independent inputs in `archives`. Cancel becomes available again at each item. |

The progress callback receives the stage, completed bytes and total bytes.
Verify and Extract count bytes per disc. A zero total means no percentage
is available. Two stages use item counts instead of bytes.

| Operation | Progress stages |
| --- | --- |
| Disc selection | SelectingDisc (13) reports the one-based disc number and set size. |
| Batch selection | SelectingItem (19) reports the one-based item number and input count. |
| Verify | VerifyingArchive (8), CheckingHashes (14), CheckingDat (15) |
| Bundle | VerifyingArchive (8), CopyingBlocks (17), VerifyingSet (18) for each disc |
| Protection and recovery | VerifyingArchive (8), HashingArchive (9), ComputingParity (10), CheckingProtection (11), Rebuilding (12) as needed |

Returning a nonzero value requests cancellation. Archive, Bundle, Extract,
Protect and Recover send Publishing (7) with zero counts as the final
cancellation checkpoint. The completion notification cannot undo publication.
The interface is experimental.

The Windows app refreshes routine progress at most ten times a second.
Stage, disc and batch item changes and completed totals appear immediately.
The app still checks for cancellation on every engine callback.

Keep archive operations separate from the read-only [emulator SDK](../sdk/include/cdla.h).
Use the bridge's return codes and structured results to distinguish cancellation,
failure and success. Rust handles output protection, cleanup and verification.

## Reference material

[Format specification](FORMAT.md) ·
[Analysis tools](#analyze-a-disc-folder) · [Emulator SDK](../sdk/README.md)

## Compression comparison

An earlier Windows 11 x64 development build produced 3,100,520,726 bytes
with Balanced across ten discs. Four-codec CHD used 3,265,846,043 bytes
for the same inputs. The 5.06% saving is the difference between those
totals divided by the CHD total. Six discs were PlayStation games. The
remaining four each came from a different system. The comparison used
single-disc archives without protection files.

The [benchmark script](../tools/benchmarks/benchmark_disc.ps1) uses
`-Study Preservation` to check restored files and compare main-channel
sectors. The CHD comparison used 19,584-byte hunks with `cdlz`, `cdzl`,
`cdfl` and `cdzs`. It did not test restoring the original CUE or sidecars
from CHD. Measure your own collection before estimating space for a backup.

## Analyze a disc folder

Analysis reads the folder without changing it. Use `verify` to check an archive.

In Windows, choose **Analyze**, browse to `Original\Game.cue` and press
**Analyze**. Check the track count and filenames at the top of the report.
Scroll down for sector details and subchannel evidence.

![Windows Analyze identifies the two BIN tracks, one data and one audio, and the SBI sidecar in the example folder.](screenshots/windows-analyze.png)

In the Linux terminal, supply the folder containing the CUE.

```bash
cda analyze Original
cda analyze Original --dat catalog.dat
```

Press Ctrl+C during `analyze` to stop
without a partial report. This includes the optional CLI `--trial` and
`--dat` checks. The current read, parsing step or codec block may need to
finish first. You can retry with the same files.

Only the second command checks a Redump catalog. Without a CUE the report
lists files and subchannel evidence but cannot infer the track layout.
Ambiguous CUEs can prevent analysis even when the files can be archived.

- **Positions.** `@N` counts sectors from zero in the current file. Stored
  pregaps run from INDEX 00 to INDEX 01. PREGAP and POSTGAP add no bytes.
- **Sector counts.** The scanner reads complete 2,352-byte BINARY sectors.
  It uses the CUE to identify AUDIO and checks the headers for MODE1/2352
  and MODE2/2352. It reports partial sectors in bytes and skips files with
  unsupported track layouts.
- **Reconstruction.** For recognized data sectors, the scanner rebuilds
  error detection and correction bytes in memory and compares the full
  sector. It lists up to five exceptions per track. If error correction
  data (ECC) differs despite a matching error detection code (EDC), CDLA
  preserves the entire original sector unchanged. A zero Mode 2 Form 2
  error detection field can be intentional. A mismatch alone cannot
  establish a bad dump. See the [sector layouts](https://psx-spx.consoledev.net/dev/ps1/cdr/cdromformat/).

## Interpret subchannel evidence

- **SBI** stores selected Q information. The scanner checks record types,
  addresses, order and truncation. It cannot establish which pressing the
  file belongs to or recover missing bytes.
- **SUB and combined captures** can contain 96 bytes of P–W data per sector,
  either separate or following 2,352 main bytes. The scanner looks for two
  distinct valid Q positions in the first 64 records under one packing.
  `Channels` groups 12 bytes per channel. `Symbols` interleaves their bits.
  Unusual captures can go undetected.
- **Q timing** uses the recorded absolute address and assumes track 1 INDEX 01
  starts at 00:02:00. Declared gaps, explicit sessions or ambiguous boundaries
  disable the CUE comparison. Investigate differences before drawing conclusions
  about alignment or completeness.
- **CloneCD** checks cover companion names and IMG/SUB lengths. For standalone
  CCD/IMG/SUB folders, [use tar](GUIDE.md#without-a-dat). The DAT check needs a
  BIN track. See the [SBI and CloneCD layouts](https://psx-spx.consoledev.net/dev/ps1/cdr/cdromfileformats/diskimages/).
- **Jaguar CD** AUDIO tracks may contain a [data header](https://github.com/RetroAchievements/rcheevos/blob/master/src/rhash/hash_disc.c#L507-L531)
  at INDEX 01 in either byte order. The report flags this without changing
  the bytes or inferring session positions.

## Source and test map

Start with [the round-trip tests](../tests/roundtrip.rs). They show what a person should get back from an archive. Then open [the library](../src/lib.rs) and follow `Options::compress_inner`. In VS Code, press **F12** on a function call to jump to its definition. **Alt+Left** takes you back.

### Application and source files

Rust uses folders to group related code. For example, `analysis.rs` declares a smaller module in `analysis/jaguar.rs`. The directory alone does not create a separate program. The last column below highlights design decisions and possible improvements. Performance ideas need measurements before adoption.

| File | What it does | What to watch when changing it |
| --- | --- | --- |
| [src/main.rs](../src/main.rs) | Parses commands, gathers options, calls the library and prints results. | Keep command-specific formatting here. Validation shared with the Windows desktop application belongs in the library. |
| [desktop/bridge/src/lib.rs](../desktop/bridge/src/lib.rs) | Converts desktop requests into library calls and reports results. | Match request fields, callbacks and status codes with the C# bridge. |
| [src/batch.rs](../src/batch.rs) | Runs independent Archive, Verify and Extract operations. | Keep completed outputs on cancellation and report failed items separately. |
| [src/disc_order.rs](../src/disc_order.rs) | Determines disc order from release labels and input names. | Preserve input order when numbering is ambiguous. |
| [src/extraction.rs](../src/extraction.rs) | Stages restored files and publishes them after verification. | Ask before replacing conflicting files and preserve unrelated ones. |
| [src/lib.rs](../src/lib.rs) | Exposes the application API. Coordinates compression, verification, extraction, source comparisons and output protection. | Check the source and reconstructed files independently before publishing an archive. |
| [src/compression.rs](../src/compression.rs) | Validates the output format and options, then chooses block sizes, codecs, sharing and worker counts. | Balanced uses smaller pages when the plan contains complete audio sectors. Keep manual settings independent of the presets. |
| [src/disc.rs](../src/disc.rs) | Lists regular files, rejects unsafe names and checks that the files named in a CUE exist. | A basic presence check lets the program preserve layouts that playback cannot interpret. |
| [src/cue.rs](../src/cue.rs) | Parses track numbers, times, indexes, flags and gaps in CUE text. | An INDEX 00 gap occupies bytes in the file. A declared PREGAP has different semantics. Preserve the original text. |
| [src/redump.rs](../src/redump.rs) | Matches file names, sizes and checksums to a single release in a local XML catalog. Reports unlisted sidecars. | One operation can reuse its parsed catalog. Each disc and restored copy still gets fresh file checksums. |
| [src/archive.rs](../src/archive.rs) | Builds the source checksum list and reads and writes the standard tar.zst alternative. | Streaming keeps large tracks out of memory. Check the end of the compressed stream as well as its files. |

### Disc analysis and preservation

A BIN contains track bytes. A CUE describes how tracks are arranged. Some dumps also include *subchannels*, extra data that can describe positions and other information. Analysis must leave every input unchanged.

| File | What it does | What to watch when changing it |
| --- | --- | --- |
| [src/analysis.rs](../src/analysis.rs) | Loads the CUE layout and checks sector boundaries for both analysis and compression. | Planning skips report formatting and seeks over complete audio tracks. Full analysis still inspects audio and stored pregaps. |
| [src/analysis/jaguar.rs](../src/analysis/jaguar.rs) | Looks for a Jaguar CD header in either of two byte orders. | A detected signature is a clue. It cannot determine track timing or change a track's bytes. |
| [src/disc_model.rs](../src/disc_model.rs) | Infers a timeline of track and index changes for supported layouts. Records why it cannot infer one when evidence is ambiguous. | Keep file offsets distinct from positions physically recorded on the disc. |
| [src/sector.rs](../src/sector.rs) | Checks and rebuilds the error detection and correction bytes in raw CD-ROM sectors. | Only omit bytes that can be reproduced exactly. Keep the independent test vectors. |
| [src/subchannel.rs](../src/subchannel.rs) | Inspects separate and combined subchannel captures and CloneCD companions. Compares supported positions with the inferred timeline. | File length alone cannot identify the arrangement of the bytes. |
| [src/subchannel/q.rs](../src/subchannel/q.rs) | Extracts the Q channel from two common layouts and decodes addresses, positions and checksums. | Keep checksum validation separate from interpreting the position. |
| [src/subchannel/sbi.rs](../src/subchannel/sbi.rs) | Reads sparse SBI records and reports unknown, incomplete or out-of-order entries. | Inspect these overrides without applying them to the original disc. |
| [src/subchannel/trial.rs](../src/subchannel/trial.rs) | Compares compression of the original subchannels, rearranged bytes and separate channels. | Every arrangement has to reverse exactly. This experiment writes no archive format. |
| [src/sector_plan.rs](../src/sector_plan.rs) | Stores per-file sector encodings and AUDIO INDEX 01 positions for the CDLA writer and compression trials. | Positions count sectors from the start of each file. Unplanned files stay verbatim. |

### Compression experiments on original files

[src/experiments.rs](../src/experiments.rs) groups the trials that read a source folder.
Trials that need internal archive or subchannel data stay with those readers.

| File | What it does | What to watch when changing it |
| --- | --- | --- |
| [src/experiments/folder.rs](../src/experiments/folder.rs) | Compares temporary streams for `analyze --trial` and verifies each against the source manifest. | The trial works on a copy of the sector tags so it can disable audio processing without changing the plan. |
| [src/experiments/audio.rs](../src/experiments/audio.rs) | Splits long audio runs into bounded FLAC streams for the folder trial. | Encoding and verification must agree on the chunk boundaries. |
| [src/experiments/sector.rs](../src/experiments/sector.rs) | Runs `sector-trial` to compare sector arrangements, repeated payloads within a limited window and optional 7-Zip samples. | The reported sizes exclude archive overhead. Keep comparisons separate from whole-disc benchmarks. |

### Compression, indexed reading and playback

CDLA stores one disc. CDLAS groups discs.

| File | What it does | What to watch when changing it |
| --- | --- | --- |
| [src/blocks.rs](../src/blocks.rs) | Encodes or decodes independent chunks of data or audio. | Keep decoding limits explicit. Each Zstandard block must fit its declared decoded length. |
| [src/audio/flac.rs](../src/audio/flac.rs) | Encodes independent audio blocks in memory with the statically linked libFLAC library. | The output buffer must outlive the native encoder and its callbacks, including on error. |
| [src/audio.rs](../src/audio.rs) | Makes the FLAC encoder available to the writer and compression trials. | Keep temporary stream handling in the experiments module. |
| [src/pcm.rs](../src/pcm.rs) | Decodes compressed audio to the original stereo sample bytes in memory. | Check sample format and count before accepting output. Avoid resampling. |
| [src/indexed.rs](../src/indexed.rs) | Recognizes archive headers, selects a reader, handles index checksums and verifies complete restored files. | The detected format travels with the opened file. Discs and sets use the same block reader and file hash checks. |
| [src/indexed/pool.rs](../src/indexed/pool.rs) | Validates CDLA storage, looks up byte ranges and caches verified blocks. | Check all descriptors sharing an offset. An unsuccessful decode must leave cached good data usable. |
| [src/indexed/pool/parallel.rs](../src/indexed/pool/parallel.rs) | Decodes upcoming LZMA2 pages in parallel during full restoration. | Keep random reads independent of the restoration queue. |
| [src/indexed/pool/writer.rs](../src/indexed/pool/writer.rs) | Groups consecutive data or audio sectors, writes independent blocks and finishes the CDLA index. | A partial data page can span files. Each file still has its own hash and ordered list of runs. |
| [src/indexed/pool/writer/flac.rs](../src/indexed/pool/writer/flac.rs) | Batches FLAC encoding, respects requested track alignment and finds duplicate audio. | Compare original audio bytes before sharing blocks and preserve input order across workers. |
| [src/indexed/pool/layout.rs](../src/indexed/pool/layout.rs) | Reads the sector map and combines each stored header with the appropriate page bytes. | Retain unusual headers even when two sectors share a payload. |
| [src/indexed/pool/playback.rs](../src/indexed/pool/playback.rs) | Maps logical positions to BIN offsets, switches discs and reads sectors, audio and sidecars. | A failed switch must preserve the active disc and its layout. Opening probes must leave the playback cache empty. |
| [sdk/src/lib.rs](../sdk/src/lib.rs) | Exposes the playback reader through the [SDK C interface](../sdk/include/cdla.h). | Keep structure layouts, buffer sizes and error lifetimes consistent with the header. The VFS bridge has a separate interface. |
| [src/indexed/pool/collection.rs](../src/indexed/pool/collection.rs) | Copies verified CDLA discs into a set, shares identical stored blocks and loads the selected sector map. | Load the next map before replacing the current one so a failed switch leaves the old disc usable. |
| [src/indexed/set.rs](../src/indexed/set.rs) | Provides the multi-disc API, bundling, selection, verification, extraction and playlist creation. | This layer owns disc order and catalog checks. The collection module handles physical storage. |
| [src/indexed/pool/trial.rs](../src/indexed/pool/trial.rs) | Measures alternative page arrangements, dictionaries, audio sharing and FLAC settings on existing archives. | Keep experiments reversible and compare them on the same unique pages or audio blocks. |

### Recovery

A separate CDLAP file contains recovery data called *parity*. A *stripe* is a group of archive pieces protected together. The repair limit applies to each stripe individually.

| File | What it does | What to watch when changing it |
| --- | --- | --- |
| [src/recovery.rs](../src/recovery.rs) | Creates and checks protection files, handles single parity and verifies a repaired copy before saving it. | Single parity can reconstruct one missing piece per stripe with intact protection. Both protection commands share a similar setup. |
| [src/recovery/double.rs](../src/recovery/double.rs) | Uses two independent parity calculations to recover up to two damaged pieces in a stripe when the required records survive. | Keep the tests covering every pair of lost positions. |
| [src/recovery/double/records.rs](../src/recovery/double/records.rs) | Writes, locates and checks independent double-parity records even if their order has changed. | A temporary file stores the offsets so memory use stays bounded. |
| [src/recovery/double/playback_trial.rs](../src/recovery/double/playback_trial.rs) | Times a simulated read failure, repair and retry on a disposable archive. | This is an optional release-mode timing test. Ordinary playback does not repair archives. |

### Examples and emulator tools

These programs exercise the library. The `compare` and `scan` examples require the optional `chd-bench` feature and a C++20 toolchain. CHD is the comparison format. The virtual file system (VFS) lets an emulator request CUE and BIN bytes from an archive.

The optional [Libretro frontend](../tools/libretro/retro.cpp) is a Windows
x64 test tool. Build it with MSVC in C++17 mode, the Windows SDK and
`libretro.h`. Put `pcsx_rearmed_libretro.dll` and the `cdla_vfs.dll` built
by `cargo build --locked --release --example cdla_vfs` beside the frontend.
Supply the Libretro header and PCSX-ReARMed core separately. Neither
packaged app needs them.

The [playback test](../tools/tests/test_core_playback.ps1) takes the
frontend path with `-Retro` and uses Release builds of `cda` and `compare`.
It compares 120 frames of playback from a synthetic CUE, CDLA and CHD.

| File | What it does | What to watch when changing it |
| --- | --- | --- |
| [examples/ranges.rs](../examples/ranges.rs) | Times repeatable random or sequential reads and checks the bytes against a source BIN. | Report cache hits separately from reads that needed decoding. |
| [examples/swap.rs](../examples/swap.rs) | Repeatedly switches discs in a set and compares sampled sectors with original BIN files. | Keep one BIN per disc open in saved set order throughout the comparison. |
| [examples/bundle_timing.rs](../examples/bundle_timing.rs) | Times the final verification of a synthetic three-disc set. | Run in Release. It checks each output against the warm-up set and reports the median of three runs. |
| [examples/encode_control.rs](../examples/encode_control.rs) | Runs serial compression controls for benchmark studies. | Use `Options::compress_manual` for controlled experiments. The CLI offers three presets. |
| [examples/scan.rs](../examples/scan.rs) | Reads a complete stored CDLA or CHD timeline and prints a hash and elapsed time. | One reader per process makes memory measurements easier to interpret. |
| [examples/compare.rs](../examples/compare.rs) | Compares archive reads with original sectors and MAME CHD. Can build a temporary reference CHD. | Keep both readers on the same workload and vary which runs first. |
| [examples/compare/playback.rs](../examples/compare/playback.rs) | Replays scripted or recorded requests and measures seeks, audio buffering and latency. | A jump invalidates buffered audio even when its target was read ahead. |
| [examples/compare/frames.rs](../examples/compare/frames.rs) | Matches host frame logs with the original read sequence to explain playback timing. | Keep unframed reads in sequence so later events stay aligned. |
| [examples/cdla_vfs.rs](../examples/cdla_vfs.rs) | Presents one archived BIN/CUE disc to the emulator tools and can record a read trace. | Reject sets even when disc 1 would play. Use the SDK for direct disc switching. |
| [examples/cdla_vfs/playlist.rs](../examples/cdla_vfs/playlist.rs) | Exposes a direct BIN/CUE disc or a verified extracted playlist as a reference for emulator tests. | Restrict requests to files admitted when the disc was mounted. |

### Integration tests

Cargo runs the top-level files under `tests/` as separate test programs. The subfolders hold helpers and additional cases. Smaller unit tests also live alongside the functions they check in `src/` and `examples/`.

| File | What it checks | Why keep it |
| --- | --- | --- |
| [tests/roundtrip.rs](../tests/roundtrip.rs) | Restores mixed-mode discs and standalone BIN files through tar.zst, including Unicode names, corruption and existing outputs. | A short starting point for understanding the preservation guarantees. |
| [tests/batch.rs](../tests/batch.rs) | Tests independent items and protected destinations. | Check partial failures and cancellation. |
| [tests/analysis.rs](../tests/analysis.rs) | Exercises CUE parsing, split tracks, gaps, ambiguous layouts and optional audio trials. | Prevents the analyzer from assuming a layout it cannot establish. |
| [tests/audio_portability.rs](../tests/audio_portability.rs) | Decodes a fixed FLAC archive and checks known stereo samples. | The same bytes can be checked on every platform. |
| [tests/common/mod.rs](../tests/common/mod.rs) | Provides helpers to change a synthetic index and recompute its footer independently of the production writer. | A valid outer checksum lets tests reach deeper content checks. |
| [tests/compatibility.rs](../tests/compatibility.rs) | Reads fixed synthetic files, tests playlists and recovery, and rejects damaged files, unsafe names and incorrect hashes. | Fixed archives catch cases where a new writer and reader could make the same mistake. |
| [tests/indexed.rs](../tests/indexed.rs) | Checks indexed round trips, random reads, catalog rules and damage. Provides shared synthetic discs. | Run the entire group with `cargo test --locked --test indexed`. |
| [tests/indexed/presets.rs](../tests/indexed/presets.rs) | Tests Fast, Balanced, Maximum and manual LZMA2 effort, including conflicting options and FLAC sharing. | Compare automatic choices with explicit settings on identical inputs. |
| [tests/indexed/cache.rs](../tests/indexed/cache.rs) | Tests memory accounting, eviction, buffer reuse and failed reads. | A failed decode must leave previous verified cache entries intact. |
| [tests/indexed/audio.rs](../tests/indexed/audio.rs) | Tests audio boundaries, duplicate sharing, seeking and recovery. | A damaged shared block can affect several tracks. |
| [tests/interruption.rs](../tests/interruption.rs) | Interrupts a running CLI operation and retries it in a disposable folder. | Exercises real output handling without special failure switches in production code. |
| [tests/playback.rs](../tests/playback.rs) | Checks disc positions, gap boundaries, audio refills, cache counts and memory after opening. | Verifies both returned bytes and the statistics used by benchmarks. |
| [tests/sector_trial.rs](../tests/sector_trial.rs) | Exercises the sector experiment across file, audio and window boundaries. | Prevents references from crossing a reset boundary. |
| [tests/subchannel.rs](../tests/subchannel.rs) | Covers both subchannel layouts, conflicting evidence, incomplete sidecars and multi-session discs. | Confirms unusual input survives even when timing cannot be inferred. |
| [tests/sets.rs](../tests/sets.rs) | Tests bundling, switching, shared storage, isolated damage and repair across stripes. | Includes cases where a healthy member should remain readable. |
| [tests/sets/index_backup.rs](../tests/sets/index_backup.rs) | Compares index backups and parity when damage crosses piece or stripe boundaries. | Includes backups from a different set and inconsistent parity. |
| [tests/sets/double.rs](../tests/sets/double.rs) | Exercises the double-parity commands, damaged records and verification requirements. | Tests CDLAP double parity through the CLI and library. |
| [tests/sets/independent.rs](../tests/sets/independent.rs) | Models repair using independent stripe checksums and a separately saved archive hash. | Demonstrates why a catalog match alone cannot identify an exact archive. |
| [tests/sets/parity_trial.rs](../tests/sets/parity_trial.rs) | Experiments with a second parity calculation and combinations of lost pieces. | Keep this test model independent of the production implementation. |
| [tests/sets/stream.rs](../tests/sets/stream.rs) | Tests finding experimental recovery records after bytes shift, markers mislead or records are truncated. | This test stream has its own framing and does not define a published format. |
