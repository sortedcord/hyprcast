//! Desktop applications, kept in memory and refreshed via inotify.

use std::sync::mpsc;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use hyprbeam_proto::{Action, Item};
use notify::{RecursiveMode, Watcher};
use nucleo_matcher::pattern::Pattern;
use nucleo_matcher::{Matcher, Utf32String};

use crate::desktop::{self, DesktopEntry};
use crate::launch;
use crate::Provider;

/// Matches on generic name / keywords / binary count for less than the name.
const SECONDARY_WEIGHT: u32 = 2; // divisor
const DEBOUNCE: Duration = Duration::from_millis(150);

struct App {
    entry: DesktopEntry,
    item_id: String,
    name: Utf32String,
    /// Generic name, keywords and binary name, space separated.
    secondary: Utf32String,
    actions: Vec<Action>,
}

impl App {
    fn new(entry: DesktopEntry) -> Self {
        let mut sec = String::new();
        let mut add = |s: &str| {
            if !s.is_empty() {
                if !sec.is_empty() {
                    sec.push(' ');
                }
                sec.push_str(s);
            }
        };
        if let Some(g) = &entry.generic_name {
            add(g);
        }
        for k in &entry.keywords {
            add(k);
        }
        let bin = desktop::exec_argv(&entry.exec, &entry);
        if let Some(b) = bin.first().and_then(|b| b.rsplit('/').next()) {
            add(b);
        }
        Self {
            item_id: format!("apps:{}", entry.id),
            name: Utf32String::from(entry.name.as_str()),
            secondary: Utf32String::from(sec),
            actions: entry
                .actions
                .iter()
                .map(|a| Action {
                    id: a.id.clone(),
                    title: a.name.clone(),
                })
                .collect(),
            entry,
        }
    }

    fn item(&self, score: u32) -> Item {
        Item {
            id: self.item_id.clone(),
            provider: "apps".into(),
            title: self.entry.name.clone(),
            subtitle: self
                .entry
                .comment
                .clone()
                .or_else(|| self.entry.generic_name.clone()),
            icon: self.entry.icon.clone(),
            score: score as f32,
            highlights: Vec::new(),
            actions: self.actions.clone(),
            ..Default::default()
        }
    }
}

type Index = Arc<RwLock<Arc<Vec<App>>>>;

pub struct Apps {
    index: Index,
    _watcher: Mutex<Option<notify::RecommendedWatcher>>,
}

fn rescan(index: &Index) {
    let t = Instant::now();
    let apps: Vec<App> = desktop::scan().into_iter().map(App::new).collect();
    let n = apps.len();
    *index.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(apps);
    eprintln!("hyprbeam: indexed {n} applications in {:?}", t.elapsed());
}

impl Apps {
    pub fn new() -> Self {
        let index: Index = Arc::default();
        rescan(&index);
        let watcher = Self::watch(index.clone())
            .map_err(|e| eprintln!("hyprbeam: app watcher disabled: {e}"))
            .ok();
        Self {
            index,
            _watcher: Mutex::new(watcher),
        }
    }

    fn watch(index: Index) -> Result<notify::RecommendedWatcher> {
        let (tx, rx) = mpsc::channel::<()>();
        let mut w = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            if res.is_ok_and(|e| !e.kind.is_access()) {
                let _ = tx.send(());
            }
        })?;
        for dir in desktop::application_dirs() {
            if dir.is_dir() {
                w.watch(&dir, RecursiveMode::Recursive)?;
            }
        }
        std::thread::Builder::new()
            .name("apps-watch".into())
            .spawn(move || {
                // Coalesce bursts (package installs touch many files) into one rescan.
                while rx.recv().is_ok() {
                    while rx.recv_timeout(DEBOUNCE).is_ok() {}
                    rescan(&index);
                }
            })?;
        Ok(w)
    }

    fn snapshot(&self) -> Arc<Vec<App>> {
        self.index.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl Default for Apps {
    fn default() -> Self {
        Self::new()
    }
}

impl Provider for Apps {
    fn name(&self) -> &'static str {
        "apps"
    }

    fn query(&self, text: &str, pattern: &Pattern, m: &mut Matcher, out: &mut Vec<Item>) {
        let apps = self.snapshot();
        if text.is_empty() {
            // Ranked purely by frecency in Engine::finalize.
            out.extend(apps.iter().map(|a| a.item(1)));
            return;
        }
        for app in apps.iter() {
            let primary = crate::coherent_score(pattern, app.name.slice(..), m);
            let secondary = crate::coherent_score(pattern, app.secondary.slice(..), m)
                .map(|s| s / SECONDARY_WEIGHT);
            if let Some(score) = primary.max(secondary) {
                out.push(app.item(score));
            }
        }
    }

    fn activate(&self, key: &str, action: Option<&str>) -> Result<()> {
        let apps = self.snapshot();
        let app = apps
            .iter()
            .find(|a| a.entry.id == key)
            .ok_or_else(|| anyhow!("unknown app {key}"))?;
        let e = &app.entry;
        let exec = match action {
            None => &e.exec,
            Some(id) => {
                &e.actions
                    .iter()
                    .find(|a| a.id == id)
                    .ok_or_else(|| anyhow!("unknown action {id}"))?
                    .exec
            }
        };
        let mut argv = desktop::exec_argv(exec, e);
        if e.terminal {
            let mut t = launch::terminal_prefix();
            t.append(&mut argv);
            argv = t;
        }
        launch::spawn_detached(&argv, e.working_dir.as_deref())
    }

    fn reload(&self) {
        rescan(&self.index);
    }
}
