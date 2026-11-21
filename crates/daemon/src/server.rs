//! Per-connection request handling.

use std::sync::Arc;
use std::time::Instant;

use anyhow::{anyhow, Result};
use hyprbeam_core::Engine;
use hyprbeam_proto::{aio, Item, Request, Response};
use tokio::io::BufWriter;
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, JoinSet};

use crate::plugins::Plugins;

pub struct State {
    pub engine: Arc<Engine>,
    pub plugins: Plugins,
    pub verbose: bool,
}

type Tx = mpsc::Sender<Response>;

pub async fn handle(stream: UnixStream, state: Arc<State>) {
    let (mut rd, wr) = stream.into_split();
    let (tx, mut rx) = mpsc::channel::<Response>(64);

    let writer = tokio::spawn(async move {
        let mut wr = BufWriter::new(wr);
        while let Some(msg) = rx.recv().await {
            if aio::write_frame(&mut wr, &msg).await.is_err() {
                break;
            }
            // Batch frames that are already queued, then flush once.
            while let Ok(msg) = rx.try_recv() {
                if aio::write_frame(&mut wr, &msg).await.is_err() {
                    return;
                }
            }
            if tokio::io::AsyncWriteExt::flush(&mut wr).await.is_err() {
                break;
            }
        }
    });

    let mut current: Option<JoinHandle<()>> = None;
    loop {
        let req = match aio::read_frame::<_, Request>(&mut rd).await {
            Ok(Some(r)) => r,
            Ok(None) => break,
            Err(e) => {
                let _ = tx
                    .send(Response::Error {
                        message: format!("bad request: {e}"),
                    })
                    .await;
                break;
            }
        };
        match req {
            Request::Query { id, text, limit } => {
                if let Some(h) = current.take() {
                    h.abort();
                }
                current = Some(tokio::spawn(run_query(
                    state.clone(),
                    tx.clone(),
                    id,
                    text,
                    limit as usize,
                )));
            }
            Request::Activate { item, action } => {
                let (state, tx) = (state.clone(), tx.clone());
                tokio::spawn(async move {
                    let resp = match activate(&state, &item, action.as_deref()).await {
                        Ok(()) => Response::Activated { item },
                        Err(e) => Response::Error {
                            message: format!("{e:#}"),
                        },
                    };
                    let _ = tx.send(resp).await;
                });
            }
            Request::Reload => {
                let engine = state.engine.clone();
                let _ = tokio::task::spawn_blocking(move || engine.reload()).await;
                state.plugins.reload();
                let _ = tx.send(Response::Reloaded).await;
            }
            Request::Ping => {
                let _ = tx.send(Response::Pong).await;
            }
        }
    }
    if let Some(h) = current {
        h.abort();
    }
    drop(tx);
    let _ = writer.await;
}

async fn run_query(state: Arc<State>, tx: Tx, id: u64, text: String, limit: usize) {
    let t0 = Instant::now();
    let routes = state.plugins.route(&text);
    // An explicit prefix (`bm foo`) scopes the query to that plugin.
    let scoped = routes.iter().any(|(_, _, boosted)| *boosted);

    let mut raw: Vec<Item> = Vec::new();
    if !scoped {
        state.engine.collect(&text, &mut raw);
    }
    let routes: Vec<_> = routes
        .into_iter()
        .filter(|(_, _, b)| *b || !scoped)
        .collect();
    // Highlight against what was actually matched.
    let hl = match routes.iter().find(|(_, _, b)| *b) {
        Some((_, sub, _)) => sub.clone(),
        None => text.clone(),
    };

    if routes.is_empty() {
        let items = state.engine.finalize(&hl, raw, limit);
        log(&state, id, &text, t0, items.len(), "done");
        let _ = tx
            .send(Response::Results {
                id,
                items,
                done: true,
            })
            .await;
        return;
    }

    // Built-ins first so the UI never waits on plugins.
    let items = state.engine.finalize(&hl, raw.clone(), limit);
    log(&state, id, &text, t0, items.len(), "builtins");
    if tx
        .send(Response::Results {
            id,
            items,
            done: false,
        })
        .await
        .is_err()
    {
        return;
    }

    let mut set = JoinSet::new();
    for (plugin, sub, boosted) in routes {
        set.spawn(async move {
            let name = plugin.manifest.name.clone();
            (name, plugin.query(&sub, boosted).await)
        });
    }
    while let Some(joined) = set.join_next().await {
        let Ok((name, res)) = joined else { continue };
        let changed = match res {
            Ok(items) => {
                let any = !items.is_empty();
                raw.extend(items);
                any
            }
            Err(e) => {
                eprintln!("hyprbeam: plugin {name}: {e:#}");
                false
            }
        };
        let done = set.is_empty();
        if changed || done {
            let items = state.engine.finalize(&hl, raw.clone(), limit);
            log(
                &state,
                id,
                &text,
                t0,
                items.len(),
                if done { "done" } else { &name },
            );
            if tx
                .send(Response::Results { id, items, done })
                .await
                .is_err()
            {
                return;
            }
        }
    }
}

fn log(state: &State, id: u64, text: &str, t0: Instant, n: usize, stage: &str) {
    if state.verbose {
        eprintln!(
            "hyprbeam: q#{id} {text:?} {stage}: {n} items in {:?}",
            t0.elapsed()
        );
    }
}

async fn activate(state: &State, id: &str, action: Option<&str>) -> Result<()> {
    let engine = state.engine.clone();
    let (owned_id, owned_action) = (id.to_owned(), action.map(str::to_owned));
    let handled =
        tokio::task::spawn_blocking(move || engine.activate(&owned_id, owned_action.as_deref()))
            .await??;
    if handled {
        return Ok(());
    }
    let (name, key) = id
        .split_once(':')
        .ok_or_else(|| anyhow!("malformed item id {id}"))?;
    let plugin = state
        .plugins
        .get(name)
        .ok_or_else(|| anyhow!("no provider named {name}"))?;
    plugin.activate(key, action).await?;
    state.engine.frecency().record(id);
    Ok(())
}
