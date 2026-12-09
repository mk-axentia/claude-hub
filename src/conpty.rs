//! Windows session backend, standing in for `tmux.rs` (same public API, loaded under the
//! same module name). Windows has no tmux, so each session gets its own holder process
//! (`claude-hub host <id>`) that owns the ConPTY and the program in it, keeps recent output
//! to replay to browsers that attach later, and outlives restarts of the hub.
//!
//! Each live session is a folder under `paths::sessions_dir()`: `meta.json` (how to start
//! it), one file per option (`@hub_status`, ...; written by the hub and by Claude hooks),
//! and what the holder reports (`holder.pid`, `child.pid`, `port`, `title`, `activity`).
//! The holder deletes the folder when the program exits.
//!
//! Browser terminals reach the holder over a loopback TCP connection that starts with the
//! hub's access token, then carries frames: `[kind u8][len u32 LE][payload]`.

use crate::paths;
use anyhow::Context;
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use serde::{Deserialize, Serialize};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

/// Holder -> client: program output.
const OUTPUT: u8 = 1;
/// Client -> holder: keyboard input.
const INPUT: u8 = 1;
/// Client -> holder: `[cols u16][rows u16]`.
const RESIZE: u8 = 2;
/// Client -> holder: end the session.
const KILL: u8 = 3;

/// Output kept for browsers that attach later.
const REPLAY: usize = 2 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct Meta {
    kind: String,
    cwd: String,
    created: u64,
    program: String,
    args: Vec<String>,
    env: Vec<(String, String)>,
}

fn dir(id: &str) -> PathBuf {
    paths::sessions_dir().join(id)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 16 && id.chars().all(|c| c.is_ascii_alphanumeric())
}

/// Write the Claude hooks settings and the sessions folder.
pub fn init() -> anyhow::Result<()> {
    std::fs::create_dir_all(paths::config_dir())?;
    std::fs::create_dir_all(paths::sessions_dir())?;
    std::fs::write(paths::hooks_settings(), hooks_settings()?)?;
    Ok(())
}

/// Claude Code settings passed with `--settings`; every hook reports to
/// `claude-hub hook <event>`, which records status in the session's folder.
fn hooks_settings() -> anyhow::Result<String> {
    let exe = paths::display(&std::env::current_exe()?);
    let mut hooks = serde_json::Map::new();
    for event in [
        "SessionStart",
        "UserPromptSubmit",
        "PreToolUse",
        "PostToolUse",
        "PermissionRequest",
        "Notification",
        "Stop",
        "SessionEnd",
    ] {
        // Runs in Git Bash or cmd alike; the hook prints nothing and never blocks Claude.
        let command = format!("\"{exe}\" hook {event}");
        let mut entry = serde_json::json!({ "hooks": [{ "type": "command", "command": command, "timeout": 5 }] });
        if matches!(event, "PreToolUse" | "PostToolUse" | "PermissionRequest") {
            entry["matcher"] = "*".into();
        }
        hooks.insert(event.into(), serde_json::Value::Array(vec![entry]));
    }
    Ok(serde_json::to_string_pretty(&serde_json::json!({ "hooks": hooks }))?)
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Link {
    pub url: String,
    pub title: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Live {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub status: String,
    pub since: u64,
    pub claude_sid: String,
    pub cwd: String,
    pub created: u64,
    pub attached: u32,
    pub command: String,
    pub title: String,
    pub activity: u64,
    pub reason: String,
    /// Claude session this shell belongs to (companion shell), if any.
    pub parent: String,
    /// Links worked on in this session (PRs, artifacts), oldest first.
    pub links: Vec<Link>,
}

fn read(id: &str, file: &str) -> String {
    std::fs::read_to_string(dir(id).join(file)).map(|s| s.trim().to_string()).unwrap_or_default()
}

pub fn list() -> Vec<Live> {
    let Ok(entries) = std::fs::read_dir(paths::sessions_dir()) else {
        return Vec::new();
    };
    let procs = win::processes();
    let num = |s: String| s.parse::<u64>().unwrap_or(0);
    let mut sessions = Vec::new();
    for e in entries.flatten() {
        let id = e.file_name().to_string_lossy().into_owned();
        let Ok(meta) = std::fs::read_to_string(e.path().join("meta.json")) else { continue };
        let Ok(meta) = serde_json::from_str::<Meta>(&meta) else { continue };
        let holder = num(read(&id, "holder.pid")) as u32;
        if holder == 0 {
            // Still starting; give up on holders that never came up.
            if now_ms().saturating_sub(meta.created) > 30_000 {
                let _ = std::fs::remove_dir_all(e.path());
            }
            continue;
        }
        if !win::alive(holder) {
            let _ = std::fs::remove_dir_all(e.path());
            continue;
        }
        let child = num(read(&id, "child.pid")) as u32;
        let shell = std::path::Path::new(&meta.program)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let kind = meta.kind.clone();
        let (status, command) = if kind == "shell" {
            match win::busy_child(&procs, child) {
                Some(c) => ("busy".to_string(), c),
                None => ("idle".to_string(), shell),
            }
        } else {
            let s = read(&id, "@hub_status");
            (if s.is_empty() { "starting".into() } else { s }, "claude".into())
        };
        let title = read(&id, "title");
        let auto = read(&id, "@hub_auto_name") == "1";
        let name = auto
            .then(|| crate::hook::name_from_title(&title))
            .flatten()
            .unwrap_or_else(|| read(&id, "@hub_name"));
        sessions.push(Live {
            name: if name.is_empty() { id.clone() } else { name },
            kind,
            status,
            since: num(read(&id, "@hub_since")),
            claude_sid: read(&id, "@claude_sid"),
            cwd: paths::tilde(&meta.cwd),
            created: meta.created,
            attached: num(read(&id, "attached")) as u32,
            command,
            title,
            activity: num(read(&id, "activity")),
            reason: read(&id, "@hub_reason"),
            parent: read(&id, "@hub_parent"),
            links: crate::hook::parse_links(&read(&id, "@hub_links"))
                .into_iter()
                .map(|(url, title)| Link { url, title })
                .collect(),
            id,
        });
    }
    sessions.sort_by_key(|s| s.created);
    sessions
}

/// (session id, pid of the program in it) for every session.
pub fn pane_pids() -> Vec<(String, u32)> {
    let Ok(entries) = std::fs::read_dir(paths::sessions_dir()) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|e| {
            let id = e.file_name().to_string_lossy().into_owned();
            let pid = read(&id, "child.pid").parse().ok()?;
            Some((id, pid))
        })
        .collect()
}

pub fn set_option(id: &str, key: &str, value: &str) -> anyhow::Result<()> {
    anyhow::ensure!(valid_id(id), "bad session id");
    let d = dir(id);
    anyhow::ensure!(d.is_dir(), "no session {id}");
    std::fs::write(d.join(key), value)?;
    Ok(())
}

pub fn get_option(id: &str, key: &str) -> String {
    if !valid_id(id) {
        return String::new();
    }
    std::fs::read_to_string(dir(id).join(key)).unwrap_or_default()
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Added to the system prompt of Claude sessions started by the hub.
const HUB_PROMPT: &str = "This session runs inside claude-hub: the user views it in a browser \
(often installed as an app) on this same Windows machine. To show the user a file, run \
`claude-hub open <path>`: it renders in their preview panel next to this session - images, PDF, \
HTML, Markdown (rendered), text/code/logs, JSON, CSV/TSV, audio and video. `claude-hub open <dir>` \
shows a directory on the Files page. When the user asks to open a repo or folder in VS Code, run \
`claude-hub code <dir>`. Whenever you give the user text to paste somewhere (a command, config, \
message), also pipe it to `claude-hub copy` (or `claude-hub copy <file>`): it pops up with a Copy \
button, since copying from the terminal is awkward. Files the user pastes or drops arrive under \
~/.cache/claude-hub/uploads/.";

pub enum Launch {
    Shell,
    /// `prompt` is appended to the hub's system prompt; `initial` (if any) is sent as the
    /// first user message.
    Claude { resume: Option<String>, cont: bool, prompt: String, initial: String },
}

pub fn new_session(launch: Launch, name: &str, cwd: &str) -> anyhow::Result<String> {
    let cwd = paths::expand(cwd);
    if !cwd.is_dir() {
        anyhow::bail!("not a directory: {}", cwd.display());
    }
    let cwd = std::path::absolute(&cwd)?;
    let id = format!("h{}", &paths::random_hex(3));
    let name: String = name.chars().filter(|c| !c.is_control()).take(60).collect();
    let (kind, program, args) = match launch {
        Launch::Shell => {
            let shell = std::env::var("CLAUDE_HUB_SHELL").unwrap_or_else(|_| "powershell.exe".into());
            let args = if shell.to_lowercase().contains("powershell") || shell.to_lowercase().contains("pwsh") {
                vec!["-NoLogo".to_string()]
            } else {
                vec![]
            };
            ("shell", shell, args)
        }
        Launch::Claude { resume, cont, prompt, initial } => {
            let mut args = vec![
                "--settings".to_string(),
                paths::display(&paths::hooks_settings()),
                "--append-system-prompt".into(),
                format!("{HUB_PROMPT}{prompt}"),
            ];
            if let Some(sid) = resume.filter(|s| !s.is_empty()) {
                args.extend(["--resume".into(), sid]);
            } else if cont {
                args.push("--continue".into());
            }
            if !initial.is_empty() {
                args.extend(["--".into(), initial]);
            }
            ("claude", "claude".to_string(), args)
        }
    };
    // `claude-hub` on PATH inside the session, for `claude-hub open` and friends.
    let exe_dir = std::env::current_exe()?.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    let path = format!("{};{}", exe_dir.display(), std::env::var("PATH").unwrap_or_default());
    let meta = Meta {
        kind: kind.into(),
        cwd: cwd.to_string_lossy().into_owned(),
        created: now_ms(),
        program,
        args,
        env: vec![
            ("HUB_ID".into(), id.clone()),
            ("PATH".into(), path),
            ("TERM".into(), "xterm-256color".into()),
            ("COLORTERM".into(), "truecolor".into()),
        ],
    };
    let d = dir(&id);
    std::fs::create_dir_all(&d)?;
    std::fs::write(d.join("meta.json"), serde_json::to_vec_pretty(&meta)?)?;
    let auto = name.trim().is_empty();
    let name = if auto {
        cwd.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| id.clone())
    } else {
        name
    };
    set_option(&id, "@hub_name", &name)?;
    if auto && kind == "claude" {
        set_option(&id, "@hub_auto_name", "1")?;
    }
    set_option(&id, "@hub_kind", kind)?;
    set_option(&id, "@hub_since", &now_ms().to_string())?;
    if let Err(e) = win::spawn_holder(&id) {
        let _ = std::fs::remove_dir_all(&d);
        return Err(e);
    }
    // Ready once the holder listens; the browser attaches right after this returns.
    for _ in 0..100 {
        if !read(&id, "port").is_empty() {
            return Ok(id);
        }
        if !d.exists() {
            anyhow::bail!("session ended right away: {} did not start", meta.program);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    anyhow::bail!("session holder did not start")
}

pub fn kill(id: &str) -> anyhow::Result<()> {
    anyhow::ensure!(valid_id(id), "bad session id");
    if let Ok(mut s) = connect(id) {
        if frame(&mut s, KILL, &[]).is_ok() {
            // The holder removes the folder once the program is gone.
            for _ in 0..40 {
                if !dir(id).exists() {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
    // Holder unreachable: end both processes ourselves.
    for file in ["child.pid", "holder.pid"] {
        if let Ok(pid) = read(id, file).parse() {
            win::terminate(pid);
        }
    }
    let _ = std::fs::remove_dir_all(dir(id));
    Ok(())
}

/// `claude-hub attach` needs a Unix terminal; on Windows use the browser.
pub fn exec_attach(_target: &str) -> anyhow::Error {
    anyhow::anyhow!("attach is not supported on Windows; open the session in the browser")
}

// ---------------------------------------------------------------- wire

fn frame(w: &mut impl Write, kind: u8, payload: &[u8]) -> std::io::Result<()> {
    let mut buf = Vec::with_capacity(5 + payload.len());
    buf.push(kind);
    buf.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    buf.extend_from_slice(payload);
    w.write_all(&buf)
}

fn read_frame(r: &mut impl Read) -> std::io::Result<(u8, Vec<u8>)> {
    let mut head = [0u8; 5];
    r.read_exact(&mut head)?;
    let len = u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize;
    if len > 16 * 1024 * 1024 {
        return Err(std::io::Error::other("frame too large"));
    }
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload)?;
    Ok((head[0], payload))
}

fn connect(id: &str) -> anyhow::Result<TcpStream> {
    let port: u16 = read(id, "port").parse().context("session not running")?;
    let mut s = TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_secs(2))?;
    s.write_all(format!("{}\n", paths::token()?).as_bytes())?;
    Ok(s)
}

// ---------------------------------------------------------------- browser bridge

/// One holder connection per browser terminal. Closing the socket only detaches.
pub async fn bridge(socket: axum::extract::ws::WebSocket, id: String, size: PtySize) -> anyhow::Result<()> {
    use axum::extract::ws::Message;
    use futures_util::{SinkExt, StreamExt};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    anyhow::ensure!(valid_id(&id), "bad session id");
    let port: u16 = read(&id, "port").parse().context("session not running")?;
    let mut tcp = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
    tcp.set_nodelay(true)?;
    tcp.write_all(format!("{}\n", paths::token()?).as_bytes()).await?;
    let resize = |cols: u16, rows: u16| {
        let mut f = vec![RESIZE, 4, 0, 0, 0];
        f.extend_from_slice(&cols.to_le_bytes());
        f.extend_from_slice(&rows.to_le_bytes());
        f
    };
    tcp.write_all(&resize(size.cols, size.rows)).await?;
    let (mut rd, mut wr) = tcp.into_split();
    let (mut sink, mut stream) = socket.split();

    #[derive(Deserialize)]
    struct Control {
        cols: u16,
        rows: u16,
    }
    let to_holder = async {
        while let Some(Ok(msg)) = stream.next().await {
            let f = match msg {
                Message::Binary(data) => {
                    let mut f = vec![INPUT];
                    f.extend_from_slice(&(data.len() as u32).to_le_bytes());
                    f.extend_from_slice(&data);
                    f
                }
                Message::Text(text) => match serde_json::from_str::<Control>(text.as_str()) {
                    Ok(c) => resize(c.cols.clamp(10, 1000), c.rows.clamp(5, 500)),
                    Err(_) => continue,
                },
                Message::Close(_) => break,
                _ => continue,
            };
            if wr.write_all(&f).await.is_err() {
                break;
            }
        }
    };
    let to_browser = async {
        loop {
            let mut head = [0u8; 5];
            if rd.read_exact(&mut head).await.is_err() {
                break;
            }
            let len = u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize;
            let mut payload = vec![0u8; len];
            if rd.read_exact(&mut payload).await.is_err() {
                break;
            }
            if head[0] == OUTPUT && sink.send(Message::Binary(payload.into())).await.is_err() {
                return;
            }
        }
        // The session ended.
        let _ = sink.send(Message::Close(None)).await;
    };
    tokio::select! {
        _ = to_holder => {}
        _ = to_browser => {}
    }
    Ok(())
}

// ---------------------------------------------------------------- holder

struct Shared {
    /// Recent output, replayed to clients that attach.
    replay: Vec<u8>,
    clients: Vec<(u64, TcpStream)>,
}

/// `claude-hub host <id>`: run the session's program in a ConPTY until it exits.
pub fn host(id: &str) -> anyhow::Result<()> {
    anyhow::ensure!(valid_id(id), "bad session id");
    let d = dir(id);
    let meta: Meta = serde_json::from_slice(&std::fs::read(d.join("meta.json"))?)?;
    let result = run_holder(id, &meta);
    let _ = std::fs::remove_dir_all(&d);
    result
}

fn run_holder(id: &str, meta: &Meta) -> anyhow::Result<()> {
    let d = dir(id);
    let token = paths::token()?;
    let pair = native_pty_system().openpty(PtySize { rows: 50, cols: 200, pixel_width: 0, pixel_height: 0 })?;
    let mut cmd = CommandBuilder::new(&meta.program);
    cmd.args(&meta.args);
    cmd.cwd(&meta.cwd);
    for (k, v) in &meta.env {
        cmd.env(k, v);
    }
    let mut child = pair.slave.spawn_command(cmd)?;
    drop(pair.slave);
    if let Some(pid) = child.process_id() {
        std::fs::write(d.join("child.pid"), pid.to_string())?;
    }
    let mut killer = child.clone_killer();
    let master = Arc::new(Mutex::new(pair.master));
    let mut reader = master.lock().unwrap().try_clone_reader()?;
    let writer = Arc::new(Mutex::new(master.lock().unwrap().take_writer()?));
    let shared = Arc::new(Mutex::new(Shared { replay: Vec::new(), clients: Vec::new() }));

    let listener = TcpListener::bind("127.0.0.1:0")?;
    std::fs::write(d.join("port"), listener.local_addr()?.port().to_string())?;
    std::fs::write(d.join("holder.pid"), std::process::id().to_string())?;

    // Output: answer ConPTY's start-up cursor query, track the title, fan out to clients.
    {
        let shared = shared.clone();
        let writer = writer.clone();
        let d = d.clone();
        std::thread::spawn(move || {
            let mut buf = vec![0u8; 64 * 1024];
            let mut answered = false;
            let mut title = TitleScanner::default();
            let mut last_activity = 0u64;
            loop {
                let n = match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                let mut chunk = buf[..n].to_vec();
                if !answered {
                    // With PSEUDOCONSOLE_INHERIT_CURSOR, ConPTY asks for the cursor position
                    // and waits; answer it here so sessions start without a browser attached.
                    if let Some(i) = find(&chunk, b"\x1b[6n") {
                        chunk.drain(i..i + 4);
                        let _ = writer.lock().unwrap().write_all(b"\x1b[1;1R");
                        answered = true;
                    }
                }
                if let Some(t) = title.feed(&chunk) {
                    let _ = std::fs::write(d.join("title"), t);
                }
                let now = now_ms();
                if now - last_activity > 1000 {
                    last_activity = now;
                    let _ = std::fs::write(d.join("activity"), now.to_string());
                }
                if chunk.is_empty() {
                    continue;
                }
                let mut s = shared.lock().unwrap();
                s.replay.extend_from_slice(&chunk);
                if s.replay.len() > REPLAY {
                    // Drop the oldest part, starting the rest at a line break.
                    let cut = s.replay.len() - REPLAY * 3 / 4;
                    let start = s.replay[cut..].iter().position(|&b| b == b'\n').map_or(cut, |p| cut + p + 1);
                    s.replay.drain(..start);
                }
                let mut gone = vec![];
                for (cid, c) in s.clients.iter_mut() {
                    if frame(c, OUTPUT, &chunk).is_err() {
                        gone.push(*cid);
                    }
                }
                if !gone.is_empty() {
                    s.clients.retain(|(cid, _)| !gone.contains(cid));
                    let _ = std::fs::write(d.join("attached"), s.clients.len().to_string());
                }
            }
        });
    }

    // Clients: browsers (via the hub) and `kill` requests.
    {
        let shared = shared.clone();
        let master = master.clone();
        let killer = child.clone_killer();
        let d = d.clone();
        std::thread::spawn(move || {
            let mut next_id = 0u64;
            for conn in listener.incoming().flatten() {
                next_id += 1;
                let cid = next_id;
                let _ = conn.set_read_timeout(Some(Duration::from_secs(5)));
                let mut line = String::new();
                let Ok(read_half) = conn.try_clone() else { continue };
                let mut rd = BufReader::new(read_half);
                if rd.read_line(&mut line).is_err() || line.trim_end() != token {
                    continue;
                }
                // On Windows a cloned socket keeps its own copy of the timeout, so clear both.
                let _ = conn.set_read_timeout(None);
                let _ = rd.get_ref().set_read_timeout(None);
                let _ = conn.set_write_timeout(Some(Duration::from_secs(3)));
                let _ = conn.set_nodelay(true);
                {
                    let mut s = shared.lock().unwrap();
                    let mut c = match conn.try_clone() {
                        Ok(c) => c,
                        Err(_) => continue,
                    };
                    if frame(&mut c, OUTPUT, &s.replay).is_err() {
                        continue;
                    }
                    s.clients.push((cid, c));
                    let _ = std::fs::write(d.join("attached"), s.clients.len().to_string());
                }
                let shared = shared.clone();
                let master = master.clone();
                let writer = writer.clone();
                let mut killer = killer.clone_killer();
                let d = d.clone();
                std::thread::spawn(move || {
                    while let Ok((kind, payload)) = read_frame(&mut rd) {
                        match kind {
                            INPUT => {
                                let mut w = writer.lock().unwrap();
                                if w.write_all(&payload).and_then(|_| w.flush()).is_err() {
                                    break;
                                }
                            }
                            RESIZE if payload.len() == 4 => {
                                let cols = u16::from_le_bytes([payload[0], payload[1]]).clamp(10, 1000);
                                let rows = u16::from_le_bytes([payload[2], payload[3]]).clamp(5, 500);
                                let _ = master.lock().unwrap().resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 });
                            }
                            KILL => {
                                let _ = killer.kill();
                            }
                            _ => {}
                        }
                    }
                    let mut s = shared.lock().unwrap();
                    s.clients.retain(|(c, _)| *c != cid);
                    let _ = std::fs::write(d.join("attached"), s.clients.len().to_string());
                });
            }
        });
    }

    let _ = child.wait();
    let _ = killer.kill();
    Ok(())
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Picks window titles (OSC 0 / OSC 2) out of the output stream, across chunk boundaries.
#[derive(Default)]
struct TitleScanner {
    /// 0 normal, 1 after ESC, 2 in OSC number, 3 in title text, 4 ESC inside the title.
    state: u8,
    num: String,
    text: Vec<u8>,
}

impl TitleScanner {
    /// The last complete title in `chunk`, if any.
    fn feed(&mut self, chunk: &[u8]) -> Option<String> {
        let mut found = None;
        for &b in chunk {
            match (self.state, b) {
                (0, 0x1b) => self.state = 1,
                (0, _) => {}
                (1, b']') => {
                    self.state = 2;
                    self.num.clear();
                    self.text.clear();
                }
                (1, 0x1b) => {}
                (1, _) => self.state = 0,
                (2, b'0'..=b'9') if self.num.len() < 4 => self.num.push(b as char),
                (2, b';') => self.state = 3,
                (2, _) => self.state = 0,
                (3, 0x07) => {
                    found = self.finish().or(found);
                }
                (3, 0x1b) => self.state = 4,
                (3, _) if self.text.len() < 512 => self.text.push(b),
                (3, _) => {}
                (4, b'\\') => {
                    found = self.finish().or(found);
                }
                (4, _) => self.state = 0,
                _ => self.state = 0,
            }
        }
        found
    }

    fn finish(&mut self) -> Option<String> {
        self.state = 0;
        matches!(self.num.as_str(), "0" | "2").then(|| String::from_utf8_lossy(&self.text).into_owned())
    }
}

// ---------------------------------------------------------------- Win32

pub mod win {
    use std::collections::HashMap;
    use windows_sys::Win32::{
        Foundation::{CloseHandle, INVALID_HANDLE_VALUE, STILL_ACTIVE},
        System::{
            Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS},
            Threading::{
                CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, GetExitCodeProcess, OpenProcess,
                PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, TerminateProcess,
            },
        },
    };

    pub struct Proc {
        pub ppid: u32,
        pub name: String,
    }

    /// Every process: pid -> (parent pid, executable name).
    pub fn processes() -> HashMap<u32, Proc> {
        let mut out = HashMap::new();
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap == INVALID_HANDLE_VALUE {
                return out;
            }
            let mut e: PROCESSENTRY32W = std::mem::zeroed();
            e.dwSize = size_of::<PROCESSENTRY32W>() as u32;
            let mut ok = Process32FirstW(snap, &mut e) != 0;
            while ok {
                let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                let name = String::from_utf16_lossy(&e.szExeFile[..len]);
                out.insert(e.th32ProcessID, Proc { ppid: e.th32ParentProcessID, name });
                ok = Process32NextW(snap, &mut e) != 0;
            }
            CloseHandle(snap);
        }
        out
    }

    /// What a shell is running: the name of a child process of `shell` (console hosts aside).
    pub fn busy_child(procs: &HashMap<u32, Proc>, shell: u32) -> Option<String> {
        if shell == 0 {
            return None;
        }
        procs
            .iter()
            .filter(|(_, p)| p.ppid == shell)
            .map(|(_, p)| p.name.trim_end_matches(".exe").to_string())
            .find(|n| !n.eq_ignore_ascii_case("conhost") && !n.eq_ignore_ascii_case("OpenConsole"))
    }

    pub fn alive(pid: u32) -> bool {
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return false;
            }
            let mut code = 0u32;
            let ok = GetExitCodeProcess(h, &mut code) != 0;
            CloseHandle(h);
            ok && code == STILL_ACTIVE as u32
        }
    }

    pub fn terminate(pid: u32) {
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
            if !h.is_null() {
                TerminateProcess(h, 1);
                CloseHandle(h);
            }
        }
    }

    /// Start `claude-hub host <id>` without a window, outside the hub's job object when
    /// allowed, so it keeps running when the hub restarts.
    pub fn spawn_holder(id: &str) -> anyhow::Result<()> {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        let exe = std::env::current_exe()?;
        let spawn = |flags: u32| {
            Command::new(&exe)
                .args(["host", id])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(flags)
                .spawn()
        };
        let base = CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP;
        // Breaking away fails (access denied) inside a job that forbids it.
        spawn(base | CREATE_BREAKAWAY_FROM_JOB).or_else(|_| spawn(base))?;
        Ok(())
    }

    /// `serve --background`: start the server again without a console window and return.
    pub fn detach_server() -> anyhow::Result<()> {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        let exe = std::env::current_exe()?;
        let spawn = |flags: u32| {
            Command::new(&exe)
                .arg("serve")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(flags)
                .spawn()
        };
        let base = CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP;
        spawn(base | CREATE_BREAKAWAY_FROM_JOB).or_else(|_| spawn(base))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::TitleScanner;

    #[test]
    fn titles_across_chunks() {
        let mut t = TitleScanner::default();
        assert_eq!(t.feed(b"abc\x1b]0;Hel"), None);
        assert_eq!(t.feed(b"lo\x07xyz").as_deref(), Some("Hello"));
        assert_eq!(t.feed(b"\x1b]2;Two\x1b\\").as_deref(), Some("Two"));
        assert_eq!(t.feed(b"\x1b]8;;https://x\x07"), None);
        assert_eq!(t.feed(b"\x1b[31m red"), None);
    }
}
