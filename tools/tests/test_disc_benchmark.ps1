# Local release binaries only. No emulator, firmware or real media required.
param(
    [string] $Cda = '.\target\release\cda.exe',
    [string] $Control = '.\target\release\examples\encode_control.exe',
    [string] $Compare = '.\target\release\examples\compare.exe',
    [string] $Scan = '.\target\release\examples\scan.exe'
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$benchmark = Join-Path $PSScriptRoot '../benchmarks/benchmark_disc.ps1'
$measureReaders = Join-Path $PSScriptRoot '../benchmarks/measure_disc_readers.ps1'
$root = Join-Path ([IO.Path]::GetTempPath()) ("cda bench " + [guid]::NewGuid())
$source = Join-Path $root 'source'
$out = Join-Path $root 'output'
$cue = Join-Path $source 'test.cue'
$bin = Join-Path $source 'test.bin'
$dat = Join-Path $root 'synthetic.dat'
$null = New-Item -ItemType Directory -Path $source
function Write-SyntheticDat {
    $roms = foreach ($file in Get-Item -LiteralPath $bin,$cue) {
        $hash = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA1).Hash
        '<rom name="{0}" size="{1}" sha1="{2}"/>' -f $file.Name,$file.Length,$hash
    }
    Set-Content -LiteralPath $dat -Encoding ascii -Value ('<datafile><game name="test">' + ($roms -join '') + '</game></datafile>')
}
try {
    Set-Content -LiteralPath $cue -Encoding ascii -Value @(
        'FILE "test.bin" BINARY','  TRACK 01 MODE2/2352','    INDEX 01 00:00:00'
    )
    $bytes = [byte[]]::new(128 * 2352)
    [Random]::new(1234).NextBytes($bytes)
    [IO.File]::WriteAllBytes($bin, $bytes)
    Write-SyntheticDat
    $options = @{ Cue=$cue; Dat=$dat; Cda=$Cda; Control=$Control; Compare=$Compare; OutputDirectory=$out }
    $null = & $benchmark @options
    $images = "$out/reference.chd","$out/data-32.cdla","$out/data-128.cdla"
    $rows = @(& $measureReaders -Scan $Scan -Images $images)
    $expected = (Get-FileHash -LiteralPath $bin).Hash
    if ($rows.Count -ne 3 -or ($rows.Sha256 -ne $expected) -or ($rows.Sectors -ne 128)) {
        throw 'Scan differs from the synthetic BIN'
    }
    $before = (Get-FileHash -LiteralPath $images).Hash
    $refused = $false
    try { $null = & $benchmark @options } catch { $refused = $true }
    if (!$refused -or (Compare-Object $before (Get-FileHash -LiteralPath $images).Hash)) {
        throw 'Existing benchmark output was not protected'
    }
    $options.OutputDirectory = Join-Path $root 'profiles'
    $null = & $benchmark @options -Profiles
    $profiles = $options.OutputDirectory
    $results = Import-Csv "$profiles/creation.csv"
    if (($results.Profile -join ',') -ne 'fast,balanced,maximum' -or
        (Get-ChildItem -LiteralPath $profiles -File | Where-Object Extension -in '.cdla','.chd')) {
        throw 'Expected all three profile measurements with no retained disc images'
    }
    foreach ($log in 'compare.log','fast-check.log','maximum-check.log') {
        if (!(Select-String -LiteralPath "$profiles/$log" -SimpleMatch 'All 128 main-channel sectors matched' -Quiet)) {
            throw "Missing profile verification in $log"
        }
    }
    $options.OutputDirectory = Join-Path $root 'study'
    foreach ($mode in 'Audio','MaximumAudio') {
        $refused = $false
        try { $null = & $benchmark @options -Study $mode }
        catch { if ($_.Exception.Message -ne 'Audio study requires AUDIO tracks.') { throw }; $refused = $true }
        if (!$refused -or (Test-Path -LiteralPath $options.OutputDirectory)) {
            throw 'Invalid audio study should fail before creating output'
        }
    }
    $study = @(& $benchmark @options -Study Data -Reverse)
    # Historical manual controls use preset 1. Maximum uses preset 6.
    $manual = Join-Path $root 'manual.cdla'
    & $Control $source $manual lzma2048 --dat $dat
    if ($LASTEXITCODE) { throw 'Manual data control failed' }
    if (($study.Profile -join ',') -ne 'lzma128,lzma2048,data2048,data128' -or
        $study[3].Sha256 -ne $results[1].Sha256 -or $study[1].Sha256 -ne (Get-FileHash -LiteralPath $manual).Hash -or
        ($study.Sha256 -notmatch '^[0-9A-F]{64}$') -or
        (Get-ChildItem -LiteralPath $options.OutputDirectory -Filter '*.cdla')) {
        throw 'Reversed data study should reproduce Balanced and the manual control and remove temporary images'
    }
    $options.OutputDirectory = Join-Path $root 'reversed'
    $null = & $benchmark @options -Profiles -Reverse
    $reversed = Import-Csv (Join-Path $options.OutputDirectory 'creation.csv')
    if (($reversed.Profile -join ',') -ne 'maximum,balanced,fast' -or
        ($reversed.Sha256 -join ',') -ne ($results[2,1,0].Sha256 -join ',')) {
        throw 'Changing preset order changed archive contents'
    }
    $options.OutputDirectory = Join-Path $root 'preservation'
    $null = & $benchmark @options -Study Preservation -Reverse
    $measured = Import-Csv -LiteralPath (Join-Path $options.OutputDirectory 'creation.csv')
    if (($measured.Profile -join ',') -ne 'maximum,balanced,fast' -or
        ($measured.Sha256 -join ',') -ne ($reversed.Sha256 -join ',') -or
        (Get-ChildItem -LiteralPath $options.OutputDirectory | Where-Object Extension -notin '.log','.csv')) {
        throw 'Preservation measurements changed the presets or left disc images'
    }
    $comparison = Get-Content -LiteralPath (Join-Path $options.OutputDirectory 'compare.log') -Raw
    if ($comparison -notmatch 'codecs cdlz, cdzl, cdfl, cdzs' -or
        $comparison -notmatch 'All 128 main-channel sectors matched') {
        throw 'Missing four-codec CHD comparison'
    }
    $bytes[0] = $bytes[0] -bxor 1
    [IO.File]::WriteAllBytes($bin, $bytes)
    Write-SyntheticDat
    & $Cda archive $source "$root/other.cdla" --dat $dat
    if ($LASTEXITCODE) { throw 'Second synthetic archive failed' }
    $refused = $false
    try { $null = & $measureReaders -Scan $Scan -Images $images[0],"$root/other.cdla" }
    catch { if ($_.Exception.Message -notlike 'Main channel differs*') { throw }; $refused = $true }
    if (!$refused) { throw 'Accepted a different sector stream' }
    # Exercise the built-in encoder across both block sizes and a short tail.
    Add-Content -LiteralPath $cue -Encoding ascii -Value @(
        '  TRACK 02 AUDIO','    INDEX 01 00:01:53'
    )
    [IO.File]::WriteAllBytes($bin, ($bytes + [byte[]]::new(257 * 2352)))
    Write-SyntheticDat
    $options.OutputDirectory = Join-Path $root 'embedded'
    $null = & $benchmark @options -Profiles
    foreach ($profile in 'fast','balanced','maximum') {
        $log = Join-Path $options.OutputDirectory "$profile.log"
        $blocks = if ($profile -eq 'balanced') { 9 } else { 2 }
        if (!(Select-String -LiteralPath $log -SimpleMatch "$blocks audio-coded blocks" -Quiet)) {
            throw "Missing built-in FLAC blocks for $profile"
        }
    }
    $options.OutputDirectory = Join-Path $root 'audio'
    $audio = @(& $benchmark @options -Study Audio)
    if (($audio.Profile -join ',') -ne 'audio32,audio256' -or
        $audio[0].Sha256 -eq $audio[1].Sha256) {
        throw 'Expected two distinct FLAC layouts at the same data page size'
    }
    foreach ($row in $audio) {
        $log = Join-Path $options.OutputDirectory "$($row.Profile)-check.log"
        if (!(Select-String -LiteralPath $log -SimpleMatch 'All 385 main-channel sectors matched' -Quiet)) {
            throw "Missing mixed-mode verification in $log"
        }
    }
    # Two identical 256-sector runs must produce shared references at both sizes.
    [IO.File]::WriteAllBytes($bin, ($bytes + [byte[]]::new(513 * 2352)))
    Write-SyntheticDat
    $options.OutputDirectory = Join-Path $root 'maximum audio'
    $maximum = @(& $benchmark @options -Study MaximumAudio -Reverse)
    if (($maximum.Profile -join ',') -ne 'maximum-flac-256,maximum-flac-32' -or
        $maximum[0].Sha256 -eq $maximum[1].Sha256 -or
        (Get-ChildItem -LiteralPath $options.OutputDirectory | Where-Object Extension -notin '.log','.csv')) {
        throw 'Expected two verified Maximum audio measurements with no retained images'
    }
    foreach ($row in $maximum) {
        $log = Join-Path $options.OutputDirectory "$($row.Profile).log"
        $refs = if ($row.Profile -eq 'maximum-flac-32') { 15 } else { 1 }
        if (!(Select-String -LiteralPath $log -Pattern "^$refs shared FLAC" -Quiet)) {
            throw "Unexpected sharing for $($row.Profile)"
        }
        if ([long]$row.StandardTotalBytes -le [long]$row.Bytes -or
            [long]$row.DoubleTotalBytes -le [long]$row.StandardTotalBytes -or
            [long]$row.CreatePeakCommitBytes -le 0 -or [long]$row.ExtractPeakCommitBytes -le 0) {
            throw 'Missing parity or memory measurements'
        }
    }
    $options.OutputDirectory = Join-Path $root 'preset'
    $null = & $benchmark @options -Study Preservation
    $preset = Import-Csv -LiteralPath (Join-Path $options.OutputDirectory 'creation.csv')
    $log = Join-Path $options.OutputDirectory 'maximum.log'
    if (!(Select-String -LiteralPath $log -Pattern '^1 shared FLAC' -Quiet)) {
        throw 'Expected one shared 256-sector FLAC block in Maximum'
    }
    $options.OutputDirectory = Join-Path $root 'preset reversed'
    $null = & $benchmark @options -Study Preservation -Reverse
    $repeat = Import-Csv -LiteralPath (Join-Path $options.OutputDirectory 'creation.csv')
    foreach ($field in 'Sha256','StandardTotalBytes','DoubleTotalBytes') {
        if ($repeat[0].$field -ne $preset[2].$field) {
            throw "Maximum with repeated audio changed in $field"
        }
    }
} finally {
    if ((Resolve-Path -LiteralPath $root).Path -eq $root -and (Split-Path $root -Leaf) -match '^cda bench [a-f0-9-]{36}$') {
        Remove-Item -LiteralPath $root -Recurse -Force
    }
}
'Synthetic disc benchmark passed.'
