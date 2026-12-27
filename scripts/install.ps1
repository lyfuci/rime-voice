<#
.SYNOPSIS
    Install or upgrade rime-voice on Windows from the latest GitHub Release.
.EXAMPLE
    irm https://raw.githubusercontent.com/lyfuci/rime-voice/main/scripts/install.ps1 | iex
.EXAMPLE
    .\install.ps1 -Version v0.1.1 -SkipModel -NoStart -AutoStart
#>
param(
    [string]$Repo = "lyfuci/rime-voice",
    [string]$Version = "latest",
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA "Programs\rime-voice"),
    [switch]$SkipModel,
    [switch]$NoStart,
    [switch]$AutoStart
)

$ErrorActionPreference = "Stop"
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
try {
    [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
} catch {}

# PowerShell does not wait for or capture stdout from Windows GUI-subsystem executables
# when invoked with `& $exe`. ProcessStartInfo with redirected pipes runs synchronously
# and streams live output with an accurate exit code.
function Invoke-GuiCli {
    param(
        [Parameter(Mandatory = $true)][string]$ExePath,
        [Parameter(Mandatory = $true)][string[]]$Arguments
    )
    $psi = [System.Diagnostics.ProcessStartInfo]::new()
    $psi.FileName = $ExePath
    $psi.Arguments = ($Arguments | ForEach-Object {
        if ($_ -match '\s') { '"' + ($_ -replace '"', '\"') + '"' } else { $_ }
    }) -join " "
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.StandardOutputEncoding = [System.Text.UTF8Encoding]::new($false)
    $psi.StandardErrorEncoding = [System.Text.UTF8Encoding]::new($false)

    $proc = [System.Diagnostics.Process]::Start($psi)
    $errTask = $proc.StandardError.ReadToEndAsync()
    while (-not $proc.StandardOutput.EndOfStream) {
        $line = $proc.StandardOutput.ReadLine()
        if ($null -ne $line) {
            Write-Host $line
        }
    }
    $proc.WaitForExit()
    $errText = $errTask.GetAwaiter().GetResult()
    if ($errText -and $errText.Trim().Length -gt 0) {
        Write-Host $errText.TrimEnd() -ForegroundColor Yellow
    }
    return $proc.ExitCode
}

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
    $dlCode = Invoke-GuiCli -ExePath $destExe -Arguments @("download-model")
    if ($dlCode -ne 0) {
        Write-Warning "Model download failed (exit $dlCode). You can retry later with: Start-Process -Wait -NoNewWindow `"$destExe`" -ArgumentList download-model"
    }
} else {
    $null = Invoke-GuiCli -ExePath $destExe -Arguments @("init-config")
    Write-Host "[3/4] Skipped local model download (-SkipModel); initialized config."
}

if ($AutoStart) {
    $runKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"
    Set-ItemProperty -Path $runKey -Name "RimeVoice" -Value "`"$destExe`""
    Write-Host "[ok]  Enabled Windows autostart (HKCU Run\RimeVoice)"
}

Write-Host "[4/4] Running doctor check..."
$docCode = Invoke-GuiCli -ExePath $destExe -Arguments @("doctor")
if ($docCode -ne 0) {
    Write-Warning "doctor returned exit code $docCode"
}

if (-not $NoStart) {
    Start-Process -FilePath $destExe
    Write-Host ""
    Write-Host "[ok]  rime-voice started! Press Right Alt to toggle voice input."
    Write-Host "      Look for the blue microphone icon in the bottom-right system tray (or inside the ^ overflow popup on Win11)."
} else {
    Write-Host ""
    Write-Host "Done! Launch with:"
    Write-Host "  Start-Process `"$destExe`""
}
