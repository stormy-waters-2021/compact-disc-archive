Compact Disc Archive for x86-64 Linux

Open a terminal in this folder and run ./cda --version.
To use cda from any folder in this Bash session, run

    export PATH="$PWD:$PATH"
    cda --help

Change to your backup folder. Use a copy of one disc in Original and
a matching local Redump XML catalog beside it named catalog.dat.

    cda archive Original Game.cdla --dat catalog.dat
    cda verify Game.cdla --against Original --dat catalog.dat
    cda extract Game.cdla Restored --dat catalog.dat

Keep the original files. The formats are experimental. Verification checks
agreement with your input and cannot prove the disc was dumped correctly.
Use cda <command> --help for options.
See LICENSE.txt and Licenses/ for terms.
