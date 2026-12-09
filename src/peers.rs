//! Other hubs shown in this one, e.g. the laptop's Windows hub, reached here through the
//! laptop tunnel's reverse forward. Their sessions appear in this hub's state with ids
//! `<hub>:<id>` and a `hub` field; requests for such a session (`/api/term/<hub>:<id>`,
//! `/api/sessions/<hub>:<id>…`) or with `?hub=<name>` are forwarded to that hub with its token.
//!
//! Peers are kept in `~/.config/claude-hub/peers.json` (`{"laptop": {"port": 1825, "token": "…"}}`),
//! written by `POST /api/peers` (the laptop's tunnel script registers its hub there).

use crate::{paths, ports};
use axum::{
    extract::Request,
    http::{HeaderValue, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{Notify, broadcast};
use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest};

#[derive(Serialize, Deserialize, Clone, PartialEq)]
pub struct Config {
    /// Port of the peer hub on this machine's loopback.
    pub port: u16,
    /// The peer hub's access token.
    pub token: String,
}

struct Peer {
    config: Config,
    /// Its latest state message; None while it is not connected.
    state: Option<Value>,
}

#[derive(Clone)]
pub struct Peers {
    list: Arc<Mutex<BTreeMap<String, Peer>>>,
    /// Wakes this hub's state loop (a peer's state changed).
    kick: Arc<Notify>,
    /// This hub's browser messages (open/copy/code), which peers' messages are relayed to.
    opens: broadcast::Sender<String>,
}

fn file() -> std::path::PathBuf {
    paths::config_dir().join("peers.json")
}

pub fn valid_name(name: &str) -> bool {
    (1..=24).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-')
}

impl Peers {
    pub fn start(kick: Arc<Notify>, opens: broadcast::Sender<String>) -> Peers {
        let saved: BTreeMap<String, Config> =
            std::fs::read_to_string(file()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        let peers = Peers { list: Default::default(), kick, opens };
        for (name, config) in saved {
            if valid_name(&name) {
                peers.list.lock().unwrap().insert(name.clone(), Peer { config, state: None });
                tokio::spawn(peers.clone().watch(name));
            }
        }
        peers
    }

    /// Add or update peer `name` (and remember it).
    pub fn register(&self, name: &str, config: Config) -> anyhow::Result<()> {
        anyhow::ensure!(valid_name(name), "name: 1-24 of a-z, 0-9 and -");
        anyhow::ensure!(config.port != 0 && config.port != paths::port(), "bad port");
        anyhow::ensure!(config.token.len() >= 32, "bad token");
        let new = {
            let mut list = self.list.lock().unwrap();
            if list.get(name).is_some_and(|p| p.config == config) {
                return Ok(());
            }
            let new = !list.contains_key(name);
            list.insert(name.to_string(), Peer { config, state: None });
            let saved: BTreeMap<&String, &Config> = list.iter().map(|(n, p)| (n, &p.config)).collect();
            save(&serde_json::to_string_pretty(&saved)?)?;
            new
        };
        if new {
            tokio::spawn(self.clone().watch(name.to_string()));
        }
        self.kick.notify_one();
        Ok(())
    }

    fn config(&self, name: &str) -> Option<Config> {
        self.list.lock().unwrap().get(name).map(|p| p.config.clone())
    }

    fn set_state(&self, name: &str, state: Option<Value>) {
        if let Some(p) = self.list.lock().unwrap().get_mut(name) {
            p.state = state;
        }
        self.kick.notify_one();
    }

    /// Follow peer `name`'s events, reconnecting until it is removed.
    async fn watch(self, name: String) {
        let mut delay = 1;
        while let Some(config) = self.config(&name) {
            match self.follow(&name, &config).await {
                Ok(()) => delay = 1,
                Err(e) => {
                    if delay == 1 {
                        eprintln!("peer {name}: {e:#}");
                    }
                    delay = (delay * 2).min(10);
                }
            }
            self.set_state(&name, None);
            tokio::time::sleep(Duration::from_secs(delay)).await;
        }
    }

    async fn follow(&self, name: &str, config: &Config) -> anyhow::Result<()> {
        let mut req = format!("ws://127.0.0.1:{}/api/events", config.port).into_client_request()?;
        req.headers_mut().insert(header::AUTHORIZATION, HeaderValue::from_str(&format!("Bearer {}", config.token))?);
        let tcp = tokio::time::timeout(Duration::from_secs(5), tokio::net::TcpStream::connect(("127.0.0.1", config.port))).await??;
        let (mut ws, _) = tokio::time::timeout(Duration::from_secs(5), tokio_tungstenite::client_async(req, tcp)).await??;
        while let Some(msg) = ws.next().await {
            let tungstenite::Message::Text(text) = msg? else { continue };
            let Ok(mut v) = serde_json::from_str::<Value>(text.as_str()) else { continue };
            if v.get("sessions").is_some() {
                self.set_state(name, Some(v));
                continue;
            }
            // `claude-hub open|copy|code` from a peer session: on to this hub's browsers.
            for key in ["open", "copy", "code"] {
                if let Some(m) = v.get_mut(key).and_then(Value::as_object_mut) {
                    if let Some(sid) = m.get("session").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                        let sid = format!("{name}:{sid}");
                        m.insert("session".into(), sid.into());
                    }
                    m.insert("hub".into(), name.into());
                }
            }
            let _ = self.opens.send(v.to_string());
        }
        Ok(())
    }

    /// Add the peers' sessions (and the like) to this hub's state, and list the peers in `hubs`.
    pub fn merge(&self, out: &mut Value) {
        let list = self.list.lock().unwrap();
        let mut hubs = Vec::new();
        for (name, peer) in list.iter() {
            let Some(st) = &peer.state else {
                hubs.push(serde_json::json!({ "name": name, "online": false }));
                continue;
            };
            let mut info = serde_json::json!({ "name": name, "online": true });
            for key in ["host", "home", "platform", "access", "default_cwd"] {
                info[key] = st.get(key).cloned().unwrap_or(Value::Null);
            }
            hubs.push(info);
            let prefix = |id: &Value| match id.as_str() {
                Some(s) if !s.is_empty() => Value::from(format!("{name}:{s}")),
                _ => id.clone(),
            };
            if let Some(sessions) = st.get("sessions").and_then(Value::as_array) {
                for s in sessions {
                    let mut s = s.clone();
                    s["id"] = prefix(&s["id"]);
                    if let Some(p) = s.get("parent") {
                        s["parent"] = prefix(p);
                    }
                    s["hub"] = name.as_str().into();
                    push(out, "sessions", s);
                }
            }
            if let Some(ended) = st.get("ended").and_then(Value::as_array) {
                for e in ended {
                    let mut e = e.clone();
                    e["hub"] = name.as_str().into();
                    push(out, "ended", e);
                }
            }
            for key in ["shown", "copies"] {
                if let Some(map) = st.get(key).and_then(Value::as_object) {
                    for (id, v) in map {
                        if let Some(o) = out.get_mut(key).and_then(Value::as_object_mut) {
                            o.insert(format!("{name}:{id}"), v.clone());
                        }
                    }
                }
            }
        }
        out["hubs"] = hubs.into();
    }

    /// Forward the request to a peer when it is for one, else hand it back.
    pub async fn route(&self, mut req: Request) -> Result<Response, Request> {
        let path = req.uri().path().to_string();
        let mut hub = None;
        let mut new_path = path.clone();
        for base in ["/api/term/", "/api/sessions/"] {
            let Some(rest) = path.strip_prefix(base) else { continue };
            let (seg, tail) = rest.split_once('/').map_or((rest, None), |(s, t)| (s, Some(t)));
            if let Some((h, id)) = ports::percent_decode(seg).split_once(':') {
                hub = Some(h.to_string());
                new_path = format!("{base}{}{}", ports::encode(id), tail.map(|t| format!("/{t}")).unwrap_or_default());
            }
        }
        let mut query: Vec<&str> = Vec::new();
        for kv in req.uri().query().unwrap_or("").split('&').filter(|kv| !kv.is_empty()) {
            match kv.strip_prefix("hub=") {
                Some(h) if !h.is_empty() => hub = Some(ports::percent_decode(h)),
                Some(_) => {}
                None => query.push(kv),
            }
        }
        let Some(hub) = hub else { return Err(req) };
        let Some(config) = self.config(&hub) else {
            return Ok((StatusCode::NOT_FOUND, format!("no hub named {hub}")).into_response());
        };
        let uri = if query.is_empty() { new_path } else { format!("{new_path}?{}", query.join("&")) };
        let Ok(uri) = uri.parse::<Uri>() else {
            return Ok((StatusCode::BAD_REQUEST, "bad path").into_response());
        };
        *req.uri_mut() = uri;
        let h = req.headers_mut();
        // The peer only sees its own token: not this hub's cookies, nor the browser's origin
        // (which is this hub's, not the peer's).
        for name in [header::COOKIE, header::ORIGIN, header::REFERER, header::AUTHORIZATION] {
            h.remove(name);
        }
        h.insert(header::HOST, HeaderValue::from_str(&format!("127.0.0.1:{}", config.port)).unwrap());
        if let Ok(v) = HeaderValue::from_str(&format!("Bearer {}", config.token)) {
            h.insert(header::AUTHORIZATION, v);
        }
        let tcp = tokio::time::timeout(Duration::from_secs(5), tokio::net::TcpStream::connect(("127.0.0.1", config.port))).await;
        let resp = match tcp {
            Ok(Ok(tcp)) => ports::relay(req, tcp).await,
            Ok(Err(e)) => Err(e.into()),
            Err(e) => Err(e.into()),
        };
        Ok(resp.unwrap_or_else(|e| (StatusCode::BAD_GATEWAY, format!("hub {hub} is not reachable ({e})")).into_response()))
    }
}

fn push(out: &mut Value, key: &str, v: Value) {
    if let Some(a) = out.get_mut(key).and_then(Value::as_array_mut) {
        a.push(v);
    }
}

fn save(json: &str) -> anyhow::Result<()> {
    std::fs::create_dir_all(paths::config_dir())?;
    let path = file();
    let tmp = path.with_extension("tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    // Holds the peers' tokens.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    std::io::Write::write_all(&mut options.open(&tmp)?, json.as_bytes())?;
    std::fs::rename(tmp, path)?;
    Ok(())
}
