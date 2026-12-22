//! HTTP + WebSocket server. Binds to localhost only; reach it through an SSH tunnel
//! (Linux) or open it directly on the same machine (Windows).

use crate::{chat, edit, forwards, history, issues, paths, peers, ports, prs, tmux, todos, usage, view};
use axum::{
    Json, Router,
    extract::{
        Path, Query, Request, State, WebSocketUpgrade,
        ws::Message,
    },
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{delete, get, post},
};
#[cfg(unix)]
use axum::extract::ws::WebSocket;
#[cfg(unix)]
use futures_util::{SinkExt, StreamExt};
#[cfg(unix)]
use portable_pty::{CommandBuilder, native_pty_system};
use portable_pty::PtySize;
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::io::{Read, Write};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
    time::Duration,
};
#[cfg(unix)]
use tokio::sync::mpsc;
use tokio::sync::watch;
#[cfg(windows)]
use tmux::bridge;

const COOKIE: &str = "claude_hub_token";

#[derive(Clone)]
struct App {
    token: Arc<String>,
    proxy_key: Arc<String>,
    state: watch::Receiver<Arc<String>>,
    persisted: Arc<Mutex<Persisted>>,
    kick: Arc<tokio::sync::Notify>,
    opens: tokio::sync::broadcast::Sender<String>,
    peers: peers::Peers,
    /// Token totals from the transcripts, refreshed in the background.
    tokens: Arc<std::sync::Mutex<serde_json::Value>>,
    todos: todos::Todos,
}

#[derive(Serialize, Deserialize, Default, Clone, PartialEq)]
struct Persisted {
    live: Vec<Seen>,
    ended: Vec<Ended>,
    /// Files shown with `claude-hub open`, per hub session id (newest last).
    #[serde(default)]
    shown: std::collections::BTreeMap<String, Vec<Shown>>,
    /// Texts popped up with `claude-hub copy`, per hub session id (newest last), so a popup
    /// from a session in the background can wait for it and be opened again.
    #[serde(default)]
    copies: std::collections::BTreeMap<String, Vec<Copied>>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
struct Copied {
    text: String,
    at: u64,
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
struct Shown {
    path: String,
    at: u64,
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
struct Seen {
    id: String,
    name: String,
    kind: String,
    cwd: String,
    claude_sid: String,
    title: String,
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
struct Ended {
    name: String,
    cwd: String,
    claude_sid: String,
    title: String,
    ended: u64,
}

pub async fn serve() -> anyhow::Result<()> {
    tmux::init()?;
    let token = paths::token()?;
    let persisted: Persisted = std::fs::read_to_string(paths::state_file())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let (tx, rx) = watch::channel(Arc::new(String::new()));
    let kick = Arc::new(tokio::sync::Notify::new());
    let opens = tokio::sync::broadcast::channel(16).0;
    let app = App {
        token: Arc::new(token),
        proxy_key: Arc::new(paths::proxy_key()?),
        state: rx,
        persisted: Arc::new(Mutex::new(persisted)),
        peers: peers::Peers::start(kick.clone(), opens.clone()),
        kick,
        opens,
        tokens: Default::default(),
        todos: todos::Todos::load(paths::todos_file())?,
    };
    tokio::spawn(count_tokens(app.tokens.clone()));
    tokio::spawn(poll(app.clone(), tx));

    let router = Router::new()
        .route("/", get(index))
        .route("/static/{*file}", get(static_file))
        .route("/api/events", get(events_ws))
        .route("/api/sessions", post(create_session))
        .route("/api/sessions/{id}/rename", post(rename_session))
        .route("/api/sessions/{id}/foundry", post(switch_foundry))
        .route("/api/sessions/{id}", delete(kill_session))
        .route("/api/ended/{sid}", delete(forget_ended))
        .route("/api/history", get(conversations))
        .route("/api/chat", get(chat_items))
        .route("/api/dirs", get(dirs))
        .route("/api/term/{id}", get(term_ws))
        .route("/api/file", get(file))
        .route("/api/open", post(open_file))
        .route("/api/code", post(open_code))
        .route("/api/copy", post(copy_text))
        .route("/api/ls", get(list_dir))
        .route("/api/view", get(view_file))
        .route("/api/schema", get(json_schema))
        .route(
            "/api/edit",
            get(edit_load)
                .put(edit_save)
                .delete(edit_discard)
                .layer(axum::extract::DefaultBodyLimit::max(MAX_FILE)),
        )
        .route("/api/prs", get(pull_requests))
        .route("/api/prs/session", post(pr_session))
        .route("/api/issues", get(work_items))
        .route("/api/issues/session", post(issue_session))
        .route("/api/todos", post(add_todo))
        .route("/api/todos/{id}", post(update_todo).delete(remove_todo))
        .route("/api/todos/{id}/session", post(todo_session))
        .route("/api/ports", get(list_ports))
        .route("/api/ports/signin", get(port_signin))
        .route("/api/forwards", post(add_forward))
        .route("/api/forwards/{port}", delete(remove_forward))
        .route("/api/forwards/sync", post(sync_forwards))
        .route("/api/peers", post(register_peer))
        .route("/manifest.webmanifest", get(|| async { asset("manifest.webmanifest") }))
        .route("/sw.js", get(|| async { asset("sw.js") }))
        .route(
            "/api/upload",
            post(upload).layer(axum::extract::DefaultBodyLimit::max(MAX_FILE)),
        )
        .layer(middleware::from_fn_with_state(app.clone(), auth))
        .with_state(app);

    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], paths::port()));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    eprintln!("claude-hub listening on http://{addr}");
    axum::serve(listener, router).await?;
    Ok(())
}

// ---------------------------------------------------------------- auth

/// `localhost`, any `*.localhost` (browsers resolve those to loopback themselves, e.g.
/// `claude.localhost` via a laptop tunnel on port 80), or an IP address (a phone on the
/// laptop's LAN IP). DNS rebinding needs a domain name, so IP literals are safe.
fn local_host(host: &str) -> bool {
    let name = host.rsplit_once(':').map_or(host, |(h, _)| h);
    let v6 = name.strip_prefix('[').and_then(|n| n.strip_suffix(']'));
    ports::is_local_name(name)
        || name.parse::<std::net::Ipv4Addr>().is_ok()
        || v6.is_some_and(|n| n.parse::<std::net::Ipv6Addr>().is_ok())
}

fn cookie_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|kv| kv.trim().strip_prefix(&format!("{COOKIE}=")).map(String::from))
}

fn eq_ct(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

const PUBLIC: &[&str] = &[
    "/manifest.webmanifest",
    "/sw.js",
    "/static/favicon.svg",
    "/static/icon-192.png",
    "/static/icon-512.png",
];

async fn auth(State(app): State<App>, req: Request, next: Next) -> Response {
    let headers = req.headers();
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
    if let Some(port) = ports::proxy_port(host) {
        return ports::handle(req, port, &app.proxy_key).await;
    }
    // Guards against DNS rebinding: only accept requests addressed to localhost.
    if !local_host(host) {
        return (StatusCode::FORBIDDEN, "forbidden host").into_response();
    }
    // Cross-site requests (other tabs on the laptop) are rejected.
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|o| o.to_str().ok()) {
        if origin != format!("http://{host}") {
            return (StatusCode::FORBIDDEN, "forbidden origin").into_response();
        }
    }
    // The manifest is fetched without cookies; these assets hold nothing private.
    if PUBLIC.contains(&req.uri().path()) {
        return next.run(req).await;
    }
    if req.uri().path() == "/" {
        if let Some(t) = req
            .uri()
            .query()
            .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("token=")))
        {
            if eq_ct(t, &app.token) {
                let cookie = format!(
                    "{COOKIE}={t}; Path=/; HttpOnly; SameSite=Strict; Max-Age=31536000"
                );
                return ([(header::SET_COOKIE, cookie)], Redirect::to("/")).into_response();
            }
        }
    }
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(String::from);
    if cookie_token(headers).or(bearer).is_some_and(|t| eq_ct(&t, &app.token)) {
        return match app.peers.route(req).await {
            Ok(resp) => resp,
            Err(req) => next.run(req).await,
        };
    }
    if req.uri().path() == "/" {
        return (
            StatusCode::UNAUTHORIZED,
            Html("<body style='font-family:sans-serif;background:#111;color:#ddd;padding:2em'>\
                  <h2>claude-hub</h2><p>Not signed in. On the hub's machine run <code>claude-hub url</code> \
                  and open the printed link once.</p></body>"),
        )
            .into_response();
    }
    (StatusCode::UNAUTHORIZED, "unauthorized").into_response()
}

// ---------------------------------------------------------------- static

macro_rules! embedded {
    ($($name:literal => $mime:literal),* $(,)?) => {
        const EMBEDDED: &[&str] = &[$($name),*];
        fn embedded(name: &str) -> Option<(&'static str, &'static [u8])> {
            match name {
                $($name => Some(($mime, include_bytes!(concat!("../static/", $name)))),)*
                _ => None,
            }
        }
    };
}

embedded! {
    "index.html" => "text/html; charset=utf-8",
    "app.js" => "text/javascript; charset=utf-8",
    "app.css" => "text/css; charset=utf-8",
    "favicon.svg" => "image/svg+xml",
    "icon-192.png" => "image/png",
    "icon-512.png" => "image/png",
    "manifest.webmanifest" => "application/manifest+json",
    "sw.js" => "text/javascript; charset=utf-8",
    "vendor/xterm.js" => "text/javascript; charset=utf-8",
    "vendor/xterm.css" => "text/css; charset=utf-8",
    "vendor/addon-fit.js" => "text/javascript; charset=utf-8",
    "vendor/addon-web-links.js" => "text/javascript; charset=utf-8",
    "vendor/addon-unicode11.js" => "text/javascript; charset=utf-8",
    "vendor/addon-clipboard.js" => "text/javascript; charset=utf-8",
}

/// Serve from disk when CLAUDE_HUB_STATIC is set (development), else embedded.
fn load(name: &str) -> Option<(&'static str, Vec<u8>)> {
    let (mime, bytes) = embedded(name)?;
    let body = match std::env::var("CLAUDE_HUB_STATIC") {
        Ok(dir) => std::fs::read(std::path::Path::new(&dir).join(name)).unwrap_or_else(|_| bytes.to_vec()),
        Err(_) => bytes.to_vec(),
    };
    Some((mime, body))
}

fn asset(name: &str) -> Response {
    match load(name) {
        Some((mime, body)) => ([(header::CONTENT_TYPE, mime), (header::CACHE_CONTROL, "no-cache")], body).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Identifies the UI build: changes whenever any embedded asset does, so open
/// browsers can tell the hub was upgraded and reload.
fn build_id() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for name in EMBEDDED {
            embedded(name).map(|(_, b)| b).hash(&mut h);
        }
        format!("{:x}", h.finish())
    })
}

/// index.html with asset URLs tagged by build, so a reload never mixes versions. Also signs
/// the browser in for all ports under the hub's name (see `ports::domain_cookie`).
async fn index(State(app): State<App>, headers: HeaderMap) -> Response {
    let (mime, body) = load("index.html").expect("index.html is embedded");
    let html = String::from_utf8_lossy(&body).replace("__BUILD__", build_id());
    let mut resp = ([(header::CONTENT_TYPE, mime), (header::CACHE_CONTROL, "no-cache")], html).into_response();
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
    if let Some(c) = ports::domain_cookie(host, &app.proxy_key).and_then(|c| c.parse().ok()) {
        resp.headers_mut().append(header::SET_COOKIE, c);
    }
    resp
}

async fn static_file(Path(file): Path<String>) -> Response {
    asset(&file)
}

// ---------------------------------------------------------------- state

fn hostname() -> String {
    if let Ok(name) = std::env::var("COMPUTERNAME") {
        return name.to_lowercase();
    }
    std::fs::read_to_string("/etc/hostname")
        .map(|h| h.trim().to_string())
        .unwrap_or_else(|_| "host".into())
}

/// Close Claude sessions that have waited on the user longer than the idle limit
/// (they land in "Ended" and can be resumed), and companion shells whose Claude
/// session is gone.
fn reap(live: &[tmux::Live]) -> bool {
    let limit = paths::idle_limit_ms();
    let now = tmux::now_ms();
    let ids: HashSet<&str> = live.iter().map(|s| s.id.as_str()).collect();
    let mut killed = false;
    for s in live {
        if !s.parent.is_empty() && !ids.contains(s.parent.as_str()) {
            killed |= tmux::kill(&s.id).is_ok();
            continue;
        }
        let waiting_on_user = matches!(s.status.as_str(), "idle" | "waiting");
        if limit > 0 && s.kind == "claude" && waiting_on_user && s.since > 0 && now.saturating_sub(s.since) > limit {
            eprintln!("closing {} ({}): no answer for {} min", s.id, s.name, (now - s.since) / 60_000);
            killed |= tmux::kill(&s.id).is_ok();
        }
    }
    killed
}

async fn poll(app: App, tx: watch::Sender<Arc<String>>) {
    let host = hostname();
    let home = paths::display(&paths::home());
    let platform = if cfg!(windows) { "windows" } else { "unix" };
    let access = if paths::local_browser() { "local" } else { "ssh" };
    // Where the new-session dialog starts: the first repo root (never ~ itself, which Claude
    // Code does not remember trust for).
    let default_cwd = std::env::var("CLAUDE_HUB_DEFAULT_CWD").unwrap_or_else(|_| {
        let root = paths::roots().remove(0);
        if root == paths::home() { "~/hub".into() } else { paths::tilde(&root.to_string_lossy()) }
    });
    loop {
        let live = tokio::task::spawn_blocking(|| {
            let live = tmux::list();
            if reap(&live) { tmux::list() } else { live }
        })
        .await
        .unwrap_or_default();
        let ids: Vec<(&str, &str)> = live.iter().map(|s| (s.id.as_str(), s.claude_sid.as_str())).collect();
        let todos = todos::shown(app.todos.track(&ids), tmux::now_ms());
        let json = {
            let mut p = app.persisted.lock().unwrap();
            let before = p.clone();
            let ids: HashSet<&str> = live.iter().map(|s| s.id.as_str()).collect();
            let live_sids: HashSet<&str> = live
                .iter()
                .map(|s| s.claude_sid.as_str())
                .filter(|s| !s.is_empty())
                .collect();
            let now = tmux::now_ms();
            let gone: Vec<Seen> = p
                .live
                .iter()
                .filter(|s| s.kind == "claude" && !s.claude_sid.is_empty() && !ids.contains(s.id.as_str()))
                .cloned()
                .collect();
            for s in gone {
                p.ended.retain(|e| e.claude_sid != s.claude_sid);
                p.ended.insert(
                    0,
                    Ended { name: s.name, cwd: s.cwd, claude_sid: s.claude_sid, title: s.title, ended: now },
                );
            }
            p.ended.retain(|e| !live_sids.contains(e.claude_sid.as_str()));
            p.shown.retain(|id, _| ids.contains(id.as_str()));
            p.copies.retain(|id, _| ids.contains(id.as_str()));
            p.ended.truncate(40);
            p.live = live
                .iter()
                .map(|s| Seen {
                    id: s.id.clone(),
                    name: s.name.clone(),
                    kind: s.kind.clone(),
                    cwd: s.cwd.clone(),
                    claude_sid: s.claude_sid.clone(),
                    title: s.title.clone(),
                })
                .collect();
            if *p != before {
                save(&p);
            }
            let mut state = serde_json::json!({
                "build": build_id(), "host": host, "home": home, "platform": platform, "access": access, "default_cwd": default_cwd,
                "sessions": live, "ended": p.ended, "shown": p.shown, "copies": p.copies,
                "usage": { "limits": usage::limits(), "tokens": app.tokens.lock().unwrap().clone() },
                "todos": todos,
            });
            app.peers.merge(&mut state);
            state.to_string()
        };
        if **tx.borrow() != json {
            tx.send_replace(Arc::new(json));
        }
        let _ = tokio::time::timeout(Duration::from_millis(700), app.kick.notified()).await;
    }
}

/// Keep the token totals current (the first scan reads every transcript, later ones only
/// what was appended).
async fn count_tokens(out: Arc<std::sync::Mutex<serde_json::Value>>) {
    let tokens = Arc::new(std::sync::Mutex::new(usage::Tokens::default()));
    loop {
        let t = tokens.clone();
        if let Ok(summary) = tokio::task::spawn_blocking(move || {
            let mut t = t.lock().unwrap();
            t.scan();
            t.summary()
        })
        .await
        {
            *out.lock().unwrap() = summary;
        }
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
}

fn save(p: &Persisted) {
    let path = paths::state_file();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, serde_json::to_vec_pretty(p).unwrap_or_default()).is_ok() {
        let _ = std::fs::rename(tmp, path);
    }
}

async fn events_ws(State(app): State<App>, ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(move |mut socket| async move {
        let mut rx = app.state.clone();
        let mut opens = app.opens.subscribe();
        let first = rx.borrow_and_update().clone();
        if socket.send(Message::Text(first.as_str().into())).await.is_err() {
            return;
        }
        loop {
            tokio::select! {
                changed = rx.changed() => {
                    if changed.is_err() { return; }
                    let s = rx.borrow_and_update().clone();
                    if socket.send(Message::Text(s.as_str().into())).await.is_err() { return; }
                }
                open = opens.recv() => {
                    if let Ok(o) = open {
                        if socket.send(Message::Text(o.into())).await.is_err() { return; }
                    }
                }
                msg = socket.recv() => match msg {
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return,
                    _ => {}
                }
            }
        }
    })
}

// ---------------------------------------------------------------- session API

fn err(e: anyhow::Error) -> Response {
    (StatusCode::BAD_REQUEST, e.to_string()).into_response()
}

#[derive(Deserialize)]
struct CreateReq {
    kind: String,
    cwd: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    resume: Option<String>,
    #[serde(default)]
    cont: bool,
    #[serde(default)]
    foundry: bool,
    /// Claude session id this shell belongs to (companion shell).
    #[serde(default)]
    parent: String,
}

async fn create_session(State(app): State<App>, Json(req): Json<CreateReq>) -> Response {
    let launch = match req.kind.as_str() {
        "shell" => tmux::Launch::Shell,
        "claude" => tmux::Launch::Claude { resume: req.resume, cont: req.cont, prompt: String::new(), initial: String::new(), foundry: req.foundry },
        _ => return err(anyhow::anyhow!("unknown kind")),
    };
    let res = tokio::task::spawn_blocking(move || {
        let id = tmux::new_session(launch, &req.name, &req.cwd)?;
        if !req.parent.is_empty() {
            tmux::set_option(&id, "@hub_parent", &req.parent)?;
        }
        Ok(id)
    })
    .await;
    app.kick.notify_one();
    match res {
        Ok(Ok(id)) => Json(serde_json::json!({ "id": id })).into_response(),
        Ok(Err(e)) => err(e),
        Err(e) => err(e.into()),
    }
}

#[derive(Deserialize)]
struct RenameReq {
    name: String,
}

async fn rename_session(State(app): State<App>, Path(id): Path<String>, Json(req): Json<RenameReq>) -> Response {
    let name: String = req.name.chars().filter(|c| !c.is_control()).take(60).collect();
    // A name picked by hand replaces the one Claude picks.
    let res = tokio::task::spawn_blocking(move || {
        tmux::set_option(&id, "@hub_name", name.trim())?;
        tmux::set_option(&id, "@hub_auto_name", "0")
    })
    .await;
    app.kick.notify_one();
    match res {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(e)) => err(e),
        Err(e) => err(e.into()),
    }
}

#[derive(Deserialize)]
struct FoundryReq {
    foundry: bool,
}

async fn switch_foundry(State(app): State<App>, Path(id): Path<String>, Json(req): Json<FoundryReq>) -> Response {
    let res = tokio::task::spawn_blocking(move || tmux::switch_claude(&id, req.foundry)).await;
    app.kick.notify_one();
    match res {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(e)) => err(e),
        Err(e) => err(e.into()),
    }
}

async fn kill_session(State(app): State<App>, Path(id): Path<String>) -> Response {
    let res = tokio::task::spawn_blocking(move || tmux::kill(&id)).await;
    app.kick.notify_one();
    match res {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(e)) => err(e),
        Err(e) => err(e.into()),
    }
}

async fn forget_ended(State(app): State<App>, Path(sid): Path<String>) -> Response {
    {
        let mut p = app.persisted.lock().unwrap();
        p.ended.retain(|e| e.claude_sid != sid);
        save(&p);
    }
    app.kick.notify_one();
    StatusCode::NO_CONTENT.into_response()
}

#[derive(Deserialize)]
struct HistoryQuery {
    cwd: String,
}

async fn conversations(Query(q): Query<HistoryQuery>) -> Response {
    let list = tokio::task::spawn_blocking(move || history::list(&q.cwd, 25)).await.unwrap_or_default();
    Json(list).into_response()
}

#[derive(Deserialize)]
struct ChatQuery {
    sid: String,
    #[serde(default)]
    from: u64,
    #[serde(default)]
    all: bool,
}

/// A conversation's messages after byte `from` of its transcript (the page polls this).
async fn chat_items(Query(q): Query<ChatQuery>) -> Response {
    match tokio::task::spawn_blocking(move || chat::read(&q.sid, q.from, q.all)).await {
        Ok(Ok(Some(chunk))) => Json(chunk).into_response(),
        Ok(Ok(None)) => (StatusCode::NOT_FOUND, "no transcript").into_response(),
        Ok(Err(e)) => err(e),
        Err(e) => err(e.into()),
    }
}

/// Directory suggestions: session cwds plus git repos directly under the repo roots ($HOME).
async fn dirs(State(app): State<App>) -> Response {
    let mut out: Vec<String> = {
        let p = app.persisted.lock().unwrap();
        p.live.iter().map(|s| s.cwd.clone()).chain(p.ended.iter().map(|e| e.cwd.clone())).collect()
    };
    for root in paths::roots() {
        let Ok(entries) = std::fs::read_dir(root) else { continue };
        let mut repos: Vec<String> = entries
            .flatten()
            .filter(|e| e.path().join(".git").exists())
            .map(|e| paths::tilde(&e.path().to_string_lossy()))
            .collect();
        repos.sort_by_key(|r| r.to_lowercase());
        out.extend(repos);
    }
    out.insert(0, "~".into());
    let mut seen = HashSet::new();
    out.retain(|d| seen.insert(d.clone()));
    Json(out).into_response()
}

// ---------------------------------------------------------------- terminal bridge

#[derive(Deserialize)]
struct TermQuery {
    cols: Option<u16>,
    rows: Option<u16>,
}

#[cfg(unix)]
#[derive(Deserialize)]
struct Control {
    cols: u16,
    rows: u16,
}

async fn term_ws(Path(id): Path<String>, Query(q): Query<TermQuery>, ws: WebSocketUpgrade) -> Response {
    let size = PtySize {
        cols: q.cols.unwrap_or(120).clamp(10, 1000),
        rows: q.rows.unwrap_or(40).clamp(5, 500),
        pixel_width: 0,
        pixel_height: 0,
    };
    ws.on_upgrade(move |socket| async move {
        if let Err(e) = bridge(socket, id, size).await {
            eprintln!("terminal bridge: {e:#}");
        }
    })
}

/// One tmux client per browser connection. Closing the socket only detaches.
#[cfg(unix)]
async fn bridge(socket: WebSocket, id: String, size: PtySize) -> anyhow::Result<()> {
    let pair = native_pty_system().openpty(size)?;
    let mut cmd = CommandBuilder::new("tmux");
    cmd.args(["-L", tmux::SOCKET, "-f"]);
    cmd.arg(paths::tmux_conf());
    cmd.args(["attach-session", "-t", &format!("={id}")]);
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    let mut child = pair.slave.spawn_command(cmd)?;
    drop(pair.slave);
    let master = pair.master;
    let mut reader = master.try_clone_reader()?;
    let mut writer = master.take_writer()?;

    let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(64);
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if out_tx.blocking_send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    let (in_tx, in_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        for chunk in in_rx {
            if writer.write_all(&chunk).and_then(|_| writer.flush()).is_err() {
                break;
            }
        }
    });

    let (mut sink, mut stream) = socket.split();
    loop {
        tokio::select! {
            out = out_rx.recv() => match out {
                Some(data) => {
                    if sink.send(Message::Binary(data.into())).await.is_err() { break; }
                }
                None => {
                    let _ = sink.send(Message::Close(None)).await;
                    break;
                }
            },
            msg = stream.next() => match msg {
                Some(Ok(Message::Binary(data))) => { let _ = in_tx.send(data.to_vec()); }
                Some(Ok(Message::Text(text))) => {
                    if let Ok(c) = serde_json::from_str::<Control>(text.as_str()) {
                        let _ = master.resize(PtySize {
                            cols: c.cols.clamp(10, 1000),
                            rows: c.rows.clamp(5, 500),
                            pixel_width: 0,
                            pixel_height: 0,
                        });
                    }
                }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                _ => {}
            }
        }
    }
    // Dropping portable-pty's writer sends "\n" + EOF to the pty. The tmux client
    // must be gone before that, or it forwards them into the session and the
    // shell exits. So: kill and reap the client first, then release the writer.
    let _ = child.kill();
    tokio::task::spawn_blocking(move || child.wait()).await.ok();
    drop(in_tx);
    Ok(())
}

// ---------------------------------------------------------------- files

const MAX_FILE: usize = 64 * 1024 * 1024;

fn mime_for(path: &std::path::Path) -> &'static str {
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "avif" => "image/avif",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "html" | "htm" => "text/html; charset=utf-8",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" | "oga" => "audio/ogg",
        "m4a" => "audio/mp4",
        "flac" => "audio/flac",
        "json" => "application/json; charset=utf-8",
        _ => "text/plain; charset=utf-8",
    }
}

/// Resolve `path` (absolute, `~/…` or relative to `cwd`).
fn resolve(path: &str, cwd: Option<&str>) -> std::path::PathBuf {
    let p = paths::expand(path);
    if p.is_absolute() {
        p
    } else {
        paths::expand(cwd.unwrap_or("~")).join(p)
    }
}

#[derive(Deserialize)]
struct FileQuery {
    path: String,
    cwd: Option<String>,
}

/// Serve a file from this machine for the preview panel. Responses are
/// sandboxed (opaque origin), so an HTML/SVG file cannot call the hub API.
async fn file(Query(q): Query<FileQuery>) -> Response {
    let path = resolve(&q.path, q.cwd.as_deref());
    let meta = match tokio::fs::metadata(&path).await {
        Ok(m) if m.is_file() => m,
        _ => return (StatusCode::NOT_FOUND, format!("not found: {}", path.display())).into_response(),
    };
    if meta.len() as usize > MAX_FILE {
        return (StatusCode::PAYLOAD_TOO_LARGE, "file too large").into_response();
    }
    // Chrome's PDF viewer will not run in a CSP sandbox; it never scripts the embedding page.
    let csp = if mime_for(&path) == "application/pdf" { "" } else { "sandbox allow-scripts allow-popups" };
    match tokio::fs::read(&path).await {
        Ok(body) => (
            [
                (header::CONTENT_TYPE, mime_for(&path)),
                (header::CACHE_CONTROL, "no-cache"),
                (header::CONTENT_SECURITY_POLICY, csp),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            body,
        )
            .into_response(),
        Err(e) => err(e.into()),
    }
}

#[derive(Deserialize, Serialize)]
struct OpenReq {
    path: String,
    #[serde(default)]
    session: String,
    /// Open in the editor instead of the preview.
    #[serde(default)]
    edit: bool,
}

/// `claude-hub open <file>`: show a file in the browser's preview panel.
async fn open_file(State(app): State<App>, Json(req): Json<OpenReq>) -> Response {
    let path = resolve(&req.path, None);
    if !path.exists() {
        return err(anyhow::anyhow!("not found: {}", path.display()));
    }
    if !req.session.is_empty() {
        let mut p = app.persisted.lock().unwrap();
        let list = p.shown.entry(req.session.clone()).or_default();
        let path = paths::display(&path);
        list.retain(|s| s.path != path);
        list.push(Shown { path, at: tmux::now_ms() });
        if list.len() > 50 {
            list.remove(0);
        }
        save(&p);
        app.kick.notify_one();
    }
    let msg = serde_json::json!({ "open": { "path": paths::display(&path), "dir": path.is_dir(), "session": req.session, "edit": req.edit } });
    let delivered = app.opens.send(msg.to_string()).unwrap_or(0);
    Json(serde_json::json!({ "browsers": delivered })).into_response()
}

#[derive(Deserialize)]
struct UploadQuery {
    name: Option<String>,
}

/// Save a pasted/dropped file under ~/.cache/claude-hub/uploads and return its path.
async fn upload(Query(q): Query<UploadQuery>, body: axum::body::Bytes) -> Response {
    let dir = paths::home().join(".cache/claude-hub/uploads");
    if let Err(e) = tokio::fs::create_dir_all(&dir).await {
        return err(e.into());
    }
    let original = q.name.unwrap_or_else(|| "pasted.png".into());
    let clean: String = std::path::Path::new(&original)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
        .collect();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let path = dir.join(format!("{stamp}-{}-{}", paths::random_hex(2), clean.trim_start_matches('.')));
    match tokio::fs::write(&path, &body).await {
        Ok(()) => Json(serde_json::json!({ "path": path.to_string_lossy() })).into_response(),
        Err(e) => err(e.into()),
    }
}

/// `claude-hub code <dir>`: ask the browser to open the path in VS Code (Remote-SSH).
async fn open_code(State(app): State<App>, Json(req): Json<OpenReq>) -> Response {
    let path = resolve(&req.path, None);
    if !path.exists() {
        return err(anyhow::anyhow!("not found: {}", path.display()));
    }
    let msg = serde_json::json!({ "code": { "path": paths::display(&path) } });
    let delivered = app.opens.send(msg.to_string()).unwrap_or(0);
    Json(serde_json::json!({ "browsers": delivered })).into_response()
}

#[derive(Deserialize)]
struct CopyReq {
    text: String,
    #[serde(default)]
    session: String,
}

/// `claude-hub copy`: show text in a popup with a Copy button. Kept on the session (last 20),
/// so the popup can wait until the user switches to it and be opened again later.
async fn copy_text(State(app): State<App>, Json(req): Json<CopyReq>) -> Response {
    let at = tmux::now_ms();
    if !req.session.is_empty() {
        let mut p = app.persisted.lock().unwrap();
        let list = p.copies.entry(req.session.clone()).or_default();
        list.push(Copied { text: req.text.clone(), at });
        if list.len() > 20 {
            list.remove(0);
        }
        save(&p);
        app.kick.notify_one();
    }
    let msg = serde_json::json!({ "copy": { "text": req.text, "session": req.session, "at": at } });
    let delivered = app.opens.send(msg.to_string()).unwrap_or(0);
    Json(serde_json::json!({ "browsers": delivered })).into_response()
}

async fn list_dir(Query(q): Query<FileQuery>) -> Response {
    let path = resolve(&q.path, q.cwd.as_deref());
    match tokio::task::spawn_blocking(move || view::list(&path)).await {
        Ok(Ok(listing)) => Json(listing).into_response(),
        Ok(Err(e)) => err(e),
        Err(e) => err(e.into()),
    }
}

/// Load a text file for the editor (with its modification time, for conflict checks on save).
async fn edit_load(Query(q): Query<FileQuery>) -> Response {
    let path = resolve(&q.path, q.cwd.as_deref());
    match tokio::task::spawn_blocking(move || edit::load(&path, MAX_FILE)).await {
        Ok(Ok(loaded)) => Json(loaded).into_response(),
        Ok(Err(e)) => err(e),
        Err(e) => err(e.into()),
    }
}

/// Save from the editor. 409 with `{"conflict": "changed" | "exists"}` instead of overwriting
/// a file that changed on disk (or exists, for a new file) unless `force` is set.
async fn edit_save(Query(q): Query<FileQuery>, Json(req): Json<edit::Save>) -> Response {
    let path = resolve(&q.path, q.cwd.as_deref());
    match tokio::task::spawn_blocking(move || edit::save(&path, &req)).await {
        Ok(Ok(saved)) => Json(serde_json::json!({ "path": saved.path, "mtime": saved.mtime })).into_response(),
        Ok(Err(edit::Error::Conflict(why))) => (StatusCode::CONFLICT, Json(serde_json::json!({ "conflict": why }))).into_response(),
        Ok(Err(edit::Error::Other(e))) => err(e),
        Err(e) => err(e.into()),
    }
}

#[derive(Deserialize)]
struct SchemaQuery {
    url: String,
}

/// Fetch a JSON schema (`$schema` in an edited file) for the editor: browsers cannot fetch most
/// schema hosts themselves (no CORS headers on their redirects).
async fn json_schema(Query(q): Query<SchemaQuery>) -> Response {
    if !q.url.starts_with("https://") {
        return err(anyhow::anyhow!("only https schema URLs"));
    }
    let out = tokio::process::Command::new("curl")
        .args(["-sSfL", "--proto", "=https", "--proto-redir", "=https", "-m", "15", "--max-filesize", "5000000", "--"])
        .arg(&q.url)
        .output()
        .await;
    match out {
        Ok(o) if o.status.success() => match serde_json::from_slice::<serde_json::Value>(&o.stdout) {
            Ok(v) => ([(header::CACHE_CONTROL, "max-age=3600")], Json(v)).into_response(),
            Err(e) => err(anyhow::anyhow!("not JSON: {e}")),
        },
        Ok(o) => err(anyhow::anyhow!("{}", String::from_utf8_lossy(&o.stderr).trim())),
        Err(e) => err(e.into()),
    }
}

/// Throw away an unsaved new file (scratch folder only).
async fn edit_discard(Query(q): Query<FileQuery>) -> Response {
    let path = resolve(&q.path, q.cwd.as_deref());
    match tokio::task::spawn_blocking(move || edit::discard(&path)).await {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(e)) => err(e),
        Err(e) => err(e.into()),
    }
}

/// Server-rendered preview page for Markdown, text and data files.
async fn view_file(Query(q): Query<FileQuery>) -> Response {
    let path = resolve(&q.path, q.cwd.as_deref());
    if path.is_dir() {
        return Redirect::to(&format!("/?files={}", q.path)).into_response();
    }
    match tokio::task::spawn_blocking(move || view::render(&path)).await {
        Ok(Ok(html)) => (
            [
                (header::CONTENT_TYPE, "text/html; charset=utf-8"),
                (header::CACHE_CONTROL, "no-cache"),
                (header::CONTENT_SECURITY_POLICY, view::CSP),
            ],
            html,
        )
            .into_response(),
        Ok(Err(e)) => (StatusCode::NOT_FOUND, e.to_string()).into_response(),
        Err(e) => err(e.into()),
    }
}

/// The user's open pull requests (GitHub + Azure DevOps).
async fn pull_requests() -> Response {
    match tokio::task::spawn_blocking(prs::list).await {
        Ok(listing) => Json(listing).into_response(),
        Err(e) => err(e.into()),
    }
}

#[derive(Deserialize)]
struct PrSessionReq {
    #[serde(flatten)]
    pr: prs::Pr,
    /// Start with `/code-review` on the PR (findings stay in the session, nothing is posted).
    #[serde(default)]
    review: bool,
}

/// Start a Claude session about one PR: in its local checkout, with the PR in the system prompt
/// and in the session's links.
async fn pr_session(State(app): State<App>, Json(req): Json<PrSessionReq>) -> Response {
    let PrSessionReq { pr, review } = req;
    let res = tokio::task::spawn_blocking(move || {
        let dir = prs::local_dir(&pr);
        let cwd = dir.as_ref().map(|(d, _)| d.clone()).unwrap_or_else(|| {
            let hub = paths::home().join("hub");
            if hub.is_dir() { hub } else { paths::roots().remove(0) }
        });
        let short = pr.repo.rsplit('/').next().unwrap_or(&pr.repo);
        let mark = if pr.source == "github" { '#' } else { '!' };
        let initial = if review { prs::review_command(&pr, dir.as_ref()) } else { String::new() };
        let launch = tmux::Launch::Claude { resume: None, cont: false, prompt: prs::session_prompt(&pr, dir.as_ref()), initial, foundry: false };
        let what = if review { "review " } else { "" };
        let id = tmux::new_session(launch, &format!("{what}{short} {mark}{}", pr.number), &cwd.to_string_lossy())?;
        crate::hook::attach(&id, vec![pr.url.clone()], &pr.title)?;
        anyhow::Ok(id)
    })
    .await;
    app.kick.notify_one();
    match res {
        Ok(Ok(id)) => Json(serde_json::json!({ "id": id })).into_response(),
        Ok(Err(e)) => err(e),
        Err(e) => err(e.into()),
    }
}

// ---------------------------------------------------------------- work items

async fn work_items() -> Response {
    match tokio::task::spawn_blocking(issues::list).await {
        Ok(list) => Json(list).into_response(),
        Err(e) => err(e.into()),
    }
}

/// Start a Claude session about one work item, with it in the system prompt and the session's links.
async fn issue_session(State(app): State<App>, Json(issue): Json<issues::Issue>) -> Response {
    let res = tokio::task::spawn_blocking(move || {
        let hub = paths::home().join("hub");
        let cwd = if hub.is_dir() { hub } else { paths::roots().remove(0) };
        let launch = tmux::Launch::Claude { resume: None, cont: false, prompt: issues::session_prompt(&issue), initial: String::new(), foundry: false };
        let id = tmux::new_session(launch, &issues::session_name(&issue), &cwd.to_string_lossy())?;
        crate::hook::attach(&id, vec![issue.url.clone()], &issue.title)?;
        anyhow::Ok(id)
    })
    .await;
    app.kick.notify_one();
    match res {
        Ok(Ok(id)) => Json(serde_json::json!({ "id": id })).into_response(),
        Ok(Err(e)) => err(e),
        Err(e) => err(e.into()),
    }
}

// ---------------------------------------------------------------- TODOs (the list is part of the state)

async fn add_todo(State(app): State<App>, Json(req): Json<todos::Change>) -> Response {
    let res = app.todos.add(req);
    app.kick.notify_one();
    match res {
        Ok(todo) => Json(todo).into_response(),
        Err(e) => err(e),
    }
}

async fn update_todo(State(app): State<App>, Path(id): Path<String>, Json(req): Json<todos::Change>) -> Response {
    let res = app.todos.update(&id, req);
    app.kick.notify_one();
    match res {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => err(e),
    }
}

async fn remove_todo(State(app): State<App>, Path(id): Path<String>) -> Response {
    let res = app.todos.remove(&id);
    app.kick.notify_one();
    match res {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => err(e),
    }
}

#[derive(Deserialize)]
struct TodoSessionReq {
    /// Start working on the TODO right away, rather than waiting for the user's first message.
    #[serde(default)]
    resolve: bool,
}

/// Start a Claude session about one TODO, in its folder.
async fn todo_session(State(app): State<App>, Path(id): Path<String>, Json(req): Json<TodoSessionReq>) -> Response {
    let list = app.todos.clone();
    let res = tokio::task::spawn_blocking(move || {
        let todo = list.get(&id)?;
        let cwd = if todo.cwd.is_empty() {
            let hub = paths::home().join("hub");
            let dir = if hub.is_dir() { hub } else { paths::roots().remove(0) };
            dir.to_string_lossy().into_owned()
        } else {
            todo.cwd.clone()
        };
        let (prompt, initial) = if req.resolve {
            (String::new(), todos::resolve_message(&todo))
        } else {
            (todos::session_prompt(&todo), String::new())
        };
        let launch = tmux::Launch::Claude { resume: None, cont: false, prompt, initial, foundry: false };
        let name = todos::session_name(&todo);
        let session = tmux::new_session(launch, &name, &cwd)?;
        list.started(&id, todos::Started { id: session.clone(), sid: String::new(), name, cwd })?;
        anyhow::Ok(session)
    })
    .await;
    app.kick.notify_one();
    match res {
        Ok(Ok(id)) => Json(serde_json::json!({ "id": id })).into_response(),
        Ok(Err(e)) => err(e),
        Err(e) => err(e.into()),
    }
}

// ---------------------------------------------------------------- ports

#[derive(Serialize)]
struct PortsListing {
    /// Key for the proxied hosts' sign-in link (`ports::AUTH_PATH`).
    key: String,
    auth_path: &'static str,
    ports: Vec<ports::Listener>,
    /// Ports forwarded to the laptop by its tunnel script (see `forwards`).
    forwards: Vec<forwards::Forward>,
}

#[derive(Deserialize)]
struct PortSignIn {
    port: u16,
    #[serde(default)]
    to: String,
}

/// A port visited without its cookie lands here (signed in to the hub) and is sent back
/// through the port's AUTH_PATH.
async fn port_signin(State(app): State<App>, headers: HeaderMap, Query(q): Query<PortSignIn>) -> Response {
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
    let mut resp = Redirect::to(&ports::signin_target(host, q.port, &q.to, &app.proxy_key)).into_response();
    if let Some(c) = ports::domain_cookie(host, &app.proxy_key).and_then(|c| c.parse().ok()) {
        resp.headers_mut().append(header::SET_COOKIE, c);
    }
    resp
}

async fn list_ports(State(app): State<App>) -> Json<PortsListing> {
    let ports = tokio::task::spawn_blocking(ports::list).await.unwrap_or_default();
    let forwards = forwards::list().await;
    Json(PortsListing { key: app.proxy_key.to_string(), auth_path: ports::AUTH_PATH, ports, forwards })
}

#[derive(Deserialize)]
struct ForwardReq {
    port: u16,
}

async fn add_forward(Json(req): Json<ForwardReq>) -> Response {
    match forwards::add(req.port) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => err(e),
    }
}

async fn remove_forward(Path(port): Path<u16>) -> StatusCode {
    forwards::remove(port);
    StatusCode::NO_CONTENT
}

/// Polled by the laptop's tunnel script with the hub token (Bearer); plain text both ways.
async fn sync_forwards(body: String) -> String {
    forwards::sync(&body)
}

// ---------------------------------------------------------------- peers

#[derive(Deserialize)]
struct PeerReq {
    name: String,
    #[serde(flatten)]
    config: peers::Config,
}

/// Show another hub's sessions here (see `peers`). Called by the laptop's tunnel script.
async fn register_peer(State(app): State<App>, Json(req): Json<PeerReq>) -> Response {
    match app.peers.register(&req.name, req.config) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => err(e),
    }
}
