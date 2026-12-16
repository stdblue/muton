<#
.SYNOPSIS
    Build release binaries and assemble the muton distribution package under dist/.
.EXAMPLE
    powershell -ExecutionPolicy Bypass -File scripts\package.ps1
#>
param(
    [string]$Version = "",
    [string]$TargetLabel = "windows-x86_64",
    [switch]$SkipBuild
)

$ErrorActionPreference = "Stop"

$Root = Split-Path -Parent $PSScriptRoot
Set-Location $Root

# Extract workspace version from Cargo.toml if not explicitly supplied
if ([string]::IsNullOrWhiteSpace($Version)) {
    $cargoToml = Get-Content -Raw (Join-Path $Root "Cargo.toml")
    if ($cargoToml -match '(?m)^version\s*=\s*"([^"]+)"') {
        $Version = $Matches[1]
    } else {
        $Version = "0.1.3"
    }
}

$PkgName = "muton-$Version-$TargetLabel"
$DistRoot = Join-Path $Root "dist"
$PkgDir = Join-Path $DistRoot $PkgName
$BinDir = Join-Path $PkgDir "bin"
$ZipPath = Join-Path $DistRoot "$PkgName.zip"
$SumsPath = Join-Path $DistRoot "SHA256SUMS.txt"

if (-not $SkipBuild) {
    Write-Host "==> Building release binaries (workspace)..." -ForegroundColor Cyan
    cargo build --release --workspace --bins
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build --release failed with exit code $LASTEXITCODE"
    }
}

Write-Host "==> Assembling $PkgDir ..." -ForegroundColor Cyan
if (Test-Path $PkgDir) {
    Remove-Item -Recurse -Force $PkgDir
}
if (Test-Path $ZipPath) {
    Remove-Item -Force $ZipPath
}

New-Item -ItemType Directory -Force -Path $BinDir | Out-Null

# 1. Binaries
$ReleaseDir = Join-Path $Root "target\release"
$Binaries = @(
    "muton_se.exe",
    "muton_cli.exe",
    "muton-plugin-curl.exe",
    "muton-plugin-mcp.exe"
)
foreach ($bin in $Binaries) {
    $src = Join-Path $ReleaseDir $bin
    if (-not (Test-Path $src)) {
        throw "Expected binary not found: $src"
    }
    Copy-Item -Path $src -Destination $BinDir
}

# 2. Standard library (`std/`)
Copy-Item -Recurse -Force -Path (Join-Path $Root "std") -Destination (Join-Path $PkgDir "std")

# 3. Extension library directory (`lib/`) — always included even if currently empty
$LibSrc = Join-Path $Root "lib"
$LibDst = Join-Path $PkgDir "lib"
if (Test-Path $LibSrc) {
    Copy-Item -Recurse -Force -Path $LibSrc -Destination $LibDst
} else {
    New-Item -ItemType Directory -Force -Path $LibDst | Out-Null
}

# 4. Examples & Docs
Copy-Item -Recurse -Force -Path (Join-Path $Root "examples") -Destination (Join-Path $PkgDir "examples")
Copy-Item -Recurse -Force -Path (Join-Path $Root "docs") -Destination (Join-Path $PkgDir "docs")

# 5. Top-level metadata files
foreach ($meta in @("README.md", "CHANGELOG.md", "LICENSE")) {
    $src = Join-Path $Root $meta
    if (Test-Path $src) {
        Copy-Item -Path $src -Destination $PkgDir
    }
}

# 6. Create ZIP archive & SHA-256 checksum
Write-Host "==> Creating archive $ZipPath ..." -ForegroundColor Cyan
Compress-Archive -Path $PkgDir -DestinationPath $ZipPath -Force

$hash = (Get-FileHash -Algorithm SHA256 -Path $ZipPath).Hash.ToLowerInvariant()
"$hash  $PkgName.zip" | Set-Content -Encoding Ascii -Path $SumsPath

Write-Host ""
Write-Host "Distribution package ready:" -ForegroundColor Green
Write-Host "  Directory : $PkgDir"
Write-Host "  Archive   : $ZipPath"
Write-Host "  SHA256    : $hash"
