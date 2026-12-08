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
- A Claude session that has waited on you (finished, question, permission) for more
  than 4 hours is closed and moves to Ended. Sessions still working and shells are
  never closed. `CLAUDE_HUB_IDLE_HOURS` in the service changes the limit (0 = off).

## Browser

- Installable as an app (Chrome/Edge: install icon in the address bar) with its own
  window and taskbar badge.
- Sidebar: Claude sessions and shells with live status. Orange = needs you
  (permission, question or plan approval), green = done/your turn, blue pulse =
  working. **Auto-next** (sidebar toggle): after you answer the session you are in,
  jump to the session that has waited longest for you. Desktop notification when a session finishes or needs you and the window
  is not focused (only while the page/app window is open; no web push).
- `+ Claude` / `+ Shell`: pick directory, optional name, and for Claude a new,
  continued or older conversation to resume.
- Keys (F1 or the sidebar button shows them all): Alt+1‥9 switch, Alt+↑/↓ previous/next,
  Alt+Enter new Claude right away (current folder), Alt+Shift+N new Claude (dialog), Alt+Backspace close session,
  Alt+Shift+T new shell, Alt+Shift+F files, Alt+Shift+J next session waiting for you,
  Alt+Shift+A toggle Auto-next, Ctrl+` session shell, Shift+Enter newline in Claude, Ctrl+V paste,
  Ctrl+C copies when text is selected, Ctrl+= / Ctrl+- font size. Double-click a name
  to rename it. Mouse wheel scrolls back (tmux); drag selects and copies to the
  laptop clipboard; Shift+drag uses the browser's own selection.
- Session shell: Ctrl+` (or `>_` on a Claude session in the sidebar) opens a shell
  drawer under that Claude session, started in its directory. Each Claude session
  has its own; Ctrl+` again focuses it / closes the drawer (the shell keeps running).
  It is not listed with the other shells and is closed when its Claude session ends.
- Files: paths to images, PDF, HTML, Markdown, text/code, JSON, CSV/TSV, audio and
  video printed in a terminal are clickable and open in the preview panel (Markdown
  and text are rendered server-side). `claude-hub open <file|dir>` shows a file or a
  folder from any shell; Claude sessions started by the hub are told to use it.
- The side panel is per session: each session keeps its own preview, history and
  folder, restored when you switch to it or reload the page. A file shown from a
  session you are not looking at waits there instead of popping up. **☰** in the
  Preview tab lists everything shown in that session (kept until it ends).
- The current session's shown files are also listed under it in the sidebar, and
  so are the pull requests worked on in it: GitHub or Azure DevOps PR links in the
  output of a command acting on a PR (`gh pr create|view|edit|merge|comment|review…`,
  `az repos pr create|show|update…`, or a `*pull_request*` MCP tool other than list/search)
  are picked up by the PostToolUse hook, and so are GitHub PRs named in the command itself
  (`gh pr <verb> <n> [-R owner/repo]`, repo otherwise from the origin remote of the
  directory it runs in, or `gh api …repos/<o>/<r>/pulls/<n>…`). So are claude.ai artifacts published from the
  session (Artifact tool `publish`, Claude Docs `batch`/`update`), labelled with the
  page's `<title>`. Stored on the session as `@hub_links` (tab-separated `<url> <title>`,
  last 30). Listings and searches are ignored. Other sessions show a 📎/🔀/✦ count.
- Files tab: browse folders (starts at the current session's directory), click to
  preview. **VS Code** opens a folder/file on the laptop via Remote-SSH
  (`vscode://vscode-remote/ssh-remote+<host>/path`; host defaults to this machine's
  hostname, Shift+click the button to change it). `claude-hub code [dir]` asks the
  browser to do the same (asks with a button if the browser blocks the launch). Paste or drop a file (e.g. a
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
claude-hub open <file|dir>      show a file in the preview / a folder in the file browser
claude-hub code [dir]           open in VS Code on the laptop (Remote-SSH)
claude-hub copy [file]          pop up text (file or stdin) with a Copy button
```

## Security

The page gives a full shell as you. It binds to localhost, needs the token cookie,
rejects non-localhost `Host` headers (DNS rebinding) and cross-origin requests, and
serves previewed files with `Content-Security-Policy: sandbox` so an HTML/SVG file
cannot call the API (PDFs excepted: Chrome's viewer refuses to run sandboxed).
Rendered previews (`/api/view`) allow no scripts at all. The web manifest, service
worker and icons are served without login; they contain nothing private. Do not expose port 1820 on the LAN.

## Development

```
cargo build --release     # needs Rust >= 1.85 (edition 2024); on kallerx use the rustup stable toolchain
install -m755 target/release/claude-hub ~/.local/bin/claude-hub.new && mv ~/.local/bin/claude-hub.new ~/.local/bin/claude-hub
systemctl --user restart claude-hub     # sessions survive
```

Set `CLAUDE_HUB_STATIC=$PWD/static` to serve the frontend from disk instead of the
embedded copy, and `CLAUDE_HUB_PORT` for a test instance.
