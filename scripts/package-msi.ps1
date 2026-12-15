<#
.SYNOPSIS
    Build the per-user Windows MSI installer for muton under dist/.
.DESCRIPTION
    Assembles the staging directory via scripts\package.ps1 (unless -SkipStage is set)
    and compiles installer\muton.wxs with WiX Toolset (v4+) into dist\muton-<version>-<target>.msi.
.EXAMPLE
    powershell -ExecutionPolicy Bypass -File scripts\package-msi.ps1
.EXAMPLE
    powershell -ExecutionPolicy Bypass -File scripts\package-msi.ps1 -SkipBuild
#>
param(
    [string]$Version = "",
    [string]$TargetLabel = "windows-x86_64",
    [switch]$SkipBuild,
    [switch]$SkipStage
)

$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"

$Root = Split-Path -Parent $PSScriptRoot
Set-Location $Root

# Extract workspace version from Cargo.toml if not explicitly supplied
if ([string]::IsNullOrWhiteSpace($Version)) {
    $cargoToml = Get-Content -Raw (Join-Path $Root "Cargo.toml")
    if ($cargoToml -match '(?m)^version\s*=\s*"([^"]+)"') {
        $Version = $Matches[1]
    } else {
        $Version = "0.1.2"
    }
}

# Verify WiX CLI is available
$wixCmd = Get-Command wix -ErrorAction SilentlyContinue
if (-not $wixCmd) {
    throw "WiX CLI ('wix') was not found on PATH. Install it with: dotnet tool install --global wix --version 5.0.2"
}

$PkgName = "muton-$Version-$TargetLabel"
$DistRoot = Join-Path $Root "dist"
$StagingDir = Join-Path $DistRoot $PkgName
$MsiPath = Join-Path $DistRoot "$PkgName.msi"
$WxsPath = Join-Path $Root "installer\muton.wxs"
$SumsPath = Join-Path $DistRoot "SHA256SUMS.txt"

if (-not $SkipStage) {
    $stageArgs = @{
        Version = $Version
        TargetLabel = $TargetLabel
    }
    if ($SkipBuild) {
        $stageArgs["SkipBuild"] = $true
    }
    Write-Host "==> Staging distribution files via scripts\package.ps1 ..." -ForegroundColor Cyan
    & (Join-Path $PSScriptRoot "package.ps1") @stageArgs
}

if (-not (Test-Path $StagingDir)) {
    throw "Staging directory not found: $StagingDir"
}

if (Test-Path $MsiPath) {
    Remove-Item -Force $MsiPath
}

Write-Host "==> Building MSI installer $MsiPath ..." -ForegroundColor Cyan
& wix build `
    -arch x64 `
    -d "ProductVersion=$Version" `
    -d "StagingDir=$StagingDir" `
    -o $MsiPath `
    $WxsPath

if ($LASTEXITCODE -ne 0) {
    throw "wix build failed with exit code $LASTEXITCODE"
}

# Update SHA256SUMS.txt (preserve other entries such as the ZIP checksum)
$msiHash = (Get-FileHash -Algorithm SHA256 -Path $MsiPath).Hash.ToLowerInvariant()
$msiFileName = Split-Path -Leaf $MsiPath
$existingLines = @()
if (Test-Path $SumsPath) {
    $existingLines = Get-Content -Path $SumsPath | Where-Object { $_ -and ($_ -notmatch "\s+$([regex]::Escape($msiFileName))$") }
}
$allLines = @($existingLines) + @("$msiHash  $msiFileName")
$allLines | Set-Content -Encoding Ascii -Path $SumsPath

Write-Host ""
Write-Host "Windows MSI installer ready:" -ForegroundColor Green
Write-Host "  Installer : $MsiPath"
Write-Host "  SHA256    : $msiHash"
