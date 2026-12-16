//! Claude usage for the sidebar: the subscription limits (5-hour session, weekly) that
//! Claude Code hands its status line, and token totals from the transcripts.

use crate::paths;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io::{BufRead, Read, Seek};
use std::path::PathBuf;

fn limits_file() -> PathBuf {
    paths::home().join(".local/state/claude-hub/usage.json")
}

/// `claude-hub statusline`: the status line command of hub Claude sessions. Records the
/// payload's `rate_limits`, then runs the user's own status line command (if any) on the
/// same input so their status line looks as before.
pub fn statusline() -> anyhow::Result<()> {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).ok();
    let payload: serde_json::Value = serde_json::from_str(&input).unwrap_or_default();
    let limits = &payload["rate_limits"];
    if limits.as_object().is_some_and(|l| !l.is_empty()) {
        let file = limits_file();
        let _ = std::fs::create_dir_all(file.parent().unwrap());
        let tmp = file.with_extension(format!("tmp{}", std::process::id()));
        let body = serde_json::json!({ "at": now_s(), "rate_limits": limits });
        if std::fs::write(&tmp, body.to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, &file);
        }
    }
    if let Some(cmd) = user_statusline() {
        use std::io::Write;
        #[cfg(unix)]
        let mut c = std::process::Command::new("sh");
        #[cfg(unix)]
        c.args(["-c", &cmd]);
        #[cfg(windows)]
        let mut c = std::process::Command::new("cmd");
        #[cfg(windows)]
        c.args(["/C", &cmd]);
        let mut child = c.stdin(std::process::Stdio::piped()).spawn()?;
        child.stdin.take().unwrap().write_all(input.as_bytes()).ok();
        child.wait()?;
    }
    Ok(())
}

/// The status line command from the user's Claude Code settings (not our own).
fn user_statusline() -> Option<String> {
    let text = std::fs::read_to_string(paths::home().join(".claude/settings.json")).ok()?;
    let settings: serde_json::Value = serde_json::from_str(&text).ok()?;
    let cmd = settings["statusLine"]["command"].as_str()?;
    (!cmd.contains("claude-hub")).then(|| cmd.to_string())
}

fn now_s() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs()
}

/// The last recorded limits, minus windows that have reset since.
pub fn limits() -> serde_json::Value {
    let Some(v) = std::fs::read_to_string(limits_file()).ok().and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
    else {
        return serde_json::Value::Null;
    };
    let now = now_s() as f64;
    let mut out = serde_json::Map::new();
    if let Some(l) = v["rate_limits"].as_object() {
        for (k, w) in l {
            if w["resets_at"].as_f64().is_some_and(|r| r > now) {
                out.insert(k.clone(), w.clone());
            }
        }
    }
    serde_json::json!({ "at": v["at"], "windows": out })
}

#[derive(Default, Clone, Copy)]
struct Counts {
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
}

impl Counts {
    fn add(&mut self, o: &Counts) {
        self.input += o.input;
        self.output += o.output;
        self.cache_read += o.cache_read;
        self.cache_write += o.cache_write;
    }
    fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "input": self.input, "output": self.output,
            "cache_read": self.cache_read, "cache_write": self.cache_write,
        })
    }
}

/// Token totals per hour, read incrementally from ~/.claude/projects/**/*.jsonl.
#[derive(Default)]
pub struct Tokens {
    offsets: HashMap<PathBuf, u64>,
    /// Message ids already counted: Claude Code writes one line per content block, all
    /// carrying the same usage, and forked/resumed sessions copy earlier messages.
    seen: HashSet<u64>,
    hours: HashMap<u64, Counts>,
}

impl Tokens {
    /// Read whatever the transcripts gained since the last call.
    pub fn scan(&mut self) {
        let mut files = Vec::new();
        collect(&paths::home().join(".claude/projects"), &mut files, 0);
        for file in files {
            let len = std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0);
            let from = self.offsets.get(&file).copied().unwrap_or(0);
            let from = if len < from { 0 } else { from };
            if len > from {
                let done = self.read(&file, from);
                self.offsets.insert(file, done);
            }
        }
    }

    /// Count the complete lines from `from` on; returns the offset after the last one.
    fn read(&mut self, file: &PathBuf, from: u64) -> u64 {
        let Ok(mut f) = std::fs::File::open(file) else { return from };
        if f.seek(std::io::SeekFrom::Start(from)).is_err() {
            return from;
        }
        let mut reader = std::io::BufReader::new(f);
        let mut pos = from;
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                // A partial last line is read again next time.
                Ok(_) if !line.ends_with('\n') => break,
                Ok(n) => pos += n as u64,
            }
            if line.contains("\"usage\"") && line.contains("\"assistant\"") {
                self.count(&line);
            }
        }
        pos
    }

    fn count(&mut self, line: &str) {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { return };
        let msg = &v["message"];
        let (Some(id), Some(ts)) = (msg["id"].as_str(), v["timestamp"].as_str()) else { return };
        let mut h = std::collections::hash_map::DefaultHasher::new();
        id.hash(&mut h);
        if !self.seen.insert(h.finish()) {
            return;
        }
        let Some(at) = parse_iso(ts) else { return };
        let u = &msg["usage"];
        let n = |k: &str| u[k].as_u64().unwrap_or(0);
        self.hours.entry(at / 3600).or_default().add(&Counts {
            input: n("input_tokens"),
            output: n("output_tokens"),
            cache_read: n("cache_read_input_tokens"),
            cache_write: n("cache_creation_input_tokens"),
        });
    }

    /// Totals for the last 24 hours, 7 days and 30 days.
    pub fn summary(&self) -> serde_json::Value {
        let now = now_s() / 3600;
        let sum = |hours: u64| {
            let mut c = Counts::default();
            for (h, v) in &self.hours {
                if *h + hours > now {
                    c.add(v);
                }
            }
            c.json()
        };
        serde_json::json!({ "day": sum(24), "week": sum(24 * 7), "month": sum(24 * 30), "all": self.all_time().json() })
    }

    /// Lifetime totals: Claude Code's own stats cache (it outlives the transcripts, which
    /// Claude Code deletes after ~30 days) up to the day it was last computed, plus the
    /// transcripts after that day.
    fn all_time(&self) -> Counts {
        let mut c = Counts::default();
        let mut from = 0;
        let stats = std::fs::read_to_string(paths::home().join(".claude/stats-cache.json")).ok();
        let stats: serde_json::Value = stats.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        let last = stats["lastComputedDate"].as_str().and_then(|d| parse_iso(&format!("{d}T00:00:00Z")));
        if let (Some(last), Some(models)) = (last, stats["modelUsage"].as_object()) {
            from = (last + 86400) / 3600;
            for m in models.values() {
                let n = |k: &str| m[k].as_u64().unwrap_or(0);
                c.add(&Counts {
                    input: n("inputTokens"),
                    output: n("outputTokens"),
                    cache_read: n("cacheReadInputTokens"),
                    cache_write: n("cacheCreationInputTokens"),
                });
            }
        }
        for (h, v) in &self.hours {
            if *h >= from {
                c.add(v);
            }
        }
        c
    }
}

fn collect(dir: &std::path::Path, out: &mut Vec<PathBuf>, depth: u32) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let p = e.path();
        match e.file_type() {
            Ok(t) if t.is_dir() && depth < 4 => collect(&p, out, depth + 1),
            Ok(t) if t.is_file() && p.extension().is_some_and(|x| x == "jsonl") => out.push(p),
            _ => {}
        }
    }
}

/// `2026-12-16T13:09:51.342Z` -> Unix seconds (UTC only, which is what Claude Code writes).
fn parse_iso(ts: &str) -> Option<u64> {
    let num = |r: std::ops::Range<usize>| ts.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hh, mm, ss) = (num(11..13)?, num(14..16)?, num(17..19)?);
    // Days from civil (Howard Hinnant).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    u64::try_from(days * 86400 + hh * 3600 + mm * 60 + ss).ok()
}

#[cfg(test)]
mod tests {
    #[test]
    fn iso() {
        assert_eq!(super::parse_iso("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(super::parse_iso("2026-12-16T13:09:51.342Z"), Some(1797426591));
    }
}
