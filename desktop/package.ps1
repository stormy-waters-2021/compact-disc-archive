param(
    [Parameter(Mandatory)][string]$Work,
    [Parameter(Mandatory)][string]$Zip,
    [Parameter(Mandatory)][string]$Dotnet,
    [Parameter(Mandatory)][string[]]$PublishArgs
)

$ErrorActionPreference = 'Stop'
$portable = Join-Path $Work 'portable'

# The Rust bridge links to the Visual C++ runtime. Use the x64 redistributable
# from the build toolchain, never a DLL copied out of Windows itself.
$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$vs = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if (!$vs) { throw 'Install Visual Studio C++ x64 build tools to package the desktop app.' }
$version = (Get-Content "$vs\VC\Auxiliary\Build\Microsoft.VCRedistVersion.default.txt" -Raw).Trim()
$runtime = Get-Item "$vs\VC\Redist\MSVC\$version\x64\Microsoft.VC*.CRT\vcruntime140.dll"
if (!$runtime) { throw 'Missing Visual C++ x64 redistributable.' }
& $Dotnet publish $PSScriptRoot --no-restore @PublishArgs -warnaserror -p:DebugType=None `
    "-p:PortableVCRuntime=$($runtime.FullName)" -o $portable
if ($LASTEXITCODE) { throw 'WinUI publish failed' }

# Use the versions actually selected by the locked restore and publish.
$config = Get-Content "$PSScriptRoot\bin\portable\Compact Disc Archive.runtimeconfig.json" -Raw | ConvertFrom-Json
$framework = $config.runtimeOptions.includedFrameworks | Where-Object name -eq 'Microsoft.NETCore.App'
if (!$framework) { throw 'The published application does not include .NET.' }
$assets = Get-Content "$PSScriptRoot\obj\project.assets.json" -Raw | ConvertFrom-Json
$packages = $assets.project.restore.packagesPath
Copy-Item "$PSScriptRoot\README.txt", "$PSScriptRoot\..\LICENSE.txt" $portable
$notices = New-Item -ItemType Directory -Path "$portable\Licenses"
Copy-Item "$PSScriptRoot\..\THIRD_PARTY_LICENSES.txt" $notices.FullName
$net = "$packages\microsoft.netcore.app.runtime.win-x64\$($framework.version)"
Copy-Item "$net\LICENSE.TXT" "$notices\dotnet-license.txt"
Copy-Item "$net\THIRD-PARTY-NOTICES.TXT" "$notices\dotnet-notices.txt"
& "$PSScriptRoot\notices.ps1" -Destination $notices.FullName -Assets $assets

Add-Type -AssemblyName System.IO.Compression.FileSystem
[System.IO.Compression.ZipFile]::CreateFromDirectory($portable, $zip)
[System.IO.Compression.ZipFile]::ExtractToDirectory($zip, "$Work\extracted")
$entries = Get-ChildItem -LiteralPath "$Work\extracted" -Force -Name
$executables = @(Get-ChildItem -LiteralPath "$Work\extracted" -Recurse -Force -File -Filter '*.exe')
$expected = @('Compact Disc Archive.exe', 'README.txt', 'LICENSE.txt', 'Licenses')
if ($executables.Count -ne 1 -or (Compare-Object $expected $entries -CaseSensitive)) {
    throw 'Expected one application executable, README.txt, LICENSE.txt and Licenses at the ZIP root'
}
foreach ($file in Get-ChildItem -LiteralPath $portable -Recurse -File) {
    $copy = Join-Path "$Work\extracted" $file.FullName.Substring($portable.Length + 1)
    if (!$file.Length -or (Get-FileHash -LiteralPath $file.FullName).Hash -ne (Get-FileHash -LiteralPath $copy).Hash) {
        throw "Empty or mismatched package file: $copy"
    }
}
