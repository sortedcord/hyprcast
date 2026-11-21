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

/// Focus the most recently focused browser window, which is where the browser opens new tabs.
/// Waits briefly for a window to appear in case the browser was just launched.
pub fn focus_browser() {
    if std::env::var_os("NIRI_SOCKET").is_none() {
        return;
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let Ok(v) = niri(&json!("Windows")) else { return };
        let wins = v.pointer("/Ok/Windows").and_then(Value::as_array).cloned().unwrap_or_default();
        let recent = wins
            .iter()
            .filter(|w| w["app_id"].as_str().is_some_and(|a| APP_IDS.contains(&a)))
            .max_by_key(|w| {
                let ts = &w["focus_timestamp"];
                (ts["secs"].as_u64().unwrap_or(0), ts["nanos"].as_u64().unwrap_or(0))
            })
            .and_then(|w| w["id"].as_u64());
        if let Some(id) = recent {
            let _ = niri(&json!({"Action": {"FocusWindow": {"id": id}}}));
            return;
        }
        if Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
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

/// `$HELIDE_BROWSER`, else `helium-browser` from `$PATH` or `~/.local/bin`
/// (which systemd user services don't have on `$PATH`).
pub fn browser_command() -> String {
    if let Ok(b) = std::env::var("HELIDE_BROWSER") {
        return b;
    }
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    dirs.extend(std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/bin")));
    dirs.into_iter()
        .map(|d| d.join("helium-browser"))
        .find(|p| p.is_file())
        .map_or_else(|| "helium-browser".into(), |p| p.to_string_lossy().into_owned())
}
