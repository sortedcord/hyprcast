//! Exponentially decaying launch counts, persisted as MessagePack.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::RwLock;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// A launch loses half its weight after this many seconds.
const HALF_LIFE: f64 = 3.0 * 86_400.0;
/// Entries that decayed below this are dropped on save.
const PRUNE_BELOW: f64 = 0.01;

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct Entry {
    score: f64,
    last: u64,
}

impl Entry {
    fn at(&self, now: u64) -> f64 {
        let age = now.saturating_sub(self.last) as f64;
        self.score * 0.5f64.powf(age / HALF_LIFE)
    }
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub struct Snapshot<'a>(&'a HashMap<String, Entry>);

impl Snapshot<'_> {
    pub fn score_at(&self, id: &str, now: u64) -> f64 {
        self.0.get(id).map_or(0.0, |e| e.at(now))
    }
}

pub struct Frecency {
    path: Option<PathBuf>,
    map: RwLock<HashMap<String, Entry>>,
}

impl Frecency {
    pub fn in_memory() -> Self {
        Self {
            path: None,
            map: RwLock::default(),
        }
    }

    pub fn default_path() -> Option<PathBuf> {
        let base = std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
        Some(base.join("hyprbeam/frecency.mpk"))
    }

    pub fn load_default() -> Self {
        match Self::default_path() {
            Some(p) => Self::load(p),
            None => Self::in_memory(),
        }
    }

    pub fn load(path: PathBuf) -> Self {
        let map = std::fs::read(&path)
            .ok()
            .and_then(|b| rmp_serde::from_slice(&b).ok())
            .unwrap_or_default();
        Self {
            path: Some(path),
            map: RwLock::new(map),
        }
    }

    pub fn with_snapshot<R>(&self, f: impl FnOnce(&Snapshot) -> R) -> R {
        let map = self.map.read().unwrap_or_else(|e| e.into_inner());
        f(&Snapshot(&map))
    }

    pub fn score(&self, id: &str) -> f64 {
        self.with_snapshot(|s| s.score_at(id, now()))
    }

    pub fn record(&self, id: &str) {
        let now = now();
        let bytes = {
            let mut map = self.map.write().unwrap_or_else(|e| e.into_inner());
            let prev = map.get(id).map_or(0.0, |e| e.at(now));
            map.insert(
                id.to_owned(),
                Entry {
                    score: prev + 1.0,
                    last: now,
                },
            );
            map.retain(|_, e| e.at(now) >= PRUNE_BELOW);
            if self.path.is_none() {
                return;
            }
            rmp_serde::to_vec(&*map)
        };
        if let (Some(path), Ok(bytes)) = (&self.path, bytes) {
            if let Err(e) = write_atomic(path, &bytes) {
                eprintln!("hyprbeam: saving frecency to {}: {e}", path.display());
            }
        }
    }
}

fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decays_and_accumulates() {
        let f = Frecency::in_memory();
        assert_eq!(f.score("a"), 0.0);
        f.record("a");
        f.record("a");
        assert!((f.score("a") - 2.0).abs() < 1e-3);
        let e = Entry {
            score: 4.0,
            last: 0,
        };
        assert!((e.at(HALF_LIFE as u64) - 2.0).abs() < 1e-9);
    }
}
