//! The conversation of a Claude session for the chat view, read from Claude Code's transcript
//! (`~/.claude/projects/<dir>/<sid>.jsonl`, one JSON object per line, append-only).

use crate::paths;
use pulldown_cmark::{CowStr, Event, LinkType, Options, Parser, Tag, TagEnd, html};
use serde::Serialize;
use serde_json::Value;
use std::io::{Read, Seek, SeekFrom};

/// Items sent when a conversation is opened; the rest on request.
const TAIL: usize = 300;
/// Longest tool input/output sent, in characters.
const MAX_DETAIL: usize = 6000;

#[derive(Serialize, Debug, PartialEq)]
#[serde(tag = "k", rename_all = "lowercase")]
pub enum Item {
    User { text: String, images: usize },
    /// `text` is Markdown until `read` turns it into HTML.
    Text { text: String, error: bool },
    Tool { id: String, name: String, title: String, input: String, old: String, new: String },
    Result { id: String, text: String, error: bool },
    Note { text: String },
}

#[derive(Serialize)]
pub struct Chunk {
    items: Vec<Item>,
    /// Byte offset to pass as `from` next time.
    next: u64,
    /// Older items left out.
    skipped: usize,
    /// `from` was not valid for this file: `items` starts over.
    reset: bool,
}

/// The transcript of conversation `sid`. It lies under the directory the session was started
/// in, which need not be its current one, so all project directories are searched.
fn find(sid: &str) -> Option<std::path::PathBuf> {
    if sid.is_empty() || !sid.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return None;
    }
    std::fs::read_dir(paths::home().join(".claude/projects"))
        .ok()?
        .flatten()
        .map(|e| e.path().join(format!("{sid}.jsonl")))
        .filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p)))
        .max()
        .map(|(_, p)| p)
}

/// Items after byte `from`; from the start only the last `TAIL` unless `all`.
pub fn read(sid: &str, from: u64, all: bool) -> anyhow::Result<Option<Chunk>> {
    let Some(path) = find(sid) else { return Ok(None) };
    let mut file = std::fs::File::open(path)?;
    let reset = from > file.metadata()?.len();
    let from = if reset { 0 } else { from };
    file.seek(SeekFrom::Start(from))?;
    let mut data = Vec::new();
    file.read_to_end(&mut data)?;
    // A line still being written is read next time.
    data.truncate(data.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1));
    let next = from + data.len() as u64;
    let mut items: Vec<Item> = String::from_utf8_lossy(&data).lines().flat_map(parse).collect();
    let skipped = if from == 0 && !all { items.len().saturating_sub(TAIL) } else { 0 };
    items.drain(..skipped);
    for i in &mut items {
        if let Item::Text { text, .. } = i {
            *text = markdown(text);
        }
    }
    Ok(Some(Chunk { items, next, skipped, reset }))
}

fn parse(line: &str) -> Vec<Item> {
    // Most of a transcript is bookkeeping: skip it without parsing.
    if !["\"user\"", "\"assistant\"", "\"queued_command\""].iter().any(|t| line.contains(t)) {
        return Vec::new();
    }
    let Ok(v) = serde_json::from_str::<Value>(line) else { return Vec::new() };
    let flag = |k: &str| v[k].as_bool() == Some(true);
    if flag("isMeta") || flag("isSidechain") {
        return Vec::new();
    }
    match v["type"].as_str() {
        // Sent while Claude was working.
        Some("attachment") if v["attachment"]["type"] == "queued_command" && v["attachment"]["commandMode"] == "prompt" => {
            user(&v["attachment"]["prompt"], true)
        }
        Some("user") if flag("isCompactSummary") => {
            vec![Item::Note { text: "Earlier conversation summarized to free up context".into() }]
        }
        Some("user") => user(&v["message"]["content"], v["origin"]["kind"] == "human"),
        Some("assistant") => assistant(&v["message"]["content"], flag("isApiErrorMessage")),
        _ => Vec::new(),
    }
}

fn user(content: &Value, human: bool) -> Vec<Item> {
    let one;
    let blocks = match content {
        Value::String(s) => {
            one = [serde_json::json!({ "type": "text", "text": s })];
            &one[..]
        }
        Value::Array(a) => a,
        _ => return Vec::new(),
    };
    let mut out = Vec::new();
    let mut texts = Vec::new();
    let mut images = 0;
    for b in blocks {
        match b["type"].as_str() {
            Some("text") => {
                let t = without(b["text"].as_str().unwrap_or(""), "system-reminder");
                let t = t.trim();
                if let Some(name) = tag(t, "command-name") {
                    texts.push(format!("{name} {}", tag(t, "command-args").unwrap_or("")).trim().to_string());
                } else if let Some(o) = tag(t, "local-command-stdout") {
                    let text = strip_ansi(o).trim().to_string();
                    if !text.is_empty() {
                        out.push(Item::Note { text: cut(&text) });
                    }
                } else if t.starts_with("[Request interrupted") {
                    out.push(Item::Note { text: "Interrupted".into() });
                } else if !t.is_empty() && (human || !t.starts_with('<')) {
                    texts.push(t.to_string());
                }
            }
            Some("image") => images += 1,
            Some("tool_result") => out.push(Item::Result {
                id: b["tool_use_id"].as_str().unwrap_or("").into(),
                text: cut(&strip_ansi(&result_text(&b["content"]))),
                error: b["is_error"].as_bool() == Some(true),
            }),
            _ => {}
        }
    }
    if !texts.is_empty() || images > 0 {
        out.push(Item::User { text: texts.join("\n\n"), images });
    }
    out
}

fn result_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .map(|b| match b["type"].as_str() {
                Some("text") => b["text"].as_str().unwrap_or("").to_string(),
                Some("image") => "[image]".into(),
                _ => String::new(),
            })
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn assistant(content: &Value, error: bool) -> Vec<Item> {
    let mut out = Vec::new();
    for b in content.as_array().into_iter().flatten() {
        match b["type"].as_str() {
            Some("text") => {
                let text = b["text"].as_str().unwrap_or("").trim();
                if !text.is_empty() {
                    out.push(Item::Text { text: text.into(), error });
                }
            }
            Some("tool_use") => out.push(tool(b)),
            _ => {}
        }
    }
    out
}

fn tool(b: &Value) -> Item {
    let input = &b["input"];
    let get = |k: &str| input[k].as_str().unwrap_or("");
    let first = |keys: &[&str]| keys.iter().map(|k| get(k)).find(|s| !s.is_empty()).unwrap_or("").to_string();
    let name = b["name"].as_str().unwrap_or("").to_string();
    let title = first(&["description", "file_path", "notebook_path", "pattern", "query", "url", "skill", "command", "prompt"]);
    let edit = matches!(name.as_str(), "Edit" | "Write");
    let shown = if edit {
        String::new()
    } else if !get("command").is_empty() {
        get("command").to_string()
    } else {
        serde_json::to_string_pretty(input).unwrap_or_default()
    };
    Item::Tool {
        id: b["id"].as_str().unwrap_or("").into(),
        title: title.lines().next().unwrap_or("").chars().take(200).collect(),
        input: cut(&shown),
        old: cut(get("old_string")),
        new: cut(if name == "Write" { get("content") } else { get("new_string") }),
        name,
    }
}

fn cut(s: &str) -> String {
    match s.char_indices().nth(MAX_DETAIL) {
        Some((i, _)) => format!("{}\n… (cut, see the terminal)", &s[..i]),
        None => s.into(),
    }
}

/// Text inside the first `<name>…</name>`.
fn tag<'a>(s: &'a str, name: &str) -> Option<&'a str> {
    let start = s.find(&format!("<{name}>"))? + name.len() + 2;
    let len = s[start..].find(&format!("</{name}>"))?;
    Some(s[start..start + len].trim())
}

/// `s` without its `<name>…</name>` blocks at the start (added by Claude Code, not typed).
fn without(s: &str, name: &str) -> String {
    let mut s = s.trim_start();
    let end = format!("</{name}>");
    while s.starts_with(&format!("<{name}>")) {
        let Some(i) = s.find(&end) else { break };
        s = s[i + end.len()..].trim_start();
    }
    s.into()
}

/// Drop terminal colour codes (`ESC [ … letter`).
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
        } else if chars.next_if_eq(&'[').is_some() {
            while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {}
        }
    }
    out
}

/// Markdown as HTML that is safe inside the hub's own page, which can do anything the user can:
/// HTML in the text is shown as text, only web links keep their address (others become
/// `hubfile:` links that the page opens as file previews), and images are not loaded, since
/// their address could carry data out.
fn markdown(text: &str) -> String {
    let opts = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let events = Parser::new_ext(text, opts).map(|ev| match ev {
        Event::Html(t) | Event::InlineHtml(t) => Event::Text(t),
        Event::Start(Tag::Link { link_type, dest_url, title, id }) => link(link_type, dest_url, title, id),
        Event::Start(Tag::Image { link_type, dest_url, title, id }) => link(link_type, dest_url, title, id),
        Event::End(TagEnd::Image) => Event::End(TagEnd::Link),
        ev => ev,
    });
    let mut out = String::new();
    html::push_html(&mut out, events);
    out
}

fn link<'a>(link_type: LinkType, url: CowStr<'a>, title: CowStr<'a>, id: CowStr<'a>) -> Event<'a> {
    let low = url.to_ascii_lowercase();
    let web = ["http://", "https://", "mailto:"].iter().any(|p| low.starts_with(p));
    let dest_url = if web { url } else { format!("hubfile:{url}").into() };
    Event::Start(Tag::Link { link_type, dest_url, title, id })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_is_safe_in_the_page() {
        let h = markdown("<script>x()</script>\n\na <img src=x onerror=y()> b");
        assert!(!h.contains("<script") && !h.contains("<img"), "{h}");
        let h = markdown("[a](javascript:x()) [b](JaVaScRiPt:x) [c](data:text/html,x) <javascript:x>");
        assert!(!h.to_lowercase().contains("href=\"javascript") && !h.contains("href=\"data"), "{h}");
        let h = markdown("![s](https://evil.example/?q=secret)");
        assert!(!h.contains("<img") && h.contains("<a href=\"https://evil.example"), "{h}");
        let h = markdown("```x\"><script>\n<b>\n```\n[q](<a\" onclick=\"x>)");
        assert!(!h.contains("<script") && !h.contains("<b>") && !h.contains("\" onclick=\"x"), "{h}");
        let h = markdown("[f](src/a.rs) **b** [w](https://a.se)");
        assert!(h.contains("href=\"hubfile:src/a.rs\"") && h.contains("<strong>b</strong>") && h.contains("href=\"https://a.se\""), "{h}");
    }

    #[test]
    fn transcript_lines() {
        let p = |s: &str| parse(s);
        let u = |t: &str| vec![Item::User { text: t.into(), images: 0 }];
        assert_eq!(p(r#"{"type":"user","origin":{"kind":"human"},"message":{"content":"<b> hej"}}"#), u("<b> hej"));
        assert_eq!(p(r#"{"type":"user","message":{"content":"<system-reminder>x</system-reminder>\nhej"}}"#), u("hej"));
        assert_eq!(p(r#"{"type":"user","message":{"content":"<command-name>/model</command-name><command-args>opus</command-args>"}}"#), u("/model opus"));
        assert_eq!(p(r#"{"type":"user","message":{"content":"<task-notification>x</task-notification>"}}"#), vec![]);
        assert_eq!(p(r#"{"type":"user","isMeta":true,"message":{"content":"x"}}"#), vec![]);
        assert_eq!(p(r#"{"type":"assistant","isSidechain":true,"message":{"content":[{"type":"text","text":"x"}]}}"#), vec![]);
        assert_eq!(p(r#"{"type":"attachment","attachment":{"type":"queued_command","commandMode":"prompt","prompt":"mer"}}"#), u("mer"));
        assert_eq!(p(r#"{"type":"attachment","attachment":{"type":"queued_command","commandMode":"task-notification","prompt":"x"}}"#), vec![]);
        assert_eq!(
            p(r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t","is_error":true,"content":[{"type":"text","text":"\u001b[31mfel\u001b[0m"}]}]}}"#),
            vec![Item::Result { id: "t".into(), text: "fel".into(), error: true }]
        );
        let long = cut(&"å".repeat(MAX_DETAIL + 5));
        assert!(long.starts_with('å') && long.contains("cut"));
    }

    #[test]
    fn only_conversation_ids() {
        assert!(find("../x").is_none() && find("").is_none() && find("a/b").is_none());
    }
}
