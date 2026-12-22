# Synthetic archive samples

Keep these files fixed. Tests read them independently of the current
writer, so a matching bug in the writer and reader cannot mask a failure.
Never use personal disc data here.

| Sample | What the tests check |
| --- | --- |
| one.tar.zst | Restore Disc 1 and reject truncation |
| one.cdla | Restore Disc 1, including a shared FLAC block, and reject corruption |
| pair.cdlas | Restore both discs in order, switch between them and check the M3U |
| playback.cdlas | Switch layouts through the C ABI and reject sets in the single-disc bridge |
| single.cdlap, double.cdlap | Repair one.cdla and check incomplete parity records |
| flac.cdla | Restore stereo ramps, read across block boundaries and reject damage |
| discs.dat | Match the two discs against synthetic file lengths and SHA-1 values |

Run `cargo test --locked --test compatibility --test audio_portability`.
The tests also rewrite copies of both indexes with unsafe names or
incorrect file hashes. Even with a valid index checksum, verification,
extraction and parity creation must reject those copies even without a DAT.

Run `cargo test --locked --test interruption` for a separate synthetic
4 MiB BIN trial. It stops child CLI processes after observing staged data
and retries in the same disposable folders. Use a debug build so the
observer has time to catch each write.

## Provenance and expected output

The separate `playback.cdlas` fixture was built on Windows on December 19,
2026 with Balanced and verified against a generated DAT. Each `disc.bin`
contains three sectors filled with the one-based disc number. Discs 1 and 3
use MODE2/2352 with one stored INDEX 00 sector at LBA −1. Only disc 3 has
`disc.sub`, with 96 bytes each of 41, 42 and 43 in order. Disc 2 has two
AUDIO sectors, a one-sector POSTGAP, a one-sector PREGAP and a MODE1/2352
sector at LBA 4. Disc 1 has only BIN and CUE so the bridge must reject the
set even when it could play the first disc alone.

The Windows audio sample retains the original FLAC 1.5.0 streams,
with 64-sector blocks. Only the archive header changed.
See [audio_portability.rs](../audio_portability.rs) for the independent
65-sector waveform and exact test.cue bytes.

The tar file and disc data come from a pre-release v0.16.0 build. The Windows
build on December 18, 2026, before reader consolidation, wrote the
CDLA disc, CDLAS set and both parity files. Disc 1 used FLAC 1.5.0
with shared single-sector audio blocks. Disc 2 used the defaults at the time.
The set bundles them in numeric order. Both sidecars protect the same
791-byte one.cdla. [compatibility.rs](../compatibility.rs) independently
constructs the expected bytes and checks the complete filename list.

Each disc has three 2,352-byte sectors filled with 17, the disc number
and 17 respectively. The 57-byte CUE uses CRLF. The three opaque sidecar
bytes are 255, zero and the disc number. Source SHA-256 values follow.

| Disc | File | SHA-256 |
| --- | --- | --- |
| 1 | disc.bin | `05D8454BBD8F2790A34A07FE08374B1020AED6E23DA5AD8229B28ACE6001570F` |
| 2 | disc.bin | `86B8949721D05734472D74345877F6055401FD8B1C4DDB24DEDCAD2C407E59E5` |
| Both | disc.cue | `3B567F5B8FD524CF6A14B26CAAFC455A6C49A90B3E1ED8960DDFAF50D20AE973` |
| 1 | disc.sbi | `942E1E2A66A427B6551732F758BC314F22B9CDEC9365A3425C9184DE299392B5` |
| 2 | disc.sbi | `81B27AC11EE1954F52F091E776EB7922B027228412419357F8B6499172E511F7` |

The default [indexed audio tests](../indexed/audio.rs) cover recovery
when damage spans multiple pieces of a shared audio archive.
