//! Past Claude Code conversations for a directory, read from ~/.claude/projects.

use crate::paths;
use serde::Serialize;
use std::io::{BufRead, BufReader};

#[derive(Serialize)]
pub struct Conversation {
    pub sid: String,
    pub modified: u64,
    pub title: String,
}

fn project_dir(cwd: &str) -> std::path::PathBuf {
    let abs = paths::expand(cwd);
    let mangled: String = abs
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    paths::home().join(".claude/projects").join(mangled)
}

pub fn list(cwd: &str, limit: usize) -> Vec<Conversation> {
    let Ok(entries) = std::fs::read_dir(project_dir(cwd)) else {
        return Vec::new();
    };
    let mut files: Vec<(u64, std::path::PathBuf)> = entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            let t = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
            Some((t.as_millis() as u64, e.path()))
        })
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    files
        .into_iter()
        .filter_map(|(modified, path)| {
            let title = title(&path)?;
            Some(Conversation {
                sid: path.file_stem()?.to_string_lossy().into_owned(),
                modified,
                title,
            })
        })
        .take(limit)
        .collect()
}

/// Custom title if set, else the first real user prompt. None for empty conversations.
fn title(path: &std::path::Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let mut first_prompt = None;
    let mut custom = None;
    for line in BufReader::new(file).lines().take(400).map_while(Result::ok) {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        match v.get("type").and_then(|t| t.as_str()) {
            Some("custom-title") => {
                custom = v.get("customTitle").and_then(|t| t.as_str()).map(String::from)
            }
            Some("summary") if custom.is_none() => {
                custom = v.get("summary").and_then(|t| t.as_str()).map(String::from)
            }
            Some("user") if first_prompt.is_none() => {
                if v.get("isMeta").and_then(|m| m.as_bool()) == Some(true) {
                    continue;
                }
                let content = &v["message"]["content"];
                let text = match content {
                    serde_json::Value::String(s) => Some(s.clone()),
                    serde_json::Value::Array(parts) => parts
                        .iter()
                        .find_map(|p| p.get("text").and_then(|t| t.as_str()).map(String::from)),
                    _ => None,
                };
                if let Some(t) = text.filter(|t| !t.trim_start().starts_with('<')) {
                    first_prompt = Some(t);
                }
            }
            _ => {}
        }
    }
    let t = custom.or(first_prompt)?;
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    Some(t.chars().take(140).collect())
}
