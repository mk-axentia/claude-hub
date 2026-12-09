#!/usr/bin/env bash
# Same as hub-tunnel.ps1 for Linux/WSL/macOS laptops. Optional third argument: an extra
# local port, e.g. 80 for http://claude.localhost (ports below 1024 need privileges here).
# Also runs the forwards requested on the hub's Ports page; the hub token comes from
# $CLAUDE_HUB_TOKEN or is read from the host over ssh.
#
# A hub running here too (e.g. in WSL) can show up in the host's hub: CLAUDE_HUB_PEER=<name>:<port>
# (its CLAUDE_HUB_PORT, not 1820) reverse-forwards the same port on the host to it and registers
# it there with this machine's hub token. With CLAUDE_HUB_PEER_ONLY=1 the script does only that,
# e.g. in WSL with mirrored networking next to hub-tunnel.ps1, which already forwards the hub:
#   CLAUDE_HUB_PEER=wsl:1831 CLAUDE_HUB_PEER_ONLY=1 deploy/hub-tunnel.sh
HOST=${1:-kallerx}; PORT=${2:-1820}; WEB=${3:-}; POLL=3
OPTS=(-N -o BatchMode=yes -o ServerAliveInterval=5 -o ServerAliveCountMax=2
      -o ExitOnForwardFailure=yes -o ConnectTimeout=5)
DIR=$(mktemp -d)
cleanup() { for f in "$DIR"/*.pid; do [ -f "$f" ] && kill "$(cat "$f")" 2>/dev/null; done; rm -rf "$DIR"; }
trap 'cleanup; exit' INT TERM
trap cleanup EXIT

listening() { (exec 3<>"/dev/tcp/127.0.0.1/$1") 2>/dev/null; }
alive() { [ -f "$DIR/$1.pid" ] && kill -0 "$(cat "$DIR/$1.pid")" 2>/dev/null; }
start() { local name=$1; shift; ssh "${OPTS[@]}" "$@" "$HOST" </dev/null & echo $! >"$DIR/$name.pid"; }

# Start, check and stop the per-port forwards so they match the wanted ports ($@).
update() {
  local wanted=" $* " now p f
  now=$(date +%s)
  for f in "$DIR"/[0-9]*.state; do
    [ -f "$f" ] || continue
    p=$(basename "$f" .state)
    case $wanted in *" $p "*) ;; *) alive "$p" && kill "$(cat "$DIR/$p.pid")"; rm -f "$DIR/$p".* ;; esac
  done
  for p in "$@"; do
    [ -f "$DIR/$p.state" ] || echo pending >"$DIR/$p.state"
    if [ -f "$DIR/$p.pid" ]; then
      if alive "$p"; then
        # Up once ssh has bound the local port (after connecting and logging in). Probed only
        # until then: each probe is a connection through the forward to the dev server.
        grep -q '^active' "$DIR/$p.state" || if listening "$p"; then echo active; else echo starting; fi >"$DIR/$p.state"
        continue
      fi
      wait "$(cat "$DIR/$p.pid")"; echo "failed ssh exited ($?)" >"$DIR/$p.state"
      rm -f "$DIR/$p.pid"; echo $((now + 10)) >"$DIR/$p.retry"
    fi
    [ "$now" -lt "$(cat "$DIR/$p.retry" 2>/dev/null || echo 0)" ] && continue
    if listening "$p"; then
      echo "busy localhost:$p is in use on the laptop" >"$DIR/$p.state"; echo $((now + 5)) >"$DIR/$p.retry"
      continue
    fi
    start "$p" -L "$p:127.0.0.1:$p"; echo starting >"$DIR/$p.state"
  done
}

report() { for f in "$DIR"/[0-9]*.state; do [ -f "$f" ] && echo "$(basename "$f" .state) $(cat "$f")"; done; }

PEER=${CLAUDE_HUB_PEER:-}; PEER_ONLY=${CLAUDE_HUB_PEER_ONLY:-}
PEER_NAME=${PEER%%:*}; PEER_PORT=${PEER##*:}; REGISTERED=; PEER_RETRY=0

# Reverse-forward the local hub to the host and register it there (see the top of the file).
peer() {
  [ -n "$PEER" ] && listening "$PEER_PORT" || return
  if ! alive peer; then
    # It exited: the host may still hold the port from the last connection, so wait a little.
    if [ -f "$DIR/peer.pid" ]; then rm -f "$DIR/peer.pid"; PEER_RETRY=$(( $(date +%s) + 10 )); fi
    [ "$(date +%s)" -lt "$PEER_RETRY" ] && return
    start peer -R "127.0.0.1:$PEER_PORT:127.0.0.1:$PEER_PORT"; REGISTERED=
  fi
  [ -n "$REGISTERED" ] || [ -z "$TOKEN" ] && return
  local own; own=$(cat ~/.config/claude-hub/token 2>/dev/null) || return
  code=$(printf '{"name":"%s","port":%s,"token":"%s"}' "$PEER_NAME" "$PEER_PORT" "$own" | curl -sS -m 5 -o /dev/null -w '%{http_code}' \
    -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' --data-binary @- "http://127.0.0.1:$PORT/api/peers" 2>/dev/null)
  [ "$code" = 204 ] && REGISTERED=1
}

TOKEN=${CLAUDE_HUB_TOKEN:-}
while :; do
  [ -n "$TOKEN" ] || TOKEN=$(ssh -o BatchMode=yes -o ConnectTimeout=5 "$HOST" 'cat ~/.config/claude-hub/token' 2>/dev/null)
  peer
  if [ -n "$PEER_ONLY" ]; then sleep "$POLL"; continue; fi
  if ! alive main; then
    set -- -L "$PORT:127.0.0.1:$PORT"
    [ -n "$WEB" ] && set -- "$@" -L "127.0.0.1:$WEB:127.0.0.1:$PORT"
    start main "$@"
  fi
  if [ -n "$TOKEN" ]; then
    code=$(report | curl -sS -m 5 -o "$DIR/resp" -w '%{http_code}' -H "Authorization: Bearer $TOKEN" \
      -H 'Content-Type: text/plain' --data-binary @- "http://127.0.0.1:$PORT/api/forwards/sync" 2>/dev/null)
    case $code in
      200) update $(grep -E '^[0-9]+$' "$DIR/resp") ;;
      401) TOKEN= ;;
    esac  # anything else: hub unreachable (tunnel reconnecting), keep the forwards as they are
  fi
  sleep "$POLL"
done
