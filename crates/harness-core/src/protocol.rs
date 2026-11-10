//! Daemon ⇄ client protocol: newline-delimited JSON over a Unix socket.
//!
//! Every connection starts with one [`Request`] line and gets one [`Response`] line.
//! After a successful `Attach`, the connection switches to a raw byte stream in both
//! directions: bytes from the client are typed into the agent, bytes from the daemon are
//! the agent's terminal output. Resizes for an attached session are sent on a separate
//! connection as a `Resize` request.

use crate::session::SessionInfo;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    Ping,
    New {
        tool: String,
        #[serde(default)]
        args: Vec<String>,
        cwd: PathBuf,
        #[serde(default)]
        name: Option<String>,
        /// The client's environment; the agent is started with it.
        #[serde(default)]
        env: BTreeMap<String, String>,
        cols: u16,
        rows: u16,
    },
    List,
    Attach {
        id: String,
        cols: u16,
        rows: u16,
    },
    Resize {
        id: String,
        cols: u16,
        rows: u16,
    },
    Kill {
        id: String,
    },
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    Pong {
        version: String,
        pid: u32,
    },
    Created {
        session: SessionInfo,
    },
    Sessions {
        sessions: Vec<SessionInfo>,
    },
    /// Sent right before the connection switches to raw attach mode.
    Attached {
        session: SessionInfo,
    },
    Ok,
    Error {
        message: String,
    },
}

/// Encode a message as one JSON line (with trailing newline).
pub fn encode_line<T: Serialize>(msg: &T) -> anyhow::Result<Vec<u8>> {
    let mut v = serde_json::to_vec(msg)?;
    v.push(b'\n');
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_roundtrip() {
        let r = Request::Attach {
            id: "abc".into(),
            cols: 80,
            rows: 24,
        };
        let line = encode_line(&r).unwrap();
        assert_eq!(*line.last().unwrap(), b'\n');
        let back: Request = serde_json::from_slice(&line).unwrap();
        assert!(matches!(back, Request::Attach { id, cols: 80, rows: 24 } if id == "abc"));
    }
}
