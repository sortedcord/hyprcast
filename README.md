# hyprbeam

A fast, Raycast-style launcher **backend** for Wayland, written in Rust. Frontends are thin
clients that talk to `hyprbeamd` over a Unix socket.

```
frontend ──unix socket (msgpack frames)──▶ hyprbeamd
                                            ├─ in-memory indexes (inotify / IPC-driven, never rescanned per keystroke)
                                            ├─ nucleo fuzzy matcher + decaying frecency
                                            ├─ built-ins: apps · calculator · niri windows
                                            └─ plugins: long-lived child processes (NDJSON over stdio), with timeouts
```

Typical full round trip from client to daemon and back is about **25 µs at p50 and under 100 µs at p99**
(`hyprbeam bench`). Indexing 50 desktop files takes about 2 ms at startup.

## Layout

| crate | what |
|---|---|
| `crates/proto` | wire types + framing, shared by daemon and clients |
| `crates/core` | `Engine`, `Provider` trait, frecency, `.desktop` parser, built-in providers |
| `crates/daemon` | `hyprbeamd`: tokio server, query streaming/cancellation, plugin manager |
| `crates/cli` | `hyprbeam`: debug client (`query`, `activate`, `repl`, `bench`, `reload`, `ping`) |

## Install

```sh
cargo install --root ~/.local --path crates/daemon && cargo install --root ~/.local --path crates/cli
cp dist/systemd/hyprbeam.{socket,service} ~/.config/systemd/user/
systemctl --user enable --now hyprbeam.socket   # daemon starts on first connection
hyprbeam q fire
```

The daemon needs `NIRI_SOCKET` / `WAYLAND_DISPLAY` in the systemd user environment, which niri
exports by default.

## Protocol (client ↔ daemon)

Each frame is a big-endian `u32` length followed by a MessagePack map (named fields). See
`crates/proto/src/lib.rs`.

Requests (`type` tag): `query {id, text, limit}`, `activate {item, action?}`, `reload`, `ping`.
Responses: `results {id, items, done}`, `activated`, `reloaded`, `pong`, `error {message}`.

* A query may produce several `results` frames. Each one **replaces** the previous list, and the last
  has `done: true`. Built-in results always arrive first, and plugin results follow as they come in.
* A new `query` on the same connection cancels the previous one. Clients should still drop any frame
  whose `id` is not the latest.
* `items[].highlights` are char indices into `title`. `items[].actions` are secondary actions; pass
  one as `activate.action`.

## Plugins

Put a manifest in `~/.config/hyprbeam/plugins/<name>/plugin.json` (or `plugins/<name>.json`):

```json
{ "name": "bm", "exec": ["./bookmarks.py"], "prefix": "bm", "timeout_ms": 200, "min_chars": 0, "lazy": false }
```

* `exec`: argv. Relative paths are resolved against the manifest directory.
* `prefix` (optional): the plugin only sees `bm <text>` and receives `<text>`. A prefixed query is
  scoped to that plugin, and its results are boosted.
* `timeout_ms`: replies arriving later are dropped. The UI is never blocked waiting for them.
* `lazy`: by default plugins start with the daemon, so the first query doesn't pay for process
  startup.

The plugin reads one JSON object per line on stdin and writes one per line on stdout:

```jsonc
// daemon → plugin
{"type":"query","id":1,"text":"git"}
{"type":"activate","id":2,"key":"https://…","action":null}
// plugin → daemon (echo the id)
{"type":"results","id":1,"items":[{"key":"…","title":"…","subtitle":"…","icon":"…","score":12.0,"actions":[{"id":"copy","title":"Copy"}]}]}
{"type":"ok","id":2}
{"type":"error","id":2,"message":"…"}
```

`score` is optional; without it the daemon fuzzy-scores `title` itself. Item ids become
`<plugin name>:<key>`, and frecency applies to them as well. Crashed plugins restart on the next
query (at most once per second). See `examples/plugins/bookmarks/`.

## Writing a built-in provider

Implement `hyprbeam_core::Provider` and add it to `providers::defaults()`. `query` runs on every
keystroke, so it must only read in-memory snapshots (`Arc<Vec<…>>` swapped by a background
watcher) with pre-converted `Utf32String` haystacks.

## Environment

| var | default |
|---|---|
| `HYPRBEAM_SOCKET` | `$XDG_RUNTIME_DIR/hyprbeam.sock` |
| `HYPRBEAM_TERMINAL` | derived from `$TERMINAL` (for `Terminal=true` apps) |
| state | `$XDG_STATE_HOME/hyprbeam/frecency.mpk` |
