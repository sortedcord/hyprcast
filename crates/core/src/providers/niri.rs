//! niri windows, kept live via the niri IPC event stream.
//! Activate focuses the window; the `close` action closes it.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use hyprbeam_proto::{Action, Item};
use nucleo_matcher::pattern::Pattern;
use nucleo_matcher::{Matcher, Utf32String};
use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Clone, Deserialize)]
struct Win {
    id: u64,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    app_id: Option<String>,
    #[serde(default)]
    workspace_id: Option<u64>,
    #[serde(default)]
    is_focused: bool,
}

#[derive(Debug, Clone, Deserialize)]
struct Workspace {
    id: u64,
    idx: u64,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    output: Option<String>,
}

struct Entry {
    id: u64,
    title: String,
    app_id: String,
    subtitle: String,
    title32: Utf32String,
    app32: Utf32String,
}

type Snapshot = Arc<RwLock<Arc<Vec<Entry>>>>;

pub struct Windows {
    socket: PathBuf,
    snapshot: Snapshot,
}

impl Windows {
    /// `None` when not running under niri.
    pub fn new() -> Option<Self> {
        let socket = PathBuf::from(std::env::var_os("NIRI_SOCKET")?);
        let snapshot: Snapshot = Arc::default();
        let (s, snap) = (socket.clone(), snapshot.clone());
        std::thread::Builder::new()
            .name("niri-events".into())
            .spawn(move || event_loop(&s, &snap))
            .ok()?;
        Some(Self { socket, snapshot })
    }

    fn request(&self, req: &Value) -> Result<()> {
        let mut s = UnixStream::connect(&self.socket).context("connecting to niri")?;
        s.set_read_timeout(Some(Duration::from_secs(2)))?;
        let mut line = serde_json::to_vec(req)?;
        line.push(b'\n');
        s.write_all(&line)?;
        let mut reply = String::new();
        BufReader::new(s).read_line(&mut reply)?;
        let v: Value = serde_json::from_str(&reply)?;
        match v.get("Err") {
            Some(e) => bail!("niri: {e}"),
            None => Ok(()),
        }
    }
}

fn event_loop(socket: &PathBuf, snap: &Snapshot) {
    let mut backoff = Duration::from_millis(100);
    loop {
        match stream_events(socket, snap) {
            Ok(()) => backoff = Duration::from_millis(100),
            Err(e) => eprintln!("hyprbeam: niri event stream: {e:#}"),
        }
        std::thread::sleep(backoff);
        backoff = (backoff * 2).min(Duration::from_secs(5));
    }
}

fn stream_events(socket: &PathBuf, snap: &Snapshot) -> Result<()> {
    let mut s = UnixStream::connect(socket)?;
    s.write_all(b"\"EventStream\"\n")?;
    let mut r = BufReader::new(s);

    let mut wins: HashMap<u64, Win> = HashMap::new();
    let mut spaces: HashMap<u64, Workspace> = HashMap::new();
    let mut line = String::new();
    loop {
        line.clear();
        if r.read_line(&mut line)? == 0 {
            bail!("niri closed the event stream");
        }
        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some((kind, body)) = obj.into_iter().next() else {
            continue;
        };
        let changed = match kind.as_str() {
            "Ok" | "Err" => false,
            "WindowsChanged" => {
                let list: Vec<Win> = field(body, "windows")?;
                wins = list.into_iter().map(|w| (w.id, w)).collect();
                true
            }
            "WindowOpenedOrChanged" => {
                let w: Win = field(body, "window")?;
                if w.is_focused {
                    wins.values_mut().for_each(|o| o.is_focused = false);
                }
                wins.insert(w.id, w);
                true
            }
            "WindowClosed" => {
                let id: u64 = field(body, "id")?;
                wins.remove(&id).is_some()
            }
            "WindowFocusChanged" => {
                let id: Option<u64> = field(body, "id")?;
                wins.values_mut()
                    .for_each(|w| w.is_focused = Some(w.id) == id);
                true
            }
            "WorkspacesChanged" => {
                let list: Vec<Workspace> = field(body, "workspaces")?;
                spaces = list.into_iter().map(|w| (w.id, w)).collect();
                true
            }
            _ => false,
        };
        if changed {
            publish(snap, &wins, &spaces);
        }
    }
}

fn field<T: for<'de> Deserialize<'de>>(mut body: Value, key: &str) -> Result<T> {
    let v = body
        .get_mut(key)
        .map(Value::take)
        .ok_or_else(|| anyhow!("missing {key}"))?;
    Ok(serde_json::from_value(v)?)
}

fn publish(snap: &Snapshot, wins: &HashMap<u64, Win>, spaces: &HashMap<u64, Workspace>) {
    let entries = wins
        .values()
        .map(|w| {
            let title = w.title.clone().unwrap_or_default();
            let app_id = w.app_id.clone().unwrap_or_default();
            let ws = w.workspace_id.and_then(|id| spaces.get(&id)).map(|ws| {
                let name = ws.name.clone().unwrap_or_else(|| ws.idx.to_string());
                match &ws.output {
                    Some(o) => format!("workspace {name} on {o}"),
                    None => format!("workspace {name}"),
                }
            });
            let mut subtitle = app_id.clone();
            if let Some(ws) = ws {
                subtitle = if subtitle.is_empty() {
                    ws
                } else {
                    format!("{subtitle} · {ws}")
                };
            }
            if w.is_focused {
                subtitle.push_str(" · focused");
            }
            Entry {
                id: w.id,
                title32: Utf32String::from(title.as_str()),
                app32: Utf32String::from(app_id.as_str()),
                title,
                app_id,
                subtitle,
            }
        })
        .collect();
    *snap.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(entries);
}

impl crate::Provider for Windows {
    fn name(&self) -> &'static str {
        "niri"
    }

    fn query(&self, text: &str, pattern: &Pattern, m: &mut Matcher, out: &mut Vec<Item>) {
        if text.is_empty() {
            return;
        }
        let snap = self
            .snapshot
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        for w in snap.iter() {
            let Some(score) = crate::coherent_score(pattern, w.title32.slice(..), m)
                .max(crate::coherent_score(pattern, w.app32.slice(..), m))
            else {
                continue;
            };
            out.push(Item {
                id: format!("niri:{}", w.id),
                provider: "niri".into(),
                title: if w.title.is_empty() {
                    w.app_id.clone()
                } else {
                    w.title.clone()
                },
                subtitle: Some(w.subtitle.clone()),
                icon: (!w.app_id.is_empty()).then(|| w.app_id.clone()),
                score: score as f32,
                highlights: Vec::new(),
                actions: vec![Action {
                    id: "close".into(),
                    title: "Close Window".into(),
                }],
                ..Default::default()
            });
        }
    }

    fn activate(&self, key: &str, action: Option<&str>) -> Result<()> {
        let id: u64 = key.parse().context("bad window id")?;
        let req = match action {
            None => serde_json::json!({ "Action": { "FocusWindow": { "id": id } } }),
            Some("close") => serde_json::json!({ "Action": { "CloseWindow": { "id": id } } }),
            Some(a) => bail!("unknown action {a}"),
        };
        self.request(&req)
    }

    fn tracks_frecency(&self) -> bool {
        false
    }
}
