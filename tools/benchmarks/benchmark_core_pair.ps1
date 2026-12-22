# Run independent processes with identical inputs. Keep all logs for inspection.
param(
    [Parameter(Mandatory)] [string] $Retro,
    [Parameter(Mandatory)] [ValidatePattern('\.cue$')] [string] $Cue,
    [Parameter(Mandatory)] [ValidatePattern('\.cdl[ax]$')] [string] $Archive,
    [Parameter(Mandatory)] [string] $OutputDirectory,
    [ValidateRange(1,36000)] [int] $Frames = 5520,
    [string] $ControllerScript,
    [switch] $Paced
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$check = Join-Path $PSScriptRoot '../libretro/compare_core_logs.ps1'
$directory = New-Item -ItemType Directory -Path $OutputDirectory
$inputs = @{ bin = $Cue; cdla = $Archive }
$controls = @()
if ($ControllerScript) { $controls = @('--input', $ControllerScript) }

foreach ($pass in 'check','first','second') {
    $options = @()
    if ($pass -eq 'check') { $options = @('--check-av') }
    elseif ($Paced) { $options = @('--paced-hires') }
    $order = 'bin','cdla'
    if ($pass -eq 'second') { $order = 'cdla','bin' }
    $logs = @{}
    foreach ($reader in $order) {
        $path = Join-Path $directory.FullName "$pass-$reader.csv"
        $logs[$reader] = $path
        & $Retro $inputs[$reader] --core-log $path $Frames @controls @options |
            Out-Host
        if ($LASTEXITCODE) { throw "Playback failed on $pass ($reader)" }
    }
    $pair = & $check $logs.bin $logs.cdla $Frames
    if ($pass -eq 'check') {
        if (!$pair[0].CheckedAV) { throw 'Missing audio/video checks' }
    } else {
        if ($pair[0].CheckedAV -or $pair[0].Paced -ne $Paced.IsPresent) {
            throw 'Unexpected timing mode'
        }
        $pair
    }
}
