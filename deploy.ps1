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

$release = Join-Path $root 'target\release'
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
Write-Host "Deployed AccessTerm to $Destination"
