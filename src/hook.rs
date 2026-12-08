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

    let status = match event {
        "SessionStart" | "Stop" => Some("idle"),
        "UserPromptSubmit" | "PreToolUse" | "PostToolUse" => Some("working"),
        "PermissionRequest" => Some("waiting"),
        "Notification" => {
            let kind = field("notification_type");
            let msg = field("message").to_lowercase();
            if kind == "permission_prompt" || kind == "elicitation_dialog" || msg.contains("permission") {
                Some("waiting")
            } else {
                None
            }
        }
        "SessionEnd" => Some("ended"),
        _ => None,
    };
    if let Some(status) = status {
        tmux::set_option(&id, "@hub_status", status)?;
        tmux::set_option(&id, "@hub_since", &tmux::now_ms().to_string())?;
    }
    let sid = field("session_id");
    if !sid.is_empty() {
        tmux::set_option(&id, "@claude_sid", sid)?;
    }
    Ok(())
}
