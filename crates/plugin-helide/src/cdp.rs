//! Open tabs via the DevTools protocol (Helide's "agent access").
//!
//! A background thread keeps one browser-level websocket open with
//! `Target.setDiscoverTargets`, so the tab list is pushed to us and a query
//! never waits on the browser. Commands use the DevTools HTTP endpoints.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use tungstenite::Message;

use crate::files::skip_url;
use crate::index::{self, host, Entry, Snapshot, Source};
use crate::profile;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TargetInfo {
    target_id: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: String,
}

/// Live tab info by target id, for activation without re-querying.
pub type Tabs = std::sync::Arc<std::sync::RwLock<HashMap<String, (String, String)>>>; // id -> (title, url)

pub fn start(snap: Snapshot, tabs: Tabs) {
    std::thread::spawn(move || {
        let mut last_err = String::new();
        loop {
            match stream(&snap, &tabs) {
                Ok(()) => last_err.clear(),
                Err(e) => {
                    let msg = format!("{e:#}");
                    if msg != last_err {
                        eprintln!("helide: tabs unavailable: {msg}");
                        last_err = msg;
                    }
                }
            }
            index::publish(&snap, Vec::new());
            tabs.write().unwrap_or_else(|e| e.into_inner()).clear();
            std::thread::sleep(Duration::from_secs(2));
        }
    });
}

fn stream(snap: &Snapshot, tabs: &Tabs) -> Result<()> {
    let (port, path) = profile::devtools()?;
    let tcp = TcpStream::connect(("127.0.0.1", port)).context("connecting to DevTools")?;
    tcp.set_nodelay(true)?;
    let (mut ws, _) = tungstenite::client(format!("ws://127.0.0.1:{port}{path}"), tcp)
        .map_err(|e| anyhow::anyhow!("DevTools handshake: {e}"))?;
    ws.send(Message::text(json!({"id": 1, "method": "Target.setDiscoverTargets", "params": {"discover": true}}).to_string()))?;
    eprintln!("helide: connected to DevTools on port {port}");

    let mut targets: HashMap<String, TargetInfo> = HashMap::new();
    loop {
        let msg = ws.read()?;
        let Message::Text(text) = msg else {
            if let Message::Close(_) = msg {
                bail!("browser closed DevTools connection");
            }
            continue;
        };
        let Ok(v) = serde_json::from_str::<Value>(&text) else { continue };
        let changed = match v.get("method").and_then(Value::as_str) {
            Some("Target.targetCreated" | "Target.targetInfoChanged") => {
                let Some(info) = v.pointer("/params/targetInfo").cloned() else { continue };
                let Ok(info) = serde_json::from_value::<TargetInfo>(info) else { continue };
                if info.kind == "page" && !skip_url(&info.url) {
                    targets.insert(info.target_id.clone(), info);
                    true
                } else {
                    targets.remove(&info.target_id).is_some()
                }
            }
            Some("Target.targetDestroyed") => {
                let Some(id) = v.pointer("/params/targetId").and_then(Value::as_str) else { continue };
                targets.remove(id).is_some()
            }
            _ => false,
        };
        if changed {
            let entries = targets
                .values()
                .map(|t| {
                    let sub = format!("Tab · {}", host(&t.url));
                    Entry::new(Source::Tab, format!("t:{}", t.target_id), t.url.clone(), t.title.clone(), sub, 1.0)
                })
                .collect();
            index::publish(snap, entries);
            *tabs.write().unwrap_or_else(|e| e.into_inner()) =
                targets.values().map(|t| (t.target_id.clone(), (t.title.clone(), t.url.clone()))).collect();
        }
    }
}

/// Minimal HTTP/1.1 request to the DevTools endpoint.
fn http(method: &str, path: &str) -> Result<String> {
    let (port, _) = profile::devtools()?;
    let mut s = TcpStream::connect(("127.0.0.1", port)).context("connecting to DevTools")?;
    s.set_read_timeout(Some(Duration::from_secs(3)))?;
    write!(s, "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n")?;
    let mut resp = String::new();
    s.read_to_string(&mut resp)?;
    let status = resp.lines().next().unwrap_or("");
    if !status.contains(" 200") {
        let body = resp.split_once("\r\n\r\n").map_or("", |(_, b)| b).trim();
        bail!("DevTools {method} {path}: {status} {body}");
    }
    Ok(resp)
}

pub fn activate(target: &str) -> Result<()> {
    http("GET", &format!("/json/activate/{target}")).map(drop)
}

pub fn close(target: &str) -> Result<()> {
    http("GET", &format!("/json/close/{target}")).map(drop)
}

pub fn new_tab(url: &str) -> Result<()> {
    http("PUT", &format!("/json/new?{}", percent_encode(url))).map(drop)
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
