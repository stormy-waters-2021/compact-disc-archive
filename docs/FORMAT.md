# Archive formats

## Supported formats

Compact Disc Archive (CDA) preserves the names and bytes of regular files
in one flat folder per disc. CDLA, CDLAS and CDLAP are experimental. Keep
the originals and a compatible decoder. For commands, see the [guide](GUIDE.md).

| File | First eight bytes (hex) | Purpose |
| --- | --- | --- |
| [CDLA](#experimental-cdla) (`.cdla`) | `43 44 4c 41 02 0d 0a 1a` | One disc with random access |
| [CDLAS](#experimental-cdlas-sets) (`.cdlas`) | `43 44 4c 53 02 0d 0a 1a` | Ordered set of two or more discs with shared storage |
| [CDLAP](#experimental-cdlap-protection-files) (`.cdlap`) | `43 44 4c 50 LL 0d 0a 1a` | Recovery data with single (`LL = 01`) or double (`LL = 02`) parity |
| [Tar](#sequential-tar-archives) (`.tar.zst`) | Standard Zstandard frame | Sequential archive with `SHA256SUMS`, DAT optional |

The [archive reader](../src/indexed.rs) selects the format by header.
The first four bytes spell `CDLA`, `CDLS` or `CDLP`. For discs and sets,
byte 4 is the layout version and only `02` is supported. For protection
files, byte 4 identifies the protection level. The archive reader
rejects sidecars, unknown `CDL` signatures and unsupported versions.
Other input goes to the tar decoder.

In Rust, use `PooledArchive` (also exported as `IndexedArchive`) for one
disc and `SetArchive` for a set. `Options::verify_members` and
`Options::extract_members` handle both.

`archive` selects CDLA for `.cdla` and reserves other extensions starting
with `.cdl`. Use `bundle` for `.cdlas` and `protect` for `.cdlap`.
To migrate an older layout, verify and extract it with a compatible build,
create a new archive at a different path, verify against the extracted
files and generate fresh parity.

### Verification and restoration

- Each disc contains at least one file. Names are strictly increasing in
  UTF-8 byte order. Reject unsafe names before writing, including path
  separators, control characters, trailing spaces or dots and reserved
  device names. See [filename validation](../src/disc.rs).
- Preserve CUE, SBI and other sidecars as ordinary files. Reconstruction
  uses the index. The folder check also validates CUE file references.
  Timestamps, permissions and attributes are
  outside the format. Extraction stages and verifies the files before
  publishing a new folder or merging into an existing one. Replacing
  files requires explicit approval.
- Indexed creation checks the source and decoded files against a local
  Redump DAT. Verification and extraction require a DAT unless `--skip-dat-check`
  is selected. Either way, check each restored file’s SHA-256, including
  files outside DAT coverage. The archive contains no DAT or executable paths.
- An indexed range read checks the blocks it uses. Full verification checks every
  file on the requested discs. Hashes establish consistency with the
  recorded data. They cannot authenticate the author or the original dump.

## Layout in file order

CDLA and CDLAS share this framing. Offsets are zero-based and absolute.
Binary integers defined here are unsigned and little-endian. Embedded
codec streams and tar headers follow their own specifications.

| Field | Bytes | Contents |
| --- | ---: | --- |
| Header | 8 | Signature, version and `0d 0a 1a` |
| Payload | Variable | Independently compressed blocks |
| Index | N | Zstandard-compressed UTF-8 JSON |
| Index hash | 32 | Binary SHA-256 of the N compressed bytes |
| Index size | 8 | N as a `u64` |

Read the last 40 bytes first to locate the index at `file_length - 40 - N`.
Require an offset of at least 8. Verify the stored hash before decoding.
The compressed index and decoded JSON each have a 32 MiB limit, shared
by the entire set in CDLAS. JSON SHA-256 values use lowercase hexadecimal.

A block occupies the byte range `[offset, offset + stored)`. After counting
legal shared ranges once, the blocks must cover the payload exactly.
Reject gaps, overlaps, overflow and trailing bytes. Follow the descriptors
for logical order. A partial data page can be written after an intervening
audio block or sidecar.

## Block decoding

Every block descriptor uses these JSON fields.

| Key | Type | Meaning |
| --- | --- | --- |
| `offset` | `u64` | First stored byte in the archive |
| `stored` | `u32` | Byte count on disk, including any audio length field |
| `raw` | `u32` | Decoded byte count |
| `kind` | String | Case-sensitive codec name |
| `crc` | `u32` | IEEE CRC32 of the stored bytes |
| `sha256` | String | SHA-256 of the decoded bytes |

| Use | Allowed `kind` | Maximum `raw` |
| --- | --- | ---: |
| Data page | `Zstd`, `Lzma2` | `page_sectors × 2352` |
| Direct run | `Zstd`, `Flac` | `2048 × 2352` |
| Sector layout | `Zstd` | 32 MiB |

Both lengths must be positive. The `stored` limit is twice the maximum
`raw` for that use. Check the CRC before decoding, then check the decoded
length and SHA-256 before using or caching the block.

- **Zstd** — The writer emits one independent Zstandard frame per block.
- **Lzma2** — One raw LZMA2 stream with a 512 KiB dictionary, no preset
  data and an end marker. Require complete consumption of the input.
- **Flac** — A `u64` equal to `stored - 8` precedes a complete
  native FLAC stream. Decode to headerless, interleaved
  stereo PCM at 44,100 Hz with signed little-endian 16-bit samples.
  The result must be a multiple of 2,352 bytes. Decoders are built in.

## Experimental CDLA

The disc index is a JSON object with four fields.

| Field | Contents |
| --- | --- |
| `page_sectors` | Maximum unique payloads per page, from 1 to 2,048 |
| `pages` | Data page descriptors in order of first use of unique payloads |
| `layout` | Sector layout descriptor, or `null` when there are no sector records |
| `files` | Ordered file objects, each with `name`, whole-file `sha256` and `runs` |

Concatenate each file’s runs in order. Empty files have no runs.

- `{"Direct": block}` contains a block descriptor. The decoded bytes
  go straight into the file. The writer uses direct runs for audio,
  sidecars, unclassified files and incomplete final sectors.
- `{"Sectors": n}` consumes the next `n` layout records. Each produces
  one 2,352-byte sector. Counts are positive, with at most 1,000,000
  records **per disc** across all files.

### Sector layout

Decode the layout in file and run order. Each record starts with a tag
byte followed by the original header bytes. The low seven bits determine
the header length, payload length and reconstruction rule.

| Tag | Sector | Header bytes | Payload bytes | Reconstructed suffix |
| ---: | --- | ---: | ---: | --- |
| 0 | Literal | 0 | 2,352 | None |
| 1 | Mode 1 | 16 | 2,048 | EDC, eight zero bytes, ECC P and Q |
| 2 | Mode 2 Form 1 | 24 | 2,048 | EDC, ECC P and Q |
| 3 | Mode 2 Form 2 | 24 | 2,324 | EDC |

- **Bit 7 clear.** Assign the next zero-based payload number. Consume
   the payload from the current page. Fill each page with `page_sectors`
   new payloads before advancing, except for the final partial page.
- **Bit 7 set.** Read a `u32` after the header. It references an earlier
   numbered payload of the same length. Keep this record’s own header.
   References consume no page bytes and receive no new number.

Reject unknown tags, forward references, missing or unused pages,
unconsumed page bytes and trailing layout bytes.

Concatenate header and payload. Compute the CD-ROM EDC over that prefix
for Mode 1, or from byte 16 to the end of the prefix for Mode 2. Append
the four-byte EDC little-endian. For Form 1, temporarily zero bytes 12–15
during ECC computation, then restore them. Compute P before Q.
See [sector reconstruction](../src/sector.rs) for the exact algorithm.

The writer omits a suffix only when reconstruction reproduces the entire
sector. It keeps unusual sectors literal when this check fails, and always
keeps a zero Form 2 EDC literal.

### Shared FLAC blocks

Within a disc, only `Flac` direct runs may repeat a physical block.
Every descriptor field must match. The writer finds candidates by SHA-256
of the original PCM and compares the bytes before reusing a descriptor.
Every occurrence contributes its full decoded bytes to the file hash.
Damage to one shared block can affect several files or positions.

### Writer settings

These choices affect compression and seek costs. All use the same layout.

| Preset | Unique payloads per page | Data page candidates | Audio |
| --- | ---: | --- | --- |
| Fast | 128 | Zstandard 6 | FLAC, 256 sectors |
| Balanced (default) | 128 without audio, 32 with audio | Zstandard 6 and 16 | FLAC, 32 sectors |
| Maximum | 2,048 | Zstandard 6 and 16, LZMA2 preset 6 | FLAC, 256 sectors |

Choose the smallest candidate per page. Ties favor the first listed.
Maximum uses a 512 KiB LZMA2 dictionary. All three presets encode complete
audio runs with FLAC level 8 and share identical FLAC blocks automatically.
Zstandard direct blocks, layouts and indexes use level 6. The reader still
accepts existing Zstandard audio blocks. See the
[preset guide](GUIDE.md#compression-presets).

## Experimental CDLAS sets

The JSON index is an ordered array of at least two objects. Each contains
a DAT `release` string and an `index` with the CDLA structure above.
Offsets refer to the set file. Each disc starts its own sector layout
and payload numbering. Standalone headers and footers are omitted.

Process discs in order, sorting each disc’s blocks by offset. Start at
byte 8. New blocks must be contiguous. A page or direct block may reuse
an earlier disc’s block only if every descriptor field agrees.
The [bundler](../src/indexed/pool/collection.rs) compares stored bytes
after a SHA-256 lookup. Each layout is private to its disc. Within a disc,
the [FLAC sharing rule](#shared-flac-blocks) still applies.

Validate all descriptors before using the offset-based cache. Load the
selected disc’s layout before switching. Bundling verifies each input,
[determines disc order](GUIDE.md#multi-disc-games) before copying blocks
and checks the restored set against the original manifests and DAT
before publication. A DAT check must match the stored release name.

### Extraction and playlists

`--disc` selects one disc, numbered from 1, and extracts directly into
the destination. Full extraction creates `disc-01`, `disc-02` and so on.
If every disc has exactly one CUE, it also writes `discs.m3u` with
relative paths such as `disc-01/Game.cue`.

The separate `playlist` command writes UTF-8 paths in caller order.
It accepts either sibling CDLA files (`./Game.cdla`) or DAT-covered CUEs
in child folders (`./Disc1/Game.cue`). It checks the DAT and requires
CDLA headers for archive entries. Playlists contain no hashes or parity.

## Sequential tar archives

The [tar writer](../src/archive.rs) produces GNU tar in a checksummed
Zstandard frame at level 6. Regular files appear as `disc/<filename>`
in filename order, followed by a single `SHA256SUMS` entry at the root.

Each manifest line contains the lowercase SHA-256, one space, an asterisk,
the full tar path and LF. The reader recomputes this manifest and requires
an exact match. It expects two 512-byte zero blocks at the end of the tar
stream and no further decoded bytes. See [independent extraction](GUIDE.md#recover-a-tarzst-file-without-compact-disc-archive).

## Recovery limits

CDLAP protects the exact archive bytes, including indexes and shared
blocks. Generate new parity after rewriting an archive. Recovery handles
overwritten bytes in an archive of unchanged length. Insertions, deletions
and truncation of the archive are outside the repair model.

Each 16 MiB stripe contains up to 64 consecutive 256 KiB pieces.
Only the final piece may be short. Single parity repairs one damaged piece per
stripe. Double parity repairs up to two when both records survive. Recovery writes
a new copy, checks any independently supplied `--expected-sha256` and
verifies all discs before publication.

## Experimental CDLAP protection files

The eight-byte header contains ASCII `CDLP`, one protection level byte
and the fixed suffix `0d 0a 1a`. The level counts parity pieces per stripe.
Single parity (`01`) is the default. Double parity (`02`) repeats the
header on each record so it can be located independently. Other values
are invalid. Both levels preserve the existing on-disk bytes.

### Single parity

Write the single-parity header, then the archive length as a `u64`. For each stripe,
write a binary SHA-256 for each piece over its actual bytes, followed by
one XOR parity piece as long as the longest piece in the stripe. Pad short
pieces with zeros for the XOR. Append a binary SHA-256 over all preceding
sidecar bytes.

Verify the sidecar digest and archive length first. XOR intact pieces
with parity. With no losses the result must be zero. With one loss,
check the reconstructed piece’s padding is zero and verify its digest
over the original length. Reject additional losses in the same stripe.
Single parity stores no whole-archive hash. Keep an independent copy of that hash.

### Double parity

`protect --double-parity` writes stripes in ascending order, each with
a P record followed by a Q record. Each record repeats the archive
identity and piece hashes. There is no global header or trailer.

| Offset | Bytes | Field |
| ---: | ---: | --- |
| 0 | 8 | Hex `43 44 4c 50 02 0d 0a 1a` |
| 8 | 1 | ASCII `P` or `Q` |
| 9 | 8 | Zero-based stripe number |
| 17 | 8 | Original archive length in bytes |
| 25 | 32 | Binary SHA-256 of the complete original archive |
| 57 | 32 × N | Binary SHA-256 of each piece in order, excluding padding |
| 57 + 32 × N | W | Parity bytes |
| 57 + 32 × N + W | 32 | Binary SHA-256 from this record's magic through its parity bytes |

For stripe number s and archive length L, the stripe length is
`S = min(16777216, L - s * 16777216)`. Require `s < ceil(L / 16777216)`
before multiplication. Then `N = ceil(S / 262144)` and `W = min(S, 262144)`.
Pad each piece with zeros to W bytes for parity calculation.

P is the bytewise XOR of all pieces. Q is the XOR of the products of
each byte and its piece's **one-based** position within the stripe
(1 through 64). Use GF(256) with polynomial `0x11d` and the low bit
representing the constant coefficient. For a one-piece stripe both
records contain the same parity bytes.

### Reading and repairing

If the sidecar begins with the single-parity header, apply strict single-parity validation.
Otherwise scan for double-parity headers. Require the actual archive length, valid stripe number,
recognized type and complete record checksum. Resume one byte after
an invalid candidate's start, or at the end of a valid record.
Require at least one valid record. Reject duplicate valid records
for the same stripe and type, conflicting archive digests and
disagreement between the two lists of piece hashes. Any independently
supplied archive SHA-256 must match the record identity.

Remove intact pieces' contributions from each available equation.
With zero losses require zero residuals. For one loss at position a,
use residual P or divide residual Q by a. Check agreement if both
exist. For two losses at positions a and b use both residuals and
solve `x = (Q XOR b*P) / (a XOR b)`, `y = P XOR x` in the same field.
Reject insufficient equations, nonzero padding or incorrect piece
digests. If a stripe has no records, copy it unchanged. Always check
the final archive SHA-256 and verify all discs before publication.

`check-protection` requires the canonical writer output for either
level, including order and all checksums. Salvage during recovery
does not establish that the protection file itself is complete.
