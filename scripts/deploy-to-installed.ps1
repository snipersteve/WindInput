$ErrorActionPreference = "Stop"
$InstallDir = "C:\Program Files\WindInput"
$TargetExe = "$InstallDir\wind_input.exe"
$OrigBackup = "$InstallDir\wind_input.exe.orig"
$SourceExe = "D:\git\WindInput-Portable\WindInput-0.134.0\wind_input.exe"
$SourceGram = "D:\git\WindInput-Portable\WindInput-0.134.0\data\schemas\pinyin\grammar\wanxiang-lts-zh-hans.gram"
$TargetGramDir = "$InstallDir\data\schemas\pinyin\grammar"
$TargetGram = "$TargetGramDir\wanxiang-lts-zh-hans.gram"
$LogFile = "D:\tmp\windinput-deploy.log"

Start-Transcript -Path $LogFile -Force | Out-Null
try {
    if (-not (Test-Path $SourceExe)) {
        throw "AI wind_input.exe not found: $SourceExe"
    }
    if (-not (Test-Path $TargetExe)) {
        throw "Installed WindInput not found: $TargetExe"
    }

    Write-Host "[1/5] Stopping running wind_input.exe..."
    Get-Process -Name "wind_input" -ErrorAction SilentlyContinue | Stop-Process -Force
    Start-Sleep -Milliseconds 600

    if (-not (Test-Path $OrigBackup)) {
        Write-Host "[2/5] Backing up original wind_input.exe -> wind_input.exe.orig"
        Copy-Item $TargetExe $OrigBackup -Force
    } else {
        Write-Host "[2/5] Backup already exists: $OrigBackup"
    }

    Write-Host "[3/5] Replacing $TargetExe with enhanced build..."
    Copy-Item $SourceExe $TargetExe -Force

    if (Test-Path $SourceGram) {
        New-Item -ItemType Directory -Force -Path $TargetGramDir | Out-Null
        $needCopy = $true
        if (Test-Path $TargetGram) {
            if ((Get-Item $TargetGram).Length -eq (Get-Item $SourceGram).Length) {
                $needCopy = $false
            }
        }
        if ($needCopy) {
            Write-Host "[4/5] Copying full grammar model wanxiang-lts-zh-hans.gram..."
            Copy-Item $SourceGram $TargetGram -Force
        } else {
            Write-Host "[4/5] Full grammar model already up to date: $TargetGram"
        }
    } else {
        Write-Host "[4/5] Skipping full grammar model (not found in portable dir)."
    }

    Write-Host "[5/5] Starting enhanced wind_input.exe..."
    # Launch via explorer so it runs at standard user session level cleanly
    Start-Process "explorer.exe" -ArgumentList "`"$TargetExe`""
    Start-Sleep -Milliseconds 1200
    $p = Get-Process -Name "wind_input" -ErrorAction SilentlyContinue
    if ($p) {
        Write-Host "SUCCESS: wind_input.exe running (PID=$($p.Id))"
    } else {
        Write-Host "NOTE: wind_input.exe will auto-start on next IME activation."
    }

    $cli = "$InstallDir\wind_cli.bat"
    if ((Test-Path $TargetGram) -and (Test-Path $cli)) {
        Write-Host "Activating full grammar model via wind_cli..."
        & $cli config set schema.pinyin.grammar.enabled true
        & $cli config set schema.pinyin.grammar.model wanxiang-lts-zh-hans.gram
    }
} finally {
    Stop-Transcript | Out-Null
}
