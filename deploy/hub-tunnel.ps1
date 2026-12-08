# Keeps an SSH tunnel to claude-hub open from a Windows laptop, reconnecting
# after network switches. Then browse to http://localhost:1820
#
# Autostart: Win+R -> shell:startup, create a shortcut with target
#   powershell.exe -WindowStyle Hidden -ExecutionPolicy Bypass -File C:\path\to\hub-tunnel.ps1
param(
    [string]$SshHost = "kallerx",   # host or ~/.ssh/config alias
    [int]$Port = 1820
)
while ($true) {
    ssh -N -o BatchMode=yes -o ServerAliveInterval=5 -o ServerAliveCountMax=2 `
        -o ExitOnForwardFailure=yes -o ConnectTimeout=5 `
        -L "${Port}:127.0.0.1:${Port}" $SshHost
    Start-Sleep -Seconds 2
}
