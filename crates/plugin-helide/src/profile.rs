//! Where the browser keeps its profile and DevTools endpoint.

use std::path::PathBuf;

use anyhow::{bail, Context, Result};

/// Profile root (the directory holding `Local State`).
/// `$HELIDE_USER_DATA_DIR`, else `~/.config/net.imput.helium`.
pub fn user_data_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("HELIDE_USER_DATA_DIR") {
        return d.into();
    }
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    config.join("net.imput.helium")
}

/// `$HELIDE_PROFILE`, else the last used profile from `Local State`, else `Default`.
pub fn profile_dir() -> PathBuf {
    let root = user_data_dir();
    let name = std::env::var("HELIDE_PROFILE").ok().or_else(|| {
        let s = std::fs::read(root.join("Local State")).ok()?;
        let v: serde_json::Value = serde_json::from_slice(&s).ok()?;
        v.pointer("/profile/last_used")?.as_str().map(str::to_owned)
    });
    root.join(name.unwrap_or_else(|| "Default".into()))
}

/// DevTools (agent access) port and browser websocket path, from `DevToolsActivePort`.
pub fn devtools() -> Result<(u16, String)> {
    let path = user_data_dir().join("DevToolsActivePort");
    let s = std::fs::read_to_string(&path)
        .with_context(|| format!("{} missing; is agent access on and the browser running?", path.display()))?;
    let mut lines = s.lines();
    let port: u16 = lines.next().unwrap_or("").trim().parse().context("bad DevToolsActivePort")?;
    let ws = lines.next().unwrap_or("").trim().to_owned();
    if !ws.starts_with('/') {
        bail!("bad DevToolsActivePort");
    }
    Ok((port, ws))
}

/// Chromium timestamps are microseconds since 1601-01-01 UTC.
pub fn chrome_time_to_unix(t: i64) -> i64 {
    t / 1_000_000 - 11_644_473_600
}
