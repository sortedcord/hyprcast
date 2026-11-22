//! Walking the roots into entries, and keeping them fresh with inotify.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant, SystemTime};

use globset::GlobSet;
use notify::{RecursiveMode, Watcher};

use crate::index::{self, Entry, Snapshot};

/// Rescan this long after the last burst of changes (downloads write continuously).
const DEBOUNCE: Duration = Duration::from_millis(1500);

pub struct Scanner {
    pub roots: Vec<PathBuf>,
    pub exclude: GlobSet,
    pub include_hidden: bool,
    pub include_dirs: bool,
    pub max_depth: usize,
    pub max_entries: usize,
    pub home: PathBuf,
}

impl Scanner {
    fn skip(&self, name: &OsStr) -> bool {
        (!self.include_hidden && name.as_encoded_bytes().first() == Some(&b'.')) || self.exclude.is_match(name)
    }

    pub fn scan(&self) -> Vec<Entry> {
        let mut out = Vec::new();
        for root in &self.roots {
            let base = root.parent().unwrap_or(root);
            let mut stack = vec![(root.clone(), 1usize)];
            while let Some((dir, depth)) = stack.pop() {
                let Ok(rd) = std::fs::read_dir(&dir) else { continue };
                for de in rd.flatten() {
                    if out.len() >= self.max_entries {
                        eprintln!("files: reached max_entries ({}), index is partial", self.max_entries);
                        return out;
                    }
                    let name = de.file_name();
                    // `DirEntry::file_type` doesn't follow symlinks; they are skipped, so a link
                    // inside a root can't lead the index out of it.
                    let Ok(ft) = de.file_type() else { continue };
                    if self.skip(&name) || !(ft.is_file() || ft.is_dir()) {
                        continue;
                    }
                    let path = de.path();
                    if ft.is_dir() {
                        if depth < self.max_depth {
                            stack.push((path.clone(), depth + 1));
                        }
                        if !self.include_dirs {
                            continue;
                        }
                    }
                    let mtime = de
                        .metadata()
                        .ok()
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                        .map_or(0, |d| d.as_secs() as i64);
                    out.push(Entry::new(path, base, &self.home, ft.is_dir(), mtime));
                }
            }
        }
        out
    }

    /// Whether a change at `path` can affect the index.
    fn relevant(&self, path: &Path) -> bool {
        let Some(root) = self.roots.iter().find(|r| path.starts_with(r)) else { return false };
        path.strip_prefix(root).is_ok_and(|rel| !rel.components().any(|c| self.skip(c.as_os_str())))
    }
}

fn rescan(s: &Scanner, snap: &Snapshot) {
    let t = Instant::now();
    let entries = s.scan();
    eprintln!("files: indexed {} entries in {:?}", entries.len(), t.elapsed());
    index::publish(snap, entries);
}

/// Index now, then rescan in a background thread whenever something under a root changes.
pub fn start(scanner: Scanner, snap: Snapshot) {
    rescan(&scanner, &snap);
    if scanner.roots.is_empty() {
        return;
    }

    let (tx, rx) = mpsc::channel::<()>();
    let scanner = Arc::new(scanner);
    let filter = scanner.clone();
    let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        let Ok(ev) = res else { return };
        if !ev.kind.is_access() && ev.paths.iter().any(|p| filter.relevant(p)) {
            let _ = tx.send(());
        }
    });
    let mut watcher = match watcher {
        Ok(w) => w,
        Err(e) => return eprintln!("files: file watcher disabled: {e}"),
    };
    for root in &scanner.roots {
        if let Err(e) = watcher.watch(root, RecursiveMode::Recursive) {
            eprintln!("files: watching {}: {e}", root.display());
        }
    }

    std::thread::spawn(move || {
        let _watcher = watcher;
        let mut due: Option<Instant> = None;
        loop {
            let ev = match due {
                Some(t) => rx.recv_timeout(t.saturating_duration_since(Instant::now())),
                None => rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
            };
            match ev {
                Ok(()) => {
                    due.get_or_insert_with(|| Instant::now() + DEBOUNCE);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
            if due.is_some_and(|t| t <= Instant::now()) {
                due = None;
                rescan(&scanner, &snap);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::exclude_set;

    #[test]
    fn scans_with_filters() {
        let dir = std::env::temp_dir().join(format!("files-scan-{}", std::process::id())).join("Documents");
        for d in ["a/b/c", "node_modules/x", ".hidden"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        for f in ["a/one.txt", "a/b/two.txt", "a/b/c/deep.txt", "node_modules/x/n.js", ".hidden/h.txt", "a/part.tmp"] {
            std::fs::write(dir.join(f), "").unwrap();
        }
        let s = Scanner {
            roots: vec![dir.clone()],
            exclude: exclude_set(&["node_modules".into(), "*.tmp".into()]).unwrap(),
            include_hidden: false,
            include_dirs: false,
            max_depth: 3,
            max_entries: 100,
            home: dir.parent().unwrap().to_owned(),
        };
        let mut names: Vec<_> = s.scan().into_iter().map(|e| e.name).collect();
        names.sort();
        assert_eq!(names, ["one.txt", "two.txt"]); // deep.txt is at depth 4
        assert!(s.relevant(&dir.join("a/new.txt")));
        assert!(!s.relevant(&dir.join("node_modules/x/new.js")));
        assert!(!s.relevant(&dir.join(".hidden/new")));
        assert!(!s.relevant(Path::new("/etc/passwd")));
        std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }
}
