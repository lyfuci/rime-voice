<#
.SYNOPSIS
    Install or upgrade rime-voice on Windows from the latest GitHub Release.
.EXAMPLE
    irm https://raw.githubusercontent.com/lyfuci/rime-voice/main/scripts/install.ps1 | iex
.EXAMPLE
    .\install.ps1 -Version v0.1.0 -SkipModel -Start -AutoStart
#>
param(
    [string]$Repo = "lyfuci/rime-voice",
    [string]$Version = "latest",
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA "Programs\rime-voice"),
    [switch]$SkipModel,
    [switch]$Start,
    [switch]$AutoStart
)

$ErrorActionPreference = "Stop"
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

if ($Version -eq "latest") {
    $baseUrl = "https://github.com/$Repo/releases/latest/download"
} else {
    $baseUrl = "https://github.com/$Repo/releases/download/$Version"
}

$exeUrl = "$baseUrl/rime-voice-windows-x64.exe"
$sumUrl = "$baseUrl/SHA256SUMS.txt"

New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
$destExe = Join-Path $InstallDir "rime-voice.exe"
$tmpExe = "$destExe.download"
$tmpSum = Join-Path $InstallDir "SHA256SUMS.txt"

Write-Host "[1/4] Downloading $exeUrl ..."
Invoke-WebRequest -Uri $exeUrl -OutFile $tmpExe -UseBasicParsing

try {
    Invoke-WebRequest -Uri $sumUrl -OutFile $tmpSum -UseBasicParsing
    $expectedLine = Get-Content $tmpSum | Where-Object { $_ -match "rime-voice-windows-x64\.exe" } | Select-Object -First 1
    if ($expectedLine) {
        $expectedHash = ($expectedLine -split "\s+")[0].ToLower()
        $actualHash = (Get-FileHash -Algorithm SHA256 $tmpExe).Hash.ToLower()
        if ($actualHash -ne $expectedHash) {
            Remove-Item -Force $tmpExe -ErrorAction SilentlyContinue
            throw "SHA256 mismatch! expected=$expectedHash actual=$actualHash"
        }
        Write-Host "[ok]  SHA256 verified: $actualHash"
    }
} catch {
    if ($_.Exception.Message -like "SHA256 mismatch*") {
        throw
    }
    Write-Warning "Skipping SHA256SUMS check: $($_.Exception.Message)"
} finally {
    Remove-Item -Force $tmpSum -ErrorAction SilentlyContinue
}

# Stop existing rime-voice instance before replacing the binary.
Get-Process -Name "rime-voice" -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 300
Move-Item -Force $tmpExe $destExe
Write-Host "[2/4] Installed to $destExe"

if (-not $SkipModel) {
    Write-Host "[3/4] Downloading default local SenseVoice-Small INT8 model (~228 MB)..."
    & $destExe download-model
    if ($LASTEXITCODE -ne 0) {
        Write-Warning "Model download failed (exit $LASTEXITCODE). You can retry later with: `"$destExe`" download-model"
    }
} else {
    & $destExe init-config | Out-Null
    Write-Host "[3/4] Skipped local model download (-SkipModel); initialized config."
}

if ($AutoStart) {
    $runKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"
    Set-ItemProperty -Path $runKey -Name "RimeVoice" -Value "`"$destExe`""
    Write-Host "[ok]  Enabled Windows autostart (HKCU Run\RimeVoice)"
}

Write-Host "[4/4] Running doctor check..."
& $destExe doctor

if ($Start) {
    Start-Process -FilePath $destExe
    Write-Host "[ok]  rime-voice started in system tray (Right Alt to toggle voice input)."
} else {
    Write-Host ""
    Write-Host "Done! Launch with:"
    Write-Host "  Start-Process `"$destExe`""
}
