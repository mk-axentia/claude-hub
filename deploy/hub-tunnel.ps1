# Keeps an SSH tunnel to claude-hub open from a Windows laptop, reconnecting
# after network switches. Then browse to http://claude.localhost (port 80, when
# free on the laptop) or http://localhost:1820. Browsers resolve every
# *.localhost name to this machine, so no hosts file entry is needed.
#
# It also runs the forwards requested on the hub's Ports page ("Forward to laptop"):
# one `ssh -L <p>:127.0.0.1:<p>` per port, so the laptop's own localhost:<p> reaches the
# host (for dev servers whose login only allows that origin). The hub token for that is
# read from the host over ssh, or from $env:CLAUDE_HUB_TOKEN when set.
#
# Phone on the same Wi-Fi: run with -Lan so the hub port listens on all interfaces, then
# open http://<laptop-ip>:1820 on the phone and sign in once with `claude-hub url`'s token.
# Plain http, so the phone gets no PWA install/notifications. Needs a one-time firewall
# rule (admin PowerShell), limited to Private networks and the local subnet:
#   New-NetFirewallRule -DisplayName "claude-hub LAN" -Direction Inbound -Protocol TCP `
#       -LocalPort 1820 -Profile Private -RemoteAddress LocalSubnet -Action Allow
#
# This laptop's own hub (deploy\install-windows.ps1) can show up in the host's hub too: run with
# -Peer laptop:1830 (name and the local hub's CLAUDE_HUB_PORT, which must not be 1820, the
# tunnel's). The same port on the host is reverse-forwarded to it, and it is registered there with
# its token (%USERPROFILE%\.config\claude-hub\token). A hub in WSL: see hub-tunnel.sh.
#
# Autostart: Win+R -> shell:startup, create a shortcut with target
#   powershell.exe -WindowStyle Hidden -ExecutionPolicy Bypass -File C:\path\to\hub-tunnel.ps1
param(
    [string]$SshHost = "kallerx",   # host or ~/.ssh/config alias
    [int]$Port = 1820,              # hub port on the host, forwarded to the same local port
    [int]$WebPort = 80,             # extra local port without a number in the URL; 0 = off
    [int]$PollSeconds = 3,          # how often to ask the hub which ports to forward
    [switch]$Lan,                   # also listen on the laptop's LAN IPs (phone access)
    [string]$Peer = ""              # <name>:<port> of a hub on this laptop to show in the host's hub
)

$SshOpts = @("-N", "-o", "BatchMode=yes", "-o", "ServerAliveInterval=5", "-o", "ServerAliveCountMax=2",
    "-o", "ExitOnForwardFailure=yes", "-o", "ConnectTimeout=5")

function Test-PortFree([int]$p) {
    try {
        $l = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, $p)
        $l.Start(); $l.Stop(); return $true
    } catch { return $false }
}

function Start-Ssh([string[]]$Forwards) {
    $p = Start-Process ssh -ArgumentList ($SshOpts + $Forwards + $SshHost) -WindowStyle Hidden -PassThru
    $null = $p.Handle   # keeps ExitCode readable after exit
    return $p
}

function Get-HubToken {
    if ($env:CLAUDE_HUB_TOKEN) { return $env:CLAUDE_HUB_TOKEN }
    $t = ssh -o BatchMode=yes -o ConnectTimeout=5 $SshHost "cat ~/.config/claude-hub/token" 2>$null
    if ($LASTEXITCODE -eq 0 -and $t) { return ([string]$t).Trim() }
    return $null
}

$Main = $null
$Token = $null
$PeerProc = $null
$PeerRetryAt = Get-Date
$Registered = $false

function Test-Listening([int]$p) { -not (Test-PortFree $p) }

# Reverse-forward this laptop's hub to the host and register it there (see the top of the file).
function Update-Peer {
    if (-not $Peer) { return }
    $name, $p = $Peer -split ":", 2
    $p = [int]$p
    if (-not (Test-Listening $p)) { return }
    if (-not $script:PeerProc -or $script:PeerProc.HasExited) {
        # It exited: the host may still hold the port from the last connection, so wait a little.
        if ($script:PeerProc) { $script:PeerProc = $null; $script:PeerRetryAt = (Get-Date).AddSeconds(10) }
        if ((Get-Date) -lt $script:PeerRetryAt) { return }
        $script:PeerProc = Start-Ssh @("-R", "127.0.0.1:${p}:127.0.0.1:${p}")
        $script:Registered = $false
    }
    if ($script:Registered -or -not $script:Token) { return }
    $own = Get-Content (Join-Path $env:USERPROFILE ".config\claude-hub\token") -ErrorAction SilentlyContinue
    if (-not $own) { return }
    try {
        $body = @{ name = $name; port = $p; token = ([string]$own).Trim() } | ConvertTo-Json -Compress
        Invoke-RestMethod -Method Post -Uri "http://127.0.0.1:${Port}/api/peers" -Headers @{ Authorization = "Bearer $($script:Token)" } `
            -ContentType "application/json" -Body $body -TimeoutSec 5 | Out-Null
        $script:Registered = $true
    } catch { }
}
$Fwd = @{}   # port -> @{ Proc; State; Detail; RetryAt }

# Start, check and stop the per-port forwards so they match the hub's wanted list.
function Update-Forwards([int[]]$Wanted) {
    foreach ($p in @($Fwd.Keys)) {
        if ($Wanted -notcontains $p) {
            $f = $Fwd[$p]
            if ($f.Proc -and -not $f.Proc.HasExited) { Stop-Process -Id $f.Proc.Id -Force -ErrorAction SilentlyContinue }
            $Fwd.Remove($p)
        }
    }
    $now = Get-Date
    foreach ($p in $Wanted) {
        $f = $Fwd[$p]
        if (-not $f) { $f = @{ Proc = $null; State = "pending"; Detail = ""; RetryAt = $now }; $Fwd[$p] = $f }
        if ($f.Proc) {
            if (-not $f.Proc.HasExited) {
                # Up once ssh has bound the local port (after connecting and logging in).
                if (Test-PortFree $p) { $f.State = "starting" } else { $f.State = "active" }
                $f.Detail = ""
                continue
            }
            $f.State = "failed"; $f.Detail = "ssh exited ($($f.Proc.ExitCode))"
            $f.Proc = $null; $f.RetryAt = $now.AddSeconds(10)
        }
        if ($now -lt $f.RetryAt) { continue }
        if (-not (Test-PortFree $p)) {
            $f.State = "busy"; $f.Detail = "localhost:$p is in use on the laptop"; $f.RetryAt = $now.AddSeconds(5)
            continue
        }
        $f.Proc = Start-Ssh @("-L", "${p}:127.0.0.1:${p}")
        $f.State = "starting"; $f.Detail = ""
    }
}

try {
    while ($true) {
        if (-not $Main -or $Main.HasExited) {
            $bind = if ($Lan) { "0.0.0.0:" } else { "" }
            $forwards = @("-L", "${bind}${Port}:127.0.0.1:${Port}")
            # Only when free, so a busy port 80 (IIS etc.) never breaks the main forward.
            if ($WebPort -gt 0 -and (Test-PortFree $WebPort)) {
                $forwards += @("-L", "127.0.0.1:${WebPort}:127.0.0.1:${Port}")
            }
            $Main = Start-Ssh $forwards
        }
        if (-not $Token) { $Token = Get-HubToken }
        Update-Peer
        if ($Token) {
            $report = ($Fwd.GetEnumerator() | ForEach-Object { "$($_.Key) $($_.Value.State) $($_.Value.Detail)" }) -join "`n"
            try {
                $resp = Invoke-RestMethod -Method Post -Uri "http://127.0.0.1:${Port}/api/forwards/sync" `
                    -Headers @{ Authorization = "Bearer $Token" } -ContentType "text/plain" -Body $report -TimeoutSec 5
                Update-Forwards @(([string]$resp -split "`n") | Where-Object { $_ -match '^\d+$' } | ForEach-Object { [int]$_ })
            } catch {
                # Hub unreachable (tunnel reconnecting): keep the forwards as they are.
                if ($_.Exception.Response -and [int]$_.Exception.Response.StatusCode -eq 401) { $Token = $null }
            }
        }
        Start-Sleep -Seconds $PollSeconds
    }
} finally {
    foreach ($f in $Fwd.Values) { if ($f.Proc -and -not $f.Proc.HasExited) { Stop-Process -Id $f.Proc.Id -Force -ErrorAction SilentlyContinue } }
    if ($PeerProc -and -not $PeerProc.HasExited) { Stop-Process -Id $PeerProc.Id -Force -ErrorAction SilentlyContinue }
    if ($Main -and -not $Main.HasExited) { Stop-Process -Id $Main.Id -Force -ErrorAction SilentlyContinue }
}
