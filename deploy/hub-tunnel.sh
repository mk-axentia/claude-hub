#!/bin/sh
# Same as hub-tunnel.ps1 for Linux/WSL/macOS laptops. Optional third argument: an extra
# local port, e.g. 80 for http://claude.localhost (ports below 1024 need privileges here).
HOST=${1:-kallerx}; PORT=${2:-1820}; WEB=${3:-}
while :; do
  set -- -L "$PORT:127.0.0.1:$PORT"
  [ -n "$WEB" ] && set -- "$@" -L "127.0.0.1:$WEB:127.0.0.1:$PORT"
  ssh -N -o BatchMode=yes -o ServerAliveInterval=5 -o ServerAliveCountMax=2 \
      -o ExitOnForwardFailure=yes -o ConnectTimeout=5 "$@" "$HOST"
  sleep 2
done
