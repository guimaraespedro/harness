//! The attach bridge: one live attach stream between the daemon and the terminal view.
//! The session's replayed scrollback and screen, then its live output, go to `on_data`;
//! keys typed in the view go back with [`Bridge::write`].

use harness_client::Client;
use harness_core::SessionInfo;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;

pub struct Bridge {
    id: String,
    stream: UnixStream,
    input: mpsc::Sender<Vec<u8>>,
    /// Set when we close it on purpose (switching sessions): no "ended" callback then.
    closing: Arc<AtomicBool>,
}

impl Bridge {
    /// Attach to session `id` at `cols` x `rows` (resuming it with `env` if it isn't
    /// running). `on_data` gets the output in order; `on_end` runs once if the stream ends
    /// by itself (the session exited, was killed, or the daemon went away).
    pub fn open(
        client: &Client,
        id: &str,
        (cols, rows): (u16, u16),
        env: BTreeMap<String, String>,
        mut on_data: impl FnMut(Vec<u8>) + Send + 'static,
        on_end: impl FnOnce() + Send + 'static,
    ) -> anyhow::Result<(Bridge, SessionInfo)> {
        // Quiet: the app shows notifications for other sessions itself; no bells slipped
        // into this one's output.
        let (stream, session) = client.open_attach(id, cols, rows, env, true)?;
        let mut reader = stream.try_clone()?;
        let mut writer = stream.try_clone()?;
        let closing = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel::<Vec<u8>>();

        let stop = Arc::clone(&closing);
        std::thread::Builder::new()
            .name(format!("attach-read-{}", session.id))
            .spawn(move || {
                let mut buf = vec![0u8; 64 * 1024];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => on_data(buf[..n].to_vec()),
                    }
                }
                if !stop.load(Ordering::SeqCst) {
                    on_end();
                }
            })?;
        std::thread::Builder::new()
            .name(format!("attach-write-{}", session.id))
            .spawn(move || {
                while let Ok(bytes) = rx.recv() {
                    if writer.write_all(&bytes).is_err() {
                        break;
                    }
                }
            })?;
        Ok((
            Bridge {
                id: session.id.clone(),
                stream,
                input: tx,
                closing,
            },
            session,
        ))
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// Type `bytes` into the session (in order, without blocking the caller).
    pub fn write(&self, bytes: Vec<u8>) {
        let _ = self.input.send(bytes);
    }
}

impl Drop for Bridge {
    /// Detach: the session keeps running.
    fn drop(&mut self) {
        self.closing.store(true, Ordering::SeqCst);
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}
