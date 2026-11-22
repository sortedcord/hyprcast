//! `files.toml`, and the allow-list that confines indexing to a few user directories.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use globset::{Glob, GlobSet, GlobSetBuilder};
use serde::Deserialize;

/// Directories (relative to `$HOME`) that may be indexed. Configured roots outside of these
/// are rejected.
pub const ALLOWED: [&str; 4] = ["Downloads", "Documents", "Pictures", "Videos"];

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub roots: Vec<String>,
    pub exclude: Vec<String>,
    pub include_hidden: bool,
    pub include_dirs: bool,
    pub max_depth: usize,
    pub max_entries: usize,
    pub limit: usize,
    pub min_quality: f32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            roots: ALLOWED.iter().map(|d| format!("~/{d}")).collect(),
            exclude: ["node_modules", "target", "__pycache__", "*.part", "*.crdownload", "*.tmp", "*~"]
                .map(String::from)
                .into(),
            include_hidden: false,
            include_dirs: true,
            max_depth: 12,
            max_entries: 100_000,
            limit: 8,
            min_quality: 0.5,
        }
    }
}

pub fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

/// `$HYPRBEAM_FILES_CONFIG`, else `$XDG_CONFIG_HOME/hyprbeam/files.toml`.
pub fn config_path() -> PathBuf {
    if let Some(p) = std::env::var_os("HYPRBEAM_FILES_CONFIG") {
        return p.into();
    }
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".config"))
        .join("hyprbeam/files.toml")
}

/// Defaults if the file is missing or invalid (the error is logged).
pub fn load(path: &Path) -> Config {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Config::default(),
        Err(e) => {
            eprintln!("files: reading {}: {e}; using defaults", path.display());
            return Config::default();
        }
    };
    match toml::from_str::<Config>(&text) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("files: {}: {e}; using defaults", path.display());
            Config::default()
        }
    }
}

fn expand(p: &str, home: &Path) -> PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None if p == "~" => home.to_owned(),
        None => PathBuf::from(p),
    }
}

/// Canonical, existing roots that lie inside an allowed directory, without nested duplicates.
/// Canonicalising resolves `..` and symlinks, so a root can't escape through either.
pub fn resolve_roots(cfg: &Config, home: &Path) -> Vec<PathBuf> {
    let allowed: Vec<PathBuf> = ALLOWED.iter().filter_map(|d| home.join(d).canonicalize().ok()).collect();
    let mut roots: Vec<PathBuf> = Vec::new();
    for raw in &cfg.roots {
        let path = expand(raw, home);
        let root = match path.canonicalize() {
            Ok(r) => r,
            Err(e) => {
                eprintln!("files: root {raw}: {e}; skipped");
                continue;
            }
        };
        if !root.is_dir() || !allowed.iter().any(|a| root.starts_with(a)) {
            eprintln!("files: root {raw} is not inside {}; skipped", ALLOWED.map(|d| format!("~/{d}")).join(", "));
            continue;
        }
        roots.push(root);
    }
    roots.sort();
    roots.dedup();
    let all = roots.clone();
    roots.retain(|r| !all.iter().any(|o| o != r && r.starts_with(o)));
    roots
}

pub fn exclude_set(patterns: &[String]) -> Result<GlobSet> {
    let mut b = GlobSetBuilder::new();
    for p in patterns {
        b.add(Glob::new(p).with_context(|| format!("bad exclude pattern {p:?}"))?);
    }
    Ok(b.build()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roots_are_confined() {
        let home = std::env::temp_dir().join(format!("files-cfg-{}", std::process::id()));
        for d in ["Documents/sub", "Music", "Pictures"] {
            std::fs::create_dir_all(home.join(d)).unwrap();
        }
        std::os::unix::fs::symlink(home.join("Music"), home.join("Pictures/escape")).unwrap();
        let cfg = Config {
            roots: ["~/Documents", "~/Documents/sub", "~/Music", "/etc", "~/Documents/../Music", "~/Pictures/escape", "~/Nope", "~/Pictures"]
                .map(String::from)
                .into(),
            ..Config::default()
        };
        let roots = resolve_roots(&cfg, &home.canonicalize().unwrap());
        std::fs::remove_dir_all(&home).unwrap();
        let names: Vec<_> = roots.iter().map(|r| r.file_name().unwrap().to_str().unwrap()).collect();
        assert_eq!(names, ["Documents", "Pictures"]);
    }

    #[test]
    fn rejects_unknown_keys() {
        assert!(toml::from_str::<Config>("rots = []").is_err());
        assert_eq!(toml::from_str::<Config>("limit = 3").unwrap().limit, 3);
    }
}
