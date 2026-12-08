use std::path::PathBuf;

pub fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/".into()))
}

pub fn config_dir() -> PathBuf {
    home().join(".config/claude-hub")
}

pub fn state_file() -> PathBuf {
    home().join(".local/state/claude-hub/state.json")
}

pub fn token_file() -> PathBuf {
    config_dir().join("token")
}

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

/// `/home/mk/foo` -> `~/foo`
pub fn tilde(path: &str) -> String {
    let home = home();
    let home = home.to_string_lossy();
    match path.strip_prefix(home.as_ref()) {
        Some("") => "~".into(),
        Some(rest) if rest.starts_with('/') => format!("~{rest}"),
        _ => path.into(),
    }
}

/// `~/foo` -> `/home/mk/foo`
pub fn expand(path: &str) -> PathBuf {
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
    use std::os::unix::fs::OpenOptionsExt;
    if let Ok(t) = std::fs::read_to_string(path) {
        let t = t.trim().to_string();
        if t.len() >= 32 {
            return Ok(t);
        }
    }
    std::fs::create_dir_all(config_dir())?;
    let t = random_hex(32);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    std::io::Write::write_all(&mut f, t.as_bytes())?;
    Ok(t)
}

pub fn random_hex(bytes: usize) -> String {
    use rand::RngCore;
    let mut b = vec![0u8; bytes];
    rand::rng().fill_bytes(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}
