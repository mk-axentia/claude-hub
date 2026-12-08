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
        attach_prs(&id, &payload["tool_response"])?;
    }
    let sid = field("session_id");
    if !sid.is_empty() {
        tmux::set_option(&id, "@claude_sid", sid)?;
    }
    Ok(())
}

/// Remember pull request links found in a tool's output on the session (`@hub_prs`).
fn attach_prs(id: &str, response: &serde_json::Value) -> anyhow::Result<()> {
    let mut found = Vec::new();
    collect_prs(response, &mut found);
    if found.is_empty() {
        return Ok(());
    }
    let mut prs: Vec<String> = tmux::get_option(id, "@hub_prs").split_whitespace().map(String::from).collect();
    for url in found {
        prs.retain(|p| *p != url);
        prs.push(url);
    }
    let skip = prs.len().saturating_sub(20);
    tmux::set_option(id, "@hub_prs", &prs[skip..].join(" "))
}

fn collect_prs(v: &serde_json::Value, out: &mut Vec<String>) {
    match v {
        serde_json::Value::String(s) => out.extend(pr_urls(s)),
        serde_json::Value::Array(a) => a.iter().for_each(|x| collect_prs(x, out)),
        serde_json::Value::Object(o) => o.values().for_each(|x| collect_prs(x, out)),
        _ => {}
    }
}

/// Web links to GitHub or Azure DevOps pull requests in `text`, normalised to
/// end at the PR number.
pub fn pr_urls(text: &str) -> Vec<String> {
    let mut urls = Vec::new();
    for (start, _) in text.match_indices("https://") {
        let token: String = text[start..]
            .chars()
            .take_while(|c| !c.is_whitespace() && !"\"'<>()[]{},`|?#".contains(*c))
            .collect();
        let parts: Vec<&str> = token.split('/').collect(); // ["https:", "", host, ...]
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
    use super::pr_urls;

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
}
