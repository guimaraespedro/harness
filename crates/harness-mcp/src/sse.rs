//! The older MCP "HTTP with Server-Sent Events" transport, which rmcp no longer ships a
//! client for: GET the SSE URL, wait for the `endpoint` event, POST requests to that
//! endpoint and read answers from the event stream.

use futures::StreamExt;
use rmcp::service::{RoleClient, RxJsonRpcMessage, TxJsonRpcMessage};
use rmcp::transport::Transport;
use std::collections::BTreeMap;
use std::future::Future;
use tokio::sync::mpsc;

#[derive(Debug)]
pub enum SseError {
    /// 401 / 403: the server wants a login.
    AuthRequired(u16),
    Status(u16),
    Http(reqwest::Error),
    BadHeader(String),
    BadEndpoint(String),
    /// The stream ended before announcing where to send requests.
    NoEndpoint,
    Encode(serde_json::Error),
}

impl std::fmt::Display for SseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SseError::AuthRequired(s) => write!(f, "HTTP {s} (Auth required)"),
            SseError::Status(s) => {
                let reason = reqwest::StatusCode::from_u16(*s)
                    .ok()
                    .and_then(|c| c.canonical_reason())
                    .unwrap_or("");
                write!(f, "HTTP {s} {reason}")
            }
            SseError::Http(e) => write!(f, "{e}"),
            SseError::BadHeader(h) => write!(f, "header `{h}` isn't valid"),
            SseError::BadEndpoint(e) => write!(f, "the server sent a bad endpoint: {e}"),
            SseError::NoEndpoint => write!(
                f,
                "the event stream ended before it said where to send requests"
            ),
            SseError::Encode(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for SseError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            SseError::Http(e) => Some(e),
            _ => None,
        }
    }
}

fn check_status(status: reqwest::StatusCode) -> Result<(), SseError> {
    match status.as_u16() {
        401 | 403 => Err(SseError::AuthRequired(status.as_u16())),
        _ if status.is_success() => Ok(()),
        s => Err(SseError::Status(s)),
    }
}

pub struct SseTransport {
    client: reqwest::Client,
    endpoint: reqwest::Url,
    headers: reqwest::header::HeaderMap,
    rx: mpsc::Receiver<RxJsonRpcMessage<RoleClient>>,
    reader: tokio::task::JoinHandle<()>,
}

impl SseTransport {
    pub async fn connect(
        client: reqwest::Client,
        url: &str,
        headers: &BTreeMap<String, String>,
    ) -> Result<Self, SseError> {
        let mut map = reqwest::header::HeaderMap::new();
        for (k, v) in headers {
            match (
                reqwest::header::HeaderName::from_bytes(k.as_bytes()),
                reqwest::header::HeaderValue::from_str(v),
            ) {
                (Ok(n), Ok(v)) => {
                    map.insert(n, v);
                }
                _ => return Err(SseError::BadHeader(k.clone())),
            }
        }
        let resp = client
            .get(url)
            .headers(map.clone())
            .header(reqwest::header::ACCEPT, "text/event-stream")
            .send()
            .await
            .map_err(SseError::Http)?;
        check_status(resp.status())?;
        let base = resp.url().clone();
        let mut body = resp.bytes_stream();
        let mut parser = EventParser::default();
        let mut early = Vec::new();
        let endpoint = 'found: loop {
            let chunk = match body.next().await {
                Some(c) => c.map_err(SseError::Http)?,
                None => return Err(SseError::NoEndpoint),
            };
            let mut events = parser.push(&chunk).into_iter();
            while let Some(ev) = events.by_ref().next() {
                if ev.event == "endpoint" {
                    early.extend(events);
                    let ep = base
                        .join(ev.data.trim())
                        .map_err(|e| SseError::BadEndpoint(e.to_string()))?;
                    break 'found ep;
                }
                early.push(ev);
            }
        };
        let (tx, rx) = mpsc::channel(64);
        let reader = tokio::spawn(async move {
            let forward = |ev: Event| {
                if ev.event != "message" && !ev.event.is_empty() {
                    return None;
                }
                serde_json::from_str::<RxJsonRpcMessage<RoleClient>>(&ev.data).ok()
            };
            for ev in early {
                if let Some(m) = forward(ev) {
                    if tx.send(m).await.is_err() {
                        return;
                    }
                }
            }
            while let Some(Ok(chunk)) = body.next().await {
                for ev in parser.push(&chunk) {
                    if let Some(m) = forward(ev) {
                        if tx.send(m).await.is_err() {
                            return;
                        }
                    }
                }
            }
        });
        Ok(Self {
            client,
            endpoint,
            headers: map,
            rx,
            reader,
        })
    }
}

impl Drop for SseTransport {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

impl Transport<RoleClient> for SseTransport {
    type Error = SseError;

    fn send(
        &mut self,
        item: TxJsonRpcMessage<RoleClient>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send + 'static {
        let client = self.client.clone();
        let url = self.endpoint.clone();
        let headers = self.headers.clone();
        async move {
            let body = serde_json::to_vec(&item).map_err(SseError::Encode)?;
            let resp = client
                .post(url)
                .headers(headers)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body)
                .send()
                .await
                .map_err(SseError::Http)?;
            check_status(resp.status())
        }
    }

    fn receive(&mut self) -> impl Future<Output = Option<RxJsonRpcMessage<RoleClient>>> + Send {
        self.rx.recv()
    }

    async fn close(&mut self) -> Result<(), Self::Error> {
        self.reader.abort();
        Ok(())
    }
}

#[derive(Debug, Default, PartialEq)]
struct Event {
    event: String,
    data: String,
}

/// Splits a byte stream into server-sent events.
#[derive(Default)]
struct EventParser {
    buf: Vec<u8>,
}

impl EventParser {
    fn push(&mut self, bytes: &[u8]) -> Vec<Event> {
        self.buf.extend(bytes.iter().filter(|&&b| b != b'\r'));
        let mut out = Vec::new();
        while let Some(end) = self.buf.windows(2).position(|w| w == b"\n\n") {
            let block: Vec<u8> = self.buf.drain(..end + 2).collect();
            let text = String::from_utf8_lossy(&block);
            let mut ev = Event::default();
            let mut data = Vec::new();
            for line in text.lines() {
                let (field, value) = line.split_once(':').unwrap_or((line, ""));
                let value = value.strip_prefix(' ').unwrap_or(value);
                match field {
                    "event" => ev.event = value.to_string(),
                    "data" => data.push(value),
                    _ => {}
                }
            }
            if !data.is_empty() || !ev.event.is_empty() {
                ev.data = data.join("\n");
                out.push(ev);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_events_split_across_chunks() {
        let mut p = EventParser::default();
        assert!(p.push(b"event: endpoint\r\nda").is_empty());
        let evs = p.push(b"ta: /messages?s=1\r\n\r\n: comment\n\ndata: {\"a\":\ndata: 1}\n\n");
        assert_eq!(
            evs,
            [
                Event {
                    event: "endpoint".into(),
                    data: "/messages?s=1".into()
                },
                Event {
                    event: String::new(),
                    data: "{\"a\":\n1}".into()
                },
            ]
        );
    }
}
