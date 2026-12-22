# Run one trusted, local BIN/CUE folder per new output directory.
param(
    [Parameter(Mandatory)] [string] $Cue,
    [Parameter(Mandatory)] [string] $Dat,
    [Parameter(Mandatory)] [string] $OutputDirectory,
    # Compare presets with four-codec CHD and retain only measurements.
    [switch] $Profiles,
    [string] $Cda = '.\target\release\cda.exe',
    [string] $Control = '.\target\release\examples\encode_control.exe',
    [string] $Compare = '.\target\release\examples\compare.exe',
    # Serial controls or full preservation measurements for all three profiles.
    [ValidateSet('Data','Audio','MaximumAudio','Preservation')] [string] $Study,
    [switch] $Reverse
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
# Long album and track names can exceed the Windows PowerShell path limit.
$cuePath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Cue)
$sourceDirectory = [IO.Path]::GetDirectoryName($cuePath)
if ($cuePath.Length -ge 260 -and $cuePath -match '^[A-Za-z]:\\') {
    $cuePath = '\\?\' + $cuePath
}
$sheet = Get-Item -LiteralPath $cuePath
$folder = $sheet.DirectoryName
$audio = Select-String -LiteralPath $sheet.FullName -Pattern '^\s*TRACK\s+\d+\s+AUDIO\s*$' -Quiet
if ($Study -and $Profiles) { throw 'Choose either Study or Profiles.' }
if ($Reverse -and !$Study -and !$Profiles) { throw 'Reverse requires Study or Profiles.' }
if ($Study -in 'Audio','MaximumAudio' -and !$audio) { throw 'Audio study requires AUDIO tracks.' }
$destination = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputDirectory)
if ($destination.StartsWith($sourceDirectory + '\', [StringComparison]::OrdinalIgnoreCase)) {
    throw 'Keep the benchmark outside the input folder.'
}
$out = (New-Item -ItemType Directory -Path $destination).FullName

function Test-DiscSectors([string] $Label, [string] $Archive) {
    # Only Balanced needs playback measurements and a new CHD.
    if ($Label -eq 'balanced') {
        & $Compare $sheet.FullName $Archive --check-all --chd-codecs add-zstd --passes 3 --seeks 512 --burst 16 > "$out/compare.log"
    } else {
        & $Compare $sheet.FullName $Archive --check-all --cdla-only --seeks 1 > "$out/$Label-check.log"
    }
    if ($LASTEXITCODE) { throw "Sector comparison failed for $Label" }
}

if ($Study -in 'MaximumAudio','Preservation') {
    . "$PSScriptRoot/measure_preservation.ps1"
    $measurement = @{ Sheet=$sheet; Dat=$Dat; Out=$out; Cda=$Cda; Compare=$Compare }
}

if ($Study -eq 'MaximumAudio') {
    $sizes = @(32,256)
    if ($Reverse) { [array]::Reverse($sizes) }
    foreach ($size in $sizes) {
        # Keep manual encoding serial and share identical FLAC blocks.
        $flags = @("storage$size")
        Measure-Preservation @measurement -Control $Control -Label "maximum-flac-$size" -Options $flags
    }
    Import-Csv -LiteralPath "$out/creation.csv"
    return
}

function Measure-Configuration([string] $Label, [string[]] $Flags) {
    $archive = Join-Path $out "$Label.cdla"
    $watch = [Diagnostics.Stopwatch]::StartNew()
    if ($Profiles) {
        & $Cda archive $folder $archive --dat $Dat @Flags > "$out/$Label.log"
    } else {
        & $Control $folder $archive --dat $Dat @Flags > "$out/$Label.log"
    }
    $watch.Stop()
    if ($LASTEXITCODE) { throw "Creation failed for $Label" }
    try {
        Test-DiscSectors $Label $archive
        [pscustomobject]@{
            Profile = $Label
            Bytes = (Get-Item -LiteralPath $archive).Length
            CreateMs = $watch.ElapsedMilliseconds
            Sha256 = (Get-FileHash -LiteralPath $archive).Hash
        } | Export-Csv "$out/creation.csv" -Append -NoTypeInformation -Encoding UTF8
    } finally {
        Remove-Item -LiteralPath $archive
    }
}

if ($Study -in 'Data','Audio') {
    # Fixed serial cases keep worker counts independent of the public profiles.
    $cases = if ($Study -eq 'Data') {
        @('data128','data2048','lzma2048','lzma128')
    } else {
        @('audio32','audio256')
    }
    if ($Reverse) { [array]::Reverse($cases) }
    foreach ($case in $cases) {
        Measure-Configuration $case @($case)
    }
    Import-Csv "$out/creation.csv"
    return
}

if ($Profiles -or $Study -eq 'Preservation') {
    $order = @('fast','balanced','maximum')
    if ($Reverse) { [array]::Reverse($order) }
    foreach ($profile in $order) {
        $flags = @("--$profile")
        if ($Profiles) {
            Measure-Configuration $profile $flags
        } else {
            Measure-Preservation @measurement -Label $profile -Options $flags
        }
    }
    Get-Content -LiteralPath "$out/compare.log"
    return
}

function New-BenchmarkArchive([int] $DataSize, [int] $AudioSize) {
    $label = "data-$DataSize"
    $case = if ($DataSize -eq 32) { "audio$AudioSize" } else { 'data128' }
    $options = @($case)
    if ($audio) {
        $label += "-audio-$AudioSize"
    }
    $archive = Join-Path $out "$label.cdla"
    $watch = [Diagnostics.Stopwatch]::StartNew()
    & $Control $folder $archive --dat $Dat @options > "$out/$label.log"
    $watch.Stop()
    if ($LASTEXITCODE) { throw "Creation failed for $label" }
    & $Cda verify $archive --against $folder --dat $Dat >> "$out/$label.log"
    if ($LASTEXITCODE) { throw "Verification failed for $label" }
    [pscustomobject]@{
        Archive = $archive
        Bytes = (Get-Item -LiteralPath $archive).Length
        CreateMs = $watch.ElapsedMilliseconds
    }
}

# Vary only one dimension per pair. Keep the other at 32.
$baseline = New-BenchmarkArchive 32 32
$variant = if ($audio) { New-BenchmarkArchive 32 16 } else { New-BenchmarkArchive 128 32 }
$baseline,$variant | Export-Csv "$out/creation.csv" -NoTypeInformation -Encoding UTF8
$chd = Join-Path $out 'reference.chd'
& $Compare $sheet.FullName $baseline.Archive $variant.Archive --check-all --save-chd $chd --passes 3 --seeks 1024 --burst 16 > "$out/compare.log"
if ($LASTEXITCODE) { throw 'Sector comparison failed.' }
Get-Content -LiteralPath "$out/compare.log"
