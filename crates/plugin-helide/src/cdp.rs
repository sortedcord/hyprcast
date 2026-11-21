//! Open tabs via the DevTools protocol (Helide's "agent access"), for listing only.
//!
//! A background thread keeps one browser-level websocket open with
//! `Target.setDiscoverTargets`, so the tab list is pushed to us and a query
//! never waits on the browser. Nothing is sent to the browser besides that:
//! Helide puts DevTools-created tabs in its background Agent group and ignores
//! DevTools activation, so opening goes through the browser command instead.

use std::collections::HashMap;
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

pub fn start(snap: Snapshot) {
    std::thread::spawn(move || {
        let mut last_err = String::new();
        loop {
            match stream(&snap) {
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
            std::thread::sleep(Duration::from_secs(2));
        }
    });
}

fn stream(snap: &Snapshot) -> Result<()> {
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
                    Entry::new(Source::Tab, format!("u:{}", t.url), t.url.clone(), t.title.clone(), sub, 1.0)
                })
                .collect();
            index::publish(snap, entries);
        }
    }
}
