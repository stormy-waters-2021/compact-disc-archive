# Changelog

## 1.0.0 (unreleased)

Compact Disc Archive's first public version includes a Windows 11 x64
desktop app and the `cda` command for Linux x86-64.

- Archive BIN/CUE images and sidecars in a single-disc CDLA file or a
  multi-disc CDLAS set. Identical blocks can share space across discs.
- Verify restored files with SHA-256 and check them against a local
  Redump XML DAT. Process independent discs in batches.
- Create optional CDLAP protection files and recover a damaged archive
  to a new, verified copy when enough recovery data survives.
- Use the Linux CLI to create and verify tar.zst backups without a DAT.

The archive formats and the [emulator SDK](sdk/README.md) are experimental.
Keep the original files and [test extraction](docs/GUIDE.md#3-extract)
before relying on a backup.
