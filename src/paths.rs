use std::path::PathBuf;

pub fn home() -> PathBuf {
    // Windows: USERPROFILE (HOME is only set inside Git Bash, as /c/Users/...).
    #[cfg(windows)]
    let var = std::env::var("USERPROFILE");
    #[cfg(not(windows))]
    let var = std::env::var("HOME");
    PathBuf::from(var.unwrap_or_else(|_| "/".into()))
}

/// Where new sessions and the PR checkout search look for git repositories: the folders in
/// `CLAUDE_HUB_ROOTS` (`;`-separated on Windows, `:` elsewhere), else the home directory.
pub fn roots() -> Vec<PathBuf> {
    let sep = if cfg!(windows) { ';' } else { ':' };
    let list: Vec<PathBuf> = std::env::var("CLAUDE_HUB_ROOTS")
        .unwrap_or_default()
        .split(sep)
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .map(expand)
        .filter(|r| r.is_dir())
        .collect();
    if list.is_empty() { vec![home()] } else { list }
}

/// A path as the browser sees it: `/` separators on every platform (Windows accepts them).
pub fn display(path: &std::path::Path) -> String {
    let s = path.to_string_lossy();
    if cfg!(windows) {
        // canonicalize() gives verbatim paths (\\?\C:\...), which other programs reject.
        s.strip_prefix(r"\\?\").unwrap_or(&s).replace('\\', "/")
    } else {
        s.into_owned()
    }
}

/// `program` ready to run from the hub. On Windows, `az`/`code` are `.cmd` scripts, which
/// Rust only runs when named with their extension.
pub fn command(program: &str) -> std::process::Command {
    #[cfg(windows)]
    if program == "az" {
        if let Some(python) = az_python() {
            // What az.cmd runs, plus UTF-8 output: otherwise az writes in the ANSI code page and
            // drops every non-ASCII character as soon as one of them is not in it. az.cmd runs
            // Python with -I, which ignores PYTHONIOENCODING/PYTHONUTF8, but -X utf8 still works.
            let mut cmd = std::process::Command::new(python);
            cmd.args(["-X", "utf8", "-IBm", "azure.cli"]);
            cmd.env("AZ_INSTALLER", "MSI");
            return cmd;
        }
    }
    #[cfg(windows)]
    let program = match program {
        "az" | "code" => format!("{program}.cmd"),
        p => p.to_string(),
    };
    std::process::Command::new(program)
}

/// The Python that az.cmd on PATH runs (`<install>\python.exe` next to its `wbin` folder).
#[cfg(windows)]
fn az_python() -> Option<PathBuf> {
    static PYTHON: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    PYTHON
        .get_or_init(|| {
            let path = std::env::var_os("PATH")?;
            std::env::split_paths(&path)
                .find(|d| d.join("az.cmd").is_file())
                .and_then(|d| Some(d.parent()?.join("python.exe")))
                .filter(|p| p.is_file())
        })
        .clone()
}

/// Whether the browser runs on this machine (`CLAUDE_HUB_ACCESS=local`) rather than on another
/// one that reaches the hub through an SSH tunnel (`ssh`). Default: local on Windows, ssh elsewhere.
pub fn local_browser() -> bool {
    match std::env::var("CLAUDE_HUB_ACCESS").as_deref().map(str::trim) {
        Ok("local") => true,
        Ok("ssh") => false,
        _ => cfg!(windows),
    }
}

/// Added to the system prompt of Claude sessions started by the hub.
pub fn hub_prompt() -> String {
    let (where_, code) = if local_browser() {
        ("on this same machine", "it opens VS Code on this machine")
    } else {
        (
            "connected over SSH from another machine, so they cannot see files on this host directly",
            "it opens VS Code on their computer via Remote-SSH",
        )
    };
    format!(
        "This session runs inside claude-hub: the user views it in a browser (often installed as an \
app), {where_}. To show the user a file, run `claude-hub open <path>`: it renders in their preview \
panel next to this session - images, PDF, HTML, Markdown (rendered), text/code/logs, JSON, CSV/TSV, \
audio and video. `claude-hub open <dir>` shows a directory on the Files page. When the user wants to edit a file \
themselves, run `claude-hub edit <path>`: it opens in an editor (VS Code's) in that panel. When the user asks to \
open a repo or folder in VS Code, run `claude-hub code <dir>`: {code}. Whenever you give the user \
text to paste somewhere (a command, config, message), also pipe it to `claude-hub copy` (or \
`claude-hub copy <file>`): it pops up with a Copy button, since copying from the terminal is \
awkward. Files the user pastes or drops arrive under ~/.cache/claude-hub/uploads/."
    )
}

pub fn config_dir() -> PathBuf {
    home().join(".config/claude-hub")
}

pub fn state_file() -> PathBuf {
    home().join(".local/state/claude-hub/state.json")
}

pub fn todos_file() -> PathBuf {
    home().join(".local/state/claude-hub/todos.json")
}

pub fn token_file() -> PathBuf {
    config_dir().join("token")
}

/// Windows: one folder per live session (metadata files, written by the hub, the session's
/// holder process and Claude hooks).
#[cfg(windows)]
pub fn sessions_dir() -> PathBuf {
    home().join(".local/state/claude-hub/sessions")
}

#[cfg_attr(windows, allow(dead_code))]
pub fn tmux_conf() -> PathBuf {
    config_dir().join("tmux.conf")
}

pub fn hooks_settings() -> PathBuf {
    config_dir().join("hooks.json")
}

/// Claude sessions waiting on the user longer than this are closed
/// (CLAUDE_HUB_IDLE_HOURS, default 4; 0 disables).
pub fn idle_limit_ms() -> u64 {
    let hours: f64 = std::env::var("CLAUDE_HUB_IDLE_HOURS").ok().and_then(|h| h.parse().ok()).unwrap_or(4.0);
    (hours.max(0.0) * 3_600_000.0) as u64
}

pub fn port() -> u16 {
    std::env::var("CLAUDE_HUB_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(1820)
}

/// `/home/mk/foo` -> `~/foo` (Windows: `C:\Users\mk\foo` -> `~/foo`, any case or separator)
pub fn tilde(path: &str) -> String {
    let path = display(std::path::Path::new(path));
    let home = display(&home());
    let rest = if cfg!(windows) {
        path.get(..home.len()).filter(|p| p.eq_ignore_ascii_case(&home)).map(|_| &path[home.len()..])
    } else {
        path.strip_prefix(home.as_str())
    };
    match rest {
        Some("") => "~".into(),
        Some(rest) if rest.starts_with('/') => format!("~{rest}"),
        _ => path,
    }
}

/// `~/foo` -> `/home/mk/foo` (Windows: also Git Bash's `/c/foo` -> `C:/foo`)
pub fn expand(path: &str) -> PathBuf {
    if cfg!(windows) {
        let b = path.as_bytes();
        if b.len() >= 2 && b[0] == b'/' && b[1].is_ascii_alphabetic() && (b.len() == 2 || b[2] == b'/') {
            return PathBuf::from(format!("{}:/{}", path[1..2].to_uppercase(), path.get(3..).unwrap_or("")));
        }
    }
    match path.strip_prefix('~') {
        Some(rest) if rest.trim_matches('/').is_empty() => home(),
        Some(rest) => home().join(rest.trim_start_matches('/')),
        None => PathBuf::from(path),
    }
}

/// Read the access token, creating it (mode 0600) on first use.
pub fn token() -> anyhow::Result<String> {
    secret(&token_file())
}

/// Key for ports opened through the hub (`<port>.localhost`), separate from the access
/// token so the proxied apps never see the latter.
pub fn proxy_key() -> anyhow::Result<String> {
    secret(&config_dir().join("proxy-key"))
}

fn secret(path: &std::path::Path) -> anyhow::Result<String> {
    if let Ok(t) = std::fs::read_to_string(path) {
        let t = t.trim().to_string();
        if t.len() >= 32 {
            return Ok(t);
        }
    }
    std::fs::create_dir_all(config_dir())?;
    let t = random_hex(32);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    // Windows: the user profile is already private to the user.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut f = options.open(path)?;
    std::io::Write::write_all(&mut f, t.as_bytes())?;
    Ok(t)
}

pub fn random_hex(bytes: usize) -> String {
    use rand::RngCore;
    let mut b = vec![0u8; bytes];
    rand::rng().fill_bytes(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}
