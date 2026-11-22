//! Default icons for plugin results, bundled as SVGs.
//!
//! Frontends take an absolute path as an icon file and anything else as a theme icon name,
//! and a missing theme icon renders as a placeholder. So plugins return paths to these files,
//! which look the same under any icon theme. They're written once to
//! `$XDG_CACHE_HOME/hyprbeam/icons/`.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

macro_rules! icons {
    ($($name:literal),* $(,)?) => {
        const ICONS: &[(&str, &str)] = &[$(($name, include_str!(concat!("../assets/", $name, ".svg")))),*];
    };
}

icons!("file", "document", "pdf", "spreadsheet", "presentation", "archive", "code", "audio", "image", "video", "folder", "webpage");

/// `$XDG_CACHE_HOME/hyprbeam`, else `~/.cache/hyprbeam`.
pub fn cache_dir() -> PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("hyprbeam")
}

/// Write the bundled icons into `dir`, replacing any that are missing or out of date.
fn install(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    for (name, svg) in ICONS {
        let path = dir.join(format!("{name}.svg"));
        if std::fs::read(&path).ok().as_deref() != Some(svg.as_bytes()) {
            let tmp = dir.join(format!(".{name}.svg.{}", std::process::id()));
            std::fs::write(&tmp, svg)?;
            std::fs::rename(&tmp, &path)?;
        }
    }
    Ok(())
}

fn icon_dir() -> Option<&'static Path> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = cache_dir().join("icons");
        install(&dir).map_err(|e| eprintln!("icons: writing {}: {e}", dir.display())).ok().map(|()| dir)
    })
    .as_deref()
}

/// Icon for `kind` (one of the bundled names): an absolute SVG path, or a theme icon name
/// if the cache directory isn't writable.
pub fn path(kind: &str) -> String {
    match icon_dir() {
        Some(dir) => dir.join(format!("{kind}.svg")).to_string_lossy().into_owned(),
        None => theme_name(kind).to_owned(),
    }
}

fn theme_name(kind: &str) -> &'static str {
    match kind {
        "folder" => "folder",
        "image" => "image-x-generic",
        "video" => "video-x-generic",
        "audio" => "audio-x-generic",
        "pdf" => "application-pdf",
        "document" => "x-office-document",
        "spreadsheet" => "x-office-spreadsheet",
        "presentation" => "x-office-presentation",
        "archive" => "package-x-generic",
        "webpage" => "text-html",
        _ => "text-x-generic",
    }
}

/// Which bundled icon suits a file name.
pub fn kind_for_file(name: &str, is_dir: bool) -> &'static str {
    if is_dir {
        return "folder";
    }
    let Some((_, ext)) = name.rsplit_once('.') else { return "file" };
    match ext.to_ascii_lowercase().as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "avif" | "heic" | "tif" | "tiff" | "ico" | "xcf" | "psd" => "image",
        "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" | "flv" | "wmv" => "video",
        "mp3" | "flac" | "ogg" | "opus" | "wav" | "m4a" | "aac" => "audio",
        "pdf" => "pdf",
        "doc" | "docx" | "odt" | "rtf" | "txt" | "md" | "epub" => "document",
        "xls" | "xlsx" | "ods" | "csv" | "tsv" => "spreadsheet",
        "ppt" | "pptx" | "odp" => "presentation",
        "zip" | "tar" | "gz" | "xz" | "bz2" | "zst" | "7z" | "rar" | "iso" | "deb" | "rpm" | "apk" | "appimage" => "archive",
        "rs" | "py" | "js" | "ts" | "c" | "h" | "cpp" | "go" | "java" | "sh" | "html" | "css" | "json" | "toml" | "yaml" | "yml" | "xml" | "qml" | "lua" => "code",
        _ => "file",
    }
}

/// Icon path for a file name.
pub fn path_for_file(name: &str, is_dir: bool) -> String {
    path(kind_for_file(name, is_dir))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(kind_for_file("a.PDF", false), "pdf");
        assert_eq!(kind_for_file("Makefile", false), "file");
        assert_eq!(kind_for_file("x.d", true), "folder");
        assert_eq!(kind_for_file("clip.mkv", false), "video");
    }

    #[test]
    fn installs_valid_svgs() {
        let dir = std::env::temp_dir().join(format!("hb-icons-{}", std::process::id()));
        install(&dir).unwrap();
        install(&dir).unwrap(); // idempotent
        for (name, svg) in ICONS {
            assert!(svg.starts_with("<svg") && svg.trim_end().ends_with("</svg>"), "{name}");
            assert!(dir.join(format!("{name}.svg")).is_file());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
