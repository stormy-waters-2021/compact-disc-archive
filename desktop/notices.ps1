param(
    [Parameter(Mandatory)][string]$Destination,
    [Parameter(Mandatory)]$Assets
)

$ErrorActionPreference = 'Stop'

# Include the Windows dependency graph conservatively, including build helpers.
# Use the restored sources so a dependency update cannot leave stale notices.
$metadata = cargo metadata --locked --offline --format-version 1 --filter-platform x86_64-pc-windows-msvc
if ($LASTEXITCODE) { throw 'Could not read locked Rust dependencies' }
$crates = ($metadata | ConvertFrom-Json).packages | Where-Object source
$rust = foreach ($crate in $crates) {
    $directory = Split-Path $crate.manifest_path
    $files = @(Get-ChildItem -LiteralPath $directory -File | Where-Object Name -Match '^(LICENSE|NOTICE|COPYING)')
    if (!$files) { throw "Review missing license for $($crate.name)" }
    if ($crate.name -eq 'zstd-sys') {
        $files += Get-Item -LiteralPath "$directory\zstd\LICENSE"
    }
    foreach ($file in $files) {
        "=== $($crate.name) $($crate.version) / $($file.FullName.Substring($directory.Length + 1)) ==="
        Get-Content -LiteralPath $file.FullName -Raw -Encoding UTF8
    }
}
$rust | Set-Content "$Destination\rust-dependencies.txt" -Encoding UTF8
$sysroot = rustc --print sysroot
if ($LASTEXITCODE) { throw 'Could not locate Rust standard library notices' }
Copy-Item "$sysroot\share\doc\rust\COPYRIGHT-library.html" "$Destination\rust-standard-library.html"

# BuildTools is only used to compile the app. Collect the runtime packages'
# license and attribution files, including WebView2 and Windows ML.
$microsoft = foreach ($library in $Assets.libraries.PSObject.Properties) {
    if ($library.Name -like 'Microsoft.Windows.SDK.BuildTools*') { continue }
    $directory = Join-Path $Assets.project.restore.packagesPath $library.Value.path
    $files = $library.Value.files | Where-Object { $_ -match '^[^/]*(license|notice)[^/]*\.txt$' }
    if (!($files -match 'license')) { throw "Review missing license for $($library.Name)" }
    foreach ($file in $files) {
        "=== $($library.Name) / $file ==="
        Get-Content -LiteralPath "$directory\$file" -Raw -Encoding UTF8
    }
}
$microsoft | Set-Content "$Destination\windows-packages.txt" -Encoding UTF8
