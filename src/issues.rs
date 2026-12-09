//! Open Azure DevOps work items assigned to the user (`az boards query`), and starting a Claude
//! session that has one of them in its context. Organisations as on the PR page.

use crate::prs;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Serialize, Deserialize, Clone)]
pub struct Issue {
    pub id: u64,
    pub title: String,
    pub url: String,
    /// Organisation URL, e.g. https://dev.azure.com/myorg.
    pub org: String,
    pub project: String,
    /// Issue, Bug, Epic, ...
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub state: String,
    /// Last part of the iteration path ("sprint2651"), empty when it is the project itself.
    #[serde(default)]
    pub iteration: String,
    /// Last change, RFC 3339.
    #[serde(default)]
    pub at: String,
}

#[derive(Serialize)]
pub struct Listing {
    pub issues: Vec<Issue>,
    /// Per organisation: what went wrong (e.g. login needed).
    pub errors: Vec<String>,
}

/// States that mean the work item needs nothing more (across the common processes).
const DONE_STATES: &str = "'Closed','Done','Removed','Resolved','Completed','Rejected'";

pub fn list() -> Listing {
    let handles: Vec<_> = prs::ado_orgs()
        .into_iter()
        .map(|org| std::thread::spawn(move || (org.clone(), query(&org))))
        .collect();
    let mut out = Listing { issues: vec![], errors: vec![] };
    for h in handles {
        match h.join() {
            Ok((_, Ok(list))) => out.issues.extend(list),
            Ok((org, Err(e))) => out.errors.push(format!("{}: {e}", org.rsplit('/').next().unwrap_or(&org))),
            Err(_) => out.errors.push("work items: fetch panicked".into()),
        }
    }
    out.issues.sort_by(|a, b| b.at.cmp(&a.at));
    out
}

fn query(org: &str) -> anyhow::Result<Vec<Issue>> {
    let wiql = format!(
        "SELECT [System.Id],[System.Title],[System.State],[System.WorkItemType],[System.TeamProject],\
         [System.IterationPath],[System.ChangedDate] FROM workitems \
         WHERE [System.AssignedTo] = @Me AND [System.State] NOT IN ({DONE_STATES})"
    );
    let mut cmd = prs::az_devops(&prs::ado_pat(org)?);
    cmd.args(["boards", "query", "--org", org, "--detect", "false", "--wiql", &wiql, "-o", "json"]);
    let v = prs::run(&mut cmd)?;
    Ok(v.as_array()
        .into_iter()
        .flatten()
        .map(|w| {
            let f = &w["fields"];
            let id = w["id"].as_u64().unwrap_or(0);
            let project = s(&f["System.TeamProject"]);
            let iteration = s(&f["System.IterationPath"]);
            Issue {
                id,
                title: s(&f["System.Title"]).trim().to_string(),
                url: format!("{org}/{}/_workitems/edit/{id}", project.replace(' ', "%20")),
                org: org.to_string(),
                kind: s(&f["System.WorkItemType"]),
                state: s(&f["System.State"]),
                iteration: iteration.rsplit_once('\\').map(|(_, i)| i.to_string()).unwrap_or_default(),
                at: s(&f["System.ChangedDate"]),
                project,
            }
        })
        .collect())
}

fn s(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

/// Session name: the id and the start of the title.
pub fn session_name(issue: &Issue) -> String {
    let name = format!("{} {}", issue.id, issue.title);
    if name.chars().count() > 40 { format!("{}…", name.chars().take(39).collect::<String>().trim_end()) } else { name }
}

/// System-prompt addition for a Claude session about `issue`.
pub fn session_prompt(issue: &Issue) -> String {
    format!(
        "\n\nThis session is about Azure DevOps work item {id} ({kind} \"{title}\", state {state}, project {project}): {url}. \
When the user says \"the issue\", \"the work item\" or \"the ticket\" without naming one, they mean this one. \
Use `az boards work-item show --id {id} --org {org}` (and `az boards`/`az devops invoke` for comments and links) to read it. \
Do not fetch anything until the user asks for something.",
        id = issue.id,
        kind = issue.kind,
        title = issue.title,
        state = issue.state,
        project = issue.project,
        url = issue.url,
        org = issue.org,
    )
}
