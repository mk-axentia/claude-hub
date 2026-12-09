//! Open pull requests the user authored or reviews, on GitHub (`gh`) and Azure DevOps (`az`),
//! and starting a Claude session that has one of them in its context.
//!
//! Azure DevOps organisations come from `CLAUDE_HUB_ADO_ORGS` (comma-separated names or URLs),
//! else the `az devops configure` default organisation.

use crate::paths;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::HashSet, path::PathBuf, process::Command};

#[derive(Serialize, Deserialize, Clone)]
pub struct Pr {
    pub source: String,
    /// author | reviewer
    pub role: String,
    pub repo: String,
    pub number: u64,
    pub title: String,
    pub url: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub branch: String,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub draft: bool,
    /// Last update (GitHub) or creation (Azure DevOps), RFC 3339.
    #[serde(default)]
    pub at: String,
    /// approved | changes | waiting | review (needs review) | "".
    #[serde(default)]
    pub review: String,
    /// success | failure | pending | "" (GitHub checks).
    #[serde(default)]
    pub checks: String,
    #[serde(default)]
    pub conflicts: bool,
    /// Reviewer PRs: the user's review is still outstanding.
    #[serde(default)]
    pub pending: bool,
}

#[derive(Serialize)]
pub struct Listing {
    pub prs: Vec<Pr>,
    /// Per source: what went wrong (e.g. login needed).
    pub errors: Vec<String>,
}

type Fetch = Box<dyn FnOnce() -> anyhow::Result<Vec<Pr>> + Send>;

pub fn list() -> Listing {
    let mut sources: Vec<(String, Fetch)> = vec![("GitHub".into(), Box::new(github))];
    for org in ado_orgs() {
        let name = org.rsplit('/').next().unwrap_or(&org).to_string();
        sources.push((name, Box::new(move || azure(&org))));
    }
    let handles: Vec<_> = sources.into_iter().map(|(name, f)| (name, std::thread::spawn(f))).collect();
    let mut out = Listing { prs: vec![], errors: vec![] };
    for (name, h) in handles {
        match h.join() {
            Ok(Ok(prs)) => out.prs.extend(prs),
            Ok(Err(e)) => out.errors.push(format!("{name}: {e}")),
            Err(_) => out.errors.push(format!("{name}: fetch panicked")),
        }
    }
    out.prs.sort_by(|a, b| b.at.cmp(&a.at));
    out
}

pub fn run(cmd: &mut Command) -> anyhow::Result<Value> {
    let out = cmd.output()?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let line = err.lines().rev().find(|l| l.contains("ERROR")).or_else(|| err.lines().rev().find(|l| !l.trim().is_empty()));
        anyhow::bail!("{}", line.unwrap_or("failed").trim());
    }
    // az boards query prints nothing at all when no work item matches.
    if out.stdout.iter().all(u8::is_ascii_whitespace) {
        return Ok(Value::Null);
    }
    Ok(serde_json::from_slice(&out.stdout)?)
}

const GH_FIELDS: &str = "nodes { ... on PullRequest {
  number title url isDraft updatedAt reviewDecision mergeable headRefName baseRefName
  author { login } repository { nameWithOwner }
  commits(last: 1) { nodes { commit { statusCheckRollup { state } } } }
} }";

fn github() -> anyhow::Result<Vec<Pr>> {
    let base = "is:pr is:open archived:false";
    let query = format!(
        "query {{ mine: search(query: \"{base} author:@me\", type: ISSUE, first: 100) {{ {GH_FIELDS} }} \
         requested: search(query: \"{base} review-requested:@me\", type: ISSUE, first: 100) {{ {GH_FIELDS} }} \
         reviewed: search(query: \"{base} reviewed-by:@me -author:@me\", type: ISSUE, first: 100) {{ {GH_FIELDS} }} }}"
    );
    let v = run(Command::new("gh").args(["api", "graphql", "-f", &format!("query={query}")]))?;
    let mut seen = HashSet::new();
    let mut out = vec![];
    for (key, role, pending) in [("mine", "author", false), ("requested", "reviewer", true), ("reviewed", "reviewer", false)] {
        for n in v["data"][key]["nodes"].as_array().into_iter().flatten() {
            let url = s(&n["url"]);
            if !seen.insert(url.clone()) {
                continue;
            }
            out.push(Pr {
                source: "github".into(),
                role: role.into(),
                repo: s(&n["repository"]["nameWithOwner"]),
                number: n["number"].as_u64().unwrap_or(0),
                title: s(&n["title"]),
                url,
                author: s(&n["author"]["login"]),
                branch: s(&n["headRefName"]),
                target: s(&n["baseRefName"]),
                draft: n["isDraft"].as_bool().unwrap_or(false),
                at: s(&n["updatedAt"]),
                review: match n["reviewDecision"].as_str() {
                    Some("APPROVED") => "approved",
                    Some("CHANGES_REQUESTED") => "changes",
                    Some("REVIEW_REQUIRED") => "review",
                    _ => "",
                }
                .into(),
                checks: match n["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["state"].as_str() {
                    Some("SUCCESS") => "success",
                    Some("FAILURE" | "ERROR") => "failure",
                    Some("PENDING" | "EXPECTED") => "pending",
                    _ => "",
                }
                .into(),
                conflicts: n["mergeable"] == "CONFLICTING",
                pending,
            });
        }
    }
    Ok(out)
}

pub fn ado_orgs() -> Vec<String> {
    let orgs = std::env::var("CLAUDE_HUB_ADO_ORGS").unwrap_or_default();
    let mut list: Vec<String> = orgs.split(',').map(str::trim).filter(|o| !o.is_empty()).map(org_url).collect();
    if list.is_empty() {
        let out = paths::command("az").args(["devops", "configure", "-l"]).output();
        let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
        list.extend(text.lines().filter_map(|l| l.strip_prefix("organization = ")).map(|o| org_url(o.trim())));
    }
    list
}

fn org_url(org: &str) -> String {
    if org.starts_with("https://") { org.trim_end_matches('/').into() } else { format!("https://dev.azure.com/{org}") }
}

/// Token to pass as the PAT when `org` belongs to another Entra tenant than the signed-in az
/// account: az devops only uses the current tenant's credentials and would ask to log in.
pub fn ado_pat(org: &str) -> anyhow::Result<Option<String>> {
    let Some(tenant) = org_tenant(org) else {
        return Ok(None);
    };
    let current = run(paths::command("az").args(["account", "show", "--query", "tenantId", "-o", "json"]))?;
    if current.as_str().unwrap_or_default().eq_ignore_ascii_case(&tenant) {
        return Ok(None);
    }
    let token = run(paths::command("az").args([
        "account", "get-access-token", "--tenant", &tenant, "--resource", "499b84ac-1321-427f-aa17-267ca6975798",
        "--query", "accessToken", "-o", "json",
    ]))
    .map_err(|e| anyhow::anyhow!("{e} (az login --tenant {tenant})"))?;
    Ok(token.as_str().map(str::to_string))
}

/// The organisation's Entra tenant, which Azure DevOps names in a header even without sign-in.
fn org_tenant(org: &str) -> Option<String> {
    let out = Command::new("curl").args(["-sSI", "-m", "10", &format!("{org}/_apis/connectionData")]).output().ok()?;
    String::from_utf8_lossy(&out.stdout).lines().find_map(|l| {
        let (key, value) = l.split_once(':')?;
        let value = value.trim();
        let real = !value.is_empty() && value.chars().any(|c| c != '0' && c != '-');
        (key.trim().eq_ignore_ascii_case("x-vss-resourcetenant") && real).then(|| value.to_string())
    })
}

/// `az` for Azure DevOps calls, signed in with `pat` when there is one (see [`ado_pat`]).
pub fn az_devops(pat: &Option<String>) -> Command {
    let mut cmd = paths::command("az");
    if let Some(pat) = pat {
        cmd.env("AZURE_DEVOPS_EXT_PAT", pat);
    }
    cmd
}

fn azure(org: &str) -> anyhow::Result<Vec<Pr>> {
    let user = run(paths::command("az").args(["account", "show", "--query", "user.name", "-o", "json"]))?;
    let user = user.as_str().unwrap_or_default().to_lowercase();
    let pat = ado_pat(org)?;
    let mut seen = HashSet::new();
    let mut out = vec![];
    for (flag, role) in [("--creator", "author"), ("--reviewer", "reviewer")] {
        let v = run(az_devops(&pat).args([
            "repos", "pr", "list", "--org", org, "-p", "", "--detect", "false", "--status", "active",
            flag, &user, "--top", "200", "-o", "json",
        ]))?;
        for p in v.as_array().into_iter().flatten() {
            let id = p["pullRequestId"].as_u64().unwrap_or(0);
            if !seen.insert(id) {
                continue;
            }
            let project = s(&p["repository"]["project"]["name"]);
            let repo = s(&p["repository"]["name"]);
            let reviewers: Vec<&Value> = p["reviewers"].as_array().into_iter().flatten().collect();
            let votes: Vec<i64> = reviewers.iter().filter_map(|r| r["vote"].as_i64()).collect();
            let my_vote = reviewers
                .iter()
                .find(|r| s(&r["uniqueName"]).to_lowercase() == user)
                .and_then(|r| r["vote"].as_i64());
            let branch = |k: &str| s(&p[k]).trim_start_matches("refs/heads/").to_string();
            out.push(Pr {
                source: "azure".into(),
                role: role.into(),
                url: format!("{org}/{}/_git/{}/pullrequest/{id}", enc(&project), enc(&repo)),
                repo,
                number: id,
                title: s(&p["title"]),
                author: s(&p["createdBy"]["displayName"]),
                branch: branch("sourceRefName"),
                target: branch("targetRefName"),
                draft: p["isDraft"].as_bool().unwrap_or(false),
                at: s(&p["creationDate"]),
                review: if votes.contains(&-10) {
                    "changes"
                } else if votes.contains(&-5) {
                    "waiting"
                } else if votes.iter().any(|&v| v >= 5) {
                    "approved"
                } else if !votes.is_empty() {
                    "review"
                } else {
                    ""
                }
                .into(),
                checks: String::new(),
                conflicts: p["mergeStatus"] == "conflicts",
                pending: role == "reviewer" && my_vote == Some(0),
            });
        }
    }
    Ok(out)
}

fn s(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

fn enc(s: &str) -> String {
    s.replace('%', "%25").replace(' ', "%20")
}

// ------------------------------------------------------------ local checkout

/// A local clone of the PR's repo under $HOME: preferably one with the PR branch checked out
/// (worktrees included), else the main clone. Returns the directory and whether it is on the branch.
pub fn local_dir(pr: &Pr) -> Option<(PathBuf, bool)> {
    let mut found: Vec<(PathBuf, String, bool)> = vec![]; // dir, branch, is main clone
    for dir in repo_dirs() {
        let git = dir.join(".git");
        if !git.exists() || !remote_matches(&dir, pr) {
            continue;
        }
        if git.is_dir() {
            for (wt, branch) in worktrees(&dir) {
                // Git prints C:/x/y on Windows, read_dir gives C:\x\y.
                let main = paths::display(&wt).eq_ignore_ascii_case(&paths::display(&dir));
                found.push((wt, branch, main));
            }
        } else {
            found.push((dir.clone(), git_out(&dir, &["branch", "--show-current"]), false));
        }
    }
    if let Some((dir, ..)) = found.iter().find(|(d, b, _)| !pr.branch.is_empty() && *b == pr.branch && d.is_dir()) {
        return Some((dir.clone(), true));
    }
    found.iter().find(|(_, _, main)| *main).or(found.first()).map(|(d, ..)| (d.clone(), false))
}

/// Git checkouts directly under the repo roots ($HOME), or one folder deeper (e.g. ~/src/<repo>).
fn repo_dirs() -> Vec<PathBuf> {
    let children = |d: &std::path::Path| -> Vec<PathBuf> {
        std::fs::read_dir(d)
            .map(|r| r.flatten().map(|e| e.path()).filter(|p| p.is_dir() && !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.'))).collect())
            .unwrap_or_default()
    };
    let mut out = vec![];
    for root in paths::roots() {
        for dir in children(&root) {
            if dir.join(".git").exists() {
                out.push(dir);
            } else {
                out.extend(children(&dir).into_iter().filter(|d| d.join(".git").exists()));
            }
        }
    }
    out
}

fn git_out(dir: &std::path::Path, args: &[&str]) -> String {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

fn remote_matches(dir: &std::path::Path, pr: &Pr) -> bool {
    let remotes = git_out(dir, &["remote", "-v"]).to_lowercase();
    let repo = pr.repo.to_lowercase().replace(' ', "%20");
    remotes.lines().filter_map(|l| l.split_whitespace().nth(1)).any(|url| {
        let url = url.trim_end_matches(".git");
        if pr.source == "github" {
            url.ends_with(&format!(":{repo}")) || url.ends_with(&format!("/{repo}"))
        } else {
            url.ends_with(&format!("/{repo}")) && !url.contains("github.com")
        }
    })
}

/// `git worktree list` of a main clone: (path, branch).
fn worktrees(dir: &std::path::Path) -> Vec<(PathBuf, String)> {
    let mut out = vec![];
    let mut path = None;
    for line in git_out(dir, &["worktree", "list", "--porcelain"]).lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            path = Some(PathBuf::from(p));
        } else if let Some(b) = line.strip_prefix("branch refs/heads/") {
            if let Some(p) = path.take() {
                out.push((p, b.to_string()));
            }
        } else if line.is_empty() {
            if let Some(p) = path.take() {
                out.push((p, String::new()));
            }
        }
    }
    if let Some(p) = path {
        out.push((p, String::new()));
    }
    out
}

/// First message of a review session: `/code-review` on the PR, without `--comment`, so the
/// findings stay in the session. GitHub PRs by number when in a clone of the repo.
pub fn review_command(pr: &Pr, dir: Option<&(PathBuf, bool)>) -> String {
    if pr.source == "github" && dir.is_some() {
        format!("/code-review {}", pr.number)
    } else {
        format!("/code-review {}", pr.url)
    }
}

/// System-prompt addition for a Claude session about `pr` started in `dir`.
pub fn session_prompt(pr: &Pr, dir: Option<&(PathBuf, bool)>) -> String {
    let who = if pr.role == "author" {
        "The user authored this pull request.".to_string()
    } else {
        format!("The user is a reviewer of this pull request (author: {}).", pr.author)
    };
    let tool = if pr.source == "github" {
        format!("Use `gh pr ... {} -R {}` and `gh api` for it.", pr.number, pr.repo)
    } else {
        let org = pr.url.split("/").take(4).collect::<Vec<_>>().join("/");
        format!("Use `az repos pr ... --id {} --org {org}` (and `az devops invoke`/`az rest` for threads) for it.", pr.number)
    };
    let checkout = match dir {
        Some((d, true)) => format!("The working directory {} has the PR branch checked out.", d.display()),
        Some((d, false)) => format!(
            "The working directory {} is a clone of the repo but not on the PR branch; check the branch out (or add a worktree) before changing code, after asking if the tree has local changes.",
            d.display()
        ),
        None => "No local clone of the repo was found under the home directory.".into(),
    };
    format!(
        "\n\nThis session is about pull request {url} ({repo} #{n}: \"{title}\", branch {b} into {t}). {who} \
When the user says \"the PR\", or asks to answer the review, keep working, check CI or merge without naming a PR, \
they mean this one. {tool} {checkout} Do not fetch anything until the user asks for something.",
        url = pr.url,
        repo = pr.repo,
        n = pr.number,
        title = pr.title,
        b = pr.branch,
        t = pr.target,
    )
}

