param([switch]$Test, [switch]$Release, [switch]$Run, [switch]$Package)

$ErrorActionPreference = 'Stop'
$originalHome = $env:DOTNET_CLI_HOME
$originalPackages = $env:NUGET_PACKAGES
$originalTelemetry = $env:DOTNET_CLI_TELEMETRY_OPTOUT
$originalBundleCache = $env:DOTNET_BUNDLE_EXTRACT_BASE_DIR
$originalRustFlags = $env:CARGO_ENCODED_RUSTFLAGS
Push-Location "$PSScriptRoot\.."
try {
    if ($Package) {
        $Release = $true
        $Test = $true
        # Panic locations in Rust dependencies can include the builder's home directory.
        # Encoded flags keep paths with spaces intact. More specific mappings go last.
        $flags = @()
        if ($originalRustFlags) {
            $flags += $originalRustFlags -split [char]31
        } elseif ($env:RUSTFLAGS) {
            $flags += $env:RUSTFLAGS.Trim() -split '\s+'
        }
        $buildPaths = @($env:USERPROFILE, $env:CARGO_HOME, $PWD.Path) | Where-Object { $_ }
        foreach ($path in $buildPaths) {
            $flags += "--remap-path-prefix=$path=build"
        }
        $env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]31
    }
    $configuration = if ($Release) { 'Release' } else { 'Debug' }
    # Match the DLL path in the desktop project even with CARGO_TARGET_DIR set.
    $cargoArgs = @('build', '--locked', '--package', 'cda-desktop', '--target-dir', 'target')
    if ($Release) { $cargoArgs += '--release' }
    cargo @cargoArgs
    if ($LASTEXITCODE) { throw 'Rust build failed' }
    if ($Package) {
        $bridge = [IO.File]::ReadAllBytes("$PWD\target\release\cda_desktop.dll")
        $strings = [Text.Encoding]::UTF8.GetString($bridge).Replace('/', '\')
        foreach ($path in $buildPaths) {
            if ($strings.IndexOf($path, [StringComparison]::OrdinalIgnoreCase) -ge 0) {
                throw 'The desktop bridge contains a local build path.'
            }
        }
    }

    $dotnet = 'dotnet'
    if (Test-Path 'target\dotnet\dotnet.exe') {
        $dotnet = "$PWD\target\dotnet\dotnet.exe"
        $env:DOTNET_CLI_HOME = "$PWD\target\cli"
        $env:NUGET_PACKAGES = "$PWD\target\nuget"
        $env:DOTNET_CLI_TELEMETRY_OPTOUT = '1'
    }
    $portableArgs = @()
    if ($Package) {
        # Isolate WinUI's single-file manifest from regular builds. Full extraction
        # keeps file-based APIs available without a separate ILLink analyzer package.
        $portableArgs = @('-p:PublishSingleFile=true', '-p:EnableMsixTooling=true',
            '-p:SelfContained=true', '-p:Configuration=Release', '-p:IncludeAllContentForSelfExtract=true',
            '-p:EnableSingleFileAnalyzer=false', '-p:IntermediateOutputPath=obj\portable\', '-p:OutputPath=bin\portable\')
    }
    & $dotnet restore desktop --locked-mode @portableArgs
    if ($LASTEXITCODE) { throw 'WinUI dependency restore failed' }

    if ($Package) {
        # Publish into an empty directory so older builds cannot leak into the ZIP.
        $work = Join-Path $PWD "target\windows-dev\$([guid]::NewGuid())"
        $version = ([xml](Get-Content "$PSScriptRoot\CompactDiscArchive.csproj" -Raw)).Project.PropertyGroup.Version
        if ($version -notmatch '^\d+\.\d+\.\d+$') { throw 'Expected a three-part desktop version' }
        $zip = Join-Path $work "Compact-Disc-Archive-$version-win-x64.zip"
        & "$PSScriptRoot\package.ps1" -Work $work -Zip $zip -Dotnet $dotnet -PublishArgs $portableArgs
        $app = Join-Path $work 'extracted\Compact Disc Archive.exe'
        $env:DOTNET_BUNDLE_EXTRACT_BASE_DIR = Join-Path $work 'test-cache'
    } else {
        & $dotnet build desktop -c $configuration --no-restore -warnaserror
        if ($LASTEXITCODE) { throw 'WinUI build failed' }
        $app = "$PWD\desktop\bin\$configuration\net10.0-windows10.0.26100.0\win-x64\Compact Disc Archive.exe"
    }
    if ($Test) {
        # Run as a user would after extracting the ZIP, away from repository fixtures.
        Push-Location -LiteralPath (Split-Path -Parent $app)
        try {
            & $app --smoke-test | Out-Host
            if ($LASTEXITCODE) { throw "Desktop tests failed ($LASTEXITCODE)" }
        } finally {
            Pop-Location
        }
    }
    if ($Package) {
        $env:DOTNET_BUNDLE_EXTRACT_BASE_DIR = $originalBundleCache
        $bridges = @(Get-ChildItem "$work\test-cache" -Recurse -File -Include 'cda_desktop.dll','cdla_desktop.dll','cdla.dll')
        if ($bridges.Count -ne 1 -or $bridges[0].Name -cne 'cda_desktop.dll') {
            throw 'Expected only the CDA desktop bridge in the app runtime.'
        }
        $runtime = $bridges[0]
        if (!(Test-Path -LiteralPath "$($runtime.DirectoryName)\vcruntime140.dll")) {
            throw 'Missing bundled Rust engine or Visual C++ runtime'
        }
        if ((Get-FileHash -LiteralPath $runtime.FullName).Hash -ne (Get-FileHash -LiteralPath 'target\release\cda_desktop.dll').Hash) {
            throw 'Bundled desktop bridge differs from the Cargo release build'
        }
        if (Get-ChildItem "$work\test-cache" -Recurse -File -Include '*.ps1','packages.lock.json','README.txt','Cargo.toml','*.rs') {
            throw 'Unexpected project files in the bundled runtime'
        }
        Write-Output "Tested package: $zip"
        if ($env:GITHUB_OUTPUT) { "package=$zip" | Out-File -FilePath $env:GITHUB_OUTPUT -Encoding utf8 -Append }
    }
    Write-Output "Built $app"
    if ($Run) {
        & $app | Out-Host
        if ($LASTEXITCODE) { throw "Desktop app exited with code $LASTEXITCODE" }
    }
} finally {
    $env:CARGO_ENCODED_RUSTFLAGS = $originalRustFlags
    $env:DOTNET_BUNDLE_EXTRACT_BASE_DIR = $originalBundleCache
    $env:DOTNET_CLI_HOME = $originalHome
    $env:NUGET_PACKAGES = $originalPackages
    $env:DOTNET_CLI_TELEMETRY_OPTOUT = $originalTelemetry
    Pop-Location
}
