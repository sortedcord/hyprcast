//! Minimal freedesktop `.desktop` parser (Desktop Entry Spec 1.5), only the
//! parts a launcher needs.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default)]
pub struct DesktopEntry {
    /// Desktop file id, e.g. `org.mozilla.firefox.desktop`.
    pub id: String,
    pub path: PathBuf,
    pub name: String,
    pub generic_name: Option<String>,
    pub comment: Option<String>,
    pub keywords: Vec<String>,
    pub exec: String,
    pub icon: Option<String>,
    pub terminal: bool,
    pub working_dir: Option<String>,
    pub actions: Vec<DesktopAction>,
}

#[derive(Debug, Clone, Default)]
pub struct DesktopAction {
    pub id: String,
    pub name: String,
    pub exec: String,
}

/// Preferred locale from `LC_ALL` / `LC_MESSAGES` / `LANG`, as (lang, country).
#[derive(Debug, Clone, Default)]
pub struct Locale {
    lang: Option<String>,
    country: Option<String>,
}

impl Locale {
    pub fn from_env() -> Self {
        let raw = ["LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .filter_map(|k| std::env::var(k).ok())
            .find(|v| !v.is_empty())
            .unwrap_or_default();
        let base = raw.split(['.', '@']).next().unwrap_or("");
        if base.is_empty() || base == "C" || base == "POSIX" {
            return Self::default();
        }
        let mut it = base.splitn(2, '_');
        Self {
            lang: it.next().map(str::to_owned),
            country: it.next().map(str::to_owned),
        }
    }

    /// 0 = unlocalized, higher = better, None = other locale.
    fn rank(&self, tag: Option<&str>) -> Option<u8> {
        let Some(tag) = tag else { return Some(0) };
        let tag = tag.split(['.', '@']).next().unwrap_or(tag);
        let (l, c) = match tag.split_once('_') {
            Some((l, c)) => (l, Some(c)),
            None => (tag, None),
        };
        if self.lang.as_deref() != Some(l) {
            return None;
        }
        match c {
            None => Some(1),
            Some(c) if self.country.as_deref() == Some(c) => Some(2),
            Some(_) => None,
        }
    }
}

fn unescape(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let mut chars = v.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some(o) => {
                out.push('\\');
                out.push(o);
            }
            None => out.push('\\'),
        }
    }
    // Only `\\` remains to resolve; `\;` is kept for list splitting.
    out.replace("\\\\", "\\")
}

fn split_list(v: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = v.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&';') => {
                cur.push(';');
                chars.next();
            }
            ';' => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// A localizable string value: keeps the best-ranked candidate seen so far.
#[derive(Default)]
struct Loc(Option<(u8, String)>);

impl Loc {
    fn offer(&mut self, rank: u8, v: &str) {
        if self.0.as_ref().is_none_or(|(r, _)| rank >= *r) {
            self.0 = Some((rank, v.to_owned()));
        }
    }
    fn get(self) -> Option<String> {
        self.0.map(|(_, v)| v)
    }
}

#[derive(Default)]
struct Raw {
    typ: String,
    name: Loc,
    generic: Loc,
    comment: Loc,
    keywords: Loc,
    exec: Option<String>,
    try_exec: Option<String>,
    icon: Option<String>,
    no_display: bool,
    hidden: bool,
    terminal: bool,
    path: Option<String>,
    only_show_in: Option<String>,
    not_show_in: Option<String>,
    action_ids: Vec<String>,
}

pub enum Parsed {
    /// Show this entry.
    Entry(Box<DesktopEntry>),
    /// Valid file that must not be shown, but still masks lower-priority files with the same id.
    Hidden,
    /// Not an application / unparsable.
    Invalid,
}

pub fn parse(
    id: String,
    path: PathBuf,
    content: &str,
    locale: &Locale,
    desktops: &[String],
) -> Parsed {
    let mut raw = Raw::default();
    let mut actions: Vec<(String, Loc, Option<String>)> = Vec::new();
    // 0 = other group, 1 = [Desktop Entry], 2 = [Desktop Action x] (last in `actions`)
    let mut section = 0u8;

    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(group) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = if group == "Desktop Entry" {
                1
            } else if let Some(a) = group.strip_prefix("Desktop Action ") {
                actions.push((a.to_owned(), Loc::default(), None));
                2
            } else {
                0
            };
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let (k, v) = (k.trim(), v.trim());
        let (key, tag) = match k.split_once('[') {
            Some((b, rest)) => (b, rest.strip_suffix(']')),
            None => (k, None),
        };
        let Some(rank) = locale.rank(tag) else {
            continue;
        };
        let unloc = tag.is_none();

        match section {
            1 => match key {
                "Type" if unloc => raw.typ = v.to_owned(),
                "Name" => raw.name.offer(rank, v),
                "GenericName" => raw.generic.offer(rank, v),
                "Comment" => raw.comment.offer(rank, v),
                "Keywords" => raw.keywords.offer(rank, v),
                "Exec" if unloc => raw.exec = Some(v.to_owned()),
                "TryExec" if unloc => raw.try_exec = Some(v.to_owned()),
                "Icon" if unloc => raw.icon = Some(v.to_owned()),
                "NoDisplay" if unloc => raw.no_display = v == "true",
                "Hidden" if unloc => raw.hidden = v == "true",
                "Terminal" if unloc => raw.terminal = v == "true",
                "Path" if unloc => raw.path = Some(v.to_owned()),
                "OnlyShowIn" if unloc => raw.only_show_in = Some(v.to_owned()),
                "NotShowIn" if unloc => raw.not_show_in = Some(v.to_owned()),
                "Actions" if unloc => raw.action_ids = split_list(v),
                _ => {}
            },
            2 => {
                let a = actions.last_mut().expect("action section");
                match key {
                    "Name" => a.1.offer(rank, v),
                    "Exec" if unloc => a.2 = Some(v.to_owned()),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    if raw.typ != "Application" {
        return Parsed::Invalid;
    }
    if raw.hidden || raw.no_display {
        return Parsed::Hidden;
    }
    let in_list = |l: &str| {
        split_list(l)
            .iter()
            .any(|d| desktops.iter().any(|c| c.eq_ignore_ascii_case(d)))
    };
    if raw.only_show_in.as_deref().is_some_and(|l| !in_list(l))
        || raw.not_show_in.as_deref().is_some_and(in_list)
    {
        return Parsed::Hidden;
    }
    if raw
        .try_exec
        .as_deref()
        .is_some_and(|t| !exec_exists(&unescape(t)))
    {
        return Parsed::Hidden;
    }
    let (Some(name), Some(exec)) = (raw.name.get(), raw.exec) else {
        return Parsed::Invalid;
    };

    let actions = actions
        .into_iter()
        .filter(|(id, _, _)| raw.action_ids.contains(id))
        .filter_map(|(id, name, exec)| {
            Some(DesktopAction {
                id,
                name: unescape(&name.get()?),
                exec: unescape(&exec?),
            })
        })
        .collect();

    Parsed::Entry(Box::new(DesktopEntry {
        id,
        path,
        name: unescape(&name),
        generic_name: raw.generic.get().map(|s| unescape(&s)),
        comment: raw.comment.get().map(|s| unescape(&s)),
        keywords: raw
            .keywords
            .get()
            .map(|s| split_list(&unescape(&s)))
            .unwrap_or_default(),
        exec: unescape(&exec),
        icon: raw.icon.map(|s| unescape(&s)),
        terminal: raw.terminal,
        working_dir: raw.path.map(|s| unescape(&s)),
        actions,
    }))
}

fn exec_exists(prog: &str) -> bool {
    if prog.contains('/') {
        return Path::new(prog).exists();
    }
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(prog).exists()))
}

/// `$XDG_DATA_HOME/applications` followed by each `$XDG_DATA_DIRS/applications`, highest priority first.
pub fn application_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        Some(d) => dirs.push(PathBuf::from(d)),
        None => dirs.extend(home.map(|h| h.join(".local/share"))),
    }
    let data_dirs = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    dirs.extend(
        data_dirs
            .split(':')
            .filter(|s| !s.is_empty())
            .map(PathBuf::from),
    );
    let mut seen = HashSet::new();
    dirs.into_iter()
        .map(|d| d.join("applications"))
        .filter(|d| seen.insert(d.clone()))
        .collect()
}

pub fn current_desktops() -> Vec<String> {
    std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .split(':')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Scan all application dirs. Earlier dirs win for duplicate ids.
pub fn scan() -> Vec<DesktopEntry> {
    let locale = Locale::from_env();
    let desktops = current_desktops();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for dir in application_dirs() {
        walk(&dir, &dir, &mut |id, path| {
            if !seen.insert(id.clone()) {
                return;
            }
            let Ok(content) = std::fs::read_to_string(&path) else {
                return;
            };
            if let Parsed::Entry(e) = parse(id, path, &content, &locale, &desktops) {
                out.push(*e);
            }
        });
    }
    out
}

fn walk(root: &Path, dir: &Path, f: &mut dyn FnMut(String, PathBuf)) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for ent in rd.flatten() {
        let path = ent.path();
        let Ok(ft) = ent.file_type() else { continue };
        if ft.is_dir() || (ft.is_symlink() && path.is_dir()) {
            walk(root, &path, f);
        } else if path.extension().is_some_and(|e| e == "desktop") {
            let Ok(rel) = path.strip_prefix(root) else {
                continue;
            };
            let id = rel.to_string_lossy().replace('/', "-");
            f(id, path);
        }
    }
}

/// Split an `Exec` value into argv and expand field codes.
pub fn exec_argv(exec: &str, entry: &DesktopEntry) -> Vec<String> {
    let mut argv = Vec::new();
    for tok in tokenize(exec) {
        match tok.as_str() {
            "%f" | "%F" | "%u" | "%U" | "%d" | "%D" | "%n" | "%N" | "%v" | "%m" => {}
            "%i" => {
                if let Some(icon) = &entry.icon {
                    argv.push("--icon".into());
                    argv.push(icon.clone());
                }
            }
            _ => {
                let mut s = String::with_capacity(tok.len());
                let mut chars = tok.chars();
                while let Some(c) = chars.next() {
                    if c != '%' {
                        s.push(c);
                        continue;
                    }
                    match chars.next() {
                        Some('%') => s.push('%'),
                        Some('c') => s.push_str(&entry.name),
                        Some('k') => s.push_str(&entry.path.to_string_lossy()),
                        _ => {}
                    }
                }
                argv.push(s);
            }
        }
    }
    argv
}

fn tokenize(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_tok = false;
    let mut quoted = false;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                in_tok = true;
            }
            '\\' if quoted => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            c if c.is_whitespace() && !quoted => {
                if in_tok {
                    out.push(std::mem::take(&mut cur));
                    in_tok = false;
                }
            }
            c => {
                cur.push(c);
                in_tok = true;
            }
        }
    }
    if in_tok {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIREFOX: &str = r#"
[Desktop Entry]
Type=Application
Name=Firefox
Name[de]=Feuerfuchs
GenericName=Web Browser
Keywords=web;browser\;x;internet;
Exec=/usr/lib/firefox/firefox %u
Icon=firefox
Actions=new-window;private;

[Desktop Action new-window]
Name=New Window
Exec=/usr/lib/firefox/firefox --new-window %u

[Desktop Action private]
Name=New Private Window
Exec=/usr/lib/firefox/firefox --private-window "%u"
"#;

    fn parse_ok(s: &str, loc: Locale) -> DesktopEntry {
        match parse("f.desktop".into(), "/x/f.desktop".into(), s, &loc, &[]) {
            Parsed::Entry(e) => *e,
            _ => panic!("not an entry"),
        }
    }

    #[test]
    fn parses_entry() {
        let e = parse_ok(FIREFOX, Locale::default());
        assert_eq!(e.name, "Firefox");
        assert_eq!(e.keywords, ["web", "browser;x", "internet"]);
        assert_eq!(e.actions.len(), 2);
        assert_eq!(exec_argv(&e.exec, &e), ["/usr/lib/firefox/firefox"]);
        assert_eq!(
            exec_argv(&e.actions[1].exec, &e),
            ["/usr/lib/firefox/firefox", "--private-window"]
        );
    }

    #[test]
    fn localized() {
        let loc = Locale {
            lang: Some("de".into()),
            country: Some("DE".into()),
        };
        assert_eq!(parse_ok(FIREFOX, loc).name, "Feuerfuchs");
    }

    #[test]
    fn tokenizer() {
        assert_eq!(
            tokenize(r#"sh -c "echo \"hi there\"" %F"#),
            ["sh", "-c", "echo \"hi there\"", "%F"]
        );
        assert_eq!(tokenize(r#"a "" b"#), ["a", "", "b"]);
    }

    #[test]
    fn hidden() {
        let s = "[Desktop Entry]\nType=Application\nName=X\nExec=x\nNoDisplay=true\n";
        assert!(matches!(
            parse("x".into(), "x".into(), s, &Locale::default(), &[]),
            Parsed::Hidden
        ));
        let s = "[Desktop Entry]\nType=Application\nName=X\nExec=x\nOnlyShowIn=GNOME;\n";
        assert!(matches!(
            parse(
                "x".into(),
                "x".into(),
                s,
                &Locale::default(),
                &["niri".into()]
            ),
            Parsed::Hidden
        ));
    }
}
