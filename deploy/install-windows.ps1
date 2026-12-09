# Build claude-hub, install it to %LOCALAPPDATA%\claude-hub and (re)start it as a scheduled
# task that runs at logon. Running sessions are kept: each one runs in its own holder process,
# which keeps using the exe it was started from.
#
#   powershell -NoProfile -File deploy\install-windows.ps1 [-NoBuild] [-NoTask]

param(
    [switch]$NoBuild,
    [switch]$NoTask
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot -Parent
$dir = Join-Path $env:LOCALAPPDATA 'claude-hub'
$exe = Join-Path $dir 'claude-hub.exe'
$taskName = 'claude-hub'

if (-not $NoBuild) {
    Push-Location $repo
    try {
        cargo build --release
        if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }
    } finally {
        Pop-Location
    }
}

# Stop the running server (not the session holders: "claude-hub.exe host <id>").
Get-CimInstance Win32_Process -Filter "Name='claude-hub.exe'" |
    Where-Object { $_.CommandLine -match '\sserve(\s|$)' } |
    ForEach-Object { Stop-Process -Id $_.ProcessId -Force }

New-Item -ItemType Directory -Force $dir | Out-Null
# Holders may still run the old exe: a running exe can be renamed but not overwritten.
Get-ChildItem $dir -Filter 'claude-hub.old-*.exe' | ForEach-Object {
    try { Remove-Item $_.FullName -Force -ErrorAction Stop } catch { }
}
if (Test-Path $exe) {
    Rename-Item $exe ("claude-hub.old-{0}.exe" -f (Get-Date -Format 'yyyyMMddHHmmss'))
}
Copy-Item (Join-Path $repo 'target\release\claude-hub.exe') $exe

# claude-hub on the user's PATH, for `claude-hub open|code|copy|url` from any terminal.
$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
if (($userPath -split ';') -notcontains $dir) {
    [Environment]::SetEnvironmentVariable('Path', "$userPath;$dir", 'User')
    Write-Host "Added $dir to your PATH (new terminals)."
}

if (-not $NoTask) {
    $action = New-ScheduledTaskAction -Execute $exe -Argument 'serve --background' -WorkingDirectory $dir
    $trigger = New-ScheduledTaskTrigger -AtLogOn -User "$env:USERDOMAIN\$env:USERNAME"
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries `
        -ExecutionTimeLimit ([TimeSpan]::Zero) -MultipleInstances IgnoreNew
    $principal = New-ScheduledTaskPrincipal -UserId "$env:USERDOMAIN\$env:USERNAME" -LogonType Interactive
    Register-ScheduledTask -TaskName $taskName -Action $action -Trigger $trigger -Settings $settings `
        -Principal $principal -Description 'claude-hub: Claude Code and shell sessions in the browser' -Force | Out-Null
    Start-ScheduledTask -TaskName $taskName
} else {
    & $exe serve --background
}

Start-Sleep -Seconds 2
Write-Host 'Open this link once to sign in (then just http://localhost:1820):'
& $exe url
