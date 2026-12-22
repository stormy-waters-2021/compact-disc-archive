#!/usr/bin/env bash
# Check the distribution as delivered, without Cargo or the build tree.
set -euo pipefail
package=$(realpath "$1")
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
(cd "$package" && sha256sum --check SHA256SUMS)
tar -xzf "$package"/Compact-Disc-Archive-*-linux-x86_64.tar.gz -C "$work"
apps=("$work"/Compact-Disc-Archive-*-linux-x86_64)
test "${#apps[@]}" -eq 1
app_dir=${apps[0]}
test -x "$app_dir/cda"
for file in "$app_dir"/{README.txt,LICENSE.txt,Licenses/*}; do
    test -s "$file"
    test ! -x "$file"
done
bash linux/smoke.sh "$app_dir/cda"
