//! hyprbeam-helide: a hyprbeam plugin for Helide (and Helium/Chromium) open tabs,
//! bookmarks and history, all in one ranked, deduplicated list.
//!
//! Speaks the hyprbeam plugin protocol (NDJSON on stdio). Item keys are `u:<url>`;
//! activating any item opens its URL in the browser as a normal tab.

mod cdp;
mod desktop;
mod files;
mod index;
mod profile;

use std::io::{BufRead, Write};
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, Result};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::index::{Searcher, Snapshot};

const LIMIT: usize = 12;

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Request {
    Query { id: u64, text: String },
    Activate { id: u64, key: String, #[serde(default)] action: Option<String> },
}

struct State {
    tabs: Snapshot,
    bookmarks: Snapshot,
    history: Snapshot,
}

fn main() {
    let profile = profile::profile_dir();
    eprintln!("helide: profile {}", profile.display());
    let state = Arc::new(State {
        tabs: Snapshot::default(),
        bookmarks: Snapshot::default(),
        history: Snapshot::default(),
    });
    cdp::start(state.tabs.clone());
    files::start(profile, state.history.clone(), state.bookmarks.clone());

    let out = Arc::new(Mutex::new(std::io::stdout()));
    let mut searcher = Searcher::default();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let req = match serde_json::from_str::<Request>(&line) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("helide: bad request: {e}");
                continue;
            }
        };
        match req {
            Request::Query { id, text } => {
                let sources = [index::load(&state.tabs), index::load(&state.bookmarks), index::load(&state.history)];
                let items = searcher.search(&text, &sources, LIMIT);
                reply(&out, json!({"type": "results", "id": id, "items": items}));
            }
            Request::Activate { id, key, action } => {
                // Activation waits on the browser and niri; don't block queries meanwhile.
                let out = out.clone();
                std::thread::spawn(move || {
                    let msg = match activate(&key, action.as_deref()) {
                        Ok(()) => json!({"type": "ok", "id": id}),
                        Err(e) => json!({"type": "error", "id": id, "message": format!("{e:#}")}),
                    };
                    reply(&out, msg);
                });
            }
        }
    }
}

fn reply(out: &Mutex<std::io::Stdout>, msg: Value) {
    let mut line = msg.to_string();
    line.push('\n');
    let mut out = out.lock().unwrap_or_else(|e| e.into_inner());
    let _ = out.write_all(line.as_bytes()).and_then(|_| out.flush());
}

fn activate(key: &str, action: Option<&str>) -> Result<()> {
    let url = key.strip_prefix("u:").ok_or_else(|| anyhow!("bad key {key}"))?;
    match action {
        None => {
            // The running browser opens it in a normal foreground tab in its last active window.
            desktop::spawn(&[&desktop::browser_command(), url])?;
            desktop::focus_browser();
            Ok(())
        }
        Some("here") => {
            desktop::navigate_current(url)?;
            desktop::focus_browser();
            Ok(())
        }
        Some("copy") => desktop::copy(url),
        Some(a) => Err(anyhow!("unknown action {a}")),
    }
}
