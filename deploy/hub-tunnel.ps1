# Keeps an SSH tunnel to claude-hub open from a Windows laptop, reconnecting
# after network switches. Then browse to http://claude.localhost (port 80, when
# free on the laptop) or http://localhost:1820. Browsers resolve every
# *.localhost name to this machine, so no hosts file entry is needed.
#
# Autostart: Win+R -> shell:startup, create a shortcut with target
#   powershell.exe -WindowStyle Hidden -ExecutionPolicy Bypass -File C:\path\to\hub-tunnel.ps1
param(
    [string]$SshHost = "kallerx",   # host or ~/.ssh/config alias
    [int]$Port = 1820,              # hub port on the host, forwarded to the same local port
    [int]$WebPort = 80              # extra local port without a number in the URL; 0 = off
)

function Test-PortFree([int]$p) {
    try {
        $l = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, $p)
        $l.Start(); $l.Stop(); return $true
    } catch { return $false }
}

while ($true) {
    $forwards = @("-L", "${Port}:127.0.0.1:${Port}")
    # Only when free, so a busy port 80 (IIS etc.) never breaks the main forward.
    if ($WebPort -gt 0 -and (Test-PortFree $WebPort)) {
        $forwards += @("-L", "127.0.0.1:${WebPort}:127.0.0.1:${Port}")
    }
    ssh -N -o BatchMode=yes -o ServerAliveInterval=5 -o ServerAliveCountMax=2 `
        -o ExitOnForwardFailure=yes -o ConnectTimeout=5 `
        @forwards $SshHost
    Start-Sleep -Seconds 2
}
