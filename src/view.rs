//! File browser listings and server-rendered previews (Markdown, text, JSON, CSV, diffs).
//! Rendered pages carry a CSP without scripts, so a previewed file cannot drive the hub.

use pulldown_cmark::{CowStr, Event, Options, Parser, Tag, TagEnd, html};
use serde::Serialize;
use std::path::Path;

/// Largest file rendered as text; bigger ones are offered as a raw download.
const MAX_TEXT: u64 = 8 * 1024 * 1024;

pub const CSP: &str = "default-src 'none'; img-src 'self' data: https:; media-src 'self'; \
                       style-src 'unsafe-inline'; form-action 'none'; base-uri 'none'";

#[derive(Serialize)]
pub struct Entry {
    name: String,
    dir: bool,
    size: u64,
    modified: u64,
}

#[derive(Serialize)]
pub struct Listing {
    path: String,
    display: String,
    entries: Vec<Entry>,
}

pub fn list(dir: &Path) -> anyhow::Result<Listing> {
    let mut entries = Vec::new();
    for e in std::fs::read_dir(dir)?.flatten().take(5000) {
        // Follow symlinks so linked directories browse like directories.
        let meta = std::fs::metadata(e.path()).or_else(|_| e.metadata());
        let Ok(meta) = meta else { continue };
        entries.push(Entry {
            name: e.file_name().to_string_lossy().into_owned(),
            dir: meta.is_dir(),
            size: if meta.is_dir() { 0 } else { meta.len() },
            modified: meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_millis() as u64),
        });
    }
    entries.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    let path = crate::paths::display(dir);
    Ok(Listing { display: crate::paths::tilde(&path), path, entries })
}

/// Render a file as a standalone HTML page for the preview iframe.
pub fn render(path: &Path) -> anyhow::Result<String> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let len = std::fs::metadata(path)?.len();
    if len > MAX_TEXT {
        return Ok(page(&name, &too_big(path, len), ""));
    }
    let bytes = std::fs::read(path)?;
    let Ok(text) = String::from_utf8(bytes) else {
        return Ok(page(&name, &binary(path, len), ""));
    };
    let dir = path.parent().unwrap_or(Path::new("/"));
    let body = match ext.as_str() {
        "md" | "markdown" | "mdx" => return Ok(page(&name, &markdown(&text, dir), "md")),
        "json" => match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(v) => pre(&serde_json::to_string_pretty(&v).unwrap_or(text)),
            Err(_) => pre(&text),
        },
        "csv" => table(&text, b','),
        "tsv" => table(&text, b'\t'),
        "diff" | "patch" => diff(&text),
        _ => pre(&text),
    };
    Ok(page(&name, &body, "code"))
}

fn page(title: &str, body: &str, class: &str) -> String {
    format!(
        "<!doctype html><html><head><meta charset=utf-8><title>{}</title><base target=_blank>\
         <style>{STYLE}</style></head><body class={class}>{body}</body></html>",
        esc(title)
    )
}

fn too_big(path: &Path, len: u64) -> String {
    format!(
        "<p class=msg>{} is {:.1} MB, too large to preview. <a href=\"{}\">Download</a></p>",
        esc(&path.to_string_lossy()),
        len as f64 / 1e6,
        file_url(path)
    )
}

fn binary(path: &Path, len: u64) -> String {
    format!(
        "<p class=msg>{} is a binary file ({len} bytes). <a href=\"{}\">Download</a></p>",
        esc(&path.to_string_lossy()),
        file_url(path)
    )
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn file_url(path: &Path) -> String {
    format!("/api/file?path={}", enc(&path.to_string_lossy()))
}

fn view_url(path: &Path) -> String {
    format!("/api/view?path={}", enc(&path.to_string_lossy()))
}

fn pre(text: &str) -> String {
    let lines: String = text
        .lines()
        .map(|l| format!("<span class=l>{}</span>\n", esc(l)))
        .collect();
    format!("<pre>{lines}</pre>")
}

/// Unified diff (git or plain) with per-file headers, old/new line numbers and coloured lines.
/// Text outside files (commit message of a `git format-patch`, etc.) is kept as-is.
fn diff(text: &str) -> String {
    let mut out = String::new();
    let (mut old, mut new) = (0u64, 0u64);
    let mut in_hunk = false;
    let mut lines = text.lines().peekable();
    let row = |class: &str, o: &str, n: &str, t: &str| {
        format!("<tr class={class}><td class=n>{o}</td><td class=n>{n}</td><td class=t>{}</td></tr>", esc(t))
    };
    let mut table_open = false;
    let open = |out: &mut String, table_open: &mut bool| {
        if !*table_open {
            out.push_str("<table class=diff>");
            *table_open = true;
        }
    };
    let close = |out: &mut String, table_open: &mut bool| {
        if *table_open {
            out.push_str("</table>");
            *table_open = false;
        }
    };
    while let Some(l) = lines.next() {
        let next_is_plus = lines.peek().is_some_and(|n| n.starts_with("+++ "));
        if l.starts_with("diff --git ") || (l.starts_with("--- ") && next_is_plus) {
            close(&mut out, &mut table_open);
            in_hunk = false;
            // File header: collect its lines up to the first hunk.
            let mut head = vec![l];
            while let Some(n) = lines.peek() {
                if n.starts_with("@@") || n.starts_with("diff --git ") {
                    break;
                }
                head.push(lines.next().unwrap());
            }
            out.push_str(&file_header(&head));
            continue;
        }
        if let Some((o, n)) = l.strip_prefix("@@ ").and_then(hunk_start) {
            (old, new, in_hunk) = (o, n, true);
            open(&mut out, &mut table_open);
            out.push_str(&row("h", "", "", l));
            continue;
        }
        if in_hunk {
            match l.chars().next() {
                Some('+') => {
                    out.push_str(&row("a", "", &new.to_string(), l));
                    new += 1;
                    continue;
                }
                Some('-') => {
                    out.push_str(&row("d", &old.to_string(), "", l));
                    old += 1;
                    continue;
                }
                Some(' ') | None => {
                    out.push_str(&row("c", &old.to_string(), &new.to_string(), l));
                    (old, new) = (old + 1, new + 1);
                    continue;
                }
                Some('\\') => {
                    out.push_str(&row("m", "", "", l));
                    continue;
                }
                _ => in_hunk = false,
            }
        }
        close(&mut out, &mut table_open);
        out.push_str(&format!("<pre class=x>{}</pre>", esc(l)));
    }
    close(&mut out, &mut table_open);
    format!("<div class=diffs>{out}</div>")
}

/// `-12,5 +14,6 @@ ...` → (12, 14).
fn hunk_start(rest: &str) -> Option<(u64, u64)> {
    let mut parts = rest.split_whitespace();
    let num = |p: Option<&str>, sign: char| -> Option<u64> {
        p?.strip_prefix(sign)?.split(',').next()?.parse().ok()
    };
    Some((num(parts.next(), '-')?, num(parts.next(), '+')?))
}

/// Header block of one file: shows the path (old → new when renamed) and keeps the git
/// metadata lines (mode changes, similarity, binary) visible but dimmed.
fn file_header(head: &[&str]) -> String {
    let strip = |p: &str| {
        let p = p.split('\t').next().unwrap_or(p);
        p.strip_prefix("a/").or_else(|| p.strip_prefix("b/")).unwrap_or(p).to_string()
    };
    let (mut from, mut to) = (None, None);
    let mut meta = Vec::new();
    for l in head {
        if let Some(p) = l.strip_prefix("--- ") {
            from = Some(strip(p));
        } else if let Some(p) = l.strip_prefix("+++ ") {
            to = Some(strip(p));
        } else if let Some(p) = l.strip_prefix("rename from ") {
            from = Some(p.to_string());
        } else if let Some(p) = l.strip_prefix("rename to ") {
            to = Some(p.to_string());
        } else if let Some(rest) = l.strip_prefix("diff --git ") {
            // Fallback for header-only entries (mode change, binary): "a/x b/x".
            if let Some((a, b)) = rest.split_once(" b/") {
                from.get_or_insert(strip(a));
                to.get_or_insert(b.to_string());
            }
        } else if !l.starts_with("index ") {
            meta.push(*l);
        }
    }
    let name = match (from.as_deref(), to.as_deref()) {
        (Some("/dev/null"), Some(t)) => format!("{} <span class=tag>new</span>", esc(t)),
        (Some(f), Some("/dev/null")) => format!("{} <span class=tag>deleted</span>", esc(f)),
        (Some(f), Some(t)) if f != t => format!("{} → {}", esc(f), esc(t)),
        (f, t) => esc(t.or(f).unwrap_or("")),
    };
    let meta: String = meta.iter().map(|m| format!("<div class=meta>{}</div>", esc(m))).collect();
    format!("<div class=file>{name}{meta}</div>")
}

fn table(text: &str, sep: u8) -> String {
    let mut out = String::from("<table>");
    for (i, row) in csv_rows(text, sep as char).iter().take(5000).enumerate() {
        let cell = if i == 0 { "th" } else { "td" };
        out.push_str("<tr>");
        for c in row {
            out.push_str(&format!("<{cell}>{}</{cell}>", esc(c)));
        }
        out.push_str("</tr>");
    }
    out + "</table>"
}

/// Minimal CSV: quoted fields with doubled quotes, newlines inside quotes.
fn csv_rows(text: &str, sep: char) -> Vec<Vec<String>> {
    let (mut rows, mut row, mut field, mut quoted) = (Vec::new(), Vec::new(), String::new(), false);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                field.push('"');
            }
            '"' if quoted => quoted = false,
            '"' if field.is_empty() => quoted = true,
            c if c == sep && !quoted => row.push(std::mem::take(&mut field)),
            '\r' if !quoted => {}
            '\n' if !quoted => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            c => field.push(c),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

/// Markdown with local links/images rewritten to hub URLs relative to the file's directory.
fn markdown(text: &str, dir: &Path) -> String {
    let local = |url: &str| -> Option<std::path::PathBuf> {
        if url.is_empty() || url.starts_with('#') || url.contains("://") || url.starts_with("mailto:") {
            return None;
        }
        let url = url.split('#').next().unwrap_or(url);
        let p = crate::paths::expand(url);
        Some(if p.is_absolute() { p } else { dir.join(p) })
    };
    let opts = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_GFM;
    let events = Parser::new_ext(text, opts).map(|ev| match ev {
        Event::Start(Tag::Image { link_type, dest_url, title, id }) => {
            let dest_url = match local(&dest_url) {
                Some(p) => CowStr::from(file_url(&p)),
                None => dest_url,
            };
            Event::Start(Tag::Image { link_type, dest_url, title, id })
        }
        // Local links stay in the preview frame; web links open a new tab (via <base>).
        Event::Start(Tag::Link { dest_url, title, .. }) => {
            let (href, target) = match local(&dest_url) {
                Some(p) if p.is_dir() || matches!(p.extension().and_then(|e| e.to_str()), Some("md" | "markdown")) || !p.exists() => {
                    (view_url(&p), "_self")
                }
                Some(p) => (file_url(&p), "_self"),
                None if dest_url.starts_with('#') => (dest_url.to_string(), "_self"),
                None => (dest_url.to_string(), "_blank"),
            };
            Event::InlineHtml(CowStr::from(format!(
                "<a href=\"{}\" title=\"{}\" target={target}>",
                esc(&href),
                esc(&title)
            )))
        }
        Event::End(TagEnd::Link) => Event::InlineHtml(CowStr::from("</a>")),
        ev => ev,
    });
    let mut out = String::new();
    html::push_html(&mut out, events);
    format!("<article>{out}</article>")
}

const STYLE: &str = r#"
:root { color-scheme: dark; --fg:#d7dae0; --dim:#8a909c; --line:#2a2e38; --bg:#15171c; --code:#1c1f26; --link:#7cb7ff; }
html { background: var(--bg); color: var(--fg); }
body { margin: 0; font: 14px/1.55 system-ui, "Segoe UI", sans-serif; }
a { color: var(--link); }
.msg { margin: 2em; color: var(--dim); }
body.code pre { margin: 0; padding: 8px 0; font: 12.5px/1.5 ui-monospace, "Cascadia Mono", Consolas, monospace;
  counter-reset: l; white-space: pre-wrap; word-break: break-word; tab-size: 4; }
body.code .l { display: block; padding: 0 12px 0 4.5em; text-indent: -3.5em; counter-increment: l; }
body.code .l::before { content: counter(l); display: inline-block; width: 2.5em; margin-right: 1em;
  text-align: right; color: var(--dim); opacity: .6; user-select: none; }
body.code .l:hover { background: #1f232b; }
table { border-collapse: collapse; margin: 8px; font: 12.5px ui-monospace, "Cascadia Mono", Consolas, monospace; }
th, td { border: 1px solid var(--line); padding: 3px 8px; text-align: left; vertical-align: top; }
th { background: var(--code); position: sticky; top: 0; }
tr:nth-child(even) td { background: #191c22; }
article { max-width: 860px; margin: 0 auto; padding: 16px 24px 48px; }
article h1, article h2 { border-bottom: 1px solid var(--line); padding-bottom: .25em; }
article code { background: var(--code); padding: .1em .35em; border-radius: 4px; font: .9em ui-monospace, "Cascadia Mono", Consolas, monospace; }
article pre { background: var(--code); padding: 10px 12px; border-radius: 6px; overflow-x: auto; }
article pre code { background: none; padding: 0; }
article blockquote { margin: 0; padding: 0 1em; color: var(--dim); border-left: 3px solid var(--line); }
article img { max-width: 100%; }
article table { margin: 8px 0; font-family: inherit; }
article hr { border: 0; border-top: 1px solid var(--line); }
article input[type=checkbox] { margin-right: .4em; }
.diffs { font: 12.5px/1.5 ui-monospace, "Cascadia Mono", Consolas, monospace; padding-bottom: 24px; }
.diffs pre.x { margin: 0; padding: 0 12px; color: var(--dim); white-space: pre-wrap; }
.diffs .file { position: sticky; top: 0; z-index: 1; margin-top: 12px; padding: 6px 12px; background: var(--code);
  border-top: 1px solid var(--line); border-bottom: 1px solid var(--line); font-weight: 600; }
.diffs .file .meta { font-weight: normal; color: var(--dim); }
.diffs .tag { font-weight: normal; font-size: 11px; padding: 0 6px; border-radius: 8px; background: var(--line); color: var(--dim); }
table.diff { width: 100%; margin: 0; font: inherit; border-collapse: collapse; table-layout: fixed; }
table.diff td { border: 0; padding: 0 8px; }
table.diff tr:nth-child(even) td { background: none; }
table.diff td.n { width: 3.5em; text-align: right; color: var(--dim); opacity: .6; user-select: none; }
table.diff td.t { white-space: pre-wrap; word-break: break-word; tab-size: 4; }
table.diff tr.a td { background: #16301f; } table.diff tr.a td.t { color: #b6f0c4; }
table.diff tr.d td { background: #3a1a1d; } table.diff tr.d td.t { color: #f3b8bd; }
table.diff tr.h td { background: #1a2333; color: #8fb3e8; padding: 2px 8px; }
table.diff tr.m td.t { color: var(--dim); font-style: italic; }
table.diff tr.c:hover td, table.diff tr.a:hover td, table.diff tr.d:hover td { filter: brightness(1.25); }
"#;
