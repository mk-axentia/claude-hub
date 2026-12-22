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
  Alt+Enter new Claude right away (current folder), Alt+N new Claude (dialog), Alt+Backspace close session,
  Alt+T new shell, Alt+F files, Alt+D TODOs, Alt+J next session waiting for you,
  Alt+A toggle Auto-next, Ctrl+` session shell, Shift+Enter newline in Claude, Ctrl+V paste,
  Ctrl+C copies when text is selected, Ctrl+= / Ctrl+- font size. Double-click a name
  to rename it. Mouse wheel scrolls back (tmux); drag selects and copies to the
  laptop clipboard; Shift+drag uses the browser's own selection.
- Prompt box: Claude sessions have a text box under the terminal (not on touch devices, which
  have the compose bar). Enter sends, Shift+Enter is a newline, pasted or dropped files become
  attachments, and there are buttons for the permission mode and for stopping Claude. Each
  session keeps its own unsent text. Claude Code's suggested next prompt shows as grey
  text in the empty box; Tab or → fills it in. Questions and permissions are still answered in the
  terminal; meanwhile Enter in the box does not send. `/` or `!` as first character continues in
  the terminal. Alt+K moves between box and terminal, Alt+Shift+K hides the box.
- Chat view: a Claude session's conversation as formatted text over its terminal, read from
  Claude Code's transcript (`src/chat.rs`): messages, answers, and tool calls folded into one
  line. Text shows per finished block, not word by word. The terminal shows below it while
  Claude asks something, or on Alt+K, `/` and `!`. Alt+L switches to the terminal only. A
  new session shows its terminal until Claude Code is ready for the first message. After a rewind the undone messages remain
  in the chat, as they do in the transcript.
- Session shell: Ctrl+` (or `>_` on a Claude session in the sidebar) opens a shell
  drawer under that Claude session, started in its directory. Each Claude session
  has its own; Ctrl+` again focuses it / closes the drawer (the shell keeps running).
  It is not listed with the other shells and is closed when its Claude session ends.
- Copy popups (`claude-hub copy`): shown right away only from the session you are on. One
  from another session waits there (orange ⧉ next to its name) and opens when you switch to
  it. The last 20 per session are listed under the current session in the sidebar; click one
  to open it again.
- Files: paths to images, PDF, HTML, Markdown, text/code, JSON, CSV/TSV, audio and
  video printed in a terminal are clickable and open in the preview panel (Markdown
  and text are rendered server-side). `claude-hub open <file|dir>` shows a file or a
  folder from any shell; Claude sessions started by the hub are told to use it.
- Editor: **Edit** on a text file's preview (side panel or Files page) swaps it for Monaco,
  VS Code's editor (loaded from cdn.jsdelivr.net on first use). Ctrl+S saves (JSON is formatted
  first); saving refuses to overwrite a file that changed on disk since it was opened (e.g. by
  Claude) unless you confirm. JSON gets syntax checks, a **Sort keys** action, and validation
  against its `"$schema"` (fetched by the hub, as most schema hosts send no CORS headers).
  Unsaved edits survive switching sessions/panels; leaving the page warns. **New file** (Alt+C,
  sidebar) asks for a format and name and opens a draft kept in `~/.cache/claude-hub/scratch`
  (saved as you type) until Ctrl+S asks where to save it. `claude-hub edit <file>` opens a file
  in the editor from any shell (creating it if missing); Claude sessions are told to use it.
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
- Files page (sidebar item above Pull requests, Alt+F): full-screen folder browser like
  the PR page, starts at the current session's directory; clicking a file goes back to
  the session and previews it in its side panel. **VS Code** opens a folder/file on the laptop via Remote-SSH
  (`vscode://vscode-remote/ssh-remote+<host>/path`; host defaults to this machine's
  hostname, Shift+click the button to change it; with `CLAUDE_HUB_ACCESS=local` it opens
  the path on this machine instead). `claude-hub code [dir]` asks the
  browser to do the same (asks with a button if the browser blocks the launch). Paste or drop a file (e.g. a
  screenshot) into the page to upload it to `~/.cache/claude-hub/uploads/` and
  insert its path. Claude Code then attaches it like a dropped image.
- Pull requests (bottom of the sidebar, Alt+P): full-screen page of open PRs you
  authored (**Mine**) and review (**To review**: GitHub review requested from / reviewed by
  you, Azure DevOps you as reviewer; "your review" = still outstanding, counted in orange
  in the sidebar). Grouped by repo with draft/conflict tags, checks (GitHub) and review
  state. **Claude** starts a session about that PR: in its local checkout under `~` (or
  one level down), preferring a clone/worktree on the PR branch, with the PR (URL,
  branch, your role, which CLI to use) appended to the system prompt and added to the
  session's links. **↪ name** jumps to a live session that already has the PR in its
  links. GitHub comes from `gh`, Azure DevOps from `az repos pr list --creator/--reviewer
  <az account>` per organisation in `CLAUDE_HUB_ADO_ORGS` (comma-separated names or URLs;
  default: the `az devops configure` organisation). An organisation in another Entra tenant
  than your az account is read with a token from that tenant (needs `az login --tenant <id>`
  once). A source that fails (e.g. expired
  PAT) shows its error above the list. Refreshed every 2 min; ⟳ refreshes now.
- Work items (sidebar, Alt+I): open Azure DevOps work items assigned to you (`az boards query`,
  same organisations as the PR page), grouped by state, with type, iteration and last change.
  States such as Closed, Done, Resolved and Rejected are left out. **Claude** starts a session
  with the work item in its system prompt and its link under the session in the sidebar (📋).
- TODOs (sidebar, Alt+D): your own list. Type one and press Enter; the folder next to it is where
  its Claude sessions start (default: the current session's). Click a TODO to edit it or add notes,
  tick it off with the box (Space). **Remind** sets a time: when it has passed, the hub chimes and
  shows a message, plus a desktop notification when its window is not in focus. That needs a hub
  window open somewhere; otherwise it comes when you next open one. **Resolve** starts a Claude session that gets going on it with
  the text and notes as its first message; **Chat** starts one that has the TODO in its system
  prompt and waits for you. **↪ name** jumps to a live session started from it, **Resume** reopens
  the last one when it has ended. Kept in `~/.local/state/claude-hub/todos.json` on the front hub
  (`src/todos.rs`); do not put passwords or other secrets in it.
- **Ports** (Alt+O, sidebar bottom): the host's TCP listeners on loopback/all
  interfaces (`ss -ltnp`), those started from a hub session first (by process tree,
  or the inherited `HUB_ID` for detached background servers) with **↪ name** to the
  session. **Open ↗** (or type a port) opens `http://<port>.<hub name>/` (e.g.
  `http://4200.claude.localhost/`, `http://4200.localhost:1820/`), which the
  hub proxies to `localhost:<port>`: browsers send every `*.localhost` name to
  loopback, i.e. into the existing tunnel, so no extra SSH forward is needed. HTTP and
  websockets (dev-server HMR); HTTPS servers (`ng serve --ssl`) are detected and
  spoken to with unverified TLS. The upstream sees `Host: localhost:<port>`, redirects
  to it are rewritten back. Plain TCP (databases, MQTT) is not proxied.

## Laptop setup

1. Start the tunnel and keep it running (it reconnects by itself):
   - Windows: `deploy/hub-tunnel.ps1` (see the autostart note in the file). Also
     forwards laptop port 80 when it is free, for `http://claude.localhost`.
   - Linux/WSL/macOS: `deploy/hub-tunnel.sh [host] [port] [extra local port]`
2. Once per address: on kallerx run `claude-hub url` and open the printed link on the
   laptop. It defaults to `http://claude.localhost` (override with an argument or
   `CLAUDE_HUB_URL`); the `localhost:1820` link is printed below it as a fallback. That sets a
   login cookie; afterwards just open `http://claude.localhost` or
   `http://localhost:1820`. Any `*.localhost` name works without a hosts file entry
   (browsers resolve them to loopback) and stays a secure context, so notifications,
   PWA and clipboard keep working; each name is its own origin (own login, settings).
   The token is in `~/.config/claude-hub/token` (delete it and restart the
   service to rotate).

## CLI

```
claude-hub ls                   list sessions
claude-hub attach <name|id>     attach in a terminal (e.g. over plain ssh)
claude-hub new [claude|shell] [dir]
claude-hub open <file|dir>      show a file in the preview / a folder on the Files page
claude-hub edit <file>          open a file in the browser's editor (created if missing)
claude-hub code [dir]           open in VS Code on the laptop (Remote-SSH, or locally)
claude-hub copy [file]          pop up text (file or stdin) with a Copy button
```

## Security

The page gives a full shell as you. It binds to localhost, needs the token cookie,
rejects non-localhost `Host` headers (DNS rebinding) and cross-origin requests, and
serves previewed files with `Content-Security-Policy: sandbox` so an HTML/SVG file
cannot call the API (PDFs excepted: Chrome's viewer refuses to run sandboxed).
The editor writes files through `PUT /api/edit` (same login, any path you can write, like the
shell); `DELETE /api/edit` only removes drafts in the scratch folder. `/api/schema` fetches
https URLs only (for `$schema`).
Rendered previews (`/api/view`) allow no scripts at all. The web manifest, service
worker and icons are served without login; they contain nothing private. The hub accepts `localhost` and `*.localhost` host names only. Opened
ports (`<port>.<name>.localhost`) need their own cookie, set from the link on the Ports page
(key in `~/.config/claude-hub/proxy-key`, never the access token; the cookie is
stripped before forwarding), and accept requests only from the hub's or other opened
ports' origins. Do not expose port 1820 on the LAN.

## SSH or local

`CLAUDE_HUB_ACCESS` says where the browser runs:

- `ssh` (default on Linux): on another machine, through the SSH tunnel above. `claude-hub url`
  prints `http://claude.localhost`, VS Code buttons use Remote-SSH, and Claude sessions are told
  the user cannot see this host's files directly.
- `local` (default on Windows): on the hub's own machine. `claude-hub url` prints
  `http://localhost:1820`, VS Code opens paths locally (`vscode://file/...`).

Everything else (sessions, PR page, ports, previews) works the same either way. Set it in the
service environment, or in `~/.config/claude-hub/env` (see below).

## Windows (run on your own PC)

The same hub also runs natively on Windows, for use in a browser on the same machine (no SSH
tunnel). Differences from Linux:

- No tmux: each session runs in its own small holder process (`claude-hub host <id>`) that owns
  the terminal (ConPTY) and keeps recent output, replayed when a browser attaches. Holders
  outlive the server, so restarting or upgrading the hub keeps the sessions; they end on logoff
  or reboot (Claude sessions then show up under **Ended** with Resume).
- Shells are Windows PowerShell (`CLAUDE_HUB_SHELL` to change). Claude starts as `claude.exe`
  directly, with the same hooks.
- Repos are looked up under `CLAUDE_HUB_ROOTS` (`;`-separated, default your user folder) for the
  new-session suggestions and the PR page's checkouts; the first root is the default folder.
- `CLAUDE_HUB_ACCESS` defaults to `local`; set it to `ssh` to use the hub from another machine
  through an SSH tunnel (OpenSSH server on Windows). `claude-hub attach` is not available; use
  the browser.

Install (Rust needed) and start at logon as the scheduled task `claude-hub`:

```
powershell -NoProfile -File deploy\install-windows.ps1
```

It builds the release exe, copies it to `%LOCALAPPDATA%\claude-hub`, adds that folder to your
PATH, registers and starts the task and prints the sign-in link; afterwards open
`http://localhost:1820`. Run it again to upgrade. Settings that the task cannot pass as
environment variables go in `~/.config/claude-hub/env`, one `KEY=value` per line, e.g.
`CLAUDE_HUB_ROOTS=C:\repo` or `CLAUDE_HUB_ADO_ORGS=myorg`.

On the PR page, **Review** starts a Claude session that runs `/code-review` on the PR in its
local checkout. It does not pass `--comment`, so nothing is posted to the PR.

## Several machines in one hub

One hub (the *front*, e.g. kallerx) can also show the sessions of other hubs (*peers*: the
laptop's Windows hub, a hub in WSL). Peer sessions are listed with a machine tag (e.g.
`laptop`), and status, notifications, Auto-next, Alt+J, previews, Files, uploads, copy popups and
VS Code buttons work on them as on local ones. The new-session dialog gets a **Machine** choice
(default: the current session's). PRs, work items, TODOs and Ports stay the front's own.

- The front follows each peer's event stream and merges its state, with session ids
  `<peer>:<id>`. Requests for such a session, or with `?hub=<peer>`, are forwarded to the peer
  with the peer's token (src/peers.rs). The browser only ever talks to the front.
- Peers are reached on the front's loopback, through a reverse forward from the laptop's
  tunnel script, and are kept in `~/.config/claude-hub/peers.json` (mode 600, holds their
  tokens) on the front. `POST /api/peers {name, port, token}` adds or updates one; the
  tunnel scripts call it. While a peer is unreachable its sessions are hidden and it is listed
  as offline in the sidebar; they come back when it reconnects (the sessions keep running there).
- Setup: run the peer hub on a port other than 1820 (the tunnel's), e.g. `CLAUDE_HUB_PORT=1830`
  in `~/.config/claude-hub/env` on Windows and 1831 in WSL. Then add it to the tunnel:
  - Windows: `hub-tunnel.ps1 -Peer laptop:1830` (also in the autostart shortcut).
  - WSL with mirrored networking, next to the Windows tunnel:
    `CLAUDE_HUB_PEER=wsl:1831 CLAUDE_HUB_PEER_ONLY=1 deploy/hub-tunnel.sh`.
  The same port number is used on the front (it must be free there).
- Security: the front holds the peers' tokens, so whoever can use the front can use the peers too
  (a full shell on the laptop). Remove a peer by deleting it from `peers.json` and restarting
  the front.

## Development

```
cargo build --release     # needs Rust >= 1.85 (edition 2024); on kallerx use the rustup stable toolchain
install -m755 target/release/claude-hub ~/.local/bin/claude-hub.new && mv ~/.local/bin/claude-hub.new ~/.local/bin/claude-hub
systemctl --user restart claude-hub     # sessions survive
```

Set `CLAUDE_HUB_STATIC=$PWD/static` to serve the frontend from disk instead of the
embedded copy, and `CLAUDE_HUB_PORT` for a test instance.
