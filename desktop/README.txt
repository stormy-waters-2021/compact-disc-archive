Compact Disc Archive for Windows 11 x64

Getting started

1. Use Extract All to unpack the ZIP into a new folder. Keep the Licenses
   folder and both text files with Compact Disc Archive.exe.
2. Open Compact Disc Archive.exe. This build is unsigned.
   The app includes its runtime and needs no installer.
3. In Analyze, select a CUE or BIN file to check the disc folder.
   Choose Cancel to stop analysis. The original files stay unchanged.
4. In Archive, use Add > Folders to select one or more disc folders.
   Choose the required local Redump DAT and a new output path outside
   the disc folders. Choose Archive for one disc (.cdla). With two or
   more discs the button changes to Bundle to create a set (.cdlas).
5. Use Verify to check an archive, or Extract to restore files to a new
   folder. Supply a local Redump DAT or select Skip the Redump DAT Check.
   SHA-256 verification still runs when you skip the DAT check.
6. Use Batch to archive, verify or extract independent items. Choose
   an existing destination folder for Archive and Extract. Archive asks
   before replacing each existing .cdla. Cancel stops the batch and keeps
   completed outputs. Extract creates a new subfolder per archive.

Keep your original files. The archive formats are experimental. A matching
hash confirms agreement with the input, not the accuracy of the disc dump.

Files on this PC

Allow about 200 MiB for the runtime cache in %TEMP%\.net on first launch.
The theme preference is stored in %LOCALAPPDATA%\Compact Disc Archive\theme.txt.
Moving or deleting the app folder leaves these files on the PC. Other apps
can share the .net folder.

Help and feedback

See Settings > About for the app version. Include it in any issue report.
To check the extracted app, open PowerShell in its folder and run

& '.\Compact Disc Archive.exe' --smoke-test | Out-Host

Expect "Desktop smoke tests passed" and a $LASTEXITCODE of 0. The test
uses built-in synthetic samples in a temporary folder.

https://github.com/stormy-waters-2021/compact-disc-archive/blob/main/docs/GUIDE.md
https://github.com/stormy-waters-2021/compact-disc-archive/issues

Compact Disc Archive is licensed under the Apache License, Version 2.0.
See LICENSE.txt for the full license and Licenses for third-party notices.
