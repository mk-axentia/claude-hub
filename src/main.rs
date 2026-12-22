mod chat;
mod edit;
mod forwards;
mod history;
mod hook;
mod issues;
mod paths;
mod peers;
mod ports;
mod prs;
// The session backend: tmux on Linux, a ConPTY holder process per session on Windows.
#[cfg(unix)]
mod tmux;
#[cfg(windows)]
#[path = "conpty.rs"]
mod tmux;
mod todos;
mod usage;
mod view;
mod web;

const USAGE: &str = "claude-hub — persistent Claude Code / shell sessions in the browser

usage:
  claude-hub serve            run the server (systemd user service)
  claude-hub serve --background   Windows: start the server without a console window and return
  claude-hub url [base]       print the sign-in link (open once on the laptop); base defaults
                              to $CLAUDE_HUB_URL, else http://claude.localhost
  claude-hub ls               list sessions
  claude-hub attach <name|id> attach to a session in this terminal (detach: close the terminal)
  claude-hub new [claude|shell] [dir]   start a session (default: claude in current dir)
  claude-hub open <file|dir>  show a file in the browser preview (images, PDF, HTML, Markdown,
                              text, JSON, CSV, audio, video) or a directory on the Files page
  claude-hub edit <file>      open a file in the browser's editor (created empty if missing)
  claude-hub code [dir]       open a folder/file in VS Code on the browser's machine
                              (Remote-SSH unless CLAUDE_HUB_ACCESS=local)
  claude-hub copy [file]      show text (file, or stdin) in a popup with a Copy button
  claude-hub hook <event>     internal: called by Claude Code hooks
  claude-hub statusline       internal: status line of hub Claude sessions (records usage
                              limits, then runs your own statusLine command)
  claude-hub host <id>        internal (Windows): holds one session's terminal";

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |i: usize| args.get(i).map(String::as_str);
    match arg(0) {
        #[cfg(windows)]
        Some("serve") if arg(1) == Some("--background") => tmux::win::detach_server(),
        #[cfg(windows)]
        Some("host") => tmux::host(arg(1).unwrap_or("")),
        Some("serve") => {
            load_env_file();
            // Sessions must not inherit the environment of a Claude Code process
            // that happened to start the server.
            for (k, _) in std::env::vars() {
                if k.starts_with("CLAUDE") && !k.starts_with("CLAUDE_HUB_") {
                    // SAFETY: single-threaded at this point, before the runtime starts.
                    unsafe { std::env::remove_var(k) };
                }
            }
            tokio::runtime::Runtime::new()?.block_on(web::serve())
        }
        Some("hook") => hook::run(arg(1).unwrap_or("")),
        Some("statusline") => usage::statusline(),
        Some("url") => {
            load_env_file();
            // How the laptop reaches the hub: argument, else CLAUDE_HUB_URL, else
            // http://claude.localhost (hub-tunnel.ps1 forwards laptop port 80 to it).
            let token = paths::token()?;
            let direct = format!("http://localhost:{}", paths::port());
            let base = arg(1)
                .map(String::from)
                .or_else(|| std::env::var("CLAUDE_HUB_URL").ok())
                .unwrap_or_else(|| {
                    // A browser on this machine has no tunnel and no port-80 forward.
                    if paths::port() == 1820 && !paths::local_browser() { "http://claude.localhost".into() } else { direct.clone() }
                });
            let base = base.trim_end_matches('/');
            println!("{base}/?token={token}");
            if base != direct {
                eprintln!("(without the port-80 forward: {direct}/?token={token})");
            }
            Ok(())
        }
        Some("open") => match arg(1) {
            Some(file) => send("open", file),
            None => anyhow::bail!("usage: claude-hub open <file|dir>"),
        },
        Some("edit") => match arg(1) {
            Some(file) if !file.starts_with('-') => edit(file),
            _ => anyhow::bail!("usage: claude-hub edit <file>"),
        },
        Some("code") => send("code", arg(1).unwrap_or(".")),
        Some("copy") => copy(arg(1)),
        Some("ls") => {
            for s in tmux::list() {
                println!("{:<8} {:<7} {:<9} {:<24} {}", s.id, s.kind, s.status, s.name, s.cwd);
            }
            Ok(())
        }
        Some("attach") => match arg(1) {
            Some(target) => Err(tmux::exec_attach(target)),
            None => anyhow::bail!("usage: claude-hub attach <name|id>"),
        },
        Some("new") => {
            let launch = match arg(1).unwrap_or("claude") {
                "shell" => tmux::Launch::Shell,
                _ => tmux::Launch::Claude { resume: None, cont: false, prompt: String::new(), initial: String::new(), foundry: false },
            };
            let cwd = match arg(2) {
                Some(d) => d.to_string(),
                None => std::env::current_dir()?.to_string_lossy().into_owned(),
            };
            let id = tmux::new_session(launch, "", &cwd)?;
            println!("{id}");
            Ok(())
        }
        _ => {
            println!("{USAGE}");
            Ok(())
        }
    }
}

/// `KEY=value` lines from `~/.config/claude-hub/env` (e.g. `CLAUDE_HUB_ROOTS`), for setups
/// such as a Windows scheduled task that cannot easily pass environment variables. Variables
/// already set win.
fn load_env_file() {
    let Ok(text) = std::fs::read_to_string(paths::config_dir().join("env")) else { return };
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        if let Some((k, v)) = line.split_once('=') {
            let (k, v) = (k.trim(), v.trim().trim_matches('"'));
            if std::env::var_os(k).is_none() {
                // SAFETY: single-threaded at this point, before the runtime starts.
                unsafe { std::env::set_var(k, v) };
            }
        }
    }
}

/// Ask the running server to show a file (`open`) or open it in VS Code (`code`)
/// in every connected browser.
fn send(action: &str, file: &str) -> anyhow::Result<()> {
    let path = std::fs::canonicalize(paths::expand(file))?;
    let browsers = post(action, serde_json::json!({ "path": paths::display(&path) }))?;
    if browsers > 0 {
        let what = if action == "code" { "sent to VS Code via" } else { "shown in" };
        println!("{what} {browsers} browser window(s): {}", path.display());
    }
    Ok(())
}

/// `claude-hub edit <file>`: open the file in the editor in the browser's side panel.
fn edit(file: &str) -> anyhow::Result<()> {
    let path = paths::expand(file);
    let path = if path.is_absolute() { path } else { std::env::current_dir()?.join(path) };
    if !path.exists() {
        std::fs::write(&path, "")?;
    }
    let path = std::fs::canonicalize(path)?;
    anyhow::ensure!(path.is_file(), "not a file: {}", path.display());
    let browsers = post("open", serde_json::json!({ "path": paths::display(&path), "edit": true }))?;
    if browsers > 0 {
        println!("opened in the editor in {browsers} browser window(s): {}", path.display());
    }
    Ok(())
}

/// `claude-hub copy [file]`: show the text (file, or stdin) in a copy popup.
fn copy(file: Option<&str>) -> anyhow::Result<()> {
    let text = match file {
        Some(f) => std::fs::read_to_string(f)?,
        None => std::io::read_to_string(std::io::stdin())?,
    };
    let browsers = post("copy", serde_json::json!({ "text": text }))?;
    if browsers > 0 {
        println!("copy popup sent to {browsers} browser window(s); it opens when the user is on this session");
    }
    Ok(())
}

/// POST `body` (plus this session's `HUB_ID`) to `/api/<action>`; returns how many
/// browsers got it, warning when none did.
fn post(action: &str, mut body: serde_json::Value) -> anyhow::Result<u64> {
    body["session"] = std::env::var("HUB_ID").unwrap_or_default().into();
    let mut child = std::process::Command::new("curl")
        .args(["-sS", "--fail-with-body", "-m", "5", "-H", "Content-Type: application/json"])
        .arg("-H")
        .arg(format!("Authorization: Bearer {}", paths::token()?))
        .args(["--data-binary", "@-"])
        .arg(format!("http://127.0.0.1:{}/api/{action}", paths::port()))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    {
        use std::io::Write;
        child.stdin.take().expect("piped").write_all(body.to_string().as_bytes())?;
    }
    let out = child.wait_with_output()?;
    let text = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() {
        anyhow::bail!("hub refused: {}{}", text, String::from_utf8_lossy(&out.stderr));
    }
    let browsers = serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|v| v["browsers"].as_u64())
        .unwrap_or(0);
    if browsers == 0 {
        eprintln!("no browser connected to the hub; nothing shown");
    }
    Ok(browsers)
}
