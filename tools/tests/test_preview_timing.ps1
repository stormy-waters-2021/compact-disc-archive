# Synthetic host logs. No window, core or audio endpoint needed.
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$checker = Join-Path $PSScriptRoot '../libretro/check_preview_timing.ps1'

# At 8 kHz the queue holds 100 endpoint frames plus 640 extra frames.
# Frame 0 starts playback. Frame 1 fills the queue with 100 frames.
# A poll frees 100 slots before a 110-frame batch. The host drops 10
# frames and refills again after the core returns.
$frames = @'
frame,start_ns,finish_ns,produced,submitted,silence,dropped,queued,render_checks,empty_checks,max_render_gap_ns,sample_rate,prebuffer_ms,endpoint_frames,stream_start_ns,snapshot_ns,pump_start_ns,pump_end_ns,messages,paints,paint_ns,bin_reads,bin_bytes,bin_read_ns,overflow_batch,free_before_batch,batch_poll,batch_start_ns,batch_end_ns,batch_submitted
0,10,30,740,100,0,0,640,0,0,0,8000,80,100,40,50,0,5,0,0,0,0,0,0,0,0,skipped,,,0
1,70,160,950,250,0,10,690,2,1,80,8000,80,100,40,200,50,60,1,1,5,1,2352,8,110,0,ready,100,140,100
2,210,220,950,250,0,10,690,2,1,0,8000,80,100,40,230,200,205,0,0,0,0,0,0,0,0,skipped,,,0
'@
$checks = @'
frame,check,trigger,check_ns,gap_ns,previous_refill_ns,waits,wait_ns,last_wait_ns,padding_ns,other_ns,refill_ns,padding,queued_before,submitted,silence,pump_ns,core_ns
1,1,batch,120,80,0,1,5,5,3,72,10,0,740,100,0,10,30
1,2,event,180,60,10,1,6,6,4,40,5,50,740,50,0,0,20
'@

function Test-LogPair([string] $FrameData, [string] $CheckData, [string] $ExpectedError) {
    Set-Content -LiteralPath $framePath -Value $FrameData -Encoding ascii
    Set-Content -LiteralPath $checkPath -Value $CheckData -Encoding ascii
    try {
        $result = & $checker -Frames $framePath -Checks $checkPath -Summary
    } catch {
        if ($ExpectedError -and $_.Exception.Message.StartsWith($ExpectedError)) { return }
        throw
    }
    if ($ExpectedError) { throw "Expected failure: $ExpectedError" }
    $result
}

$framePath = [IO.Path]::GetTempFileName()
$checkPath = [IO.Path]::GetTempFileName()
try {
    $result = Test-LogPair $frames $checks
    if ($result.Frames -ne 3 -or $result.BatchReady -ne 1 -or $result.EmptyChecks -ne 1 -or
        $result.FirstRefillFrame -ne 1 -or $result.DropsBeforeFirstRefill -ne 0 -or
        $result.DropsFirstSecond -ne 10 -or $result.DropsLater -ne 0) {
        throw 'Incorrect batch refill summary'
    }
    $result = Test-LogPair (($frames -split '\n')[0..1] -join "`n") (($checks -split '\n')[0])
    if ($null -ne $result.FirstRefillFrame -or $result.DropsTotal) { throw 'Unexpected startup refill' }

    Test-LogPair $frames ($checks.Replace('50,740,50', '50,741,50')) 'Inconsistent queue before check 2'
    Test-LogPair $frames ($checks.Replace('0,740,100', '0,739,100')) 'Inconsistent batch refill'
    Test-LogPair $frames ($checks.Replace('6,6,4', '6,7,4')) 'Inconsistent message or core time'
    Test-LogPair $frames ($checks.Replace('40,5,50', '40,21,50')) 'Inconsistent interval'
    Test-LogPair $frames (($checks -split '\n')[0..1] -join "`n") 'Missing refill checks'
    Test-LogPair ($frames.Replace('2,1,80,', '2,1,79,')) $checks 'Refill totals disagree at frame 1'
    Test-LogPair ($frames.Replace('2,1,0,8000', '2,0,0,8000')) $checks 'Refill totals disagree at frame 2'
    Test-LogPair ($frames.Replace('40,200,', '41,200,')) $checks 'Stream settings changed'
    Test-LogPair ($frames.Replace('110,0,ready', '110,101,ready')) $checks 'Inconsistent overflow'
    Test-LogPair ($frames.TrimEnd('0')) $checks 'Inconsistent batch submission'
    'Preview timing log tests passed'
} finally {
    Remove-Item -LiteralPath $framePath, $checkPath
}
