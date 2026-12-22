# Compact Disc Archive

Compact Disc Archive (CDA) archives BIN/CUE disc images and extracts the
original files byte for byte. The Windows desktop app and Linux CLI use the
same Rust engine. All files and Redump catalog checks stay on your computer.

CDA creates a Compact Disc Lossless Archive (CDLA) for one disc or a
Compact Disc Lossless Archive Set (CDLAS) for multiple discs.

[GitHub Releases](https://github.com/stormy-waters-2021/compact-disc-archive/releases) · [User guide](docs/GUIDE.md) · [Technical documentation](docs/TECHNICAL.md) · [Changelog](CHANGELOG.md)

[Download Compact Disc Archive 1.0.0](https://github.com/stormy-waters-2021/compact-disc-archive/releases/tag/v1.0.0).
Choose the unsigned ZIP for [Windows 11 x64](docs/GUIDE.md#windows-desktop-setup)
or the tarball and `SHA256SUMS` for [Linux x86-64](docs/GUIDE.md#linux-terminal-setup).
The Linux command is `cda`.

![Windows Archive shows Original, the Balanced preset, Game.cdla and the verified result.](docs/screenshots/windows-archive.png)

![The Ubuntu CLI archives the same synthetic disc and identifies Game.sbi as outside DAT coverage.](docs/screenshots/linux-archive.png)

Both examples verify all four files. The test catalog lists the two tracks
and the CUE. The archive also preserves `Game.sbi` and checks its SHA-256.

## Optional companion application

[Compact Disc Player 1.0.0 for Windows x64](https://github.com/stormy-waters-2021/compact-disc-archive/releases/download/v1.0.0/Compact-Disc-Player-1.0.0-win-x64.zip)
opens supported archives directly. PlayStation and Mega CD support single
discs and multi-disc sets. PC Engine CD supports single discs only.
The player runs independently of CDA and is based on [ares v148](https://github.com/ares-emulator/ares/releases/tag/v148).

You supply the firmware and games. The player needs SSE4.2 and the
[Visual C++ v14 x64 runtime](https://aka.ms/vc14/vc_redist.x64.exe).
It cannot play archived discs containing SBI patches, stored SUB data or
a CUE `POSTGAP`. That includes the example above with `Game.sbi`.

[Player setup and limits](docs/PLAYER.md) · [Player ZIP checksum](https://github.com/stormy-waters-2021/compact-disc-archive/releases/download/v1.0.0/Compact-Disc-Player-1.0.0-win-x64.zip.sha256)

GitHub’s source downloads cover Compact Disc Archive. The modified player
is distributed separately as a binary with its own license notices.

## Why use it?

A game might play even if a tool rewrites its CUE sheet or leaves out an
SBI sidecar. Compact Disc Archive keeps the original filenames, track data,
CUE text and sidecars together. It decompresses the archive and checks
every file against the source before saving.

In an [earlier ten-disc comparison](docs/TECHNICAL.md#compression-comparison),
the Balanced preset used **5.06% less space in total** than four-codec CHD
before adding recovery data. Results vary by disc.

A CDLAS set can save more space by storing identical blocks across discs
only once. An optional [protection file](docs/GUIDE.md#optional-recovery-data)
can repair limited damage.

## Which format fits your goal?

| Your priority | A practical choice |
| --- | --- |
| Restore the supplied filenames, track files, CUE text and sidecars with catalog checks | CDLA for one disc or CDLAS for a set |
| Back up a folder without a matching DAT using standard tools | [tar.zst through the CLI](docs/GUIDE.md#without-a-dat) |
| Play directly in an emulator today | Use the [optional player](docs/PLAYER.md) for supported archives or extract the CUE and BINs for another emulator. |

## Before you commit a collection

Try one game first. Extract it to a fresh folder, check the files and open
the CUE in your emulator. Keep the originals. The archive formats are
experimental and direct [emulator integration](sdk/README.md) is still in
development. A matching hash confirms the bytes you supplied. It cannot
prove that the physical disc was dumped correctly or recover missing data.

## Development

[Build from source](docs/TECHNICAL.md#build-from-source) · [Format specification](docs/FORMAT.md) ·
[Emulator SDK](sdk/README.md)

Licensed under [Apache 2.0](LICENSE.txt). [Third-party licenses](THIRD_PARTY_LICENSES.txt) apply to bundled components.
