//! Real SSH forwards to the laptop, for dev servers that must be reached as `localhost:<port>`
//! itself (e.g. an OAuth identity server that only allows that origin, which the
//! `<port>.localhost` proxy can't satisfy). The hub only keeps the wanted ports; the laptop's
//! tunnel script (deploy/hub-tunnel.*) polls `sync`, runs one `ssh -L p:127.0.0.1:p` per port
//! and reports back how each one went.

use crate::{paths, ports};
use serde::Serialize;
use std::{
    collections::{BTreeSet, HashMap},
    path::PathBuf,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

/// The script polls every few seconds; quieter than this means it isn't running.
const AGENT_STALE: Duration = Duration::from_secs(15);
const MAX_FORWARDS: usize = 32;

#[derive(Default)]
struct Forwards {
    wanted: BTreeSet<u16>,
    /// Per port: (state, detail) as last reported by the laptop.
    status: HashMap<u16, (String, String)>,
    last_sync: Option<Instant>,
}

fn store() -> &'static Mutex<Forwards> {
    static S: OnceLock<Mutex<Forwards>> = OnceLock::new();
    S.get_or_init(|| {
        let wanted = std::fs::read_to_string(file())
            .unwrap_or_default()
            .split_whitespace()
            .filter_map(|p| p.parse().ok())
            .collect();
        Mutex::new(Forwards { wanted, ..Default::default() })
    })
}

fn file() -> PathBuf {
    paths::state_file().with_file_name("forwards")
}

fn save(wanted: &BTreeSet<u16>) {
    let path = file();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let text: String = wanted.iter().map(|p| format!("{p}\n")).collect();
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(tmp, path);
    }
}

pub fn add(port: u16) -> anyhow::Result<()> {
    anyhow::ensure!(port != 0, "invalid port");
    anyhow::ensure!(port != paths::port(), "the hub's own port is forwarded already");
    let mut f = store().lock().unwrap();
    anyhow::ensure!(f.wanted.len() < MAX_FORWARDS || f.wanted.contains(&port), "too many forwards");
    if f.wanted.insert(port) {
        save(&f.wanted);
    }
    Ok(())
}

pub fn remove(port: u16) {
    let mut f = store().lock().unwrap();
    if f.wanted.remove(&port) {
        f.status.remove(&port);
        save(&f.wanted);
    }
}

/// The laptop's report, one `<port> <state> [detail]` line per forward it handles
/// (state: active, starting, busy, failed), answered with the wanted ports, one per line.
pub fn sync(report: &str) -> String {
    let mut f = store().lock().unwrap();
    f.status = report
        .lines()
        .filter_map(|l| {
            let mut it = l.trim().splitn(3, ' ');
            let port = it.next()?.parse().ok()?;
            let state = it.next()?.chars().filter(|c| c.is_ascii_alphanumeric()).take(16).collect();
            let detail = it.next().unwrap_or("").chars().take(200).collect();
            Some((port, (state, detail)))
        })
        .collect();
    f.last_sync = Some(Instant::now());
    f.wanted.iter().map(|p| format!("{p}\n")).collect()
}

#[derive(Serialize)]
pub struct Forward {
    pub port: u16,
    /// active / starting / busy / failed from the laptop; `pending` before it reported this
    /// port, `offline` when the laptop script isn't polling.
    pub state: String,
    pub detail: String,
    /// Whether the port speaks TLS here (`None` while nothing listens on it).
    pub tls: Option<bool>,
}

pub async fn list() -> Vec<Forward> {
    let rows: Vec<(u16, String, String)> = {
        let f = store().lock().unwrap();
        let online = f.last_sync.is_some_and(|t| t.elapsed() < AGENT_STALE);
        f.wanted
            .iter()
            .map(|&p| match f.status.get(&p) {
                _ if !online => (p, "offline".into(), "The laptop's hub-tunnel script isn't polling the hub.".into()),
                Some((s, d)) => (p, s.clone(), d.clone()),
                None => (p, "pending".into(), String::new()),
            })
            .collect()
    };
    let mut out = Vec::with_capacity(rows.len());
    for (port, state, detail) in rows {
        out.push(Forward { port, state, detail, tls: ports::tls(port).await });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_reports() {
        store().lock().unwrap().wanted = [4200, 4300].into();
        assert_eq!(sync("4200 active\n4300 failed ssh exited (255)\nbad line\n"), "4200\n4300\n");
        let f = store().lock().unwrap();
        assert_eq!(f.status[&4300], ("failed".into(), "ssh exited (255)".into()));
        assert_eq!(f.status[&4200].0, "active");
        assert_eq!(f.status.len(), 2);
    }
}
