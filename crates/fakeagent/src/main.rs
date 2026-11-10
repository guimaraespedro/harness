//! A tiny stand-in for an AI agent CLI, used only by tests.
//!
//! Prints a banner and a `> ` prompt, then reads lines:
//! - `work N`   pretend to work for N seconds (prints progress), then `done`
//! - `lines N`  print N numbered lines (`line 0001` …) to fill scrollback
//! - `exit [C]` exit with code C (default 0)
//! - `keyboard` switch on the extended keyboard modes Claude Code uses (kitty protocol
//!   flags 5, modifyOtherKeys 2, focus reporting)
//! - anything else is echoed back as `echo: <text>`
//!
//! Flags: `--resume <id>` prints `resumed <id>` instead of a fresh banner.

use std::io::{BufRead, Write};
use std::time::Duration;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let resume = args
        .iter()
        .position(|a| a == "--resume")
        .and_then(|i| args.get(i + 1).cloned());

    let mut out = std::io::stdout();
    match &resume {
        Some(id) => println!("fakeagent resumed {id}"),
        None => println!("fakeagent ready"),
    }
    let _ = write!(out, "> ");
    let _ = out.flush();

    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let line = line.trim();
        let mut parts = line.split_whitespace();
        match (parts.next(), parts.next()) {
            (Some("exit"), code) => {
                let code = code.and_then(|c| c.parse().ok()).unwrap_or(0);
                println!("bye");
                std::process::exit(code);
            }
            (Some("work"), n) => {
                let secs: u64 = n.and_then(|n| n.parse().ok()).unwrap_or(1);
                for i in 1..=secs {
                    println!("working {i}/{secs}");
                    std::thread::sleep(Duration::from_secs(1));
                }
                println!("done");
            }
            (Some("keyboard"), _) => {
                print!("\x1b[>5u\x1b[>4;2m\x1b[?1004h");
                println!("keyboard modes on");
            }
            (Some("lines"), n) => {
                let count: u32 = n.and_then(|n| n.parse().ok()).unwrap_or(10);
                for i in 1..=count {
                    println!("line {i:04}");
                }
            }
            _ => println!("echo: {line}"),
        }
        let _ = write!(out, "> ");
        let _ = out.flush();
    }
}
