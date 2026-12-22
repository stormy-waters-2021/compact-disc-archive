# Compare two --core-log runs of the same length, mode and input script.
param(
    [Parameter(Mandatory)] [string] $Reference,
    [Parameter(Mandatory)] [string] $Candidate,
    [Parameter(Mandatory)] [ValidateRange(1,36000)] [int] $Frames
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Read-CoreLog([string] $Path) {
    $rows = @(Import-Csv -LiteralPath $Path)
    if ($rows.Count -ne $Frames) { throw "Expected $Frames frames in $Path" }
    $checked = $rows[0].audio_crc32 -ne ''
    $paced = $rows[0].late_ns -ne ''
    if ($checked -and $paced) { throw "Mixed modes in $Path" }
    $durations = [long[]]::new($Frames)
    $late = 0
    $lateMs = 0
    $worstLate = 0L
    for ($i = 0; $i -lt $Frames; ++$i) {
        $row = $rows[$i]
        if ($row.frame -cne [string]$i -or $row.core_ns -notmatch '^[0-9]+$' -or
            $row.joypad_mask -notmatch '^[0-9]+$' -or $row.joypad_queried -notmatch '^[01]$' -or
            $row.audio_frames -notmatch '^[0-9]+$' -or $row.video_buffers -notmatch '^[0-9]+$' -or
            $row.width -notmatch '^[0-9]+$' -or $row.height -notmatch '^[0-9]+$') {
            throw "Invalid frame $i in $Path"
        }
        if ($checked) {
            if ($row.audio_crc32 -notmatch '^[0-9a-f]{8}$' -or $row.video_crc32 -notmatch '^[0-9a-f]{8}$') {
                throw "Missing checksum at frame $i in $Path"
            }
        } elseif ($row.audio_crc32 -ne '' -or $row.video_crc32 -ne '') {
            throw "Unexpected checksum at frame $i in $Path"
        }
        if ($paced) {
            if ($row.late_ns -notmatch '^[0-9]+$') { throw "Invalid deadline at frame $i in $Path" }
            $miss = [long]$row.late_ns
            if ($miss -gt 0) { ++$late }
            if ($miss -ge 1000000) { ++$lateMs }
            if ($miss -gt $worstLate) { $worstLate = $miss }
        } elseif ($row.late_ns -ne '') { throw "Unexpected deadline at frame $i in $Path" }
        $durations[$i] = [long]$row.core_ns
    }
    [array]::Sort($durations)
    $summary = [ordered]@{ Log = $Path; Frames = $Frames; CheckedAV = $checked; Paced = $paced }
    if (!$checked) {
        $summary.TotalMs = [math]::Round(($durations | Measure-Object -Sum).Sum / 1e6, 3)
        $summary.P99Ms = $durations[[math]::Ceiling($Frames * 0.99) - 1] / 1e6
        $summary.MaxMs = $durations[-1] / 1e6
        if ($paced) {
            $summary.LateFrames = $late
            $summary.LateAtLeast1Ms = $lateMs
            $summary.WorstLateMs = $worstLate / 1e6
        }
    }
    [pscustomobject]@{ Rows = $rows; Summary = [pscustomobject]$summary }
}

$a = Read-CoreLog $Reference
$b = Read-CoreLog $Candidate
if ($a.Summary.CheckedAV -ne $b.Summary.CheckedAV -or $a.Summary.Paced -ne $b.Summary.Paced) {
    throw 'Core log modes differ'
}
$differences = @()
foreach ($field in 'joypad_mask','joypad_queried','audio_frames','video_buffers','width','height','audio_crc32','video_crc32') {
    $count = 0
    for ($i = 0; $i -lt $Frames; ++$i) {
        if ($a.Rows[$i].$field -cne $b.Rows[$i].$field) {
            if (!$count) { $first = $i }
            ++$count
        }
    }
    if ($count) { $differences += "$field differed on $count frames starting at $first" }
}
if ($differences) { throw ($differences -join ', ') }
$a.Summary
$b.Summary
