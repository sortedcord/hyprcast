//! External providers: long-lived child processes speaking newline-delimited
//! JSON over stdio. See `docs/plugins.md` for the protocol.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use hyprbeam_core::{parse_pattern, with_matcher, Pattern, Utf32Str};
use hyprbeam_proto::{Action, Item};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{oneshot, Mutex};

/// Items from a plugin addressed by its prefix rank above unprefixed matches.
const PREFIX_BOOST: f32 = 1.0e5;
const RESPAWN_COOLDOWN: Duration = Duration::from_secs(1);
const ACTIVATE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Deserialize)]
pub struct Manifest {
    pub name: String,
    /// argv. A program path starting with `~/` is under `$HOME`; other relative paths are
    /// resolved against the manifest's directory.
    pub exec: Vec<String>,
    /// If set, the plugin only sees queries of the form `<prefix> <text>`, receiving `<text>`.
    #[serde(default)]
    pub prefix: Option<String>,
    #[serde(default = "default_timeout")]
    pub timeout_ms: u64,
    /// Minimum query length (after prefix stripping) before the plugin is asked.
    #[serde(default = "default_min_chars")]
    pub min_chars: usize,
    /// Don't start the process until the first query (default: start with the daemon).
    #[serde(default)]
    pub lazy: bool,
}

fn default_timeout() -> u64 {
    250
}
fn default_min_chars() -> usize {
    1
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Outgoing<'a> {
    Query {
        id: u64,
        text: &'a str,
    },
    Activate {
        id: u64,
        key: &'a str,
        action: Option<&'a str>,
    },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Incoming {
    Results { id: u64, items: Vec<PluginItem> },
    Ok { id: u64 },
    Error { id: u64, message: String },
}

impl Incoming {
    fn id(&self) -> u64 {
        match self {
            Incoming::Results { id, .. } | Incoming::Ok { id } | Incoming::Error { id, .. } => *id,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct PluginItem {
    pub key: String,
    pub title: String,
    #[serde(default)]
    pub subtitle: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    /// Optional; if absent the daemon fuzzy-scores `title` against the query.
    #[serde(default)]
    pub score: Option<f32>,
    #[serde(default)]
    pub actions: Vec<Action>,
    #[serde(default)]
    pub data: std::collections::BTreeMap<String, String>,
}

type Pending = Arc<StdMutex<HashMap<u64, oneshot::Sender<Incoming>>>>;

struct Proc {
    stdin: ChildStdin,
    alive: Arc<AtomicBool>,
    _child: Child,
}

pub struct Plugin {
    pub manifest: Manifest,
    dir: PathBuf,
    proc: Mutex<Option<Proc>>,
    pending: Pending,
    last_spawn: StdMutex<Option<Instant>>,
    next_id: AtomicU64,
}

/// Removes a pending request if its future is dropped (timeout or query cancelled).
struct PendingGuard<'a>(&'a Pending, u64);
impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.1);
    }
}

impl Plugin {
    fn new(manifest: Manifest, dir: PathBuf) -> Self {
        Self {
            manifest,
            dir,
            proc: Mutex::new(None),
            pending: Arc::default(),
            last_spawn: StdMutex::new(None),
            next_id: AtomicU64::new(1),
        }
    }

    fn spawn(&self) -> Result<Proc> {
        {
            let mut last = self.last_spawn.lock().unwrap_or_else(|e| e.into_inner());
            if last.is_some_and(|t| t.elapsed() < RESPAWN_COOLDOWN) {
                bail!("plugin {} is restarting", self.manifest.name);
            }
            *last = Some(Instant::now());
        }
        let (prog, args) = self
            .manifest
            .exec
            .split_first()
            .ok_or_else(|| anyhow!("empty exec"))?;
        let prog = match prog.strip_prefix("~/") {
            Some(rest) => std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join(rest),
            None if prog.contains('/') && Path::new(prog).is_relative() => self.dir.join(prog),
            None => PathBuf::from(prog),
        };
        let mut child = Command::new(&prog)
            .args(args)
            .current_dir(&self.dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| {
                format!(
                    "spawning plugin {} ({})",
                    self.manifest.name,
                    prog.display()
                )
            })?;
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let alive = Arc::new(AtomicBool::new(true));

        let (pending, alive2, name) = (
            self.pending.clone(),
            alive.clone(),
            self.manifest.name.clone(),
        );
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            loop {
                match lines.next_line().await {
                    Ok(Some(line)) => match serde_json::from_str::<Incoming>(&line) {
                        Ok(msg) => {
                            let tx = pending
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .remove(&msg.id());
                            if let Some(tx) = tx {
                                let _ = tx.send(msg);
                            }
                        }
                        Err(e) => eprintln!("hyprbeam: plugin {name}: bad message: {e}"),
                    },
                    Ok(None) => break,
                    Err(e) => {
                        eprintln!("hyprbeam: plugin {name}: read error: {e}");
                        break;
                    }
                }
            }
            eprintln!("hyprbeam: plugin {name} exited");
            alive2.store(false, Ordering::Release);
            // Fail outstanding requests immediately instead of waiting for timeouts.
            pending.lock().unwrap_or_else(|e| e.into_inner()).clear();
        });
        eprintln!("hyprbeam: started plugin {}", self.manifest.name);
        Ok(Proc {
            stdin,
            alive,
            _child: child,
        })
    }

    /// Start the process now if it isn't running, so the first query doesn't pay for startup.
    async fn warm(&self) {
        let mut proc = self.proc.lock().await;
        if proc.is_none() {
            match self.spawn() {
                Ok(p) => *proc = Some(p),
                Err(e) => eprintln!("hyprbeam: {e:#}"),
            }
        }
    }

    async fn request<'a>(
        &self,
        msg: impl FnOnce(u64) -> Outgoing<'a>,
        timeout: Duration,
    ) -> Result<Incoming> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut line = serde_json::to_vec(&msg(id))?;
        line.push(b'\n');

        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, tx);
        let _guard = PendingGuard(&self.pending, id);

        {
            let mut proc = self.proc.lock().await;
            if !proc
                .as_ref()
                .is_some_and(|p| p.alive.load(Ordering::Acquire))
            {
                *proc = None;
                *proc = Some(self.spawn()?);
            }
            let p = proc.as_mut().expect("spawned");
            if let Err(e) = p.stdin.write_all(&line).await {
                *proc = None;
                return Err(e).context("writing to plugin");
            }
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(Incoming::Error { message, .. })) => bail!("{message}"),
            Ok(Ok(msg)) => Ok(msg),
            Ok(Err(_)) => bail!("plugin exited"),
            Err(_) => bail!("timed out after {timeout:?}"),
        }
    }

    /// Query and convert results into ranked-ready [`Item`]s.
    pub async fn query(&self, text: &str, boosted: bool) -> Result<Vec<Item>> {
        let timeout = Duration::from_millis(self.manifest.timeout_ms);
        let items = match self
            .request(|id| Outgoing::Query { id, text }, timeout)
            .await?
        {
            Incoming::Results { items, .. } => items,
            other => bail!("unexpected reply {other:?}"),
        };
        let name = &self.manifest.name;
        let boost = if boosted { PREFIX_BOOST } else { 0.0 };
        let pattern = parse_pattern(text);
        Ok(items
            .into_iter()
            .map(|p| {
                let score = p.score.unwrap_or_else(|| score_title(&pattern, &p.title)) + boost;
                Item {
                    id: format!("{name}:{}", p.key),
                    provider: name.clone(),
                    title: p.title,
                    subtitle: p.subtitle,
                    icon: p.icon,
                    score,
                    highlights: Vec::new(),
                    actions: p.actions,
                    data: p.data,
                }
            })
            .collect())
    }

    pub async fn activate(&self, key: &str, action: Option<&str>) -> Result<()> {
        self.request(
            |id| Outgoing::Activate { id, key, action },
            ACTIVATE_TIMEOUT,
        )
        .await
        .map(drop)
    }
}

/// Fuzzy score of `title`, or 1.0 if it doesn't match (the plugin still chose to return it).
fn score_title(pattern: &Pattern, title: &str) -> f32 {
    let mut buf = Vec::new();
    with_matcher(|m| pattern.score(Utf32Str::new(title, &mut buf), m)).map_or(1.0, |s| s as f32)
}

pub struct Plugins {
    list: RwLock<Arc<Vec<Arc<Plugin>>>>,
    reserved: Vec<&'static str>,
}

impl Plugins {
    pub fn new(reserved: Vec<&'static str>) -> Self {
        let p = Self {
            list: RwLock::default(),
            reserved,
        };
        p.reload();
        p
    }

    pub fn dir() -> Option<PathBuf> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
        Some(base.join("hyprbeam/plugins"))
    }

    /// Re-read manifests. Old plugin processes are killed once in-flight requests drop them.
    pub fn reload(&self) {
        let mut out: Vec<Arc<Plugin>> = Vec::new();
        if let Some(dir) = Self::dir() {
            for path in manifest_paths(&dir) {
                match load_manifest(&path) {
                    Ok(m) if m.name.contains(':') || m.name.is_empty() => {
                        eprintln!(
                            "hyprbeam: {}: invalid plugin name {:?}",
                            path.display(),
                            m.name
                        )
                    }
                    Ok(m)
                        if self.reserved.contains(&m.name.as_str())
                            || out.iter().any(|p| p.manifest.name == m.name) =>
                    {
                        eprintln!(
                            "hyprbeam: {}: duplicate plugin name {:?}",
                            path.display(),
                            m.name
                        )
                    }
                    Ok(m) => {
                        let dir = path.parent().unwrap_or(Path::new("/")).to_owned();
                        out.push(Arc::new(Plugin::new(m, dir)));
                    }
                    Err(e) => eprintln!("hyprbeam: {}: {e:#}", path.display()),
                }
            }
        }
        eprintln!("hyprbeam: loaded {} plugin(s)", out.len());
        for p in out.iter().filter(|p| !p.manifest.lazy) {
            let p = p.clone();
            tokio::spawn(async move { p.warm().await });
        }
        *self.list.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(out);
    }

    pub fn get(&self, name: &str) -> Option<Arc<Plugin>> {
        self.list
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|p| p.manifest.name == name)
            .cloned()
    }

    /// Plugins that should see `text`, with the text each receives and whether it was prefix-addressed.
    pub fn route(&self, text: &str) -> Vec<(Arc<Plugin>, String, bool)> {
        let text = text.trim();
        let list = self.list.read().unwrap_or_else(|e| e.into_inner()).clone();
        list.iter()
            .filter_map(|p| {
                let (sub, boosted) = match &p.manifest.prefix {
                    None => (text, false),
                    Some(pre) => {
                        let rest = text.strip_prefix(pre.as_str())?;
                        if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
                            return None;
                        }
                        (rest.trim_start(), true)
                    }
                };
                (sub.chars().count() >= p.manifest.min_chars)
                    .then(|| (p.clone(), sub.to_owned(), boosted))
            })
            .collect()
    }
}

/// `<dir>/*.json` and `<dir>/*/plugin.json`, sorted for deterministic precedence.
fn manifest_paths(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut v: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter_map(|p| {
            if p.is_dir() {
                let m = p.join("plugin.json");
                m.is_file().then_some(m)
            } else {
                p.extension().is_some_and(|e| e == "json").then_some(p)
            }
        })
        .collect();
    v.sort();
    v
}

fn load_manifest(path: &Path) -> Result<Manifest> {
    let bytes = std::fs::read(path)?;
    let m: Manifest = serde_json::from_slice(&bytes).context("parsing manifest")?;
    if m.exec.is_empty() {
        bail!("`exec` must not be empty");
    }
    Ok(m)
}
