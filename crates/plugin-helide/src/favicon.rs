//! Favicons, cached per domain as `$XDG_CACHE_HOME/hyprbeam/favicons/<host>.png`.
//!
//! The browser keeps favicons in the profile's `Favicons` database. Hosts whose icon isn't
//! cached yet are copied out of it, so a search never reads the database. Without one,
//! Island Tabs' own per-host cache (`~/.cache/island-tabs/<host>.png`) is used, and then the
//! bundled default icon (see `default_icon`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use rusqlite::{Connection, OpenFlags};

use crate::index::Entry;

/// Re-extract an icon from the browser's database after this long.
const MAX_AGE: Duration = Duration::from_secs(30 * 86_400);
const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";

/// Cache key for a page: its host, if it is a web page that can have a favicon of its own.
/// `https://User@Docs.Example.com:8080/a` -> `docs.example.com`. IPv6 hosts and anything with
/// characters unsafe in a file name give `None`.
pub fn host_key(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    if !matches!(scheme, "http" | "https") {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = authority.split(':').next()?.to_ascii_lowercase();
    let ok = !host.is_empty()
        && !host.starts_with('.')
        && !host.contains("..")
        && host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-');
    ok.then_some(host)
}

fn favicon_dir() -> PathBuf {
    hyprbeam_icons::cache_dir().join("favicons")
}

fn island_tabs_dir() -> PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("island-tabs")
}

fn is_fresh(path: &Path) -> bool {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .is_ok_and(|t| SystemTime::now().duration_since(t).unwrap_or_default() < MAX_AGE)
}

/// Fill in `icon` for entries that don't have one, copying icons out of the browser's
/// `Favicons` database into the cache as needed.
pub fn apply(profile: &Path, entries: &mut [Entry]) {
    let dir = favicon_dir();
    let tabs_dir = island_tabs_dir();
    let have_dir = std::fs::create_dir_all(&dir).is_ok();

    // One lookup per host, not per entry (history has many pages per host).
    let mut resolved: HashMap<String, Option<String>> = HashMap::new();
    let mut stale: HashSet<String> = HashSet::new();
    for e in entries.iter().filter(|e| e.icon.is_none()) {
        let Some(host) = host_key(&e.url) else { continue };
        if resolved.contains_key(&host) {
            continue;
        }
        let cached = dir.join(format!("{host}.png"));
        if have_dir && is_fresh(&cached) {
            resolved.insert(host, Some(cached.to_string_lossy().into_owned()));
        } else {
            stale.insert(host.clone());
            resolved.insert(host, None);
        }
    }

    if have_dir && !stale.is_empty() {
        match extract(profile, &stale, &dir) {
            Ok(n) => {
                if n > 0 {
                    eprintln!("helide: cached {n} favicons in {}", dir.display());
                }
            }
            Err(e) => eprintln!("helide: favicons: {e:#}"),
        }
    }
    for host in stale {
        let cached = dir.join(format!("{host}.png"));
        let tabs = tabs_dir.join(format!("{host}.png"));
        // An expired file still beats nothing when the database no longer has the icon.
        let found = [cached, tabs].into_iter().find(|p| p.is_file());
        resolved.insert(host, found.map(|p| p.to_string_lossy().into_owned()));
    }

    for e in entries.iter_mut().filter(|e| e.icon.is_none()) {
        e.icon = host_key(&e.url).and_then(|h| resolved.get(&h).cloned().flatten());
    }
}

/// Write `<host>.png` for each host that has an icon in the database. Returns how many.
fn extract(profile: &Path, hosts: &HashSet<String>, dir: &Path) -> anyhow::Result<usize> {
    let path = profile.join("Favicons");
    if !path.is_file() {
        return Ok(0);
    }
    // The browser holds a lock; `immutable` reads the file without taking locks.
    let uri = format!("file:{}?immutable=1", path.display());
    let db = Connection::open_with_flags(
        &uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;

    // host -> icon id. A page URL that maps to an icon names the host's icon.
    let mut icon_of: HashMap<String, i64> = HashMap::new();
    let mut stmt = db.prepare("SELECT page_url, icon_id FROM icon_mapping WHERE icon_id IS NOT NULL ORDER BY id")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
    for row in rows {
        let (url, id) = row?;
        if let Some(h) = host_key(&url).filter(|h| hosts.contains(h)) {
            icon_of.insert(h, id);
        }
    }

    // Largest bitmap (the browser stores 16 and 32 px).
    let mut bitmap = db.prepare("SELECT image_data FROM favicon_bitmaps WHERE icon_id = ?1 ORDER BY width DESC LIMIT 1")?;
    let mut written = 0;
    for (host, id) in icon_of {
        let Ok(Some(data)) = bitmap.query_row([id], |r| r.get::<_, Option<Vec<u8>>>(0)) else { continue };
        if !data.starts_with(PNG_MAGIC) {
            continue;
        }
        let tmp = dir.join(format!(".{host}.png.{}", std::process::id()));
        if std::fs::write(&tmp, &data).and_then(|()| std::fs::rename(&tmp, dir.join(format!("{host}.png")))).is_ok() {
            written += 1;
        } else {
            let _ = std::fs::remove_file(&tmp);
        }
    }
    Ok(written)
}

/// Icon when there is no favicon: a file icon for `file://` URLs, a page icon otherwise.
pub fn default_icon(url: &str) -> String {
    match url.strip_prefix("file://") {
        Some(path) => {
            let path = path.split(['?', '#']).next().unwrap_or(path);
            let name = path.trim_end_matches('/').rsplit('/').next().unwrap_or("");
            hyprbeam_icons::path_for_file(&percent_decode(name), path.ends_with('/'))
        }
        None => hyprbeam_icons::path("webpage"),
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| b.get(i + 1..i + 3)).flatten().and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
        match hex {
            Some(v) => {
                out.push(v);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::Source;

    #[test]
    fn host_keys() {
        assert_eq!(host_key("https://User@Docs.Example.com:8080/a?b#c").as_deref(), Some("docs.example.com"));
        assert_eq!(host_key("http://192.168.0.109:8006/#v1").as_deref(), Some("192.168.0.109"));
        assert_eq!(host_key("file:///home/u/a.pdf"), None);
        assert_eq!(host_key("https://[::1]/"), None);
        assert_eq!(host_key("https:///x"), None);
        assert_eq!(host_key("https://a/../b").as_deref(), Some("a"));
    }

    #[test]
    fn default_icons() {
        assert!(default_icon("https://x.org/").ends_with("webpage.svg"));
        assert!(default_icon("file:///home/u/Downloads/Initiate%20Summary%20(1).pdf").ends_with("pdf.svg"));
        assert!(default_icon("file:///home/u/Pictures/").ends_with("folder.svg"));
        assert!(default_icon("file:///home/u/notes").ends_with("file.svg"));
    }

    #[test]
    fn extracts_into_cache() {
        let root = std::env::temp_dir().join(format!("hb-fav-{}", std::process::id()));
        let profile = root.join("profile");
        let cache = root.join("cache");
        std::fs::create_dir_all(&profile).unwrap();
        std::env::set_var("XDG_CACHE_HOME", &cache);
        let png = [PNG_MAGIC, b"fake"].concat();
        {
            let db = Connection::open(profile.join("Favicons")).unwrap();
            db.execute_batch(
                "CREATE TABLE icon_mapping(id INTEGER PRIMARY KEY, page_url TEXT NOT NULL, icon_id INTEGER);
                 CREATE TABLE favicon_bitmaps(id INTEGER PRIMARY KEY, icon_id INTEGER NOT NULL, image_data BLOB, width INTEGER);
                 INSERT INTO icon_mapping(page_url, icon_id) VALUES ('https://x.org/a', 1), ('https://y.org/', 2);",
            )
            .unwrap();
            db.execute("INSERT INTO favicon_bitmaps(icon_id, image_data, width) VALUES (1, ?1, 16), (1, ?2, 32)", rusqlite::params![b"small", &png]).unwrap();
            db.execute("INSERT INTO favicon_bitmaps(icon_id, image_data, width) VALUES (2, ?1, 16)", rusqlite::params![b"not a png"]).unwrap();
        }
        let mk = |u: &str| Entry::new(Source::History, format!("u:{u}"), u.into(), "t".into(), String::new(), 1.0);
        let mut entries = vec![mk("https://x.org/other"), mk("https://y.org/"), mk("https://z.org/"), mk("file:///a")];
        apply(&profile, &mut entries);
        let got: Vec<_> = entries.iter().map(|e| e.icon.clone()).collect();
        let cached = cache.join("hyprbeam/favicons/x.org.png");
        assert_eq!(got[0].as_deref(), Some(cached.to_str().unwrap()));
        assert_eq!(std::fs::read(&cached).unwrap(), png); // the largest bitmap
        assert_eq!(got[1], None); // not a PNG
        assert_eq!(got[2], None);
        assert_eq!(got[3], None);
        std::fs::remove_dir_all(root).unwrap();
    }
}
