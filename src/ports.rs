//! The host's listening ports, and opening them in the laptop browser through the hub's own
//! tunnel: `http://<port>.localhost:<hub port>/` is proxied to `localhost:<port>` here.
//! Browsers resolve every `*.localhost` name to loopback, so nothing changes on the laptop.
//! HTTP and websockets; HTTPS dev servers are detected and spoken to with TLS (unverified,
//! it is localhost). The upstream sees itself addressed as `localhost:<port>`.

use crate::{paths, tmux};
use axum::{
    body::Body,
    extract::Request,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{Html, IntoResponse, Redirect, Response},
};
use hyper_util::rt::TokioIo;
use serde::Serialize;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::io::{AsyncRead, AsyncWrite};

/// Path on a proxied host that trades the key in the link for a cookie.
pub const AUTH_PATH: &str = "/.claude-hub/auth";
const COOKIE: &str = "claude_hub_proxy";

// ---------------------------------------------------------------- listing

#[derive(Serialize)]
pub struct Listener {
    pub port: u16,
    pub process: String,
    pub pid: u32,
    pub cmd: String,
    /// Hub session the process runs in, if any.
    pub session: String,
}

/// TCP ports listening on loopback or all interfaces (reachable as `localhost:<port>`),
/// except the hub's own.
#[cfg(unix)]
pub fn list() -> Vec<Listener> {
    let Ok(out) = std::process::Command::new("ss").arg("-ltnpH").output() else {
        return Vec::new();
    };
    let panes: HashMap<u32, String> = tmux::pane_pids().into_iter().map(|(s, p)| (p, s)).collect();
    let mut seen: HashMap<u16, Listener> = HashMap::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        let Some((addr, port)) = f.get(3).and_then(|l| l.rsplit_once(':')) else { continue };
        let Ok(port) = port.parse::<u16>() else { continue };
        let addr = addr.trim_matches(|c| c == '[' || c == ']');
        let addr = addr.split('%').next().unwrap_or(addr);
        let reachable = matches!(addr, "*" | "0.0.0.0" | "::" | "::1") || addr.starts_with("127.");
        if !reachable || port == paths::port() {
            continue;
        }
        let (process, pid) = f.get(5..).map(|p| process(&p.join(" "))).unwrap_or_default();
        if seen.get(&port).is_some_and(|l| l.pid != 0) {
            continue;
        }
        let cmd = std::fs::read(format!("/proc/{pid}/cmdline"))
            .map(|b| String::from_utf8_lossy(&b).replace('\0', " ").trim().chars().take(200).collect())
            .unwrap_or_default();
        let session = if pid == 0 { String::new() } else { owning_session(pid, &panes) };
        seen.insert(port, Listener { port, process, pid, cmd, session });
    }
    let mut ports: Vec<Listener> = seen.into_values().collect();
    ports.sort_by_key(|l| (l.session.is_empty(), l.port));
    ports
}

/// TCP ports listening on loopback or all interfaces, except the hub's own (Windows:
/// `netstat -ano`, owners from the process list).
#[cfg(windows)]
pub fn list() -> Vec<Listener> {
    let Ok(out) = paths::command("netstat").args(["-ano", "-p", "TCP"]).output() else {
        return Vec::new();
    };
    let mut ipv6 = paths::command("netstat").args(["-ano", "-p", "TCPv6"]).output().map(|o| o.stdout).unwrap_or_default();
    let mut text = out.stdout;
    text.push(b'\n');
    text.append(&mut ipv6);
    let procs = tmux::win::processes();
    let panes: HashMap<u32, String> = tmux::pane_pids().into_iter().map(|(s, p)| (p, s)).collect();
    let mut seen: HashMap<u16, Listener> = HashMap::new();
    for line in String::from_utf8_lossy(&text).lines() {
        // "  TCP    127.0.0.1:4200   0.0.0.0:0   LISTENING   1234"
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() != 5 || f[3] != "LISTENING" {
            continue;
        }
        let Some((addr, port)) = f[1].rsplit_once(':') else { continue };
        let Ok(port) = port.parse::<u16>() else { continue };
        let addr = addr.trim_matches(|c| c == '[' || c == ']');
        let reachable = matches!(addr, "0.0.0.0" | "::" | "::1") || addr.starts_with("127.");
        if !reachable || port == paths::port() || seen.contains_key(&port) {
            continue;
        }
        let pid: u32 = f[4].parse().unwrap_or(0);
        let process = procs.get(&pid).map(|p| p.name.trim_end_matches(".exe").to_string()).unwrap_or_default();
        let mut session = String::new();
        let mut p = pid;
        for _ in 0..64 {
            if let Some(s) = panes.get(&p) {
                session = s.clone();
                break;
            }
            match procs.get(&p) {
                Some(x) if x.ppid != 0 && x.ppid != p => p = x.ppid,
                _ => break,
            }
        }
        seen.insert(port, Listener { port, process, pid, cmd: String::new(), session });
    }
    let mut ports: Vec<Listener> = seen.into_values().collect();
    ports.sort_by_key(|l| (l.session.is_empty(), l.port));
    ports
}

/// `users:(("node",pid=12,fd=20))` -> ("node", 12). Empty for other users' processes.
#[cfg(unix)]
fn process(users: &str) -> (String, u32) {
    let Some(rest) = users.split("((\"").nth(1) else { return Default::default() };
    let name = rest.split('"').next().unwrap_or("").to_string();
    let pid = rest
        .split("pid=")
        .nth(1)
        .and_then(|p| p.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|p| p.parse().ok())
        .unwrap_or(0);
    (name, pid)
}

/// The hub session whose pane the process descends from, else (for background processes
/// reparented to init) the `HUB_ID` it inherited.
#[cfg(unix)]
fn owning_session(pid: u32, panes: &HashMap<u32, String>) -> String {
    let ancestor = pane_ancestor(pid, panes);
    if !ancestor.is_empty() {
        return ancestor;
    }
    std::fs::read(format!("/proc/{pid}/environ"))
        .ok()
        .and_then(|env| {
            env.split(|b| *b == 0)
                .find_map(|kv| kv.strip_prefix(b"HUB_ID="))
                .map(|id| String::from_utf8_lossy(id).into_owned())
        })
        .filter(|id| panes.values().any(|s| s == id))
        .unwrap_or_default()
}

#[cfg(unix)]
fn pane_ancestor(mut pid: u32, panes: &HashMap<u32, String>) -> String {
    for _ in 0..64 {
        if let Some(s) = panes.get(&pid) {
            return s.clone();
        }
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else { break };
        // pid (comm) state ppid ...; comm may contain spaces and parentheses.
        let after = stat.rsplit_once(')').map_or("", |(_, a)| a);
        match after.split_whitespace().nth(1).and_then(|p| p.parse().ok()) {
            Some(ppid) if ppid > 1 => pid = ppid,
            _ => break,
        }
    }
    String::new()
}

// ---------------------------------------------------------------- proxy

/// `localhost` or `<anything>.localhost`.
pub fn is_local_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name == "localhost" || name.ends_with(".localhost")
}

/// `4200.localhost:1820` / `4200.claude.localhost` -> 4200: a port label in front of the
/// name the hub itself is reached under.
pub fn proxy_port(host: &str) -> Option<u16> {
    let name = host.rsplit_once(':').map_or(host, |(h, _)| h);
    let (label, rest) = name.split_once('.')?;
    if !is_local_name(rest) {
        return None;
    }
    label.parse().ok().filter(|p| *p != 0)
}

fn hub_port_of(host: &str) -> &str {
    host.rsplit_once(':').map_or("80", |(_, p)| p)
}

fn eq_ct(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query.split('&').find_map(|kv| kv.strip_prefix(key)?.strip_prefix('='))
}

fn page(status: StatusCode, msg: &str) -> Response {
    (
        status,
        Html(format!(
            "<body style='font-family:sans-serif;background:#111;color:#ddd;padding:2em'>\
             <h2>claude-hub port proxy</h2><p>{msg}</p></body>"
        )),
    )
        .into_response()
}

/// A request addressed to `<port>.localhost`.
pub async fn handle(req: Request, port: u16, key: &str) -> Response {
    let host = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("").to_string();
    let hub_port = hub_port_of(&host).to_string();

    if req.uri().path() == AUTH_PATH {
        let q = req.uri().query().unwrap_or("");
        if !query_param(q, "k").is_some_and(|k| eq_ct(k, key)) {
            return page(StatusCode::UNAUTHORIZED, "Invalid link. Open the port from the hub's Ports page.");
        }
        let to = query_param(q, "to").map(percent_decode).unwrap_or_else(|| "/".into());
        let to = if to.starts_with('/') && !to.starts_with("//") { to } else { "/".into() };
        let cookie = format!("{COOKIE}={key}; Path=/; HttpOnly; SameSite=Lax; Max-Age=31536000");
        return ([(header::SET_COOKIE, cookie)], Redirect::to(&to)).into_response();
    }
    if !cookie(req.headers(), COOKIE).is_some_and(|t| eq_ct(&t, key)) {
        // Through the hub, which knows the key when signed in and sends the browser back
        // via AUTH_PATH (and sets the cookie for all ports under its name).
        let back = req.uri().path_and_query().map_or("/", |p| p.as_str());
        return match hub_authority(&host) {
            Some(hub) => Redirect::to(&format!("http://{hub}/api/ports/signin?port={port}&to={}", encode(back))).into_response(),
            None => page(StatusCode::UNAUTHORIZED, "Not signed in for this port. Open it from the hub's Ports page."),
        };
    }
    // Pages of the hub or of other opened ports may call this one; other sites may not.
    if let Some(origin) = req.headers().get(header::ORIGIN).and_then(|o| o.to_str().ok()) {
        let ok = origin.strip_prefix("http://").is_some_and(|h| {
            let name = h.rsplit_once(':').map_or(h, |(n, _)| n);
            hub_port_of(h) == hub_port && is_local_name(name)
        });
        if !ok {
            return page(StatusCode::FORBIDDEN, "Forbidden origin.");
        }
    }
    if port == paths::port() {
        return page(StatusCode::BAD_REQUEST, "That is the hub itself.");
    }
    match forward(req, port, &host).await {
        Ok(resp) => resp,
        Err(e) => page(StatusCode::BAD_GATEWAY, &format!("Nothing answering on localhost:{port} ({e}).")),
    }
}

/// `4200.claude.localhost:80` -> `claude.localhost:80`: where the hub itself is reached.
fn hub_authority(host: &str) -> Option<String> {
    let (name, port) = host.rsplit_once(':').map_or((host, None), |(h, p)| (h, Some(p)));
    let (_, rest) = name.split_once('.')?;
    Some(port.map_or_else(|| rest.to_string(), |p| format!("{rest}:{p}")))
}

/// The port cookie for every port under the hub's name (`Domain=claude.localhost`), so
/// typed-in port URLs work too. None for plain `localhost`: browsers refuse it as a domain.
pub fn domain_cookie(hub_host: &str, key: &str) -> Option<String> {
    let name = hub_host.rsplit_once(':').map_or(hub_host, |(h, _)| h);
    (name != "localhost" && is_local_name(name) && proxy_port(hub_host).is_none())
        .then(|| format!("{COOKIE}={key}; Domain={name}; Path=/; HttpOnly; SameSite=Lax; Max-Age=31536000"))
}

/// Where the hub sends the browser to sign in for `port` and land on `to`.
pub fn signin_target(hub_host: &str, port: u16, to: &str, key: &str) -> String {
    let to = if to.starts_with('/') && !to.starts_with("//") { to } else { "/" };
    format!("http://{port}.{hub_host}{AUTH_PATH}?k={key}&to={}", encode(to))
}

pub fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

pub fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match (b[i], b.get(i + 1..i + 3)) {
            (b'%', Some(h)) if std::str::from_utf8(h).ok().and_then(|h| u8::from_str_radix(h, 16).ok()).is_some() => {
                out.push(u8::from_str_radix(std::str::from_utf8(h).unwrap(), 16).unwrap());
                i += 3;
            }
            (b'+', _) => {
                out.push(b' ');
                i += 1;
            }
            (c, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|kv| kv.trim().strip_prefix(name)?.strip_prefix('=').map(String::from))
}

const HOP: &[&str] = &["connection", "keep-alive", "proxy-connection", "te", "trailer", "transfer-encoding", "upgrade"];

fn is_upgrade(headers: &HeaderMap) -> bool {
    headers.contains_key(header::UPGRADE)
        && headers
            .get_all(header::CONNECTION)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .any(|v| v.split(',').any(|t| t.trim().eq_ignore_ascii_case("upgrade")))
}

/// Whether each port speaks TLS, learnt on first use.
fn tls_ports() -> &'static Mutex<HashMap<u16, bool>> {
    static M: std::sync::OnceLock<Mutex<HashMap<u16, bool>>> = std::sync::OnceLock::new();
    M.get_or_init(Default::default)
}

/// `http://4200.localhost:1820` (as the browser sees it) -> `http(s)://localhost:4200`.
fn upstream_origin(public: &str, hub_port: &str) -> Option<String> {
    let rest = public.strip_prefix("http://")?;
    let (authority, path) = rest.split_once('/').map_or((rest, ""), |(a, p)| (a, p));
    if hub_port_of(authority) != hub_port {
        return None;
    }
    let port = proxy_port(authority)?;
    let tls = tls_ports().lock().unwrap().get(&port).copied().unwrap_or(false);
    let sep = if rest.contains('/') { "/" } else { "" };
    Some(format!("{}://localhost:{port}{sep}{path}", if tls { "https" } else { "http" }))
}

async fn forward(mut req: Request, port: u16, host: &str) -> anyhow::Result<Response> {
    let hub_port = hub_port_of(host).to_string();
    let h = req.headers_mut();
    let cookies: Vec<String> = h
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .map(str::trim)
        .filter(|kv| !kv.is_empty() && !kv.starts_with(&format!("{COOKIE}=")))
        .map(String::from)
        .collect();
    h.remove(header::COOKIE);
    if !cookies.is_empty() {
        h.insert(header::COOKIE, HeaderValue::from_str(&cookies.join("; "))?);
    }
    for name in [header::ORIGIN, header::REFERER] {
        if let Some(v) = h.get(&name).and_then(|v| v.to_str().ok()).and_then(|v| upstream_origin(v, &hub_port)) {
            h.insert(name, HeaderValue::from_str(&v)?);
        }
    }
    h.insert(header::HOST, HeaderValue::from_str(&format!("localhost:{port}"))?);

    let tls = tls_ports().lock().unwrap().get(&port).copied();
    let tls = match tls {
        Some(t) => t,
        None => {
            let t = speaks_tls(port).await;
            tls_ports().lock().unwrap().insert(port, t);
            t
        }
    };
    let io = match connect(port, tls).await {
        Ok(io) => io,
        Err(e) => {
            tls_ports().lock().unwrap().remove(&port);
            return Err(e);
        }
    };
    let mut resp = relay(req, io).await?;

    if let Some(loc) = resp.headers().get(header::LOCATION).and_then(|v| v.to_str().ok()) {
        let public = format!("http://{host}");
        let rewritten = ["http://localhost", "https://localhost", "http://127.0.0.1", "https://127.0.0.1"]
            .iter()
            .find_map(|p| {
                let rest = loc.strip_prefix(&format!("{p}:{port}"))?;
                (rest.is_empty() || rest.starts_with('/') || rest.starts_with('?')).then(|| format!("{public}{rest}"))
            });
        if let Some(r) = rewritten {
            resp.headers_mut().insert(header::LOCATION, HeaderValue::from_str(&r)?);
        }
    }
    Ok(resp)
}

/// Send `req` over `io` as HTTP/1.1 and return the response. Websocket upgrades are spliced
/// through once both sides have switched protocols.
pub async fn relay(mut req: Request, io: impl AsyncRead + AsyncWrite + Unpin + Send + 'static) -> anyhow::Result<Response> {
    let upgrade = is_upgrade(req.headers());
    let client_upgrade = upgrade.then(|| hyper::upgrade::on(&mut req));
    if !upgrade {
        for name in HOP {
            req.headers_mut().remove(*name);
        }
    }
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(io)).await?;
    tokio::spawn(async move {
        let _ = conn.with_upgrades().await;
    });
    let mut resp = sender.send_request(req).await?;

    if resp.status() == StatusCode::SWITCHING_PROTOCOLS {
        if let Some(client) = client_upgrade {
            let server = hyper::upgrade::on(&mut resp);
            tokio::spawn(async move {
                if let (Ok(c), Ok(s)) = (client.await, server.await) {
                    let _ = tokio::io::copy_bidirectional(&mut TokioIo::new(c), &mut TokioIo::new(s)).await;
                }
            });
        }
        let (parts, _) = resp.into_parts();
        return Ok(Response::from_parts(parts, Body::empty()));
    }

    let (mut parts, body) = resp.into_parts();
    for name in HOP {
        parts.headers.remove(*name);
    }
    Ok(Response::from_parts(parts, Body::new(body)))
}

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

async fn connect(port: u16, tls: bool) -> anyhow::Result<Box<dyn Io>> {
    let tcp = tokio::time::timeout(Duration::from_secs(5), tokio::net::TcpStream::connect(("localhost", port))).await??;
    tcp.set_nodelay(true)?;
    if !tls {
        return Ok(Box::new(tcp));
    }
    let name = rustls::pki_types::ServerName::try_from("localhost")?;
    let stream = tokio::time::timeout(Duration::from_secs(5), tls_connector().connect(name, tcp)).await??;
    Ok(Box::new(stream))
}

/// Whether `port` speaks TLS (cached); None while nothing listens on it.
pub async fn tls(port: u16) -> Option<bool> {
    if let Some(t) = tls_ports().lock().unwrap().get(&port).copied() {
        return Some(t);
    }
    connect(port, false).await.ok()?;
    let t = speaks_tls(port).await;
    tls_ports().lock().unwrap().insert(port, t);
    Some(t)
}

/// A TLS handshake succeeds only against a TLS server; plain HTTP servers answer it with 400.
async fn speaks_tls(port: u16) -> bool {
    connect(port, true).await.is_ok()
}

fn tls_connector() -> tokio_rustls::TlsConnector {
    static C: std::sync::OnceLock<tokio_rustls::TlsConnector> = std::sync::OnceLock::new();
    C.get_or_init(|| {
        // Post-quantum key exchange (the deprecation's reason) is moot for a localhost hop.
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let schemes = provider.signature_verification_algorithms.supported_schemes();
        let mut config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("ring supports the default TLS versions")
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyCert(schemes)))
            .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        tokio_rustls::TlsConnector::from(Arc::new(config))
    })
    .clone()
}

/// Dev servers on localhost use self-signed certificates; the connection never leaves the host.
#[derive(Debug)]
struct AnyCert(Vec<rustls::SignatureScheme>);

impl rustls::client::danger::ServerCertVerifier for AnyCert {
    fn verify_server_cert(
        &self,
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &[rustls::pki_types::CertificateDer<'_>],
        _: &rustls::pki_types::ServerName<'_>,
        _: &[u8],
        _: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proxy_hosts() {
        assert_eq!(proxy_port("4200.localhost:1820"), Some(4200));
        assert_eq!(proxy_port("4200.localhost"), Some(4200));
        assert_eq!(proxy_port("4200.claude.localhost"), Some(4200));
        assert_eq!(proxy_port("claude.localhost"), None);
        assert_eq!(proxy_port("4200.example.com"), None);
        assert_eq!(proxy_port("localhost:1820"), None);
        assert_eq!(proxy_port("evil.4200.localhost:1820"), None);
        assert_eq!(proxy_port("99999.localhost:1820"), None);
    }

    #[test]
    #[cfg(unix)]
    fn parses_ss_process() {
        assert_eq!(process(r#"users:(("ng serve --ssl ",pid=506150,fd=60))"#), ("ng serve --ssl ".into(), 506150));
        assert_eq!(process(""), (String::new(), 0));
    }

    #[test]
    fn rewrites_origins() {
        assert_eq!(upstream_origin("http://4201.localhost:1820", "1820").as_deref(), Some("http://localhost:4201"));
        assert_eq!(upstream_origin("http://4201.localhost:1820/a?b", "1820").as_deref(), Some("http://localhost:4201/a?b"));
        assert_eq!(upstream_origin("http://4201.claude.localhost", "80").as_deref(), Some("http://localhost:4201"));
        assert_eq!(upstream_origin("http://example.com", "1820"), None);
        assert_eq!(percent_decode("%2Fa%20b"), "/a b");
        assert_eq!(percent_decode(&encode("/a b?x=1&y")), "/a b?x=1&y");
        assert_eq!(hub_authority("4200.claude.localhost").as_deref(), Some("claude.localhost"));
        assert_eq!(hub_authority("4200.localhost:1820").as_deref(), Some("localhost:1820"));
        assert!(domain_cookie("claude.localhost", "k").unwrap().contains("Domain=claude.localhost;"));
        assert!(domain_cookie("localhost:1820", "k").is_none());
        assert!(domain_cookie("4200.claude.localhost", "k").is_none());
        assert_eq!(signin_target("claude.localhost", 4200, "//evil", "k"), "http://4200.claude.localhost/.claude-hub/auth?k=k&to=%2F");
    }
}
