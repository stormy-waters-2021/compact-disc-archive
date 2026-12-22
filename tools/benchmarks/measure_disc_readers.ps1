# Windows. Run each verified image in a separate process and compare the
# entire stored main channel. Do not include the source or other readers.
param(
    [Parameter(Mandatory)] [string[]] $Images,
    [string] $Scan = '.\target\release\examples\scan.exe'
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if ($Images.Count -lt 2) { throw 'Supply at least two images of the same disc.' }
$exe = (Get-Item -LiteralPath $Scan).FullName
$reference = $null
$results = foreach ($path in $Images) {
    $image = Get-Item -LiteralPath $path
    $process = [Diagnostics.Process]::new()
    try {
        $process.StartInfo.FileName = $exe
        $process.StartInfo.Arguments = '"' + $image.FullName + '"'
        $process.StartInfo.UseShellExecute = $false
        $process.StartInfo.CreateNoWindow = $true
        $process.StartInfo.RedirectStandardOutput = $true
        $null = $process.Start()
        $output = $process.StandardOutput.ReadToEndAsync()
        $peak = 0L
        do {
            $process.Refresh()
            try {
                $peak = [Math]::Max($peak, $process.PeakWorkingSet64)
            } catch {
                # The process can exit between refreshing and reading the counter.
                if (!$process.HasExited) { throw }
            }
        } while (!$process.WaitForExit(10))
        $line = $output.GetAwaiter().GetResult().Trim()
        if ($process.ExitCode -or $line -cnotmatch '^([1-9]\d*) ([a-f0-9]{64}) (\d+)$') {
            throw "Incomplete scan of $path"
        }
        $identity = "$($Matches[1]) $($Matches[2])"
        if ($reference -and $reference -cne $identity) { throw "Main channel differs in $path" }
        $reference = $identity
        [pscustomobject]@{
            Image = $image.Name
            Bytes = $image.Length
            Sectors = [long]$Matches[1]
            Sha256 = $Matches[2]
            ScanMs = [long]$Matches[3] / 1e6
            PeakBytes = if ($peak) { $peak }
        }
    } finally {
        $process.Dispose()
    }
}
$results
