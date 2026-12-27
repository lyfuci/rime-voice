<#
.SYNOPSIS
    Install or upgrade rime-voice on Windows from the latest GitHub Release.
.EXAMPLE
    irm https://raw.githubusercontent.com/lyfuci/rime-voice/main/scripts/install.ps1 | iex
.EXAMPLE
    .\install.ps1 -Version v0.1.2 -SkipModel -NoStart -AutoStart
#>
param(
    [string]$Repo = "lyfuci/rime-voice",
    [string]$Version = "latest",
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA "Programs\rime-voice"),
    [switch]$SkipModel,
    [switch]$SkipChecksum,
    [switch]$NoStart,
    [switch]$AutoStart
)

# Run inside a child scriptblock so `irm ... | iex` never mutates the caller's
# interactive $ErrorActionPreference or leaks helper functions/variables.
& {
    param($Repo, $Version, $InstallDir, $SkipModel, $SkipChecksum, $NoStart, $AutoStart)

    $ErrorActionPreference = "Stop"
    # Preserve existing TLS protocols (such as TLS 1.3 on Win11) while ensuring TLS 1.2 is enabled.
    try {
        [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    } catch {}
    try {
        [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
    } catch {}

    function Quote-WinArg([string]$Arg) {
        if ($Arg.Length -eq 0) { return '""' }
        if ($Arg -notmatch '[\s"]') { return $Arg }
        $escaped = [regex]::Replace($Arg, '(\\*)"', '$1$1\"')
        $escaped = [regex]::Replace($escaped, '(\\+)$', '$1$1')
        return '"' + $escaped + '"'
    }

    # PowerShell does not wait for or capture stdout from Windows GUI-subsystem executables
    # when invoked with `& $exe`. ProcessStartInfo with redirected UTF-8 pipes runs synchronously
    # and streams live output with an accurate exit code.
    function Invoke-GuiCli {
        param(
            [Parameter(Mandatory = $true)][string]$ExePath,
            [Parameter(Mandatory = $true)][string[]]$Arguments
        )
        $psi = [System.Diagnostics.ProcessStartInfo]::new()
        $psi.FileName = $ExePath
        $psi.Arguments = ($Arguments | ForEach-Object { Quote-WinArg $_ }) -join " "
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

    # Normalize to an absolute path so HKCU Run autostart never stores a relative path.
    $absInstallDir = [System.IO.Path]::GetFullPath($InstallDir)
    New-Item -ItemType Directory -Force -Path $absInstallDir | Out-Null
    $destExe = Join-Path $absInstallDir "rime-voice.exe"
    $tmpExe = "$destExe.download"
    $tmpSum = Join-Path $absInstallDir "SHA256SUMS.txt"

    Write-Host "[1/4] Downloading $exeUrl ..."
    try {
        Invoke-WebRequest -Uri $exeUrl -OutFile $tmpExe -UseBasicParsing

        if (-not $SkipChecksum) {
            Invoke-WebRequest -Uri $sumUrl -OutFile $tmpSum -UseBasicParsing
            $expectedLine = Get-Content $tmpSum | Where-Object { $_ -match "rime-voice-windows-x64\.exe" } | Select-Object -First 1
            if (-not $expectedLine) {
                throw "SHA256SUMS.txt does not contain an entry for rime-voice-windows-x64.exe (pass -SkipChecksum only if intentional)."
            }
            $expectedHash = ($expectedLine -split "\s+")[0].ToLower()
            $actualHash = (Get-FileHash -Algorithm SHA256 $tmpExe).Hash.ToLower()
            if ($actualHash -ne $expectedHash) {
                throw "SHA256 mismatch! expected=$expectedHash actual=$actualHash"
            }
            Write-Host "[ok]  SHA256 verified: $actualHash"
        } else {
            Write-Warning "Skipping SHA256 verification (-SkipChecksum)."
        }
    } catch {
        Remove-Item -Force $tmpExe -ErrorAction SilentlyContinue
        throw
    } finally {
        Remove-Item -Force $tmpSum -ErrorAction SilentlyContinue
    }

    # Stop existing rime-voice instance and wait up to 5s for the process & file lock to release.
    $existing = @(Get-Process -Name "rime-voice" -ErrorAction SilentlyContinue)
    if ($existing.Count -gt 0) {
        foreach ($p in $existing) {
            try {
                Stop-Process -Id $p.Id -Force -ErrorAction Stop
            } catch {
                Remove-Item -Force $tmpExe -ErrorAction SilentlyContinue
                throw "Failed to stop running rime-voice (PID $($p.Id)). Exit it from the tray icon first or run PowerShell as Administrator: $($_.Exception.Message)"
            }
        }
        $deadline = (Get-Date).AddSeconds(5)
        while ((Get-Date) -lt $deadline -and (Get-Process -Name "rime-voice" -ErrorAction SilentlyContinue)) {
            Start-Sleep -Milliseconds 150
        }
    }

    Move-Item -Force $tmpExe $destExe
    Write-Host "[2/4] Installed to $destExe"

    if (-not $SkipModel) {
        Write-Host "[3/4] Downloading default local SenseVoice-Small INT8 model (~228 MB)..."
        $dlCode = Invoke-GuiCli -ExePath $destExe -Arguments @("download-model")
        if ($dlCode -ne 0) {
            Write-Warning "Model download failed (exit $dlCode). Retry later with: `"$destExe`" download-model"
        }
    } else {
        $null = Invoke-GuiCli -ExePath $destExe -Arguments @("init-config")
        Write-Host "[3/4] Skipped local model download (-SkipModel); initialized config."
    }

    if ($AutoStart) {
        $runKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"
        if (-not (Test-Path $runKey)) {
            New-Item -Path $runKey -Force | Out-Null
        }
        Set-ItemProperty -Path $runKey -Name "RimeVoice" -Value "`"$destExe`""
        Write-Host "[ok]  Enabled Windows autostart (HKCU Run\RimeVoice -> $destExe)"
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
        Write-Host "      Right-click the blue microphone icon in the system tray (or inside Win11 ^ overflow) to open the visual Config Wizard."
    } else {
        Write-Host ""
        Write-Host "Done! Launch with:"
        Write-Host "  Start-Process `"$destExe`""
    }
} $Repo $Version $InstallDir $SkipModel $SkipChecksum $NoStart $AutoStart
