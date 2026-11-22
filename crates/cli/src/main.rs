//! hyprbeam: command-line client for hyprbeamd.

use std::io::{BufRead, BufReader, BufWriter, Write};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use hyprbeam_proto::{read_frame, write_frame, Item, Request, Response, DEFAULT_LIMIT};

const USAGE: &str = "\
usage: hyprbeam <command> [args]

  query [-n LIMIT] [--json] [--stream] TEXT...   search; prints the final result list
  activate [--action ID] ITEM_ID                 run an item
  repl                                           one query per stdin line
  pipe                                           JSON bridge: requests on stdin, responses on stdout
  bench [-n ITERS] [TEXT]                        simulate typing TEXT, report latencies
  reload                                         rescan apps and plugins
  ping

env: HYPRBEAM_SOCKET overrides the socket path";

struct Client {
    rd: BufReader<UnixStream>,
    wr: BufWriter<UnixStream>,
    next_id: u64,
}

impl Client {
    fn connect() -> Result<Self> {
        let path = hyprbeam_proto::socket_path();
        let s = UnixStream::connect(&path)
            .with_context(|| format!("connecting to {} (is hyprbeamd running?)", path.display()))?;
        s.set_read_timeout(Some(Duration::from_secs(10)))?;
        Ok(Self {
            rd: BufReader::new(s.try_clone()?),
            wr: BufWriter::new(s),
            next_id: 1,
        })
    }

    fn send(&mut self, req: &Request) -> Result<()> {
        Ok(write_frame(&mut self.wr, req)?)
    }

    fn recv(&mut self) -> Result<Response> {
        Ok(read_frame(&mut self.rd)?)
    }

    /// Calls `on_frame` for every `Results` frame of this query; returns the final list.
    fn query(
        &mut self,
        text: &str,
        limit: u32,
        mut on_frame: impl FnMut(&[Item], bool),
    ) -> Result<Vec<Item>> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&Request::Query {
            id,
            text: text.into(),
            limit,
        })?;
        loop {
            match self.recv()? {
                Response::Results {
                    id: rid,
                    items,
                    done,
                } if rid == id => {
                    on_frame(&items, done);
                    if done {
                        return Ok(items);
                    }
                }
                Response::Results { .. } => {} // stale
                Response::Error { message } => bail!("{message}"),
                other => bail!("unexpected response: {other:?}"),
            }
        }
    }

    fn call(&mut self, req: Request) -> Result<Response> {
        self.send(&req)?;
        match self.recv()? {
            Response::Error { message } => bail!("{message}"),
            r => Ok(r),
        }
    }
}

fn main() {
    if let Err(e) = run() {
        eprintln!("hyprbeam: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some((cmd, rest)) = args.split_first() else {
        println!("{USAGE}");
        return Ok(());
    };
    match cmd.as_str() {
        "query" | "q" => cmd_query(rest),
        "activate" | "a" => cmd_activate(rest),
        "repl" => cmd_repl(),
        "pipe" => cmd_pipe(),
        "bench" => cmd_bench(rest),
        "reload" => {
            Client::connect()?.call(Request::Reload)?;
            println!("reloaded");
            Ok(())
        }
        "ping" => {
            let mut c = Client::connect()?;
            let t = Instant::now();
            c.call(Request::Ping)?;
            println!("pong in {:?}", t.elapsed());
            Ok(())
        }
        "-h" | "--help" | "help" => {
            println!("{USAGE}");
            Ok(())
        }
        _ => bail!("unknown command {cmd:?}\n\n{USAGE}"),
    }
}

fn cmd_query(args: &[String]) -> Result<()> {
    let (mut limit, mut json, mut stream, mut words) = (DEFAULT_LIMIT, false, false, Vec::new());
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-n" => limit = it.next().context("-n needs a value")?.parse()?,
            "--json" => json = true,
            "--stream" => stream = true,
            _ => words.push(a.as_str()),
        }
    }
    let text = words.join(" ");
    let mut c = Client::connect()?;
    let t = Instant::now();
    let items = c.query(&text, limit, |items, done| {
        if stream {
            eprintln!(
                "-- frame: {} items at {:?}{}",
                items.len(),
                t.elapsed(),
                if done { " (done)" } else { "" }
            );
        }
    })?;
    if json {
        println!("{}", serde_json::to_string_pretty(&items_json(&items))?);
    } else {
        print_items(&items);
    }
    Ok(())
}

fn items_json(items: &[Item]) -> serde_json::Value {
    serde_json::Value::Array(
        items
            .iter()
            .map(|i| {
                serde_json::json!({
                    "id": i.id, "provider": i.provider, "title": i.title, "subtitle": i.subtitle,
                    "icon": i.icon, "score": i.score, "highlights": i.highlights,
                    "actions": i.actions.iter().map(|a| serde_json::json!({"id": a.id, "title": a.title})).collect::<Vec<_>>(),
                })
            })
            .collect(),
    )
}

fn highlight(title: &str, idx: &[u32]) -> String {
    let mut out = String::new();
    for (i, ch) in title.chars().enumerate() {
        if idx.binary_search(&(i as u32)).is_ok() {
            out.push_str("\x1b[1;33m");
            out.push(ch);
            out.push_str("\x1b[0m");
        } else {
            out.push(ch);
        }
    }
    out
}

fn print_items(items: &[Item]) {
    for it in items {
        let sub = it.subtitle.as_deref().unwrap_or("");
        println!(
            "{:>9.1}  {:<6} {}  \x1b[2m{}  [{}]\x1b[0m",
            it.score,
            it.provider,
            highlight(&it.title, &it.highlights),
            sub,
            it.id
        );
    }
}

fn cmd_activate(args: &[String]) -> Result<()> {
    let (mut action, mut item) = (None, None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--action" => action = Some(it.next().context("--action needs a value")?.clone()),
            _ => item = Some(a.clone()),
        }
    }
    let item = item.context("missing ITEM_ID")?;
    Client::connect()?.call(Request::Activate { item, action })?;
    Ok(())
}

fn cmd_repl() -> Result<()> {
    let mut c = Client::connect()?;
    let stdin = std::io::stdin();
    eprint!("> ");
    for line in stdin.lock().lines() {
        let line = line?;
        let t = Instant::now();
        let items = c.query(&line, 10, |_, _| {})?;
        print_items(&items);
        eprintln!("({} items in {:?})", items.len(), t.elapsed());
        eprint!("> ");
        std::io::stderr().flush()?;
    }
    Ok(())
}

/// A JSON bridge for frontends that can't speak MessagePack frames (e.g. QML).
///
/// One request per stdin line (the protocol's `Request`, as JSON), one `Response`
/// per stdout line, flushed as soon as it arrives. A single daemon connection is kept
/// for the process's lifetime, so a new query still cancels the previous one.
/// Exits 0 when stdin closes. If the daemon goes away it prints an `error` line and
/// exits 1, and the frontend restarts it.
fn cmd_pipe() -> Result<()> {
    let path = hyprbeam_proto::socket_path();
    let sock = match UnixStream::connect(&path) {
        Ok(s) => s,
        Err(e) => {
            pipe_out(&Response::Error {
                message: format!("connecting to {}: {e}", path.display()),
            })?;
            std::process::exit(1);
        }
    };
    let mut rd = BufReader::new(sock.try_clone()?);
    std::thread::spawn(move || {
        let mut wr = BufWriter::new(sock);
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<Request>(&line) {
                Ok(req) => {
                    if write_frame(&mut wr, &req).is_err() {
                        break;
                    }
                }
                Err(e) => eprintln!("hyprbeam pipe: bad request: {e}"),
            }
        }
        std::process::exit(0);
    });
    loop {
        match read_frame::<_, Response>(&mut rd) {
            Ok(resp) => pipe_out(&resp)?,
            Err(e) => {
                pipe_out(&Response::Error {
                    message: format!("daemon connection lost: {e}"),
                })?;
                std::process::exit(1);
            }
        }
    }
}

fn pipe_out(resp: &Response) -> Result<()> {
    let mut out = std::io::stdout().lock();
    serde_json::to_writer(&mut out, resp)?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
}

fn cmd_bench(args: &[String]) -> Result<()> {
    let (mut iters, mut text) = (200usize, String::from("firefox"));
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-n" => iters = it.next().context("-n needs a value")?.parse()?,
            _ => text = a.clone(),
        }
    }
    let prefixes: Vec<String> = (0..=text.chars().count())
        .map(|n| text.chars().take(n).collect())
        .collect();
    let mut c = Client::connect()?;
    // Warm up.
    for p in &prefixes {
        c.query(p, DEFAULT_LIMIT, |_, _| {})?;
    }

    let (mut first, mut last) = (Vec::new(), Vec::new());
    for _ in 0..iters {
        for p in &prefixes {
            let t = Instant::now();
            let mut f = None;
            c.query(p, DEFAULT_LIMIT, |_, _| {
                f.get_or_insert_with(|| t.elapsed());
            })?;
            first.push(f.unwrap_or_default());
            last.push(t.elapsed());
        }
    }
    report("first frame", &mut first);
    report("complete   ", &mut last);
    Ok(())
}

fn report(label: &str, v: &mut [Duration]) {
    v.sort_unstable();
    let p = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize];
    println!(
        "{label}  n={}  p50={:?}  p90={:?}  p99={:?}  max={:?}",
        v.len(),
        p(0.5),
        p(0.9),
        p(0.99),
        v[v.len() - 1]
    );
}
