//! Spawning detached processes.

use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};

/// Spawn `argv` in its own process group with null stdio, reaping it on a
/// background thread so the daemon never accumulates zombies.
pub fn spawn_detached(argv: &[String], cwd: Option<&str>) -> Result<()> {
    let Some((prog, args)) = argv.split_first() else {
        bail!("empty command")
    };
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    if let Some(dir) = cwd.filter(|d| Path::new(d).is_dir()) {
        cmd.current_dir(dir);
    }
    let mut child = cmd.spawn().with_context(|| format!("spawning {prog}"))?;
    std::thread::Builder::new()
        .name("reaper".into())
        .spawn(move || {
            let _ = child.wait();
        })
        .context("spawning reaper thread")?;
    Ok(())
}

/// Command prefix that runs a program inside a terminal.
/// `$HYPRBEAM_TERMINAL` (whitespace-split, used verbatim), else `$TERMINAL`, else kitty.
pub fn terminal_prefix() -> Vec<String> {
    if let Ok(t) = std::env::var("HYPRBEAM_TERMINAL") {
        let v: Vec<String> = t.split_whitespace().map(str::to_owned).collect();
        if !v.is_empty() {
            return v;
        }
    }
    let term = std::env::var("TERMINAL")
        .ok()
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "kitty".into());
    let base = Path::new(&term)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_owned();
    match base.as_str() {
        // These take the command as trailing arguments.
        "kitty" | "foot" => vec![term],
        "wezterm" => vec![term, "start".into(), "--".into()],
        _ => vec![term, "-e".into()],
    }
}
