//! `@` in the chat box: the files of the chat's folder, and which of them match what's
//! typed after the `@`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// At most this many files are offered from one folder.
const MAX_FILES: usize = 50_000;
/// How long a folder's list is reused.
const FRESH: Duration = Duration::from_secs(10);

/// The files under `cwd`, relative to it: what git tracks plus new files it doesn't ignore;
/// outside a git repo, a shallow walk of the folder.
pub fn list(cwd: &Path) -> Vec<String> {
    let out = Command::new("git")
        .args([
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ])
        .current_dir(cwd)
        .output();
    if let Ok(o) = out {
        if o.status.success() {
            let mut files: Vec<String> = o
                .stdout
                .split(|b| *b == 0)
                .filter(|p| !p.is_empty())
                .map(|p| String::from_utf8_lossy(p).into_owned())
                .take(MAX_FILES)
                .collect();
            files.sort();
            files.dedup();
            return files;
        }
    }
    let mut files = Vec::new();
    walk(cwd, Path::new(""), 0, &mut files);
    files.sort();
    files
}

fn walk(root: &Path, rel: &Path, depth: usize, out: &mut Vec<String>) {
    if depth > 4 || out.len() >= 5_000 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(root.join(rel)) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name == "node_modules" || name == "target" {
            continue;
        }
        let path = rel.join(&name);
        match e.file_type() {
            Ok(t) if t.is_dir() => walk(root, &path, depth + 1, out),
            Ok(t) if t.is_file() => out.push(path.display().to_string()),
            _ => {}
        }
    }
}

/// How well `path` matches `query` (higher is better), or `None` if it doesn't: every
/// character of the query must appear in the path in order (case doesn't matter). Matches
/// in the file's own name, at the start of a word and in a row count more; shorter paths
/// win ties.
pub fn score(query: &str, path: &str) -> Option<i64> {
    let q: Vec<char> = query.to_lowercase().chars().filter(|c| *c != ' ').collect();
    let p: Vec<char> = path.to_lowercase().chars().collect();
    let orig: Vec<char> = path.chars().collect();
    if q.is_empty() {
        return Some(-(p.len() as i64));
    }
    let name_start = p
        .iter()
        .rposition(|c| *c == '/')
        .map(|i| i + 1)
        .unwrap_or(0);
    // Prefer a match inside the file name: try it there first, then anywhere.
    let attempt = |from: usize| -> Option<Vec<usize>> {
        let mut at = Vec::with_capacity(q.len());
        let mut i = from;
        for qc in &q {
            while i < p.len() && p[i] != *qc {
                i += 1;
            }
            if i >= p.len() {
                return None;
            }
            at.push(i);
            i += 1;
        }
        Some(at)
    };
    let hits = attempt(name_start).or_else(|| attempt(0))?;
    let mut score: i64 = 0;
    let mut prev: Option<usize> = None;
    for &i in &hits {
        score += 1;
        if i >= name_start {
            score += 4;
        }
        let boundary = i == 0
            || matches!(p[i - 1], '/' | '.' | '_' | '-' | ' ')
            || (orig[i].is_uppercase() && orig.get(i - 1).is_some_and(|c| c.is_lowercase()));
        if boundary {
            score += 6;
        }
        if prev.is_some_and(|pi| pi + 1 == i) {
            score += 5;
        }
        prev = Some(i);
    }
    if hits.first() == Some(&name_start) {
        score += 10;
    }
    if p[name_start..].iter().collect::<String>() == q.iter().collect::<String>() {
        score += 50;
    }
    score -= p.len() as i64 / 8;
    Some(score)
}

/// The best `limit` matches of `query` among `files`, best first.
pub fn find(files: &[String], query: &str, limit: usize) -> Vec<String> {
    let mut scored: Vec<(i64, &String)> = files
        .iter()
        .filter_map(|f| score(query, f).map(|s| (s, f)))
        .collect();
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.len().cmp(&b.1.len()))
            .then_with(|| a.1.cmp(b.1))
    });
    scored
        .into_iter()
        .take(limit)
        .map(|(_, f)| f.clone())
        .collect()
}

/// A folder's files, and when they were listed.
type Listed = (Instant, Arc<Vec<String>>);

/// Each folder's file list, kept for a few seconds (typing after `@` asks on every key).
#[derive(Default)]
pub struct FileCache {
    lists: Mutex<HashMap<PathBuf, Listed>>,
}

impl FileCache {
    pub fn get(&self, cwd: &Path) -> Arc<Vec<String>> {
        if let Some((at, files)) = self
            .lists
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(cwd)
        {
            if at.elapsed() < FRESH {
                return Arc::clone(files);
            }
        }
        let files = Arc::new(list(cwd));
        self.lists
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(cwd.to_path_buf(), (Instant::now(), Arc::clone(&files)));
        files
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files() -> Vec<String> {
        [
            "README.md",
            "src/auth/login.ts",
            "src/auth/login.test.ts",
            "src/components/LoginButton.tsx",
            "docs/logging.md",
            "src/lib/strings.ts",
            "package.json",
        ]
        .map(String::from)
        .to_vec()
    }

    #[test]
    fn matches_in_order_ignoring_case() {
        assert!(score("lgn", "src/auth/login.ts").is_some());
        assert!(score("LOGIN", "src/auth/login.ts").is_some());
        assert!(score("nigol", "src/auth/login.ts").is_none());
        assert!(score("zzz", "src/auth/login.ts").is_none());
        // Spaces are ignored.
        assert!(score("auth login", "src/auth/login.ts").is_some());
    }

    #[test]
    fn the_file_name_and_word_starts_count_more() {
        let f = files();
        assert_eq!(find(&f, "login", 3)[0], "src/auth/login.ts");
        let found = find(&f, "login", 10);
        let at = |f: &str| found.iter().position(|x| x == f).unwrap();
        // `logging` has l-o-g-i-n in order too, but further apart.
        assert!(at("src/components/LoginButton.tsx") < at("docs/logging.md"));
        assert!(!found.contains(&"package.json".to_string()));
        // Word starts: `lb` is LoginButton's L and B.
        assert_eq!(find(&f, "lb", 1)[0], "src/components/LoginButton.tsx");
        // A folder in the query.
        assert_eq!(find(&f, "auth/login.t", 1)[0], "src/auth/login.ts");
        assert_eq!(find(&f, "pkg", 1)[0], "package.json");
        // An exact file name wins.
        assert_eq!(find(&f, "readme.md", 1)[0], "README.md");
    }

    #[test]
    fn nothing_typed_lists_short_paths_first() {
        let f = files();
        let found = find(&f, "", 3);
        assert_eq!(found, ["README.md", "package.json", "docs/logging.md"]);
        assert_eq!(find(&f, "", 100).len(), f.len());
    }

    #[test]
    fn lists_a_repos_files_without_ignored_ones() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let git = |args: &[&str]| {
            assert!(Command::new("git")
                .args(args)
                .current_dir(d)
                .output()
                .unwrap()
                .status
                .success());
        };
        git(&["init", "-q"]);
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::write(d.join("src/a.rs"), "x").unwrap();
        std::fs::write(d.join(".gitignore"), "out/\n").unwrap();
        std::fs::create_dir_all(d.join("out")).unwrap();
        std::fs::write(d.join("out/big.bin"), "x").unwrap();
        git(&["add", "src/a.rs"]);
        std::fs::write(d.join("new.txt"), "x").unwrap();
        assert_eq!(list(d), [".gitignore", "new.txt", "src/a.rs"]);
        // Not a repo: the folder itself, without hidden folders.
        let plain = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(plain.path().join("x/.hidden")).unwrap();
        std::fs::write(plain.path().join("x/.hidden/h"), "x").unwrap();
        std::fs::write(plain.path().join("x/y.txt"), "x").unwrap();
        assert_eq!(list(plain.path()), ["x/y.txt"]);
    }
}
