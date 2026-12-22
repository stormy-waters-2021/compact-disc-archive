# Compact Disc Player 1.0.0

Compact Disc Player (CDP) is an optional, unsigned Windows x64 application.
It opens supported `.cdla` archives and `.cdlas` sets without extracting
them. You can also open a CUE with its matching BIN files. No separate
installation of Compact Disc Archive (CDA) is required.

## Download and verify

Download the [player ZIP](https://github.com/stormy-waters-2021/compact-disc-archive/releases/download/v1.0.0/Compact-Disc-Player-1.0.0-win-x64.zip)
and its [SHA-256 file](https://github.com/stormy-waters-2021/compact-disc-archive/releases/download/v1.0.0/Compact-Disc-Player-1.0.0-win-x64.zip.sha256)
to the same folder. Open PowerShell there and run

```powershell
$zip = 'Compact-Disc-Player-1.0.0-win-x64.zip'
$expected = (Get-Content -LiteralPath "$zip.sha256" -Raw).Split(' ')[0]
if ((Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash -ne $expected) {
    throw 'Checksum mismatch. Download both files again.'
}
'Player ZIP checksum matched.'
```

1. Use a Windows x64 PC with SSE4.2 and the
   [Microsoft Visual C++ v14 x64 runtime](https://learn.microsoft.com/en-us/cpp/windows/latest-supported-vc-redist?view=msvc-170).
2. Choose **Extract All** and select a new, writable folder. Keep
   `cdla.dll`, `README.txt` and `Licenses` beside `Compact Disc Player.exe`.
3. Start the player. Under **Settings → Firmware**, select your system and
   region, then **Assign** your own firmware. Under **Settings → Input**,
   map a keyboard or controller to port 1.
4. Drag the game onto the player or choose its system under **Load**.
   The download includes no games or console firmware.

## Supported systems

| System | Archive playback | Firmware |
| --- | --- | --- |
| PlayStation | MODE2 data tracks, single discs and sets | Matching PlayStation BIOS |
| Mega CD | MODE1 data tracks, single discs and sets | Matching Mega CD BIOS |
| PC Engine CD | MODE1 data tracks, single discs only | Usually System Card 3.0 |

For US PC Engine CD games, keep `(USA)` in the filename so the player
selects the US region. CHD files are unsupported.

## Change discs and keep saves

Open the `.cdlas` set to start on disc 1. When the game asks, choose
**PlayStation → Change Disc** or **Mega CD → Change Disc**, then select the
disc number. Wait for the title bar to show the new disc before continuing.
If you opened a single disc, **Change Disc** opens a file picker instead.
Use **Load** to open a set.

A set shares one memory card or save file. Use distinct filenames for
different games on the same system, since the player uses the filename
without its extension for saves. Exit normally and back up `Saves`,
`Systems` and `settings.bml` before updating.

## When to extract instead

The player checks each disc as you select it. A later disc can be
unsupported even when disc 1 plays. Version 1.0.0 refuses archive playback
for discs with SBI patches (`.sbi`), stored subchannel data (`.sub`) or
a CUE `POSTGAP`. This includes the [CDA example](GUIDE.md#prepare-your-files)
with `Game.sbi`. A playback limitation alone does not indicate corruption.

Keep the original archive intact. [Verify it](GUIDE.md#2-verify), then
[extract the files](GUIDE.md#3-extract) and use an emulator that supports
the required feature. Keep the sidecars with the CUE and BIN files.

## Credits and support

This independent build is based on [ares v148](https://github.com/ares-emulator/ares/releases/tag/v148)
and uses the CDLA reader. The player ZIP includes the upstream copyright,
permission notices and dependency licenses in `Licenses`. GitHub’s generated
source archives contain CDA and its SDK. The modified player source is
not included in those archives.

[Report player issues here](https://github.com/stormy-waters-2021/compact-disc-archive/issues)
with the player version, system, disc number and steps to reproduce.
Please leave out games, firmware, saves and personal paths.
