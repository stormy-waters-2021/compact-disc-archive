#!/usr/bin/env bash
# Exercise the extracted package from outside the repository.
set -euo pipefail
cli=$(realpath "$1")
app_dir=$(dirname "$cli")
test "$(basename "$cli")" = cda
test ! -e "$app_dir/cdla"
test ! -e "$app_dir/Compact Disc Archive"
export PATH="$app_dir:$PATH"
fixtures=$(realpath tests/fixtures)
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
cd "$work"
test "$(command -v cda)" = "$cli"
cda --version | grep -E '^Compact Disc Archive [0-9]+\.[0-9]+\.[0-9]+$'
unset CDA_REDUMP_DAT CDLA_REDUMP_DAT
dat="$fixtures/discs.dat"

expect_failure() {
    local message=$1
    shift
    if cda "$@" </dev/null 2>error.txt; then
        echo "Unexpected success: $*" >&2
        exit 1
    fi
    if ! grep -Fq -- "$message" error.txt; then
        cat error.txt >&2
        exit 1
    fi
}

cda --help > help.txt
grep -q '^Compact Disc Archive ' help.txt
grep -q '^Usage: cda ' help.txt
cda archive --help | grep '^Usage: cda archive '
expect_failure 'Usage: cda archive ' archive
grep -q 'archive' help.txt
cda extract "$fixtures/one.cdla" "Disc 1" --dat "$dat"
cda archive "Disc 1" Game.cdla --dat "$dat" 2>progress.txt
test ! -s progress.txt
cda verify Game.cdla --against "Disc 1" --dat "$dat"
CDA_REDUMP_DAT="$dat" cda verify Game.cdla > catalog.txt
grep -Fq 'Redump DAT matched 3 files' catalog.txt
cda extract Game.cdla Restored --skip-dat-check
diff -r "Disc 1" Restored

# The standard tar.zst path works independently of the Redump catalog.
cda archive "Disc 1" Game.tar.zst
cda verify Game.tar.zst --against "Disc 1"
cda extract Game.tar.zst RestoredTar
diff -r "Disc 1" RestoredTar

for preset in fast balanced maximum; do
    cda archive "Disc 1" "$preset.cdla" "--$preset" --dat "$dat"
    cda extract "$preset.cdla" "$preset" --dat "$dat"
    diff -r "Disc 1" "$preset"
done

cda verify "$fixtures/pair.cdlas" --dat "$dat"
cda extract "$fixtures/pair.cdlas" "Disc 2" --disc 2 --dat "$dat"
mkdir Archives Batch
archives=("Archives/Disc 1.cdla" "Archives/Disc 2.cdla")
cda batch archive "Disc 1" "Disc 2" --destination Archives --dat "$dat"
cda batch verify "${archives[@]}" --dat "$dat"
cda batch extract "${archives[@]}" --destination Batch --skip-dat-check
diff -r "Disc 1" "Batch/Disc 1"
diff -r "Disc 2" "Batch/Disc 2"

# Playlists preserve input order. Bundles default to verified disc numbers.
cda playlist Archives/Play.m3u "${archives[1]}" "${archives[0]}" --dat "$dat"
printf './Disc 2.cdla\n./Disc 1.cdla\n' | cmp - Archives/Play.m3u
cda bundle Game.cdlas "Disc 2" "Disc 1" --dat "$dat" > bundle.txt
grep -Fq 'Reused 1 block,' bundle.txt
cda extract Game.cdlas Set --dat "$dat"
diff -qr "Disc 1" Set/disc-01
diff -qr "Disc 2" Set/disc-02
printf 'disc-01/disc.cue\ndisc-02/disc.cue\n' | cmp - Set/discs.m3u
cda bundle Custom.cdlas "Disc 2" "Disc 1" --keep-input-order --dat "$dat"
cda extract Custom.cdlas Custom --dat "$dat"
diff -qr "Disc 2" Custom/disc-01
diff -qr "Disc 1" Custom/disc-02
cmp Set/discs.m3u Custom/discs.m3u

# Unattended jobs must refuse conflicts without changing existing files.
cp Game.cdla original.cdla
expect_failure 'already exists' archive "Disc 1" Game.cdla --dat "$dat"
cmp original.cdla Game.cdla
printf 'keep me' > Restored/disc.cue
expect_failure '--overwrite' extract Game.cdla Restored --skip-dat-check
grep -qx 'keep me' Restored/disc.cue
cda extract Game.cdla Restored --skip-dat-check --overwrite
diff -r "Disc 1" Restored

# Keep the catalog valid but change the first disc's BIN checksum.
sed 's/8814E1AF/0814E1AF/' "$dat" > wrong.dat
mkdir Rejected
expect_failure 'Redump DAT mismatch' archive "Disc 1" Rejected/Game.cdla --dat wrong.dat
expect_failure 'Redump DAT mismatch' verify Game.cdla --dat wrong.dat
expect_failure 'Redump DAT mismatch' extract Game.cdla Rejected/Disc --dat wrong.dat

expect_failure 'Choose a new .cdlap file.' protect Game.cdla Rejected/Bad.cdla --dat "$dat"
cda protect Game.cdla Game.cdlap --dat "$dat"
cda check-protection Game.cdla Game.cdlap --skip-dat-check > check.txt
grep -Fxq 'Archive verified and protection file matches.' check.txt
grep -Fxq 'Stored SHA-256 hashes matched. Redump DAT check skipped.' check.txt
cda check-protection Game.cdla Game.cdlap --dat "$dat" > check.txt
grep -Fxq 'Redump DAT check passed.' check.txt
cp Game.cdla damaged.cdla
printf '\377' | dd of=damaged.cdla bs=1 seek=10 count=1 conv=notrunc status=none
expect_failure 'CRC mismatch' verify damaged.cdla --skip-dat-check
expect_failure 'CRC mismatch' extract damaged.cdla Rejected/Damaged --skip-dat-check
rmdir Rejected
cda recover damaged.cdla Game.cdlap recovered.cdla --skip-dat-check > recover.txt
grep -Fxq 'Rebuilt 1 piece in a new verified copy.' recover.txt
grep -Fxq 'Stored SHA-256 hashes matched. Redump DAT check skipped.' recover.txt
cmp Game.cdla recovered.cdla
