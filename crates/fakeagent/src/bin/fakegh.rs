//! A stand-in for GitHub's `gh` command-line tool, used only by tests (M12). Never talks to
//! GitHub. Everything lives in the folder `$FAKEGH_DIR`:
//!
//! - `search.json`: what `gh api graphql` answers for the PR search (a query with `search(`)
//! - `closed`: `owner/name#n` lines; for the "still open?" query (aliases `p0`, `p1`, …)
//!   those PRs are `MERGED`, the rest `OPEN`
//! - `logged_out`: if it exists, every command fails like `gh` does when not logged in
//! - `posted.jsonl`: `gh pr review <url> …` appends `{"url", "args", "body"}` (the body
//!   is read from stdin with `--body-file -`)
//! - `calls.log`: every command line, one per line

use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::PathBuf;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir = PathBuf::from(std::env::var("FAKEGH_DIR").unwrap_or_else(|_| ".".into()));
    append(&dir.join("calls.log"), &args.join(" "));
    if dir.join("logged_out").exists() {
        eprintln!("To get started with GitHub CLI, please run:  gh auth login");
        std::process::exit(4);
    }
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["api", "graphql", "-f", q] => {
            let query = q.strip_prefix("query=").unwrap_or(q);
            if query.contains("search(") {
                match std::fs::read_to_string(dir.join("search.json")) {
                    Ok(t) => print!("{t}"),
                    Err(_) => print!("{}", json!({"data": {"viewer": {"login": "me"}}})),
                }
            } else {
                print!("{}", states(query, &dir));
            }
        }
        ["pr", "review", url, rest @ ..] => {
            let mut body = String::new();
            if rest.windows(2).any(|w| w == ["--body-file", "-"]) {
                let _ = std::io::stdin().read_to_string(&mut body);
            }
            let line = json!({ "url": url, "args": rest, "body": body });
            append(&dir.join("posted.jsonl"), &line.to_string());
        }
        _ => {
            eprintln!("fakegh: unknown command: {}", args.join(" "));
            std::process::exit(1);
        }
    }
}

/// Answer `pN: repository(owner: "o", name: "n") { pullRequest(number: K) { state } }`.
fn states(query: &str, dir: &std::path::Path) -> Value {
    let closed = std::fs::read_to_string(dir.join("closed")).unwrap_or_default();
    let mut data = serde_json::Map::new();
    for seg in query.split("} }") {
        let seg = seg.trim().trim_start_matches("query {").trim();
        let Some((alias, rest)) = seg.split_once(": repository(owner: \"") else {
            continue;
        };
        let field = |after: &str, end: char| {
            rest.split_once(after)
                .and_then(|(_, r)| r.split_once(end))
                .map(|(v, _)| v.to_string())
        };
        let owner = rest.split_once('"').map(|(o, _)| o.to_string());
        let (Some(owner), Some(name), Some(number)) = (
            owner,
            field("name: \"", '"'),
            field("pullRequest(number: ", ')'),
        ) else {
            continue;
        };
        let key = format!("{owner}/{name}#{number}");
        let state = if closed.lines().any(|l| l.trim() == key) {
            "MERGED"
        } else {
            "OPEN"
        };
        data.insert(
            alias.trim().to_string(),
            json!({ "pullRequest": { "state": state } }),
        );
    }
    json!({ "data": data })
}

fn append(path: &std::path::Path, line: &str) {
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "{line}");
    }
}
