//! File entries and ranking.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str, Utf32String};
use serde_json::{json, Value};

pub struct Entry {
    pub path: PathBuf,
    pub name: String,
    /// Parent directory, with `$HOME` shown as `~`.
    pub dir: String,
    pub is_dir: bool,
    pub mtime: i64,
    name32: Utf32String,
    /// Path from the root's parent (`Documents/sub/file.txt`), so a directory name can match too.
    path32: Utf32String,
}

impl Entry {
    pub fn new(path: PathBuf, base: &Path, home: &Path, is_dir: bool, mtime: i64) -> Self {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let rel = path.strip_prefix(base).unwrap_or(&path).to_string_lossy().into_owned();
        let dir = path.parent().map_or(String::new(), |p| match p.strip_prefix(home) {
            Ok(r) => format!("~/{}", r.display()),
            Err(_) => p.display().to_string(),
        });
        Self {
            name32: Utf32String::from(name.as_str()),
            path32: Utf32String::from(rel),
            path,
            name,
            dir,
            is_dir,
            mtime,
        }
    }
}

pub type Snapshot = Arc<RwLock<Arc<Vec<Entry>>>>;

pub fn publish(snap: &Snapshot, entries: Vec<Entry>) {
    *snap.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(entries);
}

pub fn load(snap: &Snapshot) -> Arc<Vec<Entry>> {
    snap.read().unwrap_or_else(|e| e.into_inner()).clone()
}

pub struct Searcher {
    matcher: Matcher,
    indices: Vec<u32>,
    min_quality: f32,
}

impl Searcher {
    pub fn new(min_quality: f32) -> Self {
        let mut c = Config::DEFAULT;
        c.set_match_paths();
        c.prefer_prefix = true;
        Self { matcher: Matcher::new(c), indices: Vec::new(), min_quality }
    }

    pub fn search(&mut self, text: &str, entries: &[Entry], limit: usize) -> Vec<Value> {
        let text = text.trim();
        if text.is_empty() || limit == 0 {
            return Vec::new();
        }
        let pattern = Pattern::parse(text, CaseMatching::Smart, Normalization::Smart);
        let mut buf = Vec::new();
        let ideal = pattern.score(Utf32Str::new(text, &mut buf), &mut self.matcher).unwrap_or(0);
        let min = (ideal as f32 * self.min_quality) as u32;
        let max_runs = pattern.atoms.len() + text.chars().filter(|c| !c.is_whitespace()).count() / 4;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);

        let mut hits: Vec<(f32, &Entry)> = Vec::new();
        for e in entries {
            // A name match counts fully; a match only via the directory path counts less.
            let best = [(e.name32.slice(..), 1.0f32), (e.path32.slice(..), 0.6)]
                .into_iter()
                .filter_map(|(hay, w)| {
                    let s = pattern.score(hay, &mut self.matcher).filter(|&s| s >= min)?;
                    self.coherent(&pattern, hay, max_runs).then_some(s as f32 * w)
                })
                .fold(None, |a: Option<f32>, s| Some(a.map_or(s, |a| a.max(s))));
            if let Some(s) = best {
                let age_days = (now - e.mtime).max(0) as f32 / 86_400.0;
                let recency = 0.5f32.powf(age_days / 30.0);
                hits.push((s * (1.0 + 0.25 * recency), e));
            }
        }
        hits.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
        hits.truncate(limit);
        hits.into_iter().map(|(score, e)| item(score, e)).collect()
    }

    /// Whether a match reads like the user meant it: few contiguous runs, or every run
    /// starting a word (`cn` in `CN Case study`). Rejects letters strung across a long name.
    fn coherent(&mut self, pattern: &Pattern, hay: Utf32Str<'_>, max_runs: usize) -> bool {
        self.indices.clear();
        if pattern.indices(hay, &mut self.matcher, &mut self.indices).is_none() {
            return false;
        }
        self.indices.sort_unstable();
        self.indices.dedup();
        let mut runs = 0;
        let mut all_word_starts = true;
        let mut prev: Option<u32> = None;
        for &i in &self.indices {
            if prev != Some(i.wrapping_sub(1)) {
                runs += 1;
                all_word_starts &= word_start(hay, i);
            }
            prev = Some(i);
        }
        runs <= max_runs || all_word_starts
    }
}

fn word_start(hay: Utf32Str<'_>, i: u32) -> bool {
    if i == 0 {
        return true;
    }
    let (p, c) = (hay.get(i - 1), hay.get(i));
    !p.is_alphanumeric() || (p.is_lowercase() && c.is_uppercase()) || (p.is_alphabetic() != c.is_alphabetic())
}

fn icon(e: &Entry) -> &'static str {
    if e.is_dir {
        return "folder";
    }
    let ext = e.name.rsplit_once('.').map_or(String::new(), |(_, x)| x.to_lowercase());
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "avif" | "heic" | "tiff" => "image-x-generic",
        "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" | "flv" => "video-x-generic",
        "mp3" | "flac" | "ogg" | "opus" | "wav" | "m4a" => "audio-x-generic",
        "pdf" => "application-pdf",
        "doc" | "docx" | "odt" | "rtf" => "x-office-document",
        "xls" | "xlsx" | "ods" | "csv" => "x-office-spreadsheet",
        "ppt" | "pptx" | "odp" => "x-office-presentation",
        "zip" | "tar" | "gz" | "xz" | "bz2" | "zst" | "7z" | "rar" | "iso" => "package-x-generic",
        _ => "text-x-generic",
    }
}

fn item(score: f32, e: &Entry) -> Value {
    let path = e.path.to_string_lossy();
    json!({
        "key": path,
        "title": e.name,
        "subtitle": e.dir,
        "icon": icon(e),
        "score": score,
        "actions": [
            {"id": "reveal", "title": "Show in Folder"},
            {"id": "copy", "title": "Copy Path"},
        ],
        "data": {
            "kind": "file",
            "path": path,
            "name": e.name,
            "dir": e.dir,
            "is_dir": e.is_dir.to_string(),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(paths: &[&str]) -> Vec<Entry> {
        paths
            .iter()
            .map(|p| Entry::new(PathBuf::from(format!("/home/u/{p}")), Path::new("/home/u"), Path::new("/home/u"), p.ends_with('/'), 0))
            .collect()
    }

    fn titles(q: &str, paths: &[&str]) -> Vec<String> {
        Searcher::new(0.5).search(q, &entries(paths), 10).iter().map(|v| v["title"].as_str().unwrap().to_owned()).collect()
    }

    #[test]
    fn matches_names_and_dirs() {
        let t = ["Documents/CN VIVA NEW/notes.txt", "Documents/report.pdf", "Pictures/holiday.png"];
        assert_eq!(titles("report", &t), ["report.pdf"]);
        assert_eq!(titles("viva", &t), ["notes.txt"]); // via the directory name
        assert_eq!(titles("holiday", &t), ["holiday.png"]);
    }

    #[test]
    fn rejects_scattered() {
        let t = ["Documents/Quarterly sheets enhanced by pipeline results for budget estimates and plans.txt", "Documents/hyprbeam.md"];
        assert_eq!(titles("hyprbeam", &t), ["hyprbeam.md"]);
    }

    #[test]
    fn item_shape() {
        let r = Searcher::new(0.5).search("report", &entries(&["Documents/report.pdf"]), 5);
        assert_eq!(r[0]["data"]["kind"], "file");
        assert_eq!(r[0]["data"]["path"], "/home/u/Documents/report.pdf");
        assert_eq!(r[0]["subtitle"], "~/Documents");
        assert_eq!(r[0]["icon"], "application-pdf");
    }
}
