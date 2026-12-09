//! `claude-hub hook <event>`: called by Claude Code hooks inside a hub session.
//! Records the session status and Claude session id as tmux options.

use crate::tmux;
use std::io::Read;

pub fn run(event: &str) -> anyhow::Result<()> {
    let Ok(id) = std::env::var("HUB_ID") else {
        return Ok(()); // not running under the hub
    };
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).ok();
    let payload: serde_json::Value = serde_json::from_str(&input).unwrap_or_default();
    let field = |k: &str| payload.get(k).and_then(|v| v.as_str()).unwrap_or("");

    // Why Claude is waiting on the user: tells the browser what to notify about.
    let reason = |tool: &str| match tool {
        "AskUserQuestion" => "question",
        "ExitPlanMode" => "plan",
        _ => "permission",
    };
    let tool = field("tool_name");
    let (status, why) = match event {
        "SessionStart" | "Stop" => (Some("idle"), ""),
        "PreToolUse" if matches!(tool, "AskUserQuestion" | "ExitPlanMode") => (Some("waiting"), reason(tool)),
        "UserPromptSubmit" | "PreToolUse" | "PostToolUse" => (Some("working"), ""),
        "PermissionRequest" => (Some("waiting"), reason(tool)),
        "Notification" => {
            let kind = field("notification_type");
            let msg = field("message").to_lowercase();
            if kind == "elicitation_dialog" {
                (Some("waiting"), "question")
            } else if kind == "permission_prompt" || msg.contains("permission") {
                (Some("waiting"), "permission")
            } else {
                (None, "")
            }
        }
        "SessionEnd" => (Some("ended"), ""),
        _ => (None, ""),
    };
    if let Some(status) = status {
        tmux::set_option(&id, "@hub_status", status)?;
        tmux::set_option(&id, "@hub_reason", why)?;
        tmux::set_option(&id, "@hub_since", &tmux::now_ms().to_string())?;
    }
    if event == "PostToolUse" {
        let input = &payload["tool_input"];
        if works_on_pr(tool, input) {
            attach(&id, find_urls(&payload["tool_response"], pr_urls), "")?;
        }
        if tool == "Bash" {
            let cmd = input["command"].as_str().unwrap_or("");
            attach(&id, command_pr_urls(cmd, field("cwd"), origin_repo), "")?;
        }
        if works_on_artifact(tool, input) {
            let mut urls = find_urls(&payload["tool_response"], artifact_urls);
            urls.extend(artifact_urls(input["url"].as_str().unwrap_or("")));
            attach(&id, urls, &artifact_title(input))?;
        }
    }
    let sid = field("session_id");
    if !sid.is_empty() {
        tmux::set_option(&id, "@claude_sid", sid)?;
    }
    Ok(())
}

/// Whether a tool call acts on a specific pull request (create, view, edit, merge,
/// comment, review...), as opposed to listing or searching many.
fn works_on_pr(tool: &str, input: &serde_json::Value) -> bool {
    let tool = tool.to_lowercase();
    if tool.contains("pull_request") {
        return !(tool.contains("list") || tool.contains("search"));
    }
    if tool != "bash" {
        return false;
    }
    let cmd = input["command"].as_str().unwrap_or("");
    const VERBS: &[&str] = &[
        "gh pr create", "gh pr view", "gh pr edit", "gh pr merge", "gh pr comment", "gh pr review",
        "gh pr checks", "gh pr ready", "gh pr reopen", "gh pr close", "gh pr checkout", "gh pr diff",
        "az repos pr create", "az repos pr show", "az repos pr update", "az repos pr set-vote",
        "az repos pr reviewer", "az repos pr work-item",
    ];
    let words = cmd.split_whitespace().collect::<Vec<_>>().join(" ");
    VERBS.iter().any(|v| words.contains(v))
}

/// Whether a tool call publishes a claude.ai artifact (or edits a Claude Docs doc).
fn works_on_artifact(tool: &str, input: &serde_json::Value) -> bool {
    let tool = tool.to_lowercase();
    if tool == "artifact" {
        return matches!(input["action"].as_str().unwrap_or("publish"), "publish");
    }
    tool.contains("claude_docs") && (tool.ends_with("__batch") || tool.ends_with("__update"))
}

/// The artifact's name: the given title, a new doc's name, or the HTML page's <title>.
fn artifact_title(input: &serde_json::Value) -> String {
    let given = input["title"].as_str().or(input["container"]["create"]["name"].as_str());
    if let Some(t) = given {
        return t.to_string();
    }
    let file = input["file_path"].as_str().unwrap_or("");
    if !file.ends_with(".html") || input["asset"].as_bool() == Some(true) {
        return String::new();
    }
    let html = std::fs::read_to_string(file).unwrap_or_default();
    html.split_once("<title>")
        .and_then(|(_, rest)| rest.split_once("</title>"))
        .map(|(t, _)| t.trim().to_string())
        .unwrap_or_default()
}

/// The session name to show for a Claude session that was started without a name:
/// the terminal title Claude Code sets from the conversation, minus its status glyph.
/// None until Claude has picked a title of its own.
pub fn name_from_title(title: &str) -> Option<String> {
    let name = title.trim_start_matches(|c: char| !c.is_alphanumeric()).trim();
    (!name.is_empty() && name != "Claude Code").then(|| name.chars().take(60).collect())
}

/// Links (PRs, artifacts) worked on in the session, oldest first, as stored in
/// `@hub_links`: entries separated by tabs, each `<url> <title>`.
pub fn parse_links(raw: &str) -> Vec<(String, String)> {
    raw.split('\t')
        .filter_map(|e| {
            let (url, title) = e.split_once(' ').unwrap_or((e, ""));
            (!url.is_empty()).then(|| (url.to_string(), title.to_string()))
        })
        .collect()
}

/// Add `urls` (newest last) to the session's links; `title` labels them unless empty.
pub fn attach(id: &str, urls: Vec<String>, title: &str) -> anyhow::Result<()> {
    if urls.is_empty() {
        return Ok(());
    }
    let title: String = title.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(80).collect();
    let mut links = parse_links(&tmux::get_option(id, "@hub_links"));
    for url in urls {
        let old = links.iter().position(|(u, _)| *u == url).map(|i| links.remove(i).1);
        let t = if title.is_empty() { old.unwrap_or_default() } else { title.clone() };
        links.push((url, t));
    }
    let skip = links.len().saturating_sub(30);
    let raw: Vec<String> = links[skip..].iter().map(|(u, t)| format!("{u} {t}").trim_end().to_string()).collect();
    tmux::set_option(id, "@hub_links", &raw.join("\t"))
}

/// All URLs `find` recognises in the string values of `v`, without duplicates.
fn find_urls(v: &serde_json::Value, find: fn(&str) -> Vec<String>) -> Vec<String> {
    fn walk(v: &serde_json::Value, find: fn(&str) -> Vec<String>, out: &mut Vec<String>) {
        match v {
            serde_json::Value::String(s) => out.extend(find(s).into_iter().filter(|u| !out.contains(u)).collect::<Vec<_>>()),
            serde_json::Value::Array(a) => a.iter().for_each(|x| walk(x, find, out)),
            serde_json::Value::Object(o) => o.values().for_each(|x| walk(x, find, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(v, find, &mut out);
    out
}

/// URL-like tokens starting with https:// in `text`, split into path segments
/// (["https:", "", host, ...]), stopping at a query, fragment or delimiter.
fn url_parts(text: &str) -> impl Iterator<Item = Vec<&str>> {
    text.match_indices("https://").map(move |(start, _)| {
        let rest = &text[start..];
        let end = rest
            .find(|c: char| c.is_whitespace() || "\"'<>()[]{},`|?#".contains(c))
            .unwrap_or(rest.len());
        rest[..end].split('/').collect()
    })
}

/// Links to claude.ai artifacts in `text`, normalised to end at the artifact id.
pub fn artifact_urls(text: &str) -> Vec<String> {
    let id_ok = |s: Option<&&str>| s.is_some_and(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
    let mut urls = Vec::new();
    for parts in url_parts(text) {
        if parts.get(2) != Some(&"claude.ai") {
            continue;
        }
        let keep = if parts.get(3) == Some(&"artifact") && id_ok(parts.get(4)) {
            5
        } else if parts.get(3) == Some(&"code") && parts.get(4) == Some(&"artifact") && id_ok(parts.get(5)) {
            6
        } else {
            continue;
        };
        let url = parts[..keep].join("/");
        if !urls.contains(&url) {
            urls.push(url);
        }
    }
    urls
}

/// GitHub PRs a shell command acts on, named in the command itself rather than its
/// output: `gh pr <verb> <n|url> [-R owner/repo]` (repo from `-R`, else the origin
/// remote of the directory the command runs in) and `gh api .../repos/<o>/<r>/pulls/<n>...`.
/// `repo_of(dir)` gives `owner/repo` of a directory's GitHub remote.
fn command_pr_urls(cmd: &str, cwd: &str, repo_of: fn(&str) -> Option<String>) -> Vec<String> {
    const VERBS: &[&str] =
        &["view", "edit", "merge", "comment", "review", "checks", "ready", "reopen", "close", "checkout", "diff"];
    let home = std::env::var("HOME").unwrap_or_default();
    let mut dir = cwd.to_string();
    let mut urls = Vec::new();
    for words in shell_commands(cmd) {
        let w: Vec<&str> = words.iter().map(String::as_str).collect();
        let url = match w.as_slice() {
            ["cd", to, ..] => {
                let to = to.replacen('~', &home, usize::from(to.starts_with('~')));
                dir = if to.starts_with('/') { to } else { format!("{dir}/{to}") };
                None
            }
            ["gh", "pr", verb, rest @ ..] if VERBS.contains(verb) => {
                let repo = rest.windows(2).find(|p| p[0] == "-R" || p[0] == "--repo").map(|p| p[1].to_string());
                rest.iter().find_map(|a| {
                    if let Some(u) = pr_urls(a).into_iter().next() {
                        return Some(u);
                    }
                    let n = a.trim_start_matches('#');
                    (!n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
                        .then(|| repo.clone().or_else(|| repo_of(&dir)))
                        .flatten()
                        .map(|r| format!("https://github.com/{r}/pull/{n}"))
                })
            }
            ["gh", "api", rest @ ..] => rest.iter().find_map(|a| {
                let p: Vec<&str> = a.trim_start_matches('/').split(['/', '?']).collect();
                let num = p.get(4).is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
                (p.first() == Some(&"repos") && p.get(3) == Some(&"pulls") && num)
                    .then(|| format!("https://github.com/{}/{}/pull/{}", p[1], p[2], p[4]))
            }),
            _ => None,
        };
        if let Some(url) = url.filter(|u| !urls.contains(u)) {
            urls.push(url);
        }
    }
    urls
}

/// The simple commands in a shell command line, as words with quotes removed: split at
/// `;`, `&`, `|` and newlines outside quotes, so quoted text is never taken for a command.
fn shell_commands(line: &str) -> Vec<Vec<String>> {
    let (mut cmds, mut words, mut word) = (Vec::new(), Vec::new(), None::<String>);
    let mut quote = None;
    for c in line.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => word.get_or_insert_with(String::new).push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                word.get_or_insert_with(String::new);
            }
            (None, c) if c.is_whitespace() || matches!(c, ';' | '&' | '|') => {
                words.extend(word.take());
                if c != ' ' && c != '\t' && !words.is_empty() {
                    cmds.push(std::mem::take(&mut words));
                }
            }
            (None, c) => word.get_or_insert_with(String::new).push(c),
        }
    }
    words.extend(word);
    if !words.is_empty() {
        cmds.push(words);
    }
    cmds
}

/// `owner/repo` of the GitHub origin remote of `dir`.
fn origin_repo(dir: &str) -> Option<String> {
    let out = std::process::Command::new("git").args(["-C", dir, "remote", "get-url", "origin"]).output().ok()?;
    let url = String::from_utf8(out.stdout).ok()?;
    let path = url.trim().split_once("github.com").map(|(_, p)| p.trim_start_matches([':', '/']))?;
    let path = path.trim_end_matches('/').trim_end_matches(".git");
    (path.split('/').count() == 2).then(|| path.to_string())
}

/// Web links to GitHub or Azure DevOps pull requests in `text`, normalised to
/// end at the PR number.
pub fn pr_urls(text: &str) -> Vec<String> {
    let mut urls = Vec::new();
    for parts in url_parts(text) {
        let host = parts.get(2).copied().unwrap_or("");
        let is_num = |i: usize| parts.get(i).is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
        // github.com/<owner>/<repo>/pull/<n>
        let keep = if host == "github.com" && parts.get(5) == Some(&"pull") && is_num(6) {
            7
        // dev.azure.com/<org>/<project>/_git/<repo>/pullrequest/<n>
        } else if host == "dev.azure.com" && parts.get(5) == Some(&"_git") && parts.get(7) == Some(&"pullrequest") && is_num(8) {
            9
        // <org>.visualstudio.com/<project>/_git/<repo>/pullrequest/<n>
        } else if host.ends_with(".visualstudio.com") && parts.get(4) == Some(&"_git") && parts.get(6) == Some(&"pullrequest") && is_num(7) {
            8
        } else {
            continue;
        };
        let url = parts[..keep].join("/");
        if !urls.contains(&url) {
            urls.push(url);
        }
    }
    urls
}

#[cfg(test)]
mod tests {
    use super::{artifact_urls, command_pr_urls, name_from_title, parse_links, pr_urls, works_on_artifact, works_on_pr};
    use serde_json::json;

    #[test]
    fn names_from_claude_titles() {
        assert_eq!(name_from_title("✳ Strukton accelerometer sensor logs").as_deref(), Some("Strukton accelerometer sensor logs"));
        assert_eq!(name_from_title("◐ Claude hub reconnecting loop").as_deref(), Some("Claude hub reconnecting loop"));
        assert_eq!(name_from_title("✳ Claude Code"), None);
        assert_eq!(name_from_title(""), None);
    }

    #[test]
    fn only_pr_work_counts() {
        let bash = |c: &str| works_on_pr("Bash", &json!({ "command": c }));
        assert!(bash("gh pr create --title x --body y"));
        assert!(bash("cd repo &&  gh  pr view 12"));
        assert!(bash("az repos pr create --source-branch b"));
        assert!(!bash("gh search prs --author @me"));
        assert!(!bash("gh pr list --state all"));
        assert!(!bash("echo https://github.com/o/r/pull/1"));
        assert!(works_on_pr("mcp__github__create_pull_request", &json!({})));
        assert!(!works_on_pr("mcp__github__list_pull_requests", &json!({})));
        assert!(!works_on_pr("WebFetch", &json!({})));
    }

    #[test]
    fn prs_named_in_commands() {
        let repo = |d: &str| (d == "/home/x/r").then(|| "o/r".to_string());
        let urls = |c: &str| command_pr_urls(c, "/home/x", repo);
        assert_eq!(urls("gh pr view 922 -R Axentia/VPC --json body"), ["https://github.com/Axentia/VPC/pull/922"]);
        assert_eq!(urls("cd r && gh pr view 12 --json body"), ["https://github.com/o/r/pull/12"]);
        assert_eq!(urls("cd /home/x/r; gh pr comment '#7' -b hi"), ["https://github.com/o/r/pull/7"]);
        assert_eq!(urls("gh pr view https://github.com/a/b/pull/3"), ["https://github.com/a/b/pull/3"]);
        assert_eq!(
            urls("gh api -X POST repos/A/V/pulls/922/comments/48/replies -f body=x"),
            ["https://github.com/A/V/pull/922"]
        );
        assert_eq!(urls("gh api '/repos/A/V/pulls/5?per_page=1'"), ["https://github.com/A/V/pull/5"]);
        assert!(urls("gh api repos/A/V/pulls --jq .").is_empty());
        assert!(urls("gh pr view 12").is_empty()); // /home/x has no GitHub remote
        assert!(urls("gh pr list --limit 5 -R o/r").is_empty());
        assert!(urls("gh pr create --title 5 -R o/r").is_empty());
        assert!(urls("echo gh pr view 3 -R o/r").is_empty());
        assert!(urls(r#"echo '{"command":"cd r && gh pr view 9"}' | x"#).is_empty());
    }

    #[test]
    fn finds_pr_links() {
        let text = "Created https://github.com/o/r/pull/12\n see https://dev.azure.com/Org/Proj/_git/repo/pullrequest/4928?_a=files \
            and (https://org.visualstudio.com/P/_git/r/pullrequest/7). Not https://github.com/o/r/issues/3 \
            nor https://dev.azure.com/Org/Proj/_apis/git/repositories/x/pullRequests/5";
        assert_eq!(
            pr_urls(text),
            [
                "https://github.com/o/r/pull/12",
                "https://dev.azure.com/Org/Proj/_git/repo/pullrequest/4928",
                "https://org.visualstudio.com/P/_git/r/pullrequest/7",
            ]
        );
    }

    #[test]
    fn artifacts() {
        let text = "Published https://claude.ai/code/artifact/0f3a-9b?x=1 and https://claude.ai/artifact/Qt2xojR3 (also https://claude.ai/chat/abc)";
        assert_eq!(artifact_urls(text), ["https://claude.ai/code/artifact/0f3a-9b", "https://claude.ai/artifact/Qt2xojR3"]);
        assert!(works_on_artifact("Artifact", &json!({ "file_path": "x.html" })));
        assert!(!works_on_artifact("Artifact", &json!({ "action": "list" })));
        assert!(works_on_artifact("mcp__claude_ai_Claude_Docs__batch", &json!({})));
        assert!(!works_on_artifact("mcp__claude_ai_Claude_Docs__read", &json!({})));
        assert_eq!(
            parse_links("https://a/1 Some title\thttps://b/2"),
            [("https://a/1".to_string(), "Some title".to_string()), ("https://b/2".to_string(), String::new())]
        );
    }
}
