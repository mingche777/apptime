<#
.SYNOPSIS
  Builds the per-user NSIS installer for AppTimeTracker and writes SHA-256 checksums.

.DESCRIPTION
  Prerequisites:
    - cargo build --release has produced target\release\apptime.exe and apptime-cli.exe
    - NSIS 3.x (makensis.exe) is installed (PATH, MAKENSIS env var, or -Makensis)
  Optional code signing (left unconfigured by default):
    - Pass -SignPfx <path.pfx> -SignPassword <password> (and optional -TimestampUrl)
      or set APPTIME_SIGN_PFX / APPTIME_SIGN_PFX_PASSWORD.
    - Requires signtool.exe (Windows SDK). Without a certificate the build is unsigned.

  Outputs:
    dist\AppTimeTracker-Setup-<version>.exe
    dist\SHA256SUMS.txt

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File scripts\build_installer.ps1
#>
param(
    [string]$Version = '',
    [string]$Makensis = '',
    [string]$OutDir = '',
    [string]$SignPfx = '',
    [string]$SignPassword = '',
    [string]$TimestampUrl = 'http://timestamp.digicert.com',
    [switch]$SkipSizeCheck
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$mb = 1024 * 1024

if ([string]::IsNullOrEmpty($Version)) {
    $tomlPath = Join-Path $root 'Cargo.toml'
    $toml = Get-Content -LiteralPath $tomlPath -Raw -Encoding UTF8
    $m = [regex]::Match($toml, '(?ms)^\[package\].*?^version\s*=\s*"([^"]+)"')
    if (-not $m.Success) { throw 'Cannot read package version from Cargo.toml' }
    $Version = $m.Groups[1].Value
}

# Numeric version for VIProductVersion: strip pre-release/build suffix and pad to 4 parts.
$core = ($Version -split '[-+]')[0]
$parts = @($core -split '\.')
while ($parts.Count -lt 4) { $parts += '0' }
$numVersion = ($parts[0..3]) -join '.'
if ($numVersion -notmatch '^\d+\.\d+\.\d+\.\d+$') {
    throw ("Version '{0}' cannot be converted to a numeric x.x.x.x version" -f $Version)
}

$releaseDir = Join-Path $root 'target\release'
$binaries = @('apptime.exe', 'apptime-cli.exe')
foreach ($b in $binaries) {
    $p = Join-Path $releaseDir $b
    if (-not (Test-Path -LiteralPath $p)) {
        throw ("Missing {0}; run 'cargo build --release' first." -f $p)
    }
    if (-not $SkipSizeCheck) {
        $sz = (Get-Item -LiteralPath $p).Length
        if ($sz -gt (10 * $mb)) {
            throw ("{0} is {1:N2} MB, exceeds the 10 MB executable budget" -f $b, ($sz / $mb))
        }
    }
}

$required = @('LICENSE-MIT', 'LICENSE-APACHE', 'README.md', 'THIRD_PARTY_LICENSES.md', 'installer\apptime.nsi', 'assets\apptime.ico')
foreach ($r in $required) {
    $p = Join-Path $root $r
    if (-not (Test-Path -LiteralPath $p)) { throw ("Missing required file: {0}" -f $p) }
}

if ([string]::IsNullOrEmpty($OutDir)) { $OutDir = Join-Path $root 'dist' }
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$outFile = Join-Path $OutDir ("AppTimeTracker-Setup-{0}.exe" -f $Version)

function Find-Makensis([string]$hint) {
    if (-not [string]::IsNullOrEmpty($hint)) {
        if (-not (Test-Path -LiteralPath $hint)) { throw ("makensis not found at {0}" -f $hint) }
        return (Resolve-Path -LiteralPath $hint).Path
    }
    if (-not [string]::IsNullOrEmpty($env:MAKENSIS)) {
        if (Test-Path -LiteralPath $env:MAKENSIS) { return $env:MAKENSIS }
    }
    $cmd = Get-Command makensis.exe -ErrorAction SilentlyContinue
    if ($null -ne $cmd) { return $cmd.Source }
    $cands = @(
        'C:\Program Files (x86)\NSIS\makensis.exe',
        'C:\Program Files\NSIS\makensis.exe',
        (Join-Path $env:LOCALAPPDATA 'Programs\NSIS\makensis.exe'),
        (Join-Path $env:ProgramData 'chocolatey\bin\makensis.exe')
    )
    foreach ($c in $cands) {
        if (Test-Path -LiteralPath $c) { return $c }
    }
    return $null
}

function Find-SignTool {
    $cmd = Get-Command signtool.exe -ErrorAction SilentlyContinue
    if ($null -ne $cmd) { return $cmd.Source }
    $kits = @(
        (Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'),
        (Join-Path $env:ProgramFiles 'Windows Kits\10\bin')
    )
    $best = $null
    foreach ($k in $kits) {
        if (-not (Test-Path -LiteralPath $k)) { continue }
        $dirs = Get-ChildItem -LiteralPath $k -Directory -ErrorAction SilentlyContinue | Sort-Object Name -Descending
        foreach ($d in $dirs) {
            $cand = Join-Path $d.FullName 'x64\signtool.exe'
            if (Test-Path -LiteralPath $cand) { $best = $cand; break }
        }
        if ($null -ne $best) { break }
    }
    return $best
}

$mk = Find-Makensis $Makensis
if ($null -eq $mk) {
    throw 'makensis.exe not found. Install NSIS 3.x (e.g. winget install NSIS.NSIS / choco install nsis) or pass -Makensis.'
}

if ([string]::IsNullOrEmpty($SignPfx) -and -not [string]::IsNullOrEmpty($env:APPTIME_SIGN_PFX)) {
    $SignPfx = $env:APPTIME_SIGN_PFX
}
if ([string]::IsNullOrEmpty($SignPassword) -and -not [string]::IsNullOrEmpty($env:APPTIME_SIGN_PFX_PASSWORD)) {
    $SignPassword = $env:APPTIME_SIGN_PFX_PASSWORD
}

$signing = $false
$signTool = $null
if (-not [string]::IsNullOrEmpty($SignPfx)) {
    if (-not (Test-Path -LiteralPath $SignPfx)) { throw ("Signing certificate not found: {0}" -f $SignPfx) }
    $signTool = Find-SignTool
    if ($null -eq $signTool) { throw 'signtool.exe not found; install the Windows SDK or drop signing options.' }
    foreach ($b in $binaries) {
        $binPath = Join-Path $releaseDir $b
        & $signTool sign /fd SHA256 /f $SignPfx /p $SignPassword /tr $TimestampUrl /td SHA256 $binPath | Out-Host
        if ($LASTEXITCODE -ne 0) { throw ("signtool failed for {0} (exit {1})" -f $binPath, $LASTEXITCODE) }
    }
    $signing = $true
    Write-Host 'Code signing: application binaries signed.'
} else {
    Write-Host 'Code signing not configured (optional, left empty): building unsigned installer.'
}

Write-Host ("Building {0} -> {1}" -f $Version, $outFile)
& $mk /V2 ("/DVERSION=" + $Version) ("/DNUMVERSION=" + $numVersion) ("/DROOT=" + $root) ("/DOUTFILE=" + $outFile) (Join-Path $root 'installer\apptime.nsi')
if ($LASTEXITCODE -ne 0) {
    throw ("makensis failed with exit code {0}" -f $LASTEXITCODE)
}
if (-not (Test-Path -LiteralPath $outFile)) { throw 'makensis reported success but the installer is missing.' }

if ($signing) {
    & $signTool sign /fd SHA256 /f $SignPfx /p $SignPassword /tr $TimestampUrl /td SHA256 $outFile | Out-Host
    if ($LASTEXITCODE -ne 0) { throw ("signtool failed for installer (exit {0})" -f $LASTEXITCODE) }
    Write-Host 'Code signing: installer signed.'
}

$size = (Get-Item -LiteralPath $outFile).Length
if (-not $SkipSizeCheck -and $size -gt (15 * $mb)) {
    throw ("Installer is {0:N2} MB, exceeds the 15 MB budget" -f ($size / $mb))
}

$hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $outFile).Hash.ToLowerInvariant()
$sumFile = Join-Path $OutDir 'SHA256SUMS.txt'
$sumLine = "{0}  {1}" -f $hash, (Split-Path -Leaf $outFile)
[IO.File]::WriteAllText($sumFile, ($sumLine + "`n"), (New-Object System.Text.UTF8Encoding($false)))

Write-Host ("Installer : {0}" -f $outFile)
Write-Host ("Size      : {0:N0} bytes ({1:N2} MB)" -f $size, ($size / $mb))
Write-Host ("SHA-256   : {0}" -f $hash)
Write-Host ("Checksums : {0}" -f $sumFile)
Write-Host 'BUILD_OK'
