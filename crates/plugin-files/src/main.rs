//! hyprbeam-files: a hyprbeam plugin that indexes and searches files in a few user
//! directories (`~/Downloads`, `~/Documents`, `~/Pictures`, `~/Videos`).
//!
//! Speaks the hyprbeam plugin protocol (NDJSON on stdio). This plugin only finds things:
//! each item's `data` (`kind` = `file`) tells the frontend what to open or reveal.
//! Configuration is `~/.config/hyprbeam/files.toml`; see `dist/plugins/files/files.toml`.

mod config;
mod index;
mod scan;

use std::io::{BufRead, Write};

use serde::Deserialize;
use serde_json::{json, Value};

use crate::index::{Searcher, Snapshot};

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Request {
    Query { id: u64, text: String },
    Activate { id: u64 },
}

fn main() {
    let path = config::config_path();
    let cfg = config::load(&path);
    let home = config::home();
    let roots = config::resolve_roots(&cfg, &home);
    eprintln!("files: config {}, roots {roots:?}", path.display());

    let exclude = config::exclude_set(&cfg.exclude).unwrap_or_else(|e| {
        eprintln!("files: {e:#}; excluding nothing");
        globset::GlobSet::empty()
    });
    let snap = Snapshot::default();
    scan::start(
        scan::Scanner {
            roots,
            exclude,
            include_hidden: cfg.include_hidden,
            include_dirs: cfg.include_dirs,
            max_depth: cfg.max_depth,
            max_entries: cfg.max_entries,
            home,
        },
        snap.clone(),
    );

    let mut out = std::io::stdout();
    let mut searcher = Searcher::new(cfg.min_quality);
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let req = match serde_json::from_str::<Request>(&line) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("files: bad request: {e}");
                continue;
            }
        };
        match req {
            Request::Query { id, text } => {
                let items = searcher.search(&text, &index::load(&snap), cfg.limit);
                reply(&mut out, json!({"type": "results", "id": id, "items": items}));
            }
            Request::Activate { id, .. } => reply(
                &mut out,
                json!({"type": "error", "id": id, "message": "files are opened by the frontend (see the item's data)"}),
            ),
        }
    }
}

fn reply(out: &mut std::io::Stdout, msg: Value) {
    let mut line = msg.to_string();
    line.push('\n');
    let _ = out.write_all(line.as_bytes()).and_then(|_| out.flush());
}
