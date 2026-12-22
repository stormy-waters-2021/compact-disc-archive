# CDLA emulator SDK

This SDK provides a reader for the CDLA and CDLAS formats. Its Windows
library is `cdla.dll`. The Compact Disc Archive (CDA) desktop application
uses a separate bridge, `cda_desktop.dll`, with a different interface.

Use one read-only handle per virtual drive. The reader detects CDLA and
CDLAS by header, starts on disc 1 and decodes requested blocks on demand.
No CLI, external codec program or extraction directory is needed at runtime.
This SDK is experimental. Use trusted archives, keep them unchanged while
open and keep your originals. Playback checks blocks as accessed. Verify
the entire archive separately. The SDK is licensed under Apache 2.0.
See LICENSE.txt in the installed SDK. The ABI remains experimental.

## Use an installed SDK

The package includes [cdla.h](include/cdla.h), [a C reader](examples/read.c),
[a C++ disc swap](examples/swap.cpp) and two synthetic samples. From the
installed SDK directory, build and run the examples with CMake 3.20 or newer
and a native C/C++ compiler. No Rust installation is needed for these steps.

```powershell
cmake -S examples -B build -DCMAKE_BUILD_TYPE=Release
cmake --build build --config Release
ctest --test-dir build -C Release --output-on-failure
```

For an emulator target named `emulator`, set `CMAKE_PREFIX_PATH` to the
installed SDK directory during configuration and add these lines.

```cmake
find_package(cdla CONFIG REQUIRED)
target_link_libraries(emulator PRIVATE cdla::cdla)
```

This target uses the shared library. On Windows x64 MSVC, link
`lib/cdla.dll.lib` and put `bin/cdla.dll` beside the executable. The separate
`lib/cdla.lib` is a static archive. Use `cdla::static` for a Release MSVC
build with the dynamic CRT. On Linux and macOS make the installed shared
library available to the loader. On macOS the install name is
`@rpath/libcdla.dylib`. When packaging an app, include the library and set
the app's runtime search path to its containing directory.
Static linking on those platforms requires
additional system libraries and is outside the example configuration.

## Connect the drive

1. Pass a null-terminated UTF-8 path to `cdla_open`. Register both extensions.
   On Windows, convert wide paths to UTF-8 as in [the examples](examples/utf8_main.h).
   A null handle or zero return indicates failure. Copy `cdla_last_error()`
   immediately on the calling thread. Serialize calls per handle.
2. Enumerate tracks from 1 through `cdla_track_count`. Use `cdla_track_info`
   for start, INDEX 01, exclusive end and mode. Read `cdla_cue` for original
   flags and metadata. Query `cdla_position` for the index and gap at any LBA.
3. Pass signed LBAs to `cdla_read_sector`. LBA 0 is track 1 INDEX 01.
   A stored INDEX 00 can start below zero. Each read delivers 2,352 original
   bytes. Declared gaps have addresses but no stored bytes. Handle these
   explicitly in the drive. For CD audio, advance only by the number of
   sectors returned from `cdla_read_audio`. No sample conversion is applied.
4. On a tray change call `cdla_select_disc` with a one-based number. On
   success discard emulator read-ahead and reload track and sidecar metadata.
   On failure the previous disc stays selected. Close with `cdla_close`.
   After an internal panic error, close the handle and reopen before use.

The samples contain one AUDIO track with three sectors. Each byte in
sectors 0 and 2 is 17. Each byte in sector 1 is the disc number. The
three-byte SBI samples are opaque test data, not valid patches.

### Supported layouts

One single-session UTF-8 CUE up to 1 MiB with consecutive tracks from 01,
BINARY BIN files and AUDIO, MODE1/2352 or MODE2/2352 tracks. A single
matching SUB beside a continuous single BIN with no declared gaps and
exactly 96 bytes per sector is returned in original packing. The reader
does not infer packing, synthesize Q, apply SBI or map combined 2,448-byte
captures. A single SBI can be read verbatim in ranges. Treat missing or
ambiguous sidecars as errors when the game requires them.

## Build the SDK from the repository

Use stable Rust, Cargo, CMake and native C/C++ build tools on PATH.
Use x64 MSVC on Windows. From the repository root, choose a fresh install
prefix for each package. Cargo builds the host architecture.

```powershell
cmake -S sdk -B target/sdk-build -DCMAKE_BUILD_TYPE=Release
cmake --build target/sdk-build --config Release
ctest --test-dir target/sdk-build -C Release --output-on-failure
cmake --install target/sdk-build --config Release --prefix target/sdk
```

Rust emulators can depend on the `cda` package at the repository root.
Use `cda::DiscReader::open(path)`, `spans()`, `read_sector(lba, &mut bytes)`,
`disc_count()` and `select_disc(number)`. The SDK uses the same reader.
