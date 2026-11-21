//! hyprbeam wire protocol.
//!
//! Transport: a Unix stream socket (see [`socket_path`]). Every message is a
//! frame of a 4-byte big-endian length followed by a MessagePack payload
//! (encoded with field names, so it is self-describing).
//!
//! The client sends [`Request`]s, the daemon answers with [`Response`]s.
//! A `Query` may yield several `Results` frames for the same `id`: each one
//! *replaces* the previous list, and the last one has `done == true`.
//! Sending a new `Query` cancels any in-flight one on the same connection.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::path::PathBuf;

/// Upper bound on a single frame, protects both sides from garbage input.
pub const MAX_FRAME: usize = 16 * 1024 * 1024;

pub const DEFAULT_LIMIT: u32 = 50;

fn default_limit() -> u32 {
    DEFAULT_LIMIT
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    /// Search. `id` is chosen by the client and echoed in `Results`.
    Query {
        id: u64,
        text: String,
        #[serde(default = "default_limit")]
        limit: u32,
    },
    /// Run an item (or one of its secondary actions).
    Activate {
        item: String,
        #[serde(default)]
        action: Option<String>,
    },
    /// Rescan indexes and plugin manifests.
    Reload,
    Ping,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    Results {
        id: u64,
        items: Vec<Item>,
        done: bool,
    },
    Activated {
        item: String,
    },
    Reloaded,
    Pong,
    Error {
        message: String,
    },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Item {
    /// Globally unique, stable id: `<provider>:<key>`. Pass it back to `Activate`.
    pub id: String,
    pub provider: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    /// Freedesktop icon name or absolute path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default)]
    pub score: f32,
    /// Char (not byte) indices into `title` that matched the query, sorted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub highlights: Vec<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<Action>,
    /// Provider-specific details for frontends, e.g. `kind: browser-tab` with the tab's ids.
    /// Frontends that recognise a `kind` may handle the item themselves instead of `Activate`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub data: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Action {
    pub id: String,
    pub title: String,
}

/// `$HYPRBEAM_SOCKET`, else `$XDG_RUNTIME_DIR/hyprbeam.sock`.
pub fn socket_path() -> PathBuf {
    if let Some(p) = std::env::var_os("HYPRBEAM_SOCKET") {
        return p.into();
    }
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    dir.join("hyprbeam.sock")
}

pub fn encode<T: Serialize>(msg: &T) -> io::Result<Vec<u8>> {
    let mut buf = vec![0u8; 4];
    rmp_serde::encode::write_named(&mut buf, msg)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let len = (buf.len() - 4) as u32;
    buf[..4].copy_from_slice(&len.to_be_bytes());
    Ok(buf)
}

pub fn decode<'a, T: Deserialize<'a>>(payload: &'a [u8]) -> io::Result<T> {
    rmp_serde::from_slice(payload).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn check_len(len: usize) -> io::Result<()> {
    if len > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "frame too large",
        ));
    }
    Ok(())
}

/// Blocking frame I/O.
pub fn write_frame<W: Write, T: Serialize>(w: &mut W, msg: &T) -> io::Result<()> {
    w.write_all(&encode(msg)?)?;
    w.flush()
}

pub fn read_frame<R: Read, T: for<'a> Deserialize<'a>>(r: &mut R) -> io::Result<T> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len) as usize;
    check_len(len)?;
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf)?;
    decode(&buf)
}

#[cfg(feature = "tokio")]
pub mod aio {
    use super::*;
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

    pub async fn write_frame<W: AsyncWrite + Unpin, T: Serialize>(
        w: &mut W,
        msg: &T,
    ) -> io::Result<()> {
        w.write_all(&encode(msg)?).await
    }

    /// Returns `Ok(None)` on clean EOF.
    pub async fn read_frame<R: AsyncRead + Unpin, T: for<'a> Deserialize<'a>>(
        r: &mut R,
    ) -> io::Result<Option<T>> {
        let mut len = [0u8; 4];
        match r.read_exact(&mut len).await {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(e),
        }
        let len = u32::from_be_bytes(len) as usize;
        check_len(len)?;
        let mut buf = vec![0u8; len];
        r.read_exact(&mut buf).await?;
        decode(&buf).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let req = Request::Query {
            id: 7,
            text: "fire".into(),
            limit: 10,
        };
        let bytes = encode(&req).unwrap();
        let back: Request = read_frame(&mut &bytes[..]).unwrap();
        assert_eq!(req, back);

        let resp = Response::Results {
            id: 7,
            done: true,
            items: vec![Item {
                id: "apps:x".into(),
                title: "X".into(),
                ..Default::default()
            }],
        };
        let bytes = encode(&resp).unwrap();
        let back: Response = read_frame(&mut &bytes[..]).unwrap();
        assert_eq!(resp, back);
    }
}
