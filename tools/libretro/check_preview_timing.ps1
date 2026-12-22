# Cross-check a completed --audio-log / --refill-log pair without running the core.
param(
    [Parameter(Mandatory)] [string] $Frames,
    [Parameter(Mandatory)] [string] $Checks,
    [switch] $Summary
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$previousSnapshot = 0L
$previousCheck = 0L
$previousRefill = 0L
$frame = 0
$check = 0

$rows = @(Import-Csv -LiteralPath $Frames)
if (!$rows.Count) { throw 'Missing preview frames' }
$hasBatch = $null -ne $rows[0].PSObject.Properties['batch_poll']
$previousChecks = 0L
$produced = 0L
$queued = 0L
$dropped = 0L
$batchChecks = @{}
$firstRefill = $null
$beforeRefill = 0L
$firstSecond = 0L
$polls = 0
$ready = 0
$streamStart = $null
for ($i = 0; $i -lt $rows.Count; $i++) {
    $f = $rows[$i]
    if ($f.stream_start_ns -and $null -eq $streamStart) {
        $streamStart = [long]$f.stream_start_ns
        if ($streamStart -lt [long]$f.finish_ns -or $streamStart -gt [long]$f.snapshot_ns) {
            throw "Invalid stream start at frame $i"
        }
    }
    if (($null -ne $streamStart -and $f.stream_start_ns -ne [string]$streamStart) -or
        $f.endpoint_frames -ne $rows[0].endpoint_frames -or $f.sample_rate -ne $rows[0].sample_rate -or
        $f.prebuffer_ms -ne $rows[0].prebuffer_ms) {
        throw "Stream settings changed at frame $i"
    }
    $pump = [long]$f.pump_end_ns - [long]$f.pump_start_ns
    $core = [long]$f.finish_ns - [long]$f.start_ns
    if ([long]$f.start_ns -lt 1000000000) { $firstSecond = [long]$f.dropped }
    if ($hasBatch) {
        $batch = [long]$f.overflow_batch
        $free = [long]$f.free_before_batch
        $submitted = [long]$f.batch_submitted
        $endpoint = [long]$f.endpoint_frames
        $capacity = $endpoint + [math]::Floor([long]$f.sample_rate * 80 / 1000)
        $incoming = [long]$f.produced - $produced
        $spaceAtStart = $capacity - $queued
        $atRisk = $incoming -gt $spaceAtStart
        # Earlier callbacks in this frame fit without a refill.
        $beforeBatch = $spaceAtStart - $free
        if ($atRisk) {
            if ($free -lt 0 -or $beforeBatch -lt 0 -or $batch -le $free -or
                $beforeBatch + $batch -gt $incoming) {
                throw "Inconsistent overflow size or free space at frame $i"
            }
        } elseif ($batch -or $free) {
            throw "Unexpected overflow at frame $i"
        }

        $eligible = $atRisk -and $i -gt 0 -and $rows[$i - 1].stream_start_ns -and
                    $capacity - $free -ge $endpoint
        $polled = $f.batch_poll -in 'miss','ready'
        if ($f.batch_poll -notin 'off','skipped','miss','ready' -or
            ($f.batch_poll -eq 'off') -ne ($rows[0].batch_poll -eq 'off') -or
            ($f.batch_poll -ne 'off' -and $polled -ne $eligible)) {
            throw "Unexpected batch poll at frame $i"
        }
        if ($polled) {
            $polls++
            if (!$f.batch_start_ns -or !$f.batch_end_ns -or
                [long]$f.batch_start_ns -lt [long]$f.start_ns -or
                [long]$f.batch_end_ns -lt [long]$f.batch_start_ns -or
                [long]$f.batch_end_ns -gt [long]$f.finish_ns) {
                throw "Inconsistent batch timing at frame $i"
            }
        } elseif ($f.batch_start_ns -or $f.batch_end_ns) {
            throw "Unexpected batch timing at frame $i"
        }
        if (!$f.batch_submitted -or $submitted -lt 0 -or $submitted -gt $endpoint -or
            ($f.batch_poll -ne 'ready' -and $submitted)) {
            throw "Inconsistent batch submission at frame $i"
        }
        if ($f.batch_poll -eq 'ready') {
            $ready++
            if ([long]$f.render_checks -le $previousChecks) { throw "Missing batch refill at frame $i" }
            $batchChecks[$previousChecks + 1] = $capacity - $free
        }
        # Only the in-core refill can free slots before the last callback.
        $loss = [math]::Max(0.0, $incoming - $spaceAtStart - $submitted)
        if ([long]$f.queued -gt $capacity -or [long]$f.dropped - $dropped -ne $loss) {
            throw "Inconsistent queue or loss at frame $i"
        }
    }
    if ([long]$f.produced -lt $produced -or [long]$f.dropped -lt $dropped -or
        [long]$f.queued -lt 0 -or
        [long]$f.produced -ne [long]$f.submitted + [long]$f.dropped + [long]$f.queued) {
        throw "Inconsistent audio counts at frame $i"
    }
    $produced = [long]$f.produced
    $queued = [long]$f.queued
    $dropped = [long]$f.dropped
    # Earlier frame logs did not include synchronous BIN read counters.
    if ($f.PSObject.Properties['bin_reads']) {
        $reads = [long]$f.bin_reads
        $bytes = [long]$f.bin_bytes
        $elapsed = [long]$f.bin_read_ns
        if ($reads -lt 0 -or $bytes -lt $reads -or $elapsed -lt 0 -or $elapsed -gt $core -or
            ($reads -eq 0 -and ($bytes -or $elapsed))) {
            throw "Inconsistent BIN reads at frame $i"
        }
    }
    if ([long]$f.frame -ne $i -or [long]$f.pump_start_ns -lt $previousSnapshot -or
        [long]$f.pump_end_ns -gt [long]$f.start_ns -or $core -lt 0 -or
        [long]$f.finish_ns -gt [long]$f.snapshot_ns -or
        [long]$f.paints -gt [long]$f.messages -or [long]$f.paint_ns -gt $pump -or
        [long]$f.paint_ns -lt 0 -or (![long]$f.paints -and [long]$f.paint_ns)) {
        throw "Inconsistent window timing at frame $i"
    }
    $previousSnapshot = [long]$f.snapshot_ns
    if ([long]$f.render_checks -lt $previousChecks) {
        throw "Decreasing check count at frame $i"
    }
    $previousChecks = [long]$f.render_checks
}

function Assert-FrameTotals($snapshot) {
    $initial = if ($snapshot.stream_start_ns) { [long]$snapshot.endpoint_frames } else { 0L }
    if ($initial + $refilled -ne [long]$snapshot.submitted -or $silence -ne [long]$snapshot.silence -or
        $empty -ne [long]$snapshot.empty_checks -or $maxGap -ne [long]$snapshot.max_render_gap_ns) {
        throw "Refill totals disagree at frame $($snapshot.frame)"
    }
}

# Stream the larger file. Each check belongs to the first snapshot that
# includes it, even if the interval began several frames earlier.
$remainingCore = 0L
$refilled = 0L
$silence = 0L
$empty = 0L
$maxGap = 0L
Import-Csv -LiteralPath $Checks | ForEach-Object {
    $row = $_
    $check++
    $pump = 0L
    $core = $remainingCore
    $remainingCore = 0L
    while ($frame -lt $rows.Count -and [long]$rows[$frame].render_checks -lt $check) {
        Assert-FrameTotals $rows[$frame]
        $maxGap = 0L
        $started = $rows[$frame].stream_start_ns
        $frame++
        if ($started -and $frame -lt $rows.Count) {
            $f = $rows[$frame]
            $pump += [long]$f.pump_end_ns - [long]$f.pump_start_ns
            $core += [long]$f.finish_ns - [long]$f.start_ns
            # Exclude the poll itself. On a hit only the part before
            # the poll belongs to this gap, even for the final frame.
            if ($hasBatch -and $f.batch_start_ns) {
                $core -= [long]$f.batch_end_ns - [long]$f.batch_start_ns
                if ($f.batch_poll -eq 'ready') {
                    $remainingCore = [long]$f.finish_ns - [long]$f.batch_end_ns
                    $core -= $remainingCore
                }
            }
        }
    }
    if ($frame -eq $rows.Count -or [long]$row.frame -ne $frame -or [long]$row.check -ne $check) {
        throw "Wrong frame or check number at check $check"
    }
    $current = $rows[$frame]
    if (!$current.stream_start_ns) { throw "Check $check precedes stream start" }
    # Ordinary checks follow the last callback and the initial endpoint fill.
    # A batch check happens inside a callback and has its own queue snapshot.
    $expectedQueue = [long]$current.produced - [long]$current.dropped - [long]$current.endpoint_frames - $refilled
    if ($row.trigger -ne 'batch' -and [long]$row.queued_before -ne $expectedQueue) {
        throw "Inconsistent queue before check $check"
    }
    $space = [long]$current.endpoint_frames - [long]$row.padding
    if ($space -lt 0 -or [long]$row.padding -lt 0 -or [long]$row.queued_before -lt 0 -or
        [long]$row.submitted -ne [math]::Min($space, [long]$row.queued_before) -or
        [long]$row.silence -ne $space - [long]$row.submitted) {
        throw "Inconsistent audio counts at check $check"
    }
    $refilled += [long]$row.submitted
    $maxGap = [math]::Max($maxGap, [long]$row.gap_ns)
    $silence += [long]$row.silence
    if (![long]$row.padding) { $empty++ }
    if ($null -eq $firstRefill -and $refilled) {
        $firstRefill = $frame
        # A batch poll precedes the first possible drop in this core call.
        # An ordinary refill happens after all its audio callbacks.
        $beforeRefill = if ($row.trigger -eq 'batch') {
            [long]$rows[$frame - 1].dropped
        } else {
            [long]$current.dropped
        }
    }
    if ($check -eq 1) {
        $previousCheck = [long]$current.stream_start_ns
    }
    $other = [long]$row.gap_ns - $previousRefill - [long]$row.wait_ns - [long]$row.padding_ns
    if (!$row.core_ns -or [long]$row.waits -lt 1 -or [long]$row.last_wait_ns -lt 0 -or
        [long]$row.last_wait_ns -gt [long]$row.wait_ns -or [long]$row.padding_ns -lt 0 -or
        [long]$row.refill_ns -lt 0 -or [long]$row.other_ns -ne $other -or $pump + $core -gt $other -or
        [long]$row.pump_ns -ne $pump -or [long]$row.core_ns -ne $core) {
        throw "Inconsistent message or core time at check $check"
    }
    $begin = [long]$current.finish_ns
    $end = [long]$current.snapshot_ns
    if ($batchChecks.ContainsKey([long]$check)) {
        $begin = [long]$current.batch_start_ns
        $end = [long]$current.batch_end_ns
        if ($row.trigger -ne 'batch' -or [long]$row.queued_before -ne $batchChecks[[long]$check] -or
            [long]$row.submitted -ne [long]$current.batch_submitted -or [long]$row.silence -or
            [long]$row.padding + [long]$row.submitted -ne [long]$current.endpoint_frames) {
            throw "Inconsistent batch refill at check $check"
        }
    } elseif ($row.trigger -notin 'event','poll') {
        throw "Unexpected trigger at check $check"
    }
    if ([long]$row.check_ns -lt $begin -or [long]$row.check_ns + [long]$row.refill_ns -gt $end -or
        [long]$row.check_ns - $previousCheck -ne [long]$row.gap_ns -or
        [long]$row.previous_refill_ns -ne $previousRefill) {
        throw "Inconsistent interval at check $check"
    }
    $previousCheck = [long]$row.check_ns
    $previousRefill = [long]$row.refill_ns
}
if ($check -ne [long]$rows[-1].render_checks) { throw 'Missing refill checks' }
while ($frame -lt $rows.Count) {
    Assert-FrameTotals $rows[$frame]
    $maxGap = 0L
    $frame++
}
$last = $rows[-1]
if ($Summary) {
    if ($null -eq $firstRefill) { $beforeRefill = [long]$last.dropped }
    [pscustomobject]@{
        Frames = $rows.Count
        PrebufferMs = [int]$last.prebuffer_ms
        FirstRefillFrame = $firstRefill
        DropsBeforeFirstRefill = $beforeRefill
        DropsFirstSecond = $firstSecond
        DropsLater = [long]$last.dropped - $firstSecond
        DropsTotal = [long]$last.dropped
        BatchPolls = $polls
        BatchReady = $ready
        EmptyChecks = $empty
        Silence = $silence
    }
    return
}
"Timing matched across $($rows.Count) frames and $check refill checks"
