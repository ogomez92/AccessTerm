# Builds AccessTerm in release mode and copies it to %USERPROFILE%\stuff\software\accessterm.
# Usage: .\deploy.ps1            build, then copy
#        .\deploy.ps1 -NoBuild   copy what was last built
param(
    [switch]$NoBuild,
    [string]$Destination = (Join-Path $env:USERPROFILE 'stuff\software\accessterm')
)

$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot

if (-not $NoBuild) {
    Push-Location $root
    try {
        cargo build --release
        if ($LASTEXITCODE -ne 0) { throw "cargo build failed (exit code $LASTEXITCODE)" }
    } finally {
        Pop-Location
    }
}

# Where cargo put the build: CARGO_TARGET_DIR if it is set, as cargo itself does.
$targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root 'target' }
$release = Join-Path $targetDir 'release'
$files = @(
    (Join-Path $release 'accessterm.exe'),
    (Join-Path $release 'nvdaControllerClient.dll'),
    (Join-Path $root 'README.md'),
    (Join-Path $root 'LICENSE')
)
foreach ($file in $files) {
    if (-not (Test-Path $file)) { throw "Missing $file" }
}

# A running copy locks its executable: say so instead of failing halfway through.
$target = Join-Path $Destination 'accessterm.exe'
$running = Get-Process accessterm -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $target }
if ($running) {
    throw "AccessTerm is running from $Destination. Close it, then run deploy.ps1 again."
}

New-Item -ItemType Directory -Force -Path $Destination | Out-Null
foreach ($file in $files) {
    Copy-Item -LiteralPath $file -Destination $Destination -Force
}
# The bell sounds. Sounds added to the deployed folder by hand are left alone.
$sounds = Join-Path $root 'sounds'
if (Test-Path $sounds) {
    $soundsDest = Join-Path $Destination 'sounds'
    New-Item -ItemType Directory -Force -Path $soundsDest | Out-Null
    Copy-Item -Path (Join-Path $sounds '*') -Destination $soundsDest -Force
}
Write-Host "Deployed AccessTerm to $Destination"
