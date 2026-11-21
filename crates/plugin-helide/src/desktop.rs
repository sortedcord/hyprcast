//! Desktop glue: focusing the browser window in niri, the address bar socket, clipboard.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

/// Wayland app ids the browser may use.
const APP_IDS: &[&str] = &["helium", "helide", "helium-browser"];

fn niri(req: &Value) -> Result<Value> {
    let path = std::env::var_os("NIRI_SOCKET").context("NIRI_SOCKET not set")?;
    let mut s = UnixStream::connect(path)?;
    s.set_read_timeout(Some(Duration::from_secs(1)))?;
    let mut line = serde_json::to_vec(req)?;
    line.push(b'\n');
    s.write_all(&line)?;
    let mut reply = String::new();
    BufReader::new(s).read_line(&mut reply)?;
    let v: Value = serde_json::from_str(&reply)?;
    if let Some(e) = v.get("Err") {
        bail!("niri: {e}");
    }
    Ok(v)
}

/// Focus the browser window that shows `title` (window titles are `<tab title> - Helide`),
/// waiting briefly for the browser to update it. Falls back to the most recently focused browser window.
pub fn focus_browser(title: Option<&str>) {
    if std::env::var_os("NIRI_SOCKET").is_none() {
        return;
    }
    let deadline = Instant::now() + Duration::from_millis(400);
    let target = loop {
        let Ok(v) = niri(&json!("Windows")) else { return };
        let wins = v.pointer("/Ok/Windows").and_then(Value::as_array).cloned().unwrap_or_default();
        let browser: Vec<&Value> = wins
            .iter()
            .filter(|w| w["app_id"].as_str().is_some_and(|a| APP_IDS.contains(&a)))
            .collect();
        let hit = title.and_then(|t| {
            browser.iter().find(|w| w["title"].as_str().is_some_and(|wt| wt.starts_with(t)))
        });
        if let Some(w) = hit {
            break w["id"].as_u64();
        }
        let recent = browser
            .iter()
            .max_by_key(|w| {
                let ts = &w["focus_timestamp"];
                (ts["secs"].as_u64().unwrap_or(0), ts["nanos"].as_u64().unwrap_or(0))
            })
            .and_then(|w| w["id"].as_u64());
        if title.is_none() || Instant::now() >= deadline {
            break recent;
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    if let Some(id) = target {
        let _ = niri(&json!({"Action": {"FocusWindow": {"id": id}}}));
    }
}

fn address_bar_socket() -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    dir.join("helide-address-bar.sock")
}

/// Navigate the focused browser window's current tab (needs Synergy mode).
pub fn navigate_current(url: &str) -> Result<()> {
    let mut s = UnixStream::connect(address_bar_socket()).context("address bar socket unavailable (is Synergy mode on?)")?;
    s.set_read_timeout(Some(Duration::from_secs(2)))?;
    let mut line = serde_json::to_vec(&json!({"id": 1, "cmd": "navigate", "url": url}))?;
    line.push(b'\n');
    s.write_all(&line)?;
    for reply in BufReader::new(s).lines() {
        let v: Value = serde_json::from_str(&reply?)?;
        if v.get("id") != Some(&json!(1)) {
            continue; // an event
        }
        if v["ok"] == json!(true) {
            return Ok(());
        }
        bail!("browser: {}", v["error"].as_str().unwrap_or("navigate failed"));
    }
    bail!("browser closed the address bar socket")
}

pub fn spawn(argv: &[&str]) -> Result<()> {
    let (prog, args) = argv.split_first().context("empty command")?;
    let mut child = Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .with_context(|| format!("spawning {prog}"))?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

pub fn copy(text: &str) -> Result<()> {
    spawn(&["wl-copy", "--", text])
}

/// `$HELIDE_BROWSER`, else `helium-browser`.
pub fn browser_command() -> String {
    std::env::var("HELIDE_BROWSER").unwrap_or_else(|_| "helium-browser".into())
}
