//! hyprbeamd: the hyprbeam launcher daemon.
//!
//! Listens on `$XDG_RUNTIME_DIR/hyprbeam.sock` (or `$HYPRBEAM_SOCKET`), or on a
//! socket passed by systemd socket activation.

mod plugins;
mod server;

use std::os::fd::FromRawFd;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{bail, Context, Result};
use hyprbeam_core::Engine;
use tokio::net::UnixListener;
use tokio::signal::unix::{signal, SignalKind};

use crate::plugins::Plugins;
use crate::server::State;

const SD_LISTEN_FDS_START: i32 = 3;

fn usage() -> ! {
    eprintln!("usage: hyprbeamd [-v|--verbose] [--socket PATH]");
    std::process::exit(2);
}

fn main() -> Result<()> {
    let mut verbose = false;
    let mut socket: Option<PathBuf> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "-v" | "--verbose" => verbose = true,
            "--socket" => socket = Some(args.next().unwrap_or_else(|| usage()).into()),
            "-h" | "--help" => usage(),
            _ => usage(),
        }
    }

    // Must happen before any threads exist (it mutates the environment).
    let activated = socket.is_none() && activated_fds() >= 1;

    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?
        .block_on(run(verbose, socket, activated))
}

async fn run(verbose: bool, socket: Option<PathBuf>, activated: bool) -> Result<()> {
    // Bind first so clients can connect (and queue) while we index.
    let (listener, owned_path) = listen(socket, activated)?;

    let t = Instant::now();
    let engine = tokio::task::spawn_blocking(|| Arc::new(Engine::with_defaults())).await?;
    let plugins = Plugins::new(engine.provider_names());
    eprintln!("hyprbeam: ready in {:?}", t.elapsed());
    let state = Arc::new(State {
        engine,
        plugins,
        verbose,
    });

    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    loop {
        tokio::select! {
            res = listener.accept() => match res {
                Ok((stream, _)) => { tokio::spawn(server::handle(stream, state.clone())); }
                Err(e) => eprintln!("hyprbeam: accept: {e}"),
            },
            _ = term.recv() => break,
            _ = int.recv() => break,
        }
    }
    if let Some(p) = owned_path {
        let _ = std::fs::remove_file(p);
    }
    Ok(())
}

/// Returns the listener and, if we created the socket file ourselves, its path.
fn listen(socket: Option<PathBuf>, activated: bool) -> Result<(UnixListener, Option<PathBuf>)> {
    if activated {
        // SAFETY: systemd guarantees fd 3 is a listening socket we own.
        let std = unsafe { std::os::unix::net::UnixListener::from_raw_fd(SD_LISTEN_FDS_START) };
        std.set_nonblocking(true)?;
        eprintln!("hyprbeam: using socket-activated listener");
        return Ok((UnixListener::from_std(std)?, None));
    }

    let path = socket.unwrap_or_else(hyprbeam_proto::socket_path);
    if path.exists() {
        if std::os::unix::net::UnixStream::connect(&path).is_ok() {
            bail!(
                "another hyprbeamd is already listening on {}",
                path.display()
            );
        }
        std::fs::remove_file(&path)
            .with_context(|| format!("removing stale {}", path.display()))?;
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let l = UnixListener::bind(&path).with_context(|| format!("binding {}", path.display()))?;
    eprintln!("hyprbeam: listening on {}", path.display());
    Ok((l, Some(path)))
}

fn activated_fds() -> i32 {
    let pid_ok = std::env::var("LISTEN_PID")
        .ok()
        .and_then(|p| p.parse::<u32>().ok())
        == Some(std::process::id());
    let n = std::env::var("LISTEN_FDS")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    std::env::remove_var("LISTEN_PID");
    std::env::remove_var("LISTEN_FDS");
    std::env::remove_var("LISTEN_FDNAMES");
    if pid_ok {
        n
    } else {
        0
    }
}
