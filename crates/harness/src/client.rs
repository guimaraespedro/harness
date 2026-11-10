//! Talking to the daemon from short-lived client commands.

use harness_core::paths::Paths;
use harness_core::protocol::encode_line;
use harness_core::{Request, Response};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub struct Client {
    pub paths: Paths,
}

impl Client {
    pub fn new(paths: Paths) -> Self {
        Self { paths }
    }

    pub fn connect(&self) -> std::io::Result<UnixStream> {
        UnixStream::connect(self.paths.socket())
    }

    /// Connect, starting the daemon in the background first if it isn't running.
    pub fn connect_or_start(&self) -> anyhow::Result<UnixStream> {
        if let Ok(s) = self.connect() {
            return Ok(s);
        }
        self.paths.check_socket_path()?;
        let mut daemon = self.start_daemon()?;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match self.connect() {
                Ok(s) => return Ok(s),
                // Exit status 0 = another daemon won the race to start; keep connecting.
                Err(e) if matches!(daemon.try_wait(), Ok(Some(st)) if !st.success()) => {
                    anyhow::bail!(
                        "the harness daemon failed to start ({e}); see logs in {}",
                        self.paths.logs_dir().display()
                    )
                }
                Err(e) if Instant::now() > deadline => {
                    anyhow::bail!(
                        "the harness daemon did not start ({e}); see logs in {}",
                        self.paths.logs_dir().display()
                    )
                }
                Err(_) => std::thread::sleep(Duration::from_millis(25)),
            }
        }
    }

    /// Spawn `harness daemon` fully detached from this terminal (own session, no stdio), so
    /// closing the terminal window doesn't take it down.
    fn start_daemon(&self) -> anyhow::Result<std::process::Child> {
        let exe = std::env::current_exe()?;
        let mut cmd = Command::new(exe);
        cmd.arg("daemon")
            .env(harness_core::paths::HOME_ENV, &self.paths.home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .current_dir("/");
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok(cmd.spawn()?)
    }

    /// One request, one response. Starts the daemon if needed when `start` is true.
    pub fn request(&self, req: &Request, start: bool) -> anyhow::Result<Response> {
        let mut stream = if start {
            self.connect_or_start()?
        } else {
            self.connect()
                .map_err(|_| anyhow::anyhow!("the harness daemon is not running"))?
        };
        send(&mut stream, req)?;
        read_response(&mut stream)
    }
}

pub fn send(stream: &mut UnixStream, req: &Request) -> anyhow::Result<()> {
    stream.write_all(&encode_line(req)?)?;
    Ok(())
}

/// Read exactly one response line, byte by byte, so nothing after it (attach stream data)
/// gets swallowed into a buffer.
pub fn read_response(stream: &mut UnixStream) -> anyhow::Result<Response> {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        match stream.read(&mut byte)? {
            0 => anyhow::bail!("the harness daemon closed the connection unexpectedly"),
            _ if byte[0] == b'\n' => break,
            _ => line.push(byte[0]),
        }
    }
    Ok(serde_json::from_slice(&line)?)
}
