#!/bin/sh
# Same as hub-tunnel.ps1 for Linux/WSL/macOS laptops.
HOST=${1:-kallerx}; PORT=${2:-1820}
while :; do
  ssh -N -o BatchMode=yes -o ServerAliveInterval=5 -o ServerAliveCountMax=2 \
      -o ExitOnForwardFailure=yes -o ConnectTimeout=5 -L "$PORT:127.0.0.1:$PORT" "$HOST"
  sleep 2
done
