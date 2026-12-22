# Windows x64 helpers for the MaximumAudio and Preservation studies.
# Peak job commit includes the embedded FLAC encoder and differs from working set.
if (![Environment]::Is64BitProcess) { throw 'Use 64-bit PowerShell.' }
if (!('CdaBenchmarkJob' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

public static class CdaBenchmarkJob {
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern SafeFileHandle CreateJobObject(IntPtr security, string name);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool AssignProcessToJobObject(SafeFileHandle job, IntPtr process);
    [DllImport("kernel32.dll", SetLastError=true)]
    static extern bool QueryInformationJobObject(SafeFileHandle job, int kind,
        [Out] long[] data, int bytes, IntPtr returned);

    public static SafeFileHandle Create() {
        var job = CreateJobObject(IntPtr.Zero, null);
        if (job.IsInvalid) throw new Win32Exception();
        return job;
    }
    public static void Attach(SafeFileHandle job, IntPtr process) {
        if (!AssignProcessToJobObject(job, process)) throw new Win32Exception();
    }
    static long[] Query(SafeFileHandle job, int kind, int words) {
        var data = new long[words];
        if (!QueryInformationJobObject(job, kind, data, words * 8, IntPtr.Zero))
            throw new Win32Exception();
        return data;
    }
    public static double CpuSeconds(SafeFileHandle job) {
        // JOBOBJECT_BASIC_ACCOUNTING_INFORMATION starts with user and kernel ticks.
        var accounting = Query(job, 1, 6);
        return (accounting[0] + accounting[1]) / 1e7;
    }
    public static long PeakBytes(SafeFileHandle job) {
        // PeakJobMemoryUsed ends the 144-byte x64 extended limit structure.
        return Query(job, 9, 18)[17];
    }
}
'@
}

function Measure-ArchiveCommand([string] $Cda, [string[]] $Arguments, [string] $Log) {
    $process = [Diagnostics.Process]::new()
    $job = [CdaBenchmarkJob]::Create()
    try {
        $process.StartInfo.FileName = (Get-Item -LiteralPath $Cda).FullName
        $process.StartInfo.Arguments = '"' + ($Arguments -join '" "') + '"'
        $process.StartInfo.UseShellExecute = $false
        $process.StartInfo.CreateNoWindow = $true
        $process.StartInfo.RedirectStandardOutput = $true
        $watch = [Diagnostics.Stopwatch]::StartNew()
        $null = $process.Start()
        $stdout = $process.StandardOutput.ReadToEndAsync()
        try {
            [CdaBenchmarkJob]::Attach($job, $process.Handle)
        } finally {
            $process.WaitForExit()
        }
        $watch.Stop()
        $stdout.GetAwaiter().GetResult() | Set-Content -LiteralPath $Log
        if ($process.ExitCode) { throw "Failed $($Arguments[0]) for $Log" }
        [pscustomobject]@{
            Ms = $watch.ElapsedMilliseconds
            Cpu = [CdaBenchmarkJob]::CpuSeconds($job)
            Peak = [CdaBenchmarkJob]::PeakBytes($job)
        }
    } finally {
        $process.Dispose()
        $job.Dispose()
    }
}

function Measure-Preservation([string] $Label, [string] $Control, [string[]] $Options,
    [IO.FileInfo] $Sheet, [string] $Dat, [string] $Out, [string] $Cda, [string] $Compare) {
    $folder = $Sheet.DirectoryName
    $archive = Join-Path $Out "$label.cdla"
    $restored = Join-Path $Out "$label-restored"
    $flags = @($folder,$archive,'--dat',$Dat) + $Options
    if ($Control) {
        $created = Measure-ArchiveCommand $Control $flags "$Out/$label.log"
    } else {
        $created = Measure-ArchiveCommand $Cda (@('archive') + $flags) "$Out/$label.log"
    }
    $extracted = Measure-ArchiveCommand $Cda @('extract',$archive,$restored,'--dat',$Dat) "$Out/$label-extract.log"

    $files = @(Get-ChildItem -LiteralPath $restored -Force)
    $originals = @(Get-ChildItem -LiteralPath $folder -Force)
    if ($files.Count -ne $originals.Count) { throw 'Restored file count differs.' }
    foreach ($file in $files) {
        $original = [IO.Path]::Combine($folder, $file.Name)
        if ($file.Name -cnotin $originals.Name -or $file.Length -ne (Get-Item -LiteralPath $original).Length -or
            (Get-FileHash -LiteralPath $file.FullName).Hash -ne (Get-FileHash -LiteralPath $original).Hash) {
            throw "Restoration mismatch for $($file.Name)"
        }
    }
    Test-DiscSectors $label $archive

    $bytes = (Get-Item -LiteralPath $archive).Length
    $totals = foreach ($level in 'standard','double') {
        $sidecar = Join-Path $Out "$label-$level.cdlap"
        $flags = @()
        if ($level -eq 'double') { $flags = @('--double-parity') }
        & $Cda protect $archive $sidecar --dat $Dat @flags > "$Out/$label-$level.log"
        if ($LASTEXITCODE) { throw "Failed to create $level parity" }
        & $Cda check-protection $archive $sidecar --dat $Dat >> "$Out/$label-$level.log"
        if ($LASTEXITCODE) { throw "Failed to verify $level parity" }
        $bytes + (Get-Item -LiteralPath $sidecar).Length
        Remove-Item -LiteralPath $sidecar
    }
    [pscustomobject]@{
        Profile = $label
        Bytes = $bytes
        StandardTotalBytes = $totals[0]
        DoubleTotalBytes = $totals[1]
        CreateMs = $created.Ms
        CreateCpuSeconds = $created.Cpu
        CreatePeakCommitBytes = $created.Peak
        ExtractMs = $extracted.Ms
        ExtractCpuSeconds = $extracted.Cpu
        ExtractPeakCommitBytes = $extracted.Peak
        Sha256 = (Get-FileHash -LiteralPath $archive).Hash
    } | Export-Csv -LiteralPath "$Out/creation.csv" -Append -NoTypeInformation -Encoding UTF8

    # Remove only files from this successful run. Leave failures for inspection.
    foreach ($file in $files) { Remove-Item -LiteralPath $file.FullName }
    [IO.Directory]::Delete($restored)
    Remove-Item -LiteralPath $archive
}
