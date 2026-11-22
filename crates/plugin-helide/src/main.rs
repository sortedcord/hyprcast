//! hyprbeam-helide: a hyprbeam plugin for Helide (and Helium/Chromium) open tabs,
//! bookmarks and history, all in one ranked, deduplicated list.
//!
//! Speaks the hyprbeam plugin protocol (NDJSON on stdio). This plugin only finds
//! things: each item's `data` (`kind` = `browser-tab` or `browser-url`) tells the
//! frontend what to open, and the frontend opens or switches to it itself.

mod favicon;
mod files;
mod index;
mod profile;
mod tabs;

use std::io::{BufRead, Write};
use std::sync::Mutex;

use serde::Deserialize;
use serde_json::{json, Value};

use crate::index::{Searcher, Snapshot};

const LIMIT: usize = 12;

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Request {
    Query { id: u64, text: String },
    Activate { id: u64 },
}

struct State {
    tabs: Snapshot,
    bookmarks: Snapshot,
    history: Snapshot,
}

fn main() {
    let profile = profile::profile_dir();
    eprintln!("helide: profile {}", profile.display());
    let state = State {
        tabs: Snapshot::default(),
        bookmarks: Snapshot::default(),
        history: Snapshot::default(),
    };
    tabs::start(profile::tabs_file(), profile.clone(), state.tabs.clone());
    files::start(profile, state.history.clone(), state.bookmarks.clone());

    let out = Mutex::new(std::io::stdout());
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
            Request::Activate { id, .. } => reply(
                &out,
                json!({"type": "error", "id": id, "message": "browser items are opened by the frontend (see the item's data)"}),
            ),
        }
    }
}

fn reply(out: &Mutex<std::io::Stdout>, msg: Value) {
    let mut line = msg.to_string();
    line.push('\n');
    let mut out = out.lock().unwrap_or_else(|e| e.into_inner());
    let _ = out.write_all(line.as_bytes()).and_then(|_| out.flush());
}
