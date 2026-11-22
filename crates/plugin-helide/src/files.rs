//! History (SQLite) and bookmarks (JSON) from the profile directory, reloaded on change.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use notify::{RecursiveMode, Watcher};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

use crate::favicon;
use crate::index::{self, host, Entry, Snapshot, Source};
use crate::profile::chrome_time_to_unix;

const MAX_HISTORY: u32 = 100_000;
/// The browser writes History on every visit; don't reparse more often than this.
const HISTORY_DEBOUNCE: Duration = Duration::from_secs(3);
const BOOKMARKS_DEBOUNCE: Duration = Duration::from_millis(300);

fn now_unix() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

pub fn load_history(profile: &Path) -> Result<Vec<Entry>> {
    let path = profile.join("History");
    // The browser holds an exclusive lock; `immutable` reads the file without taking locks.
    let uri = format!("file:{}?immutable=1", path.display());
    let db = Connection::open_with_flags(
        &uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("opening {}", path.display()))?;
    let mut stmt = db.prepare(
        "SELECT url, title, visit_count, typed_count, last_visit_time FROM urls
         WHERE hidden = 0 ORDER BY last_visit_time DESC LIMIT ?1",
    )?;
    let now = now_unix();
    let rows = stmt.query_map([MAX_HISTORY], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?, r.get::<_, i64>(4)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (url, title, visits, typed, last) = row?;
        if skip_url(&url) {
            continue;
        }
        let age_days = (now - chrome_time_to_unix(last)).max(0) as f32 / 86_400.0;
        let popularity = ((1 + visits + 3 * typed) as f32).ln();
        let recency = 0.5f32.powf(age_days / 14.0);
        let boost = 1.0 + 0.15 * popularity + 0.3 * recency;
        let visits_txt = if visits == 1 { "1 visit".to_owned() } else { format!("{visits} visits") };
        let subtitle = format!("History · {} · {visits_txt}", host(&url));
        out.push(Entry::new(Source::History, format!("u:{url}"), url, title.unwrap_or_default(), subtitle, boost));
    }
    Ok(out)
}

pub fn load_bookmarks(profile: &Path) -> Result<Vec<Entry>> {
    let path = profile.join("Bookmarks");
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let v: Value = serde_json::from_slice(&bytes).context("parsing Bookmarks")?;
    let mut out = Vec::new();
    if let Some(roots) = v.get("roots").and_then(Value::as_object) {
        for root in roots.values() {
            walk_bookmarks(root, &mut Vec::new(), &mut out);
        }
    }
    Ok(out)
}

fn walk_bookmarks<'a>(node: &'a Value, path: &mut Vec<&'a str>, out: &mut Vec<Entry>) {
    let name = node.get("name").and_then(Value::as_str).unwrap_or("");
    match node.get("type").and_then(Value::as_str) {
        Some("url") => {
            let Some(url) = node.get("url").and_then(Value::as_str) else { return };
            if skip_url(url) {
                return;
            }
            let mut subtitle = String::from("Bookmark");
            // Skip the root ("Bookmarks bar") for brevity.
            for folder in path.iter().skip(1) {
                subtitle.push_str(" · ");
                subtitle.push_str(folder);
            }
            subtitle.push_str(" · ");
            subtitle.push_str(host(url));
            out.push(Entry::new(Source::Bookmark, format!("u:{url}"), url.to_owned(), name.to_owned(), subtitle, 1.0));
        }
        Some("folder") => {
            path.push(name);
            for child in node.get("children").and_then(Value::as_array).into_iter().flatten() {
                walk_bookmarks(child, path, out);
            }
            path.pop();
        }
        _ => {}
    }
}

pub fn skip_url(url: &str) -> bool {
    url.starts_with("chrome-extension://")
        || url.starts_with("devtools://")
        || url.starts_with("about:")
        || url.starts_with("data:")
        || url.starts_with("chrome://newtab")
        || url.starts_with("chrome://new-tab-page")
}

fn reload(which: Source, profile: &Path, snap: &Snapshot) {
    let t = Instant::now();
    let res = match which {
        Source::History => load_history(profile),
        _ => load_bookmarks(profile),
    }
    .map(|mut entries| {
        favicon::apply(profile, &mut entries);
        entries
    });
    match res {
        Ok(entries) => {
            eprintln!("helide: loaded {} {:?} entries in {:?}", entries.len(), which, t.elapsed());
            index::publish(snap, entries);
        }
        // A read racing a browser write can fail; keep the old index, the next change retries.
        Err(e) => eprintln!("helide: loading {which:?}: {e:#}"),
    }
}

/// Load both now, then keep them fresh in a background thread.
pub fn start(profile: PathBuf, history: Snapshot, bookmarks: Snapshot) {
    reload(Source::History, &profile, &history);
    reload(Source::Bookmark, &profile, &bookmarks);

    let (tx, rx) = mpsc::channel::<Source>();
    let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        let Ok(ev) = res else { return };
        if ev.kind.is_access() {
            return;
        }
        for p in &ev.paths {
            match p.file_name().and_then(|n| n.to_str()) {
                Some("History" | "History-journal") => drop(tx.send(Source::History)),
                Some("Bookmarks") => drop(tx.send(Source::Bookmark)),
                _ => {}
            }
        }
    });
    let mut watcher = match watcher {
        Ok(w) => w,
        Err(e) => return eprintln!("helide: file watcher disabled: {e}"),
    };
    if let Err(e) = watcher.watch(&profile, RecursiveMode::NonRecursive) {
        return eprintln!("helide: watching {}: {e}", profile.display());
    }

    std::thread::spawn(move || {
        let _watcher = watcher;
        let mut due: [Option<Instant>; 2] = [None, None]; // history, bookmarks
        loop {
            let next = due.iter().flatten().min().copied();
            let ev = match next {
                Some(t) => rx.recv_timeout(t.saturating_duration_since(Instant::now())),
                None => rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
            };
            match ev {
                Ok(Source::History) => {
                    due[0].get_or_insert_with(|| Instant::now() + HISTORY_DEBOUNCE);
                }
                Ok(_) => due[1] = Some(Instant::now() + BOOKMARKS_DEBOUNCE),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
            let now = Instant::now();
            if due[0].is_some_and(|t| t <= now) {
                due[0] = None;
                reload(Source::History, &profile, &history);
            }
            if due[1].is_some_and(|t| t <= now) {
                due[1] = None;
                reload(Source::Bookmark, &profile, &bookmarks);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bookmarks() {
        let dir = std::env::temp_dir().join(format!("helide-bm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("Bookmarks"),
            r#"{"roots":{"bookmark_bar":{"type":"folder","name":"Bookmarks bar","children":[
                {"type":"url","name":"Docs","url":"https://docs.rs/"},
                {"type":"folder","name":"Dev","children":[{"type":"url","name":"Crates","url":"https://crates.io/"}]}
            ]},"other":{"type":"folder","name":"Other","children":[]}}}"#,
        )
        .unwrap();
        let b = load_bookmarks(&dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(b.len(), 2);
        assert_eq!(b[1].title, "Crates");
        assert_eq!(b[1].subtitle, "Bookmark · Dev · crates.io");
        assert_eq!(b[1].key, "u:https://crates.io/");
    }
}
