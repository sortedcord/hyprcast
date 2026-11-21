//! Searchable entries and ranking shared by all three sources.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str, Utf32String};
use serde_json::{json, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Source {
    // Order is dedupe priority: an open tab beats a bookmark beats history.
    Tab,
    Bookmark,
    History,
}

impl Source {
    fn weight(self) -> f32 {
        match self {
            Source::Tab => 1.0,
            Source::Bookmark => 0.85,
            Source::History => 0.6,
        }
    }
}

pub struct Entry {
    pub source: Source,
    /// Plugin item key (without the `helide:` prefix).
    pub key: String,
    pub url: String,
    pub title: String,
    pub subtitle: String,
    /// Popularity / recency multiplier, around 1.0.
    pub boost: f32,
    /// Passed to the frontend, which opens the item itself.
    pub data: Value,
    pub icon: Option<String>,
    title32: Utf32String,
    url32: Utf32String,
}

impl Entry {
    pub fn new(source: Source, key: String, url: String, title: String, subtitle: String, boost: f32) -> Self {
        let short = short_url(&url);
        let title = if title.trim().is_empty() { short.clone() } else { title };
        Self {
            title32: Utf32String::from(title.as_str()),
            url32: Utf32String::from(short),
            data: json!({"kind": "browser-url", "url": url}),
            icon: None,
            source,
            key,
            url,
            title,
            subtitle,
            boost,
        }
    }
}

/// `https://www.example.com/a/b?q=1#x` -> `example.com/a/b`. Query strings only add noise to matching.
pub fn short_url(url: &str) -> String {
    let s = url.split_once("://").map_or(url, |(_, r)| r);
    let s = s.strip_prefix("www.").unwrap_or(s);
    let s = s.split(['?', '#']).next().unwrap_or(s);
    let s = s.strip_suffix('/').unwrap_or(s);
    s.chars().take(200).collect()
}

pub fn host(url: &str) -> &str {
    let s = url.split_once("://").map_or(url, |(_, r)| r);
    let s = s.split(['/', '?', '#']).next().unwrap_or(s);
    s.strip_prefix("www.").unwrap_or(s)
}

pub type Snapshot = Arc<RwLock<Arc<Vec<Entry>>>>;

pub fn publish(snap: &Snapshot, entries: Vec<Entry>) {
    *snap.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(entries);
}

pub fn load(snap: &Snapshot) -> Arc<Vec<Entry>> {
    snap.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Minimum match score as a fraction of a perfect match. `$HELIDE_MIN_QUALITY` overrides.
fn min_quality() -> f32 {
    static Q: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *Q.get_or_init(|| std::env::var("HELIDE_MIN_QUALITY").ok().and_then(|v| v.parse().ok()).unwrap_or(0.5))
}

pub struct Searcher {
    matcher: Matcher,
    indices: Vec<u32>,
}

impl Default for Searcher {
    fn default() -> Self {
        let mut c = Config::DEFAULT;
        c.prefer_prefix = true;
        Self { matcher: Matcher::new(c), indices: Vec::new() }
    }
}

impl Searcher {
    /// Ranked, deduplicated plugin items (as JSON) across all sources.
    pub fn search(&mut self, text: &str, sources: &[Arc<Vec<Entry>>], limit: usize) -> Vec<Value> {
        let text = text.trim();
        if text.is_empty() {
            return Vec::new();
        }
        let pattern = Pattern::parse(text, CaseMatching::Smart, Normalization::Smart);
        // Reject scattered matches: history has thousands of entries that fuzzy-match nearly
        // anything. Compare against the score of a perfect match (the query against itself).
        let mut buf = Vec::new();
        let ideal = pattern.score(Utf32Str::new(text, &mut buf), &mut self.matcher).unwrap_or(0);
        let min = (ideal as f32 * min_quality()) as u32;
        let needle = text.chars().filter(|c| !c.is_whitespace()).count();

        let max_runs = pattern.atoms.len() + needle / 4;

        let mut hits: Vec<(f32, &Entry)> = Vec::new();
        for list in sources {
            for e in list.iter() {
                let best = [e.title32.slice(..), e.url32.slice(..)]
                    .into_iter()
                    .filter_map(|hay| {
                        let s = pattern.score(hay, &mut self.matcher).filter(|&s| s >= min)?;
                        self.coherent(&pattern, hay, max_runs).then_some(s)
                    })
                    .max();
                if let Some(s) = best {
                    hits.push((s as f32 * e.source.weight() * e.boost, e));
                }
            }
        }

        // One row per page: keep the highest-priority source, with the best score of the group.
        // Pages are the same if they share host and title (`youtube.com/` vs `youtube.com/?bp=…`).
        let mut by_page: HashMap<(&str, &str), usize> = HashMap::new();
        let mut rows: Vec<(f32, &Entry)> = Vec::new();
        for (score, e) in hits {
            let k = (host(&e.url), e.title.as_str());
            match by_page.get(&k) {
                Some(&i) => {
                    let row = &mut rows[i];
                    row.0 = row.0.max(score);
                    if e.source < row.1.source {
                        row.1 = e;
                    }
                }
                None => {
                    by_page.insert(k, rows.len());
                    rows.push((score, e));
                }
            }
        }
        rows.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
        rows.truncate(limit);
        rows.into_iter().map(|(score, e)| item(score, e)).collect()
    }
}

impl Searcher {
    /// Whether a match reads like the user meant it: few contiguous runs (`hyprb` in
    /// `hyprbeam`), or every run starting a word (`gh` in `GitHub`, `yt` in `YouTube`).
    /// Rejects letters strung across a long title (`h…y…p…r…b…e…a…m`).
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

fn item(score: f32, e: &Entry) -> Value {
    let icon = e.icon.as_deref().unwrap_or(match e.source {
        Source::Tab => "helium-browser",
        Source::Bookmark => "bookmarks",
        Source::History => "document-open-recent",
    });
    let actions = match e.source {
        Source::Tab => json!([{"id": "copy", "title": "Copy URL"}]),
        _ => json!([
            {"id": "here", "title": "Open in Current Tab"},
            {"id": "copy", "title": "Copy URL"},
        ]),
    };
    json!({
        "key": e.key,
        "title": e.title,
        "subtitle": e.subtitle,
        "icon": icon,
        "score": score,
        "actions": actions,
        "data": e.data,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(short_url("https://www.example.com/a/b/?q=1#x"), "example.com/a/b");
        assert_eq!(host("https://www.example.com:8080/a"), "example.com:8080");
    }

    fn titles(q: &str, titles: &[&str]) -> Vec<String> {
        let list = Arc::new(
            titles
                .iter()
                .enumerate()
                .map(|(i, t)| Entry::new(Source::History, format!("u:{i}"), format!("https://h{i}.com/"), (*t).into(), String::new(), 1.0))
                .collect(),
        );
        Searcher::default().search(q, &[list], 10).iter().map(|v| v["title"].as_str().unwrap().to_owned()).collect()
    }

    #[test]
    fn rejects_scattered() {
        let t = ["(21) Blocking women from handsome guy prank (ft. beautiful female TV artists) - YouTube", "sortedcord/hyprbeam"];
        assert_eq!(titles("hyprbeam", &t), ["sortedcord/hyprbeam"]);
        assert_eq!(titles("yt", &["YouTube", "my tea"]), ["YouTube"]);
        assert_eq!(titles("gh", &["GitHub"]), ["GitHub"]);
    }

    #[test]
    fn dedupe_prefers_tab() {
        let tabs = Arc::new(vec![Entry::new(Source::Tab, "u:tab".into(), "https://gh.com/".into(), "GitHub".into(), String::new(), 1.0)]);
        let hist = Arc::new(vec![
            Entry::new(Source::History, "u:https://gh.com".into(), "https://gh.com".into(), "GitHub".into(), String::new(), 3.0),
            Entry::new(Source::History, "u:x".into(), "https://x.org".into(), "Unrelated".into(), String::new(), 1.0),
        ]);
        let r = Searcher::default().search("github", &[tabs, hist], 10);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0]["key"], "u:tab");
    }
}
