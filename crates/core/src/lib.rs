//! Core search engine: providers produce raw scored items, the [`Engine`]
//! applies frecency, sorts, truncates and computes highlights.

pub mod desktop;
pub mod frecency;
pub mod launch;
pub mod providers;

use std::cell::RefCell;
use std::sync::Arc;

use anyhow::{anyhow, Result};
use hyprbeam_proto::Item;
use nucleo_matcher::pattern::{CaseMatching, Normalization};
use nucleo_matcher::{Config, Matcher};

pub use frecency::Frecency;
pub use nucleo_matcher::{pattern::Pattern, Utf32Str};

thread_local! {
    static MATCHER: RefCell<Matcher> = RefCell::new(Matcher::new(matcher_config()));
}

fn matcher_config() -> Config {
    let mut c = Config::DEFAULT;
    // Launcher queries are typed prefixes ("fir" -> "Firefox").
    c.prefer_prefix = true;
    c
}

pub fn parse_pattern(text: &str) -> Pattern {
    Pattern::parse(text, CaseMatching::Smart, Normalization::Smart)
}

/// Run `f` with this thread's reusable matcher (avoids reallocating its scratch buffers).
pub fn with_matcher<R>(f: impl FnOnce(&mut Matcher) -> R) -> R {
    MATCHER.with(|m| f(&mut m.borrow_mut()))
}

/// A synchronous, in-process result source. `query` runs on the hot path for
/// every keystroke, so it must only touch in-memory data.
pub trait Provider: Send + Sync {
    /// Prefix of item ids (`<name>:<key>`).
    fn name(&self) -> &'static str;

    /// Push matching items with their raw match score into `out`.
    /// `text` is trimmed; `pattern` is the parsed form of `text`.
    fn query(&self, text: &str, pattern: &Pattern, m: &mut Matcher, out: &mut Vec<Item>);

    /// `key` is the item id with the `<name>:` prefix removed.
    fn activate(&self, key: &str, action: Option<&str>) -> Result<()>;

    /// Whether activations should feed frecency (false for ephemeral ids).
    fn tracks_frecency(&self) -> bool {
        true
    }

    fn reload(&self) {}
}

pub struct Engine {
    providers: Vec<Arc<dyn Provider>>,
    frecency: Frecency,
}

impl Engine {
    pub fn new(providers: Vec<Arc<dyn Provider>>, frecency: Frecency) -> Self {
        Self {
            providers,
            frecency,
        }
    }

    /// Built-in engine with all default providers.
    pub fn with_defaults() -> Self {
        Self::new(providers::defaults(), Frecency::load_default())
    }

    pub fn provider_names(&self) -> Vec<&'static str> {
        self.providers.iter().map(|p| p.name()).collect()
    }

    pub fn frecency(&self) -> &Frecency {
        &self.frecency
    }

    /// Raw, unranked items from every built-in provider.
    pub fn collect(&self, text: &str, out: &mut Vec<Item>) {
        let text = text.trim();
        let pattern = parse_pattern(text);
        with_matcher(|m| {
            for p in &self.providers {
                p.query(text, &pattern, m, out);
            }
        });
    }

    /// Apply frecency, sort, keep the top `limit`, and fill `highlights`.
    pub fn finalize(&self, text: &str, mut items: Vec<Item>, limit: usize) -> Vec<Item> {
        let now = frecency::now();
        self.frecency.with_snapshot(|f| {
            for it in &mut items {
                let fr = f.score_at(&it.id, now);
                it.score = it.score.max(1.0) * (1.0 + 0.25 * (fr as f32).ln_1p());
            }
        });

        let cmp = |a: &Item, b: &Item| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.title.cmp(&b.title))
        };
        if items.len() > limit {
            items.select_nth_unstable_by(limit, cmp);
            items.truncate(limit);
        }
        items.sort_unstable_by(cmp);

        let text = text.trim();
        if !text.is_empty() {
            let pattern = parse_pattern(text);
            let mut buf = Vec::new();
            with_matcher(|m| {
                for it in &mut items {
                    it.highlights.clear();
                    if pattern
                        .indices(Utf32Str::new(&it.title, &mut buf), m, &mut it.highlights)
                        .is_some()
                    {
                        it.highlights.sort_unstable();
                        it.highlights.dedup();
                    } else {
                        it.highlights.clear();
                    }
                }
            });
        }
        items
    }

    /// Convenience: built-ins only, ranked.
    pub fn search(&self, text: &str, limit: usize) -> Vec<Item> {
        let mut items = Vec::new();
        self.collect(text, &mut items);
        self.finalize(text, items, limit)
    }

    /// Returns `Ok(false)` if no built-in provider owns this id.
    pub fn activate(&self, id: &str, action: Option<&str>) -> Result<bool> {
        let (name, key) = id
            .split_once(':')
            .ok_or_else(|| anyhow!("malformed item id: {id}"))?;
        let Some(p) = self.providers.iter().find(|p| p.name() == name) else {
            return Ok(false);
        };
        p.activate(key, action)?;
        if p.tracks_frecency() {
            self.frecency.record(id);
        }
        Ok(true)
    }

    pub fn reload(&self) {
        for p in &self.providers {
            p.reload();
        }
    }
}
