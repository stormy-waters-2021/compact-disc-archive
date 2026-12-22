Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$check = Join-Path $PSScriptRoot '../libretro/compare_core_logs.ps1'
$a = [IO.Path]::GetTempFileName()
$b = [IO.Path]::GetTempFileName()
$log = @'
frame,core_ns,late_ns,joypad_mask,joypad_queried,audio_frames,video_buffers,width,height,audio_crc32,video_crc32
0,500000,,1,1,736,1,320,240,00112233,00000000
1,1000000,,0,1,734,0,0,0,aabbccdd,00000000
'@

function Test-CorePair([string] $First, [string] $Second, [string] $ExpectedError) {
    Set-Content -LiteralPath $a -Value $First -Encoding ascii
    Set-Content -LiteralPath $b -Value $Second -Encoding ascii
    try {
        $result = & $check $a $b 2
    } catch {
        if ($ExpectedError -and $_.Exception.Message.StartsWith($ExpectedError)) { return }
        throw
    }
    if ($ExpectedError) { throw "Expected failure for $ExpectedError" }
    $result
}

try {
    $checked = Test-CorePair $log ($log.Replace('500000','400000')) ''
    if (!$checked[1].CheckedAV) { throw 'Expected AV checks' }
    Test-CorePair $log ($log.Replace('aabbccdd','aabbccde')) 'audio_crc32 differed on 1 frames starting at 1'
    Test-CorePair $log ($log.Replace('aabbccdd','')) 'Missing checksum'
    Test-CorePair $log ($log.Replace('1,1000000','2,1000000')) 'Invalid frame'
    Test-CorePair $log ($log.Split([char]10)[0..1] -join "`n") 'Expected 2 frames'
    $plain = $log -replace ',[a-f0-9]{8},[a-f0-9]{8}', ',,'
    $paced = $plain.Replace('500000,,','500000,0,').Replace('1000000,,','1000000,1,')
    Test-CorePair $plain $paced 'Core log modes differ'
    $pair = Test-CorePair $paced $paced ''
    if ($pair[0].LateAtLeast1Ms -ne 0 -or $pair[0].WorstLateMs -ne 0.000001) {
        throw 'Incorrect sub-millisecond deadline summary'
    }
    $misses = $plain.Replace('500000,,','500000,1000000,').Replace('1000000,,','1000000,2500000,')
    $late = Test-CorePair $paced $misses ''
    if ($late[1].LateAtLeast1Ms -ne 2 -or $late[1].WorstLateMs -ne 2.5) {
        throw 'Incorrect deadline summary'
    }
    if ($pair[0].LateFrames -ne 1 -or $pair[0].P99Ms -ne 1 -or $pair[0].TotalMs -ne 1.5) {
        throw 'Incorrect timing summary'
    }
    'Core log tests passed'
} finally {
    Remove-Item -LiteralPath $a, $b
}
