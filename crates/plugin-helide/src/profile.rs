//! Where the browser keeps its profile and DevTools endpoint.

use std::path::PathBuf;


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

/// Tab list written by the Island Tabs extension's native host: `$XDG_RUNTIME_DIR/island-tabs.json`.
pub fn tabs_file() -> PathBuf {
    if let Some(p) = std::env::var_os("HELIDE_TABS_FILE") {
        return p.into();
    }
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    dir.join("island-tabs.json")
}

/// Chromium timestamps are microseconds since 1601-01-01 UTC.
pub fn chrome_time_to_unix(t: i64) -> i64 {
    t / 1_000_000 - 11_644_473_600
}
