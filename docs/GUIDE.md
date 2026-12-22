# Compact Disc Archive user guide for Windows desktop and Linux CLI

[Downloads](#setup) · [Windows setup](#windows-desktop-setup) · [Linux setup](#linux-terminal-setup) ·
[Player](PLAYER.md) · [Archive](#1-archive) · [Verify](#2-verify) · [Extract](#3-extract) ·
[Progress](#progress-and-cancellation) · [Presets](#compression-presets) · [Without a DAT](#without-a-dat) ·
[Sets](#multi-disc-games) · [Batch](#batch-processing) ·
[Recovery](#optional-recovery-data) · [How it works](#how-it-works)

Start with a copy of one disc. Use Compact Disc Archive (CDA) to create
a single-disc CDLA file named `Game.cdla`, check it and
extract its files into a new folder called `Restored`. Choose either
the Windows steps or the Linux commands for each operation.
The Windows app and Ubuntu terminal screenshots use the same synthetic
discs and test catalog. In Windows, use **Browse** to choose paths on your PC.

## Setup

Open [GitHub Releases](https://github.com/stormy-waters-2021/compact-disc-archive/releases).
Under **Assets**, choose the package for your system. The source code
downloads are for developers. If a package is unavailable, you can
[try a development build](#development-builds).

- **Windows 11 x64** users can download the unsigned Windows ZIP and follow the steps below.
- **Linux x86-64** users need the tarball and `SHA256SUMS` together.
  Follow [Linux terminal setup](#linux-terminal-setup), then return to
  [Prepare your files](#prepare-your-files).
- **Compact Disc Player** is a separate [optional Windows download](PLAYER.md).
  It plays supported archives. The example below includes an SBI file,
  so use Extract for that disc.

### Windows desktop setup

1. In File Explorer, right-click the ZIP and choose **Extract All**.
   Choose a new folder for each version.
2. Open **Compact Disc Archive.exe**. Keep `README.txt`, `LICENSE.txt`
   and the `Licenses` folder with it. The app includes its runtime and codecs.
3. The app opens on **Archive**. Prepare the disc folder below, then
   [add it to the archive](#1-archive).

To change the theme, open **Settings → Appearance** and choose **System
default**, **Light** or **Dark**. The change takes effect immediately.
The app remembers your theme in `%LOCALAPPDATA%\Compact Disc Archive\theme.txt`.
It keeps form entries until you close the window. Returning to a section
clears its previous result.

Open **Settings → About** to check the app version and find the license
information. Include the version when reporting a problem.

Allow about 200 MiB on first launch for the [runtime cache](https://learn.microsoft.com/en-us/dotnet/core/deploying/single-file/overview#native-libraries),
normally in `%TEMP%\.net`. Moving or deleting the app folder leaves the cache
and theme on the PC. Other apps may share the cache.

### Prepare your files

Leave the input and destination folders unchanged while an operation runs.
Use UTF-8 filenames and CUE text. Hidden files count. Timestamps and
permissions are excluded. Use this layout on either platform. Keep the original filenames inside `Original`.

```text
Disc Backups/
  catalog.dat
  Original/
    Game.cue
    Game (Track 1).bin
    Game (Track 2).bin
    Game.sbi
```

- Put one disc's files in each folder. Include any sidecars you have.
  An SBI is optional. Leave out unrelated files, subfolders and links.
  Each filename in the CUE must match the corresponding file.
- Download the [Redump DAT](https://redump.info/downloads) for the system,
  extract the XML catalog and save it beside the disc folder as `catalog.dat`.
  Keep it for later checks. [No matching DAT?](#without-a-dat)
- Choose output paths outside the input folder. Allow space for the archive
  and a temporary restored disc. Keep your originals and an independent backup
  while the archive formats are experimental.

In Linux, you can check the folder before archiving. Here the DAT lists
the two BIN tracks and the CUE. `Game.sbi` is outside DAT coverage.

```bash
cda check Original --dat catalog.dat
```

![Ubuntu lists catalog.dat beside Original, shows the four source files and matches three against the DAT.](screenshots/linux-setup.png)

## Archive and restore one disc

### 1. Archive

**Windows.** Open **Archive**. Under **Source Discs**, choose **Add → Folders**
and select `Original`.

![The Add menu on the Windows Archive screen offers Files and Folders.](screenshots/windows-add.png)

Set **Destination File** to `Game.cdla` beside `Original`. Leave **Compression**
on **Balanced**, select `catalog.dat` under **Redump DAT** and press **Archive**.
Wait for **Archive created and verified**. Windows asks before replacing
an existing archive.

![Archive shows Original as the only source and confirms all four files matched their SHA-256 checksums after decompression.](screenshots/windows-archive.png)

**Linux.** Run this from `Disc Backups`. Replacing an existing archive
requires `--overwrite`.

```bash
cda archive Original Game.cdla --dat catalog.dat
```

![Ubuntu finishes step 6 of 6 and reports matching SHA-256 checksums for all four files.](screenshots/linux-archive.png)

The application decompresses the new archive
and checks the files before saving it. If a track fails the DAT check,
check the system, release, filenames and source files. [**Analyze**](TECHNICAL.md#analyze-a-disc-folder) can
show the layout. In Windows select a CUE or BIN. The CLI takes the folder
and can also compare it with the DAT.

```bash
cda analyze Original --dat catalog.dat
```

To change compression, use `cda archive Game.cdla Copy.cdla --fast --dat catalog.dat`.
Always use a different output path when recompressing.

### 2. Verify

**Windows.** Open **Verify** to check a saved archive without extracting
files to a destination. Choose `Game.cdla` and `catalog.dat`, then press
**Verify**. Under **Archive Verified**, compare the two file counts.

![Windows Verify confirms four stored SHA-256 matches and three DAT matches. The DAT did not list Game.sbi.](screenshots/windows-verify.png)

**Linux.** Check the saved archive against its stored hashes and the DAT.

```bash
cda verify Game.cdla --dat catalog.dat
```

![Ubuntu Verify reports four verified files and identifies Game.sbi as outside DAT coverage.](screenshots/linux-verify.png)

The CLI also accepts `--against Original` to compare with the source folder.
Review any unlisted files. A sidecar can pass the stored SHA-256 check even
when the catalog has no entry for it.

For repeated commands in Bash, `export CDA_REDUMP_DAT="$PWD/catalog.dat"`
sets a default catalog for this terminal session. An explicit `--dat`
takes priority. If you used an earlier development build, rename
`CDLA_REDUMP_DAT` to `CDA_REDUMP_DAT`. The CLI still reads the old variable
when the new one is unset. The `check` and `analyze` commands use only the
DAT supplied on the command line. The Windows app uses the path you select
in the form.

### 3. Extract

**Windows.** Open **Extract**, select `Game.cdla` and enter the path to a new
**Destination Folder** called `Restored` beside `Original`. Select the DAT
and press **Extract**. Wait for **Files Restored and Verified**.

![Windows Extract shows Game.cdla as the input, Restored as the destination and all four restored files verified.](screenshots/windows-extract.png)

**Linux.** List the restored files after extraction succeeds.

```bash
cda extract Game.cdla Restored --dat catalog.dat
ls Restored
```

![Ubuntu lists both BIN tracks, Game.cue and Game.sbi in Restored after verification.](screenshots/linux-restore.png)

Open the restored CUE in a compatible emulator. If you choose an existing
folder, unrelated files stay in place. Review any replacement prompt.
Cancel if you want to keep the conflicting files.

The terminal asks once about conflicts. Enter cancels. In scripts, extraction
stops on conflicts unless you supply `--overwrite`. A new destination folder
appears all at once. When adding to an existing folder, an interruption
during final placement can leave a partial result.

## Verification

- **`verify`** decompresses files and checks their stored SHA-256 hashes. Add
  `--against Original` to catch extra, missing, renamed or changed files
  in the comparison folder, including sidecars.
- **`--dat catalog.dat`** requires at least one BIN track and checks one
  complete release per disc. Names, sizes, SHA-1 and any listed CRC32
  and MD5 values must match. Extra BIN tracks fail. `Outside DAT coverage` means a file such as an SBI
  was preserved but the catalog supplied no independent check for it.
- **If a check fails**, confirm the exact filenames, edition and DAT version.
  Keep the original bytes intact. After an interruption, verify any existing
  output before using it. For an [unsupported layout](FORMAT.md#supported-formats),
  extract with a compatible build before creating a new archive.

## Progress and cancellation

Windows shows progress in the app. The CLI writes progress to standard
error when attached to a terminal. Archive reports each step separately.
Extract counts restoration, SHA-256 and the optional DAT pass together.
Set progress restarts for each disc. Source comparisons and tar.zst
streams have no percentage.
Verification with a DAT needs temporary space for restored files. Verifying
a set needs space for one disc at a time even when you skip the DAT check.

Here **100%** applies to compression, step 4 of 6. Wait for the final
verification message before using the archive.

![Windows shows Compressing files at 100% with Cancel still available.](screenshots/windows-progress.png)

Choose **Cancel** or press Ctrl+C during a supported operation and wait
for cleanup. A codec block or repair group may need to finish first.
Cancellation before saving preserves existing outputs. Once placement
starts, allow it to finish. Batch keeps completed items.
Cancelling Analyze discards the partial report. Protect, Check Protection
and Recover restart the percentage at each step.

## Compression presets

In **Archive** or **Batch → Archive**, open **Compression** to choose a preset.

![The Windows Compression menu shows Fast, Balanced and Maximum with Balanced selected.](screenshots/windows-presets.png)

| Windows | CLI | Choose it for |
| --- | --- | --- |
| Balanced | Default or `--balanced` | Everyday use and random reads |
| Fast | `--fast` | Shorter compression time |
| Maximum | `--maximum` | Smaller archives when slower reads are acceptable |

All three restore the same files. Add the flag to `archive`, `bundle` or `batch archive`.

## Without a DAT

**Already have an archive?** Select **Skip the Redump DAT Check** in
Verify, Extract, Check Protection or Recover. In the CLI, replace
`--dat catalog.dat` with `--skip-dat-check`. Stored SHA-256 checks still run.

![Windows Extract disables the DAT field and confirms all four SHA-256 checks passed with the DAT check skipped.](screenshots/windows-skip.png)

```bash
cda extract Game.cdla RestoredWithoutDat --skip-dat-check
```

![Ubuntu reports that all four restored files matched and the DAT check was skipped.](screenshots/linux-skip.png)

**Making a new backup?** CDLA, CDLAS and Protect require a matching DAT.
For an uncatalogued disc, use the Linux CLI without a preset. Clear any
default catalog settings in this shell first.

```bash
unset CDA_REDUMP_DAT CDLA_REDUMP_DAT
cda archive Original Game.tar.zst
cda verify Game.tar.zst --against Original
cda extract Game.tar.zst RestoredTar
```

![Ubuntu creates Game.tar.zst, verifies it against Original and extracts four files without a DAT.](screenshots/linux-tar.png)

### Recover a .tar.zst file without Compact Disc Archive

From a new empty folder beside your trusted archive, use a tar build with
Zstandard support and `sha256sum`. GNU tar needs `zstd` on your PATH.
The files appear in `disc/`. Check that every file reports `OK`.

```sh
tar -xf ../Game.tar.zst
sha256sum -c SHA256SUMS
```

## Multi-disc games

### Bundle the discs

Use **Archive → Add → Folders** to select two or more disc folders.
The button changes to **Bundle**. Review the order, choose a new `Game.cdlas`
and the DAT, then press **Bundle**. Automatic ordering uses verified disc
numbers when available. Choose **Keep input order** (`--keep-input-order`)
to use your own sequence. Moving a disc manually enables this option.
Use **Add → Files** for existing `.cdla` archives or to add a whole folder
by selecting a CUE or BIN. Existing sets cannot be replaced.

![Windows Bundle shows Disc 1 and Disc 2 in saved order, the Move Up and Move Down controls and a verified Game.cdlas set.](screenshots/windows-bundle.png)

```bash
cda bundle Game.cdlas 'Disc 1' 'Disc 2' --dat catalog.dat
```

![Ubuntu Bundle reports two verified discs in the order taken from the DAT.](screenshots/linux-bundle.png)

Verified release numbers take priority over folder and archive names.
Missing, ambiguous or duplicate numbers preserve the supplied order.
Bundle verifies and recompresses all discs with one preset. Allow space
for temporary compressed copies and up to two restored discs. During
**Verifying bundled disc**, the next disc can start decompressing while
the current disc is checked. If the two restored discs do not fit together,
Bundle retries the next disc on its own. Shared blocks mean damage can
affect more than one disc.

```bash
cda bundle Mixed.cdlas Disc1.cdla 'Disc 2' --fast --dat catalog.dat
```

### Extract the set or one disc

Select `Game.cdlas` in **Extract**. Leave **Disc Number** blank for the whole
set. This creates one folder per disc and a `discs.m3u` playlist if each disc
has exactly one CUE. Enter `2` to extract only the second disc. **Verify**
uses the same selection.

![Windows Extract shows Disc Number set to 2 and confirms that disc 2 was verified in RestoredDisc2.](screenshots/windows-disc.png)

```bash
cda extract Game.cdlas RestoredSet --dat catalog.dat
cda verify Game.cdlas --disc 2 --against 'Disc 2' --dat catalog.dat
cda extract Game.cdlas RestoredDisc2 --disc 2 --dat catalog.dat
```

![Ubuntu uses --disc 2 to extract the second disc and reports the matching Game (Disc 2) release.](screenshots/linux-disc.png)

To keep discs separate, create a playlist instead. Choose either archives
beside the playlist or DAT-listed CUEs in immediate subfolders. Keep the
relative paths intact. To change discs in [Compact Disc Player](PLAYER.md#change-discs-and-keep-saves),
open the CDLAS set. Other emulators need a [CDLA reader](../sdk/README.md)
for direct archive playback.

```bash
cda playlist Archives.m3u Disc1.cdla Disc2.cdla --dat catalog.dat
cda playlist Play.m3u './Disc1/Game 1.cue' './Disc2/Game 2.cue' --dat catalog.dat
```

## Batch processing

### 1. Archive separate games

Create the folders `Archives` and `RestoredGames` beside your game folders.
Choose **Batch → Archive**, then **Add Folders** and select `GameA` and `GameB`.
Check that **2 inputs** appears. Choose `Archives` as the destination, supply
the DAT and press **Start Batch**.

![Windows Batch with Archive selected, one source folder per line and Archives as the existing destination.](screenshots/windows-batch.png)

```bash
mkdir Archives RestoredGames
cda batch archive GameA GameB --destination Archives --dat catalog.dat
```

![Ubuntu Batch Archive reports two successful jobs and lists the separate GameA.cdla and GameB.cdla output paths.](screenshots/linux-batch.png)

### 2. Verify the archives

Switch **Operation** to **Verify**. Clear the folder paths, choose **Add Files**
and select both archives in `Archives`. Leave the DAT selected and press
**Start Batch**. Verify needs no destination.

![Windows Batch Verify lists GameA.cdla and GameB.cdla with the DAT check enabled.](screenshots/windows-batch-verify.png)

```bash
cda batch verify Archives/GameA.cdla Archives/GameB.cdla --dat catalog.dat
```

### 3. Extract into separate folders

Switch to **Extract**, keep both archive paths and choose `RestoredGames`.
If the catalog is unavailable, select **Skip the Redump DAT Check** as shown.
Press **Start Batch**. Each extracted file still has its stored SHA-256
checksum verified.

![Windows Batch Extract uses RestoredGames as the destination and disables the DAT field when the check is skipped.](screenshots/windows-batch-extract.png)

```bash
cda batch extract Archives/GameA.cdla Archives/GameB.cdla \
  --destination RestoredGames --skip-dat-check
```

![Ubuntu verifies both archives with the DAT, then extracts them into GameA and GameB with only the stored SHA-256 checks.](screenshots/linux-batch-check.png)

Batch Archive creates a separate archive per input. Windows asks before
replacing each archive. The CLI's `--overwrite` authorizes replacement
for the entire Batch Archive command. Inputs and earlier outputs stay protected.

Batch Verify and Extract accept whole sets. Batch Extract creates a new
subfolder for each archive, using its name without the extension. If that
folder already exists, the item fails and the queue continues.

Cancel or Ctrl+C keeps completed outputs. Before retrying, remove completed
items from the input list. The CLI exits with a nonzero status on any
failure or cancellation.

## Optional recovery data

### 1. Protect a healthy archive

Open **Protection → Protect**, choose `Game.cdla` and set **New Protection File**
to `Game.cdlap`. Both apps require the `.cdlap` extension for a new protection
file. Choose **Single parity** (default) or **Double parity** under
**Protection Level**. Select the DAT and press **Protect**.

![Windows Protect confirms that it verified Game.cdla and created Game.cdlap with single parity.](screenshots/windows-protect.png)

```bash
cda protect Game.cdla Game.cdlap --dat catalog.dat
```

Single parity repairs one damaged 256 KiB piece per 16 MiB group.
For double parity, add `--double-parity` to `protect` to repair up to two
pieces per group. Neither mode repairs insertions, deletions or truncation.
See [recovery limits](FORMAT.md#recovery-limits).

### 2. Check the pair

Switch to **Check Protection**. Select `Game.cdlap` as the **Protection File**,
confirm the archive and DAT paths and press **Check Protection**.
Look for **Protection Verified**. Keep the protection file on another drive.
The two tabs share the archive and DAT paths. Each remembers its own
protection file path. The app remembers the last tab during the session.

![Windows Check Protection confirms that Game.cdlap matches Game.cdla and the Redump DAT check passed.](screenshots/windows-check-protection.png)

```bash
cda check-protection Game.cdla Game.cdlap --dat catalog.dat
(set -C; sha256sum Game.cdla > Game.cdla.sha256)
```

Bash's `set -C` prevents overwriting an existing checksum file here.
Keep the checksum somewhere independent of the archive.

![Protect creates Game.cdlap with single parity. Check Protection confirms that the protection file matches Game.cdla.](screenshots/linux-recovery.png)

### 3. Recover a damaged archive

In **Recover**, select the damaged archive (called `Damaged.cdla` here),
its matching `Game.cdlap` and the DAT. Choose a new name, `Recovered.cdla`,
and press **Recover**. The app verifies the new copy and leaves the damaged
input intact. Check Protection and Recover detect the protection level
automatically. Both accept `--skip-dat-check` in the CLI.

![Windows Recover reports one repair and a verified Recovered.cdla, with Damaged.cdla still selected as input.](screenshots/windows-recover.png)

Compare the recovered copy with the hash saved before the damage. The hash
guards against restoring a different version of the same disc.
The CLI can check that hash before saving the new copy.

```bash
read -r expected _ < Game.cdla.sha256 &&
  cda recover Damaged.cdla Game.cdlap Recovered.cdla --dat catalog.dat \
    --expected-sha256 "$expected"
```

![Ubuntu Recover uses the saved SHA-256 and reports one piece rebuilt in a new verified copy.](screenshots/linux-recover.png)

## Linux terminal setup

Use an x86-64 Linux system with glibc and libgcc. Compact Disc Archive
includes its codecs. You can run the packaged executable without Rust or CMake.

Open Bash in the folder containing the tarball and `SHA256SUMS`.
Use the version number from your download. For version 1.0.0 run

```bash
sha256sum -c SHA256SUMS &&
  tar -xzf Compact-Disc-Archive-1.0.0-linux-x86_64.tar.gz &&
  ./Compact-Disc-Archive-1.0.0-linux-x86_64/cda --version
```

![Ubuntu verifies the tarball and prints Compact Disc Archive 1.0.0 from the extracted directory.](screenshots/linux-install.png)

From the same folder, add the extracted directory to your Bash session.
You can then run `cda` from any folder in that terminal.

```bash
export PATH="$PWD/Compact-Disc-Archive-1.0.0-linux-x86_64:$PATH"
cda --help
```

For future Bash sessions, keep the extracted folder in a permanent location
and add its full path to `PATH` in `~/.bashrc`. For example, if you moved
the folder into `~/apps`, add this line and open a new terminal.

```bash
export PATH="$HOME/apps/Compact-Disc-Archive-1.0.0-linux-x86_64:$PATH"
```

Switch to your backup folder, for example `cd "$HOME/Disc Backups"`, then
[prepare your files](#prepare-your-files). For command options, run
`cda archive --help` or replace `archive` with another command.
If your distribution reports a missing glibc version, see
[Build the Linux CLI](TECHNICAL.md#build-the-linux-cli).

## Development builds

To try a build before release, sign in to GitHub.
Open **Actions**, choose the workflow below and select a successful run
for your branch. Under **Artifacts**, download the package. These test
builds expire after 14 days.

| Workflow | Download | Next step |
| --- | --- | --- |
| [Windows development build](../.github/workflows/windows-dev.yml) | Unsigned ZIP such as `Compact-Disc-Archive-1.0.0-win-x64.zip` | [Extract and open the app](#windows-desktop-setup) |
| [Linux development build](../.github/workflows/linux-dev.yml) | ZIP such as `Compact-Disc-Archive-1.0.0-linux-x86_64.zip` | Extract the ZIP, then [verify and unpack the tarball](#linux-terminal-setup) |

## How it works

```text
Original folder          Saved archive          Restored folder
Game.cue                                        Game.cue
Game (Track 1).bin  →      Game.cdla       →    Game (Track 1).bin
Game (Track 2).bin                              Game (Track 2).bin
Game.sbi                                        Game.sbi
```

### Checking the source

The application lists the files in the folder. It checks that the tracks
named in the CUE exist and looks for a matching release in your Redump DAT,
a catalog of known disc files and checksums. A missing or mismatched
track stops archive creation.

The catalog might list both BINs but omit the SBI. The application
reports that gap in coverage and keeps the SBI. It records a SHA-256
checksum for **every** file. A checksum is a short value calculated from
the contents that can reveal a change later.

### Compressing the tracks

The application reads the CUE to find the tracks. A track consists of
small chunks called sectors. Suppose the first track holds game data
and the second holds music.

- Some data sectors contain error-checking bytes that the application
  can calculate again. It tries that calculation and compares the entire
  rebuilt sector with the original. If anything differs, it keeps the
  original bytes.
- Repeated game data can be stored once. The archive records where each
  copy belongs, even if the sectors have different headers.
- Complete audio runs use FLAC, which restores the original audio bytes.
  Identical audio blocks can also share space.
- The original CUE and SBI are compressed as files. This keeps comments,
  spacing and unusual bytes intact.

The archive includes an index that tells the reader how to put each file
back together. The DAT stays separate.

### Checking the result

The application decompresses the temporary archive and compares the restored
names and checksums with the original list. It checks the files against the
DAT again. Only then does it save `Game.cdla`, even if you approved replacing
an older copy. Later, Verify and Extract can detect a changed SBI using its
stored checksum even when the DAT never listed it.

[Follow these steps through the Rust code](TECHNICAL.md)
