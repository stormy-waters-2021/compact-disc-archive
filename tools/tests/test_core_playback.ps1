# Local Windows smoke test with a synthetic 64-sector disc and a looping PS-X EXE.
param(
    [Parameter(Mandatory)] [string] $Retro,
    [string] $Cda = '.\target\release\cda.exe',
    [string] $Compare = '.\target\release\examples\compare.exe'
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$check = Join-Path $PSScriptRoot '../libretro/compare_core_logs.ps1'
$root = Join-Path ([IO.Path]::GetTempPath()) ('cda-core-' + [guid]::NewGuid().ToString('N'))
$folder = Join-Path $root 'source'
$cue = Join-Path $folder 'test.cue'
$bin = Join-Path $folder 'test.bin'
$dat = Join-Path $root 'test.dat'
$archive = Join-Path $root 'test.cdla'
$chd = Join-Path $root 'test.chd'
$direct = Join-Path $root 'direct.csv'
$packed = Join-Path $root 'packed.csv'
$reference = Join-Path $root 'chd.csv'
$invalid = Join-Path $root 'invalid.csv'
$null = New-Item -ItemType Directory -Path $folder
try {
    $data = [byte[]]::new(64 * 2352)
    for ($i = 0; $i -lt 64; ++$i) {
        $offset = $i * 2352
        for ($j = 1; $j -le 10; ++$j) { $data[$offset + $j] = 255 }
        $data[$offset + 13] = 2
        $data[$offset + 14] = [math]::Floor($i / 10) * 16 + ($i % 10)
        $data[$offset + 15] = 2
        $data[$offset + 18] = $data[$offset + 22] = 8
    }
    # Minimal ISO 9660 directory for the core's HLE loader. Sector suffixes are
    # intentionally zero so the archive must preserve the sectors verbatim.
    function Set-FixtureBytes([int] $Sector, [int] $Offset, [byte[]] $Bytes) {
        $Bytes.CopyTo($data, ($Sector * 2352 + 24 + $Offset))
    }
    function Set-FixtureRecord([int] $Offset, [byte] $Sector, [int] $Length, [string] $Name) {
        $record = [byte[]]::new(33 + $Name.Length + (1 - $Name.Length % 2))
        $record[0] = $record.Length
        $record[2] = $record[9] = $Sector
        $record[10] = $record[17] = $Length % 256
        $record[11] = $record[16] = $Length -shr 8
        $record[18] = 126
        $record[19] = $record[20] = $record[28] = $record[31] = 1
        if ($Sector -eq 20) { $record[25] = 2 }
        $record[32] = $Name.Length
        [Text.Encoding]::ASCII.GetBytes($Name).CopyTo($record, 33)
        Set-FixtureBytes 20 $Offset $record
        if (!$Offset) { Set-FixtureBytes 16 156 $record }
    }
    $ascii = [Text.Encoding]::ASCII
    Set-FixtureBytes 16 0 @(1,67,68,48,48,49,1)
    Set-FixtureBytes 16 8 ($ascii.GetBytes('PLAYSTATION'.PadRight(32) + 'CDLA SYNTHETIC TEST'.PadRight(32)))
    Set-FixtureBytes 16 80 @(64,0,0,0,0,0,0,64)
    Set-FixtureBytes 16 120 @(1,0,0,1,1,0,0,1,0,8,8,0)
    Set-FixtureBytes 17 0 @(255,67,68,48,48,49,1)
    $config = "BOOT = cdrom:\TEST.EXE;1`r`nTCB = 4`r`nEVENT = 10`r`nSTACK = 801FFFF0`r`n"
    Set-FixtureRecord 0 20 2048 ([char]0)
    Set-FixtureRecord 34 20 2048 ([char]1)
    Set-FixtureRecord 68 21 $config.Length 'SYSTEM.CNF;1'
    Set-FixtureRecord 114 22 4096 'TEST.EXE;1'
    Set-FixtureBytes 21 0 ($ascii.GetBytes($config))
    Set-FixtureBytes 22 0 ($ascii.GetBytes('PS-X EXE'))
    Set-FixtureBytes 22 16 @(0,0,1,128,0,0,0,0,0,0,1,128,0,8)
    Set-FixtureBytes 22 48 @(240,255,31,128)
    Set-FixtureBytes 23 0 @(0,64,0,8)
    [IO.File]::WriteAllBytes($bin, $data)
    Set-Content -LiteralPath $cue -Encoding ascii -Value @('FILE test.bin BINARY','  TRACK 01 MODE2/2352','    INDEX 01 00:00:00')
    $roms = foreach ($file in Get-Item -LiteralPath $bin, $cue) {
        $hash = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA1).Hash
        '<rom name="{0}" size="{1}" sha1="{2}"/>' -f $file.Name, $file.Length, $hash
    }
    Set-Content -LiteralPath $dat -Encoding ascii -Value ('<datafile><game name="synthetic">' + ($roms -join '') + '</game></datafile>')
    & $Cda archive $folder $archive --dat $dat
    if ($LASTEXITCODE) { throw 'Synthetic archive failed' }
    & $Compare $cue $archive --check-all --save-chd $chd --seeks 1
    if ($LASTEXITCODE) { throw 'Synthetic CHD failed' }
    & $Retro $cue --core-log $direct 120 --check-av
    if ($LASTEXITCODE) { throw 'CUE playback failed' }
    & $Retro $archive --core-log $packed 120 --check-av
    if ($LASTEXITCODE) { throw 'CDLA playback failed' }
    & $Retro $chd --chd --core-log $reference 120 --check-av
    if ($LASTEXITCODE) { throw 'CHD playback failed' }
    & $check $direct $packed 120
    & $check $direct $reference 120
    $hash = (Get-FileHash -LiteralPath $direct).Hash
    & $Retro $archive --core-log $direct 120
    if (!$LASTEXITCODE -or (Get-FileHash -LiteralPath $direct).Hash -ne $hash) { throw 'Log overwrite' }
    & $Retro $archive --core-log $invalid 120 --check-av --paced-hires
    if (!$LASTEXITCODE -or (Test-Path -LiteralPath $invalid)) { throw 'Accepted mixed modes' }
    'Synthetic core playback passed'
} finally {
    # Remove only the files created by this test.
    foreach ($file in $direct,$packed,$reference,$archive,$chd,$dat,$bin,$cue,$invalid) {
        if ($file -and (Test-Path -LiteralPath $file)) { Remove-Item -LiteralPath $file }
    }
    [IO.Directory]::Delete($folder)
    [IO.Directory]::Delete($root)
}
