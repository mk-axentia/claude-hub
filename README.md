# claude-hub

Persistent Claude Code and shell sessions on this machine, used from a browser on
your laptop. The laptop is only a viewer: switching Wi-Fi/ethernet, sleeping or
closing the browser does not affect the sessions; reopen the page and they are there.

## How it works

- `claude-hub serve` (systemd user service `claude-hub`) listens on
  `127.0.0.1:1820` only. Reach it through an SSH tunnel.
- Sessions live in a private tmux server (`tmux -L claude-hub`, config generated in
  `~/.config/claude-hub/tmux.conf`). You never use tmux directly. The service uses
  `KillMode=process`, so restarting or upgrading the hub keeps the sessions.
- Each browser tab attaches one tmux client per open session over a WebSocket
  (xterm.js). Closing the tab only detaches.
- Claude sessions start with `--settings ~/.config/claude-hub/hooks.json`; the hooks
  call `claude-hub hook <event>`, which stores status (working / waiting / idle) and the
  Claude session id on the tmux session. Your own settings and hooks still apply.
- Sessions start via `fish -l`, so they get your normal environment (ssh-agent, PATH).
- When a Claude session ends (or the machine reboots) it moves to **Ended** with a
  Resume button (`claude --resume <id>` in the same directory).

## Browser

- Sidebar: Claude sessions and shells with live status. Orange = needs permission,
  green = done/your turn, blue pulse = working. Desktop notification when a session
  in the background finishes or needs you.
- `+ Claude` / `+ Shell`: pick directory, optional name, and for Claude a new,
  continued or older conversation to resume.
- Keys: Alt+1‥9 switch, Alt+Shift+↑/↓ previous/next, Alt+Shift+N new Claude,
  Alt+Shift+T new shell, Shift+Enter newline in Claude, Ctrl+V paste,
  Ctrl+C copies when text is selected, Ctrl+= / Ctrl+- font size. Double-click a name
  to rename it. Mouse wheel scrolls back (tmux); drag selects and copies to the
  laptop clipboard; Shift+drag uses the browser's own selection.
- Files: paths to images/PDF/HTML/video printed in a terminal are clickable and open
  in the preview panel. `claude-hub open <file>` shows a file from any shell; Claude
  sessions started by the hub are told to use it. Paste or drop a file (e.g. a
  screenshot) into the page to upload it to `~/.cache/claude-hub/uploads/` and
  insert its path. Claude Code then attaches it like a dropped image.

## Laptop setup

1. Start the tunnel and keep it running (it reconnects by itself):
   - Windows: `deploy/hub-tunnel.ps1` (see the autostart note in the file)
   - Linux/WSL/macOS: `deploy/hub-tunnel.sh`
2. Once: on kallerx run `claude-hub url` and open the printed link on the laptop.
   That sets a login cookie; afterwards just open `http://localhost:1820`.
   The token is in `~/.config/claude-hub/token` (delete it and restart the
   service to rotate).

## CLI

```
claude-hub ls                   list sessions
claude-hub attach <name|id>     attach in a terminal (e.g. over plain ssh)
claude-hub new [claude|shell] [dir]
claude-hub open <file>          show a file in the browser preview
```

## Security

The page gives a full shell as you. It binds to localhost, needs the token cookie,
rejects non-localhost `Host` headers (DNS rebinding) and cross-origin requests, and
serves previewed files with `Content-Security-Policy: sandbox` so an HTML/SVG file
cannot call the API. Do not expose port 1820 on the LAN.

## Development

```
cargo build --release
install -m755 target/release/claude-hub ~/.local/bin/claude-hub.new && mv ~/.local/bin/claude-hub.new ~/.local/bin/claude-hub
systemctl --user restart claude-hub     # sessions survive
```

Set `CLAUDE_HUB_STATIC=$PWD/static` to serve the frontend from disk instead of the
embedded copy, and `CLAUDE_HUB_PORT` for a test instance.
