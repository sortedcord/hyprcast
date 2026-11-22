//! Open tabs from the Island Tabs extension (`island-tabs.json`, also used by the
//! Quickshell window switcher). Read-only: the frontend switches tabs itself.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Context, Result};
use notify::{RecursiveMode, Watcher};
use serde::Deserialize;
use serde_json::json;

use crate::files::skip_url;
use crate::favicon;
use crate::index::{self, host, Entry, Snapshot, Source};

const DEBOUNCE: Duration = Duration::from_millis(50);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Tab {
    id: i64,
    window_id: i64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: String,
    /// The window's visible tab: already listed as a niri window, so skipped.
    #[serde(default)]
    active: bool,
    /// Milliseconds since the epoch.
    #[serde(default)]
    last_accessed: f64,
    /// Cached favicon path.
    #[serde(default)]
    icon: Option<String>,
}

pub fn load(path: &Path) -> Result<Vec<Entry>> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let tabs: Vec<Tab> = serde_json::from_slice(&bytes).context("parsing tab list")?;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_millis() as f64);
    Ok(tabs
        .into_iter()
        .filter(|t| !t.active && !skip_url(&t.url))
        .map(|t| {
            let age_h = ((now_ms - t.last_accessed) / 3_600_000.0).max(0.0) as f32;
            let boost = 1.0 + 0.2 * 0.5f32.powf(age_h / 24.0);
            let mut e = Entry::new(
                Source::Tab,
                format!("t:{}", t.id),
                t.url.clone(),
                t.title.clone(),
                format!("Tab · {}", host(&t.url)),
                boost,
            );
            e.data = json!({
                "kind": "browser-tab",
                "url": t.url,
                "title": t.title,
                "tab_id": t.id.to_string(),
                "window_id": t.window_id.to_string(),
            });
            e.icon = t.icon.filter(|p| Path::new(p).is_file());
            e
        })
        .collect())
}

fn reload(path: &Path, profile: &Path, snap: &Snapshot) {
    match load(path) {
        Ok(mut entries) => {
            favicon::apply(profile, &mut entries);
            index::publish(snap, entries);
        }
        Err(e) => eprintln!("helide: tabs: {e:#}"),
    }
}

pub fn start(path: PathBuf, profile: PathBuf, snap: Snapshot) {
    reload(&path, &profile, &snap);
    let Some(dir) = path.parent().map(Path::to_owned) else { return };
    let name = path.file_name().map(|n| n.to_owned());
    let (tx, rx) = mpsc::channel::<()>();
    let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        // The host writes a temp file and renames it over the list.
        if res.is_ok_and(|ev| !ev.kind.is_access() && ev.paths.iter().any(|p| p.file_name() == name.as_deref())) {
            let _ = tx.send(());
        }
    });
    let mut watcher = match watcher {
        Ok(w) => w,
        Err(e) => return eprintln!("helide: tab watcher disabled: {e}"),
    };
    if let Err(e) = watcher.watch(&dir, RecursiveMode::NonRecursive) {
        return eprintln!("helide: watching {}: {e}", dir.display());
    }
    std::thread::spawn(move || {
        let _watcher = watcher;
        while rx.recv().is_ok() {
            while rx.recv_timeout(DEBOUNCE).is_ok() {}
            reload(&path, &profile, &snap);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_island_tabs() {
        let path = std::env::temp_dir().join(format!("island-tabs-{}.json", std::process::id()));
        std::fs::write(
            &path,
            r#"[{"id":5,"windowId":2,"title":"VoltSwitch","url":"http://volt.localhost/","active":false,"lastAccessed":1},
                {"id":6,"windowId":2,"title":"Current","url":"https://x.org/","active":true}]"#,
        )
        .unwrap();
        let tabs = load(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].key, "t:5");
        assert_eq!(tabs[0].data["kind"], "browser-tab");
        assert_eq!(tabs[0].data["tab_id"], "5");
        assert_eq!(tabs[0].data["window_id"], "2");
    }
}
