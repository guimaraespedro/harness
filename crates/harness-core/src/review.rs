//! PR reviews (M12): an agent reviews every open pull request that's waiting for me (my
//! review is requested, or I'm an assignee) and every one I opened. Shared by the daemon
//! (which finds the PRs with `gh` and runs the reviewing CLI), the dashboard and the Mac app
//! (which show them), so they can't disagree about what a review says or which PRs need one.
//!
//! The reviewing CLI answers in a small fixed format ([`instructions`]) that [`parse`] turns
//! into a verdict, a "what this PR does" and findings.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

/// Reviews run at the same time, at most (the rest wait their turn).
pub const MAX_PARALLEL: usize = 3;
/// The PR list is checked again when it's older than this (seconds).
pub const REFRESH_SECS: u64 = 10 * 60;
/// Most diff (in characters) handed to the reviewer; it can read the rest itself.
pub const MAX_DIFF_CHARS: usize = 120_000;
/// Most characters of a PR's description handed to the reviewer.
pub const MAX_BODY_CHARS: usize = 6_000;

/// Which group a PR is listed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PrGroup {
    /// My review is requested (me, not just a team I'm in), or I'm an assignee.
    #[default]
    ToReview,
    /// I opened it.
    Mine,
}

impl PrGroup {
    pub fn title(self) -> &'static str {
        match self {
            PrGroup::ToReview => "For me to review",
            PrGroup::Mine => "Mine",
        }
    }
}

/// An open pull request, as GitHub reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PullRequest {
    /// `owner/name`.
    pub repo: String,
    pub number: u64,
    pub title: String,
    pub url: String,
    /// Login of whoever opened it.
    pub author: String,
    #[serde(default)]
    pub draft: bool,
    /// Its latest commit.
    pub head_sha: String,
    /// The branch it merges into, and the branch it comes from.
    #[serde(default)]
    pub base_ref: String,
    #[serde(default)]
    pub head_ref: String,
    /// Its description.
    #[serde(default)]
    pub body: String,
    /// When it last changed (ISO 8601, as GitHub gives it; sorts as text).
    #[serde(default)]
    pub updated_at: String,
    pub group: PrGroup,
}

impl PullRequest {
    /// `owner/name#123`: how a PR is named in requests and in the database.
    pub fn key(&self) -> String {
        format!("{}#{}", self.repo, self.number)
    }

    /// `name#123`, for lists.
    pub fn short(&self) -> String {
        let name = self.repo.rsplit('/').next().unwrap_or(&self.repo);
        format!("{name}#{}", self.number)
    }

    /// The folder name of its review worktree.
    pub fn worktree_name(&self) -> String {
        let safe: String = self
            .repo
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        format!("{safe}-{}", self.number)
    }
}

/// The GraphQL query that finds my open PRs (`gh api graphql -f query=…`): who I am, PRs
/// whose review is requested of me, PRs assigned to me, and PRs I opened.
pub fn search_query() -> String {
    const FIELDS: &str = "nodes { ... on PullRequest { number title url isDraft headRefOid \
        baseRefName headRefName body updatedAt author { login } \
        repository { nameWithOwner } } }";
    let search = |alias: &str, q: &str| {
        format!("{alias}: search(query: \"is:pr is:open archived:false {q}\", type: ISSUE, first: 50) {{ {FIELDS} }} ")
    };
    format!(
        "query {{ viewer {{ login }} {}{}{}}}",
        search("requested", "user-review-requested:@me"),
        search("assigned", "assignee:@me"),
        search("mine", "author:@me"),
    )
}

/// What [`search_query`] answered: my login and the PRs, each once (a PR I opened is in
/// *Mine* even if I'm also asked to review it), newest change first within each group.
pub fn parse_search(json: &str) -> anyhow::Result<(String, Vec<PullRequest>)> {
    let v: Value = serde_json::from_str(json)
        .map_err(|e| anyhow::anyhow!("GitHub's answer isn't JSON: {e}"))?;
    if let Some(errors) = v.get("errors").and_then(Value::as_array) {
        let msgs: Vec<&str> = errors
            .iter()
            .filter_map(|e| e.get("message").and_then(Value::as_str))
            .collect();
        if !msgs.is_empty() && v.get("data").is_none_or(Value::is_null) {
            anyhow::bail!("GitHub said: {}", msgs.join("; "));
        }
    }
    let data = v
        .get("data")
        .ok_or_else(|| anyhow::anyhow!("GitHub's answer has no data"))?;
    let login = data
        .pointer("/viewer/login")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mut prs: Vec<PullRequest> = Vec::new();
    for (alias, group) in [
        ("mine", PrGroup::Mine),
        ("requested", PrGroup::ToReview),
        ("assigned", PrGroup::ToReview),
    ] {
        let nodes = data
            .pointer(&format!("/{alias}/nodes"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for n in nodes {
            let Some(pr) = pr_from(&n, group) else {
                continue;
            };
            if !prs.iter().any(|p| p.key() == pr.key()) {
                prs.push(pr);
            }
        }
    }
    sort(&mut prs);
    Ok((login, prs))
}

fn pr_from(n: &Value, group: PrGroup) -> Option<PullRequest> {
    let s = |p: &str| n.pointer(p).and_then(Value::as_str).map(str::to_string);
    Some(PullRequest {
        repo: s("/repository/nameWithOwner")?,
        number: n.get("number").and_then(Value::as_u64)?,
        title: s("/title").unwrap_or_default(),
        url: s("/url").unwrap_or_default(),
        author: s("/author/login").unwrap_or_else(|| "ghost".into()),
        draft: n.get("isDraft").and_then(Value::as_bool).unwrap_or(false),
        head_sha: s("/headRefOid")?,
        base_ref: s("/baseRefName").unwrap_or_default(),
        head_ref: s("/headRefName").unwrap_or_default(),
        body: s("/body").unwrap_or_default(),
        updated_at: s("/updatedAt").unwrap_or_default(),
        group,
    })
}

/// *For me to review* first, then *Mine*; newest change first within each.
pub fn sort(prs: &mut [PullRequest]) {
    prs.sort_by(|a, b| {
        a.group
            .cmp(&b.group)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| a.key().cmp(&b.key()))
    });
}

/// The query that asks whether PRs (`owner/name#n` keys) are still open: one alias `p<i>`
/// per PR. Answered `{"data": {"p0": {"pullRequest": {"state": "MERGED"}}, …}}`.
pub fn state_query(keys: &[String]) -> String {
    let mut q = String::from("query { ");
    for (i, key) in keys.iter().enumerate() {
        let Some((owner, name, number)) = split_key(key) else {
            continue;
        };
        q.push_str(&format!(
            "p{i}: repository(owner: \"{owner}\", name: \"{name}\") {{ pullRequest(number: {number}) {{ state }} }} "
        ));
    }
    q.push('}');
    q
}

/// The keys (from the same list given to [`state_query`]) of PRs that are no longer open.
/// A PR GitHub doesn't answer for (deleted, or no access any more) counts as closed.
pub fn closed_from(json: &str, keys: &[String]) -> anyhow::Result<Vec<String>> {
    let v: Value = serde_json::from_str(json)
        .map_err(|e| anyhow::anyhow!("GitHub's answer isn't JSON: {e}"))?;
    let data = v.get("data").cloned().unwrap_or(Value::Null);
    if data.is_null() {
        anyhow::bail!("GitHub's answer has no data");
    }
    Ok(keys
        .iter()
        .enumerate()
        .filter(|(i, _)| {
            data.pointer(&format!("/p{i}/pullRequest/state"))
                .and_then(Value::as_str)
                != Some("OPEN")
        })
        .map(|(_, k)| k.clone())
        .collect())
}

/// `owner/name#12` → (`owner`, `name`, 12). Only plain GitHub names are accepted (they go
/// into a query).
pub fn split_key(key: &str) -> Option<(&str, &str, u64)> {
    let (repo, number) = key.rsplit_once('#')?;
    let (owner, name) = repo.split_once('/')?;
    let ok = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    if !ok(owner) || !ok(name) {
        return None;
    }
    Some((owner, name, number.parse().ok()?))
}

/// The GitHub repository (`owner/name`) a git remote URL points at, if it's on github.com:
/// `https://github.com/o/r(.git)`, `git@github.com:o/r.git`, `ssh://git@github.com/o/r`.
pub fn github_repo(url: &str) -> Option<String> {
    let url = url.trim();
    let rest = [
        "https://github.com/",
        "http://github.com/",
        "git@github.com:",
        "ssh://git@github.com/",
        "ssh://github.com/",
        "git://github.com/",
    ]
    .iter()
    .find_map(|p| strip_prefix_ci(url, p))
    .or_else(|| {
        // https://user@github.com/o/r
        let after = url.strip_prefix("https://")?;
        let (_, rest) = after.split_once('@')?;
        strip_prefix_ci(rest, "github.com/")
    })?;
    let rest = rest.trim_end_matches('/');
    let rest = rest.strip_suffix(".git").unwrap_or(rest);
    let mut parts = rest.split('/');
    let (owner, name) = (parts.next()?, parts.next()?);
    if owner.is_empty() || name.is_empty() || parts.next().is_some() {
        return None;
    }
    Some(format!("{owner}/{name}"))
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    (s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix))
        .then(|| &s[prefix.len()..])
}

// ---------------------------------------------------------------------------------------
// What the reviewer is asked, and what it answers

/// What the reviewing CLI is told to do (the PR, its files and diff arrive on stdin; it
/// runs in a worktree at the PR's latest commit).
pub fn instructions() -> String {
    "You are reviewing a GitHub pull request. Its title, description, changed files and diff \
     are on stdin. The current folder is a checkout of the PR's latest commit: read the \
     surrounding code to understand the change, and use git (git diff, git log, git show) if \
     the diff was cut short. Don't change any files.\n\
     \n\
     Look for real problems: bugs, wrong behaviour, missing edge cases, security issues, \
     data loss, breaking changes, missing tests for risky logic. Skip style opinions unless \
     they hide a bug. Be specific and brief.\n\
     \n\
     Answer in exactly this format, nothing before or after it:\n\
     \n\
     Verdict: looks good | has issues | needs a decision\n\
     What it does: <one to three sentences>\n\
     Findings:\n\
     - [bug] path/to/file.ext:123 — what's wrong. Why it matters. How to fix it.\n\
     - [risk] path/to/file.ext:45 — …\n\
     - [nit] …\n\
     - [question] … (something the author should answer)\n\
     \n\
     Use `Findings: none` when there's nothing to report. Severity is one of bug, risk, nit, \
     question. Give the file and line where the problem is whenever there is one."
        .to_string()
}

/// What the reviewer gets on stdin for `pr`: who/what/where, its files, its diff.
pub fn input(pr: &PullRequest, stat: &str, diff: &str) -> String {
    let body = pr.body.trim();
    let body = if body.is_empty() {
        "(no description)".to_string()
    } else {
        clip(body, MAX_BODY_CHARS)
    };
    let (diff, cut) = if diff.chars().count() > MAX_DIFF_CHARS {
        (clip(diff, MAX_DIFF_CHARS), true)
    } else {
        (diff.to_string(), false)
    };
    let mut s = format!(
        "Pull request: {} #{} — {}\nURL: {}\nAuthor: {}{}\nMerges {} into {}\n\n\
         --- Description ---\n{body}\n\n--- Files changed ---\n{}\n\n--- Diff ---\n{diff}\n",
        pr.repo,
        pr.number,
        pr.title,
        pr.url,
        pr.author,
        if pr.draft { " (draft)" } else { "" },
        if pr.head_ref.is_empty() {
            "its branch"
        } else {
            &pr.head_ref
        },
        if pr.base_ref.is_empty() {
            "the default branch"
        } else {
            &pr.base_ref
        },
        stat.trim_end(),
    );
    if cut {
        s.push_str(
            "\n(The diff was cut short here. Read the rest with `git diff HEAD~..HEAD` style \
             commands or by opening the files.)\n",
        );
    }
    s
}

/// The reviewer's overall opinion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    LooksGood,
    HasIssues,
    NeedsDecision,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Verdict::LooksGood => "looks good",
            Verdict::HasIssues => "has issues",
            Verdict::NeedsDecision => "needs a decision",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        let s = s.trim().trim_end_matches('.').to_ascii_lowercase();
        if s.starts_with("looks good") || s == "lgtm" || s == "good" {
            Some(Verdict::LooksGood)
        } else if s.starts_with("has issue") || s.starts_with("issues") {
            Some(Verdict::HasIssues)
        } else if s.starts_with("needs a decision") || s.starts_with("needs decision") {
            Some(Verdict::NeedsDecision)
        } else {
            None
        }
    }
}

/// How serious a finding is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Bug,
    Risk,
    Question,
    Nit,
}

impl Severity {
    pub fn label(self) -> &'static str {
        match self {
            Severity::Bug => "bug",
            Severity::Risk => "risk",
            Severity::Question => "question",
            Severity::Nit => "nit",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "bug" | "bugs" => Some(Severity::Bug),
            "risk" | "warning" => Some(Severity::Risk),
            "question" | "q" => Some(Severity::Question),
            "nit" | "nitpick" | "style" => Some(Severity::Nit),
            _ => None,
        }
    }
}

/// One thing the reviewer found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub severity: Severity,
    /// Where (relative to the repository), if it's about a place in the code.
    #[serde(default)]
    pub file: Option<String>,
    #[serde(default)]
    pub line: Option<u32>,
    /// What's wrong, why it matters, how to fix it.
    pub text: String,
}

impl Finding {
    /// `src/a.rs:12`, `src/a.rs`, or nothing.
    pub fn place(&self) -> Option<String> {
        let file = self.file.as_ref()?;
        Some(match self.line {
            Some(l) => format!("{file}:{l}"),
            None => file.clone(),
        })
    }
}

/// A review laid out for showing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ParsedReview {
    /// `None` if the reviewer didn't say (or said something else).
    #[serde(default)]
    pub verdict: Option<Verdict>,
    /// What the PR does.
    #[serde(default)]
    pub what: String,
    #[serde(default)]
    pub findings: Vec<Finding>,
    /// Anything it said outside the format, as is.
    #[serde(default)]
    pub other: String,
}

impl ParsedReview {
    /// `2 issues · 1 question`, `looks good`, `needs a decision`.
    pub fn outcome(&self) -> String {
        let count = |sevs: &[Severity]| {
            self.findings
                .iter()
                .filter(|f| sevs.contains(&f.severity))
                .count()
        };
        let mut parts = Vec::new();
        let issues = count(&[Severity::Bug, Severity::Risk]);
        if issues > 0 {
            parts.push(plural(issues, "issue"));
        }
        let questions = count(&[Severity::Question]);
        if questions > 0 {
            parts.push(plural(questions, "question"));
        }
        let nits = count(&[Severity::Nit]);
        if nits > 0 {
            parts.push(plural(nits, "nit"));
        }
        match (self.verdict, parts.is_empty()) {
            (Some(Verdict::LooksGood), true) | (None, true) => self
                .verdict
                .map(|v| v.label().to_string())
                .unwrap_or_else(|| "reviewed".into()),
            (Some(Verdict::LooksGood), false) => format!("looks good · {}", parts.join(" · ")),
            (Some(Verdict::NeedsDecision), _) if issues == 0 => {
                let mut p = vec!["needs a decision".to_string()];
                p.extend(parts);
                p.join(" · ")
            }
            (Some(Verdict::HasIssues), true) => "has issues".into(),
            _ => parts.join(" · "),
        }
    }

    /// The review is worth a look: it has issues, or wants a decision.
    pub fn has_issues(&self) -> bool {
        matches!(
            self.verdict,
            Some(Verdict::HasIssues) | Some(Verdict::NeedsDecision)
        ) || self
            .findings
            .iter()
            .any(|f| matches!(f.severity, Severity::Bug | Severity::Risk))
    }
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
}

/// Turn the reviewer's answer into a verdict, a description and findings. Forgiving:
/// markdown bold, `*` / `•` / numbered bullets, `—` / `-` / `:` separators and findings
/// spread over several lines are all understood; anything else is kept in `other`.
pub fn parse(text: &str) -> ParsedReview {
    #[derive(PartialEq)]
    enum In {
        Start,
        What,
        Findings,
    }
    let mut out = ParsedReview::default();
    let mut at = In::Start;
    let mut other: Vec<String> = Vec::new();
    for raw in text.lines() {
        let line = raw.trim().replace("**", "").replace('`', "");
        let line = line.trim_start_matches('#').trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = label(line, &["verdict"]) {
            out.verdict = Verdict::parse(rest);
            if out.verdict.is_none() {
                other.push(line.to_string());
            }
            at = In::Start;
            continue;
        }
        if let Some(rest) = label(line, &["what it does", "what this pr does", "summary"]) {
            out.what = rest.to_string();
            at = In::What;
            continue;
        }
        if let Some(rest) = label(line, &["findings", "issues"]) {
            at = In::Findings;
            let rest = rest.trim().trim_end_matches('.');
            if !rest.is_empty() && !rest.eq_ignore_ascii_case("none") {
                if let Some(f) = finding(rest) {
                    out.findings.push(f);
                }
            }
            continue;
        }
        match at {
            In::Findings => {
                let bullet = strip_bullet(line);
                match bullet.and_then(finding) {
                    Some(f) => out.findings.push(f),
                    None => {
                        let text = bullet.unwrap_or(line);
                        if text.eq_ignore_ascii_case("none") {
                            continue;
                        }
                        match out.findings.last_mut() {
                            Some(last) if bullet.is_none() => {
                                last.text.push(' ');
                                last.text.push_str(text);
                            }
                            _ => other.push(line.to_string()),
                        }
                    }
                }
            }
            In::What => {
                out.what.push(' ');
                out.what.push_str(line);
            }
            In::Start => other.push(line.to_string()),
        }
    }
    out.what = out.what.trim().to_string();
    out.other = other.join("\n");
    out
}

/// `Label: rest` for one of `labels` (case ignored).
fn label<'a>(line: &'a str, labels: &[&str]) -> Option<&'a str> {
    let (l, rest) = line.split_once(':')?;
    let l = l.trim().trim_start_matches(['-', '*', '•']).trim();
    labels
        .iter()
        .any(|k| k.eq_ignore_ascii_case(l))
        .then_some(rest.trim())
}

/// `- x`, `* x`, `• x`, `1. x`, `1) x` → `x`.
fn strip_bullet(line: &str) -> Option<&str> {
    if let Some(rest) = line
        .strip_prefix("- ")
        .or_else(|| line.strip_prefix("* "))
        .or_else(|| line.strip_prefix("• "))
    {
        return Some(rest.trim());
    }
    let digits = line.chars().take_while(char::is_ascii_digit).count();
    if digits > 0 {
        let rest = &line[digits..];
        if let Some(r) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
            return Some(r.trim());
        }
    }
    None
}

/// `[bug] src/a.rs:12 — text` (also `bug: …`, `[bug] text` without a place).
fn finding(s: &str) -> Option<Finding> {
    let s = s.trim();
    let (sev, rest) = if let Some(r) = s.strip_prefix('[') {
        let (sev, rest) = r.split_once(']')?;
        (Severity::parse(sev)?, rest.trim())
    } else {
        let (sev, rest) = s.split_once(|c: char| c == ':' || c.is_whitespace())?;
        (Severity::parse(sev)?, rest.trim())
    };
    let rest = rest.trim_start_matches([':', '-', '—', '–']).trim();
    // A place: the first word, if it looks like a path (with an optional :line).
    let (first, after) = match rest.split_once(char::is_whitespace) {
        Some((a, b)) => (a, b),
        None => (rest, ""),
    };
    let first_clean = first.trim_end_matches([':', ',']);
    let (file, line) = match first_clean.rsplit_once(':') {
        Some((f, l)) if l.chars().all(|c| c.is_ascii_digit()) && !l.is_empty() => {
            let line = l.parse().ok();
            (f, line)
        }
        Some((f, l)) if l.contains('-') && l.split('-').all(|p| p.parse::<u32>().is_ok()) => {
            (f, l.split('-').next().and_then(|p| p.parse().ok()))
        }
        _ => (first_clean, None),
    };
    let looks_like_path = !file.is_empty()
        && (file.contains('/') || file.contains('.'))
        && !file.ends_with('.')
        && file
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '@' | '+'));
    let (file, text) = if looks_like_path {
        (Some(file.to_string()), after)
    } else {
        (None, rest)
    };
    let text = text.trim().trim_start_matches(['—', '–', '-', ':']).trim();
    if text.is_empty() && file.is_none() {
        return None;
    }
    Some(Finding {
        severity: sev,
        file,
        line: if looks_like_path { line } else { None },
        text: text.to_string(),
    })
}

/// What "Post to GitHub" posts: the review as markdown, with only the findings whose
/// index is in `keep`.
pub fn post_body(review: &ParsedReview, keep: &[usize]) -> String {
    let mut s = String::new();
    if let Some(v) = review.verdict {
        s.push_str(&format!("**Verdict:** {}\n\n", v.label()));
    }
    if !review.what.is_empty() {
        s.push_str(&format!("{}\n\n", review.what));
    }
    let kept: Vec<&Finding> = review
        .findings
        .iter()
        .enumerate()
        .filter(|(i, _)| keep.contains(i))
        .map(|(_, f)| f)
        .collect();
    if !kept.is_empty() {
        for f in kept {
            s.push_str(&format!("- **{}**", f.severity.label()));
            if let Some(p) = f.place() {
                s.push_str(&format!(" `{p}`"));
            }
            s.push_str(&format!(" — {}\n", f.text));
        }
        s.push('\n');
    }
    s.push_str("_Reviewed with an AI agent via harness._\n");
    s
}

/// The notification after "Review all": `5 PRs reviewed — 2 have issues`.
pub fn done_message(reviewed: usize, with_issues: usize, failed: usize) -> String {
    let mut s = if reviewed == 1 {
        "1 PR reviewed".to_string()
    } else {
        format!("{reviewed} PRs reviewed")
    };
    match with_issues {
        0 => s.push_str(" — all look good"),
        1 => s.push_str(" — 1 has issues"),
        n => s.push_str(&format!(" — {n} have issues")),
    }
    if failed > 0 {
        s.push_str(&format!(", {failed} failed"));
    }
    s
}

// ---------------------------------------------------------------------------------------
// The list, as the daemon reports it

/// Where a PR's review is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ReviewState {
    /// Never reviewed.
    #[default]
    None,
    /// Waiting for a free slot.
    Waiting,
    /// The reviewer is at it.
    Working,
    Ready,
    /// Couldn't (`error` says why).
    Failed,
}

/// One PR in the list, with its review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PrReview {
    pub pr: PullRequest,
    pub state: ReviewState,
    /// The latest review (also while a newer one is being written), as the reviewer wrote
    /// it, and laid out.
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub review: Option<ParsedReview>,
    /// The commit that was reviewed.
    #[serde(default)]
    pub reviewed_sha: Option<String>,
    /// When it was written (Unix seconds).
    #[serde(default)]
    pub at: u64,
    #[serde(default)]
    pub error: Option<String>,
    /// The local folder the repo is cloned in (`None`: ask for one).
    #[serde(default)]
    pub folder: Option<PathBuf>,
    /// The session open to discuss it, if any.
    #[serde(default)]
    pub session: Option<String>,
    /// When it was posted to GitHub (Unix seconds), if it was.
    #[serde(default)]
    pub posted_at: Option<u64>,
}

impl PrReview {
    /// The PR has commits the review hasn't seen.
    pub fn outdated(&self) -> bool {
        self.text.is_some()
            && self
                .reviewed_sha
                .as_deref()
                .is_some_and(|s| s != self.pr.head_sha)
    }

    /// "Review all" would review it: it has a folder, isn't being reviewed, and has no
    /// review of its latest commit (a failed one is tried again).
    pub fn needs_review(&self) -> bool {
        self.folder.is_some()
            && !matches!(self.state, ReviewState::Waiting | ReviewState::Working)
            && (self.text.is_none() || self.outdated() || self.state == ReviewState::Failed)
    }

    /// The mark and words in front of it in lists: `✓ 2 issues · 1 question`.
    pub fn status(&self) -> (&'static str, String) {
        if self.folder.is_none() {
            return (
                "!",
                format!("no folder for {} — Choose folder…", self.pr.repo),
            );
        }
        match self.state {
            ReviewState::Working => ("◐", "reviewing…".into()),
            ReviewState::Waiting => ("·", "waiting".into()),
            ReviewState::Failed => (
                "!",
                format!(
                    "failed: {}",
                    self.error.as_deref().unwrap_or("unknown error")
                ),
            ),
            _ if self.outdated() => ("↻", "new commits since the review".into()),
            _ => match &self.review {
                Some(r) => ("✓", r.outcome()),
                None => ("·", "not reviewed yet".into()),
            },
        }
    }
}

/// The Reviews tab: whose PRs, how fresh the list is, and each PR with its review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ReviewsReport {
    /// My GitHub login (`gh`'s account), once known.
    #[serde(default)]
    pub login: Option<String>,
    /// Why the list can't be had (`gh` missing, not logged in, offline…).
    #[serde(default)]
    pub problem: Option<String>,
    /// When the list was last fetched (Unix seconds; 0 = never).
    #[serde(default)]
    pub checked_at: u64,
    /// Fetching it right now.
    #[serde(default)]
    pub checking: bool,
    pub prs: Vec<PrReview>,
}

impl ReviewsReport {
    /// How many PRs "Review all" would review.
    pub fn to_review(&self) -> usize {
        self.prs.iter().filter(|r| r.needs_review()).count()
    }

    /// Reviews running or waiting.
    pub fn busy(&self) -> usize {
        self.prs
            .iter()
            .filter(|r| matches!(r.state, ReviewState::Waiting | ReviewState::Working))
            .count()
    }

    pub fn find(&self, key: &str) -> Option<&PrReview> {
        self.prs.iter().find(|r| r.pr.key() == key)
    }
}

/// The text shown for a review that's being discussed: what the discussing session gets as
/// its first prompt when the CLI can't continue the reviewer's own conversation.
pub fn discuss_prompt(pr: &PullRequest, text: &str) -> String {
    format!(
        "You reviewed pull request {} #{} (\"{}\", {}). The current folder is a checkout of \
         the commit you reviewed. This was your review:\n\n{}\n\nI'd like to discuss it. \
         Wait for my question.",
        pr.repo,
        pr.number,
        pr.title,
        pr.url,
        text.trim()
    )
}

/// The name of the session that discusses a PR's review.
pub fn discuss_name(pr: &PullRequest) -> String {
    format!("Review {}", pr.short())
}

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn node(repo: &str, n: u64, updated: &str, author: &str) -> Value {
        json!({
            "number": n, "title": format!("PR {n}"), "url": format!("https://github.com/{repo}/pull/{n}"),
            "isDraft": false, "headRefOid": format!("sha{n}"), "baseRefName": "main",
            "headRefName": format!("feature/{n}"), "body": "", "updatedAt": updated,
            "author": {"login": author}, "repository": {"nameWithOwner": repo}
        })
    }

    #[test]
    fn search_groups_dedups_and_sorts() {
        let answer = json!({"data": {
            "viewer": {"login": "me"},
            "requested": {"nodes": [
                node("acme/app", 1, "2026-12-01T10:00:00Z", "ana"),
                node("acme/app", 3, "2026-12-03T10:00:00Z", "me"),
                {},
            ]},
            "assigned": {"nodes": [
                node("acme/app", 1, "2026-12-01T10:00:00Z", "ana"),
                node("acme/api", 7, "2026-12-05T10:00:00Z", "joao"),
            ]},
            "mine": {"nodes": [node("acme/app", 3, "2026-12-03T10:00:00Z", "me")]},
        }});
        let (login, prs) = parse_search(&answer.to_string()).unwrap();
        assert_eq!(login, "me");
        let keys: Vec<_> = prs.iter().map(|p| (p.key(), p.group)).collect();
        assert_eq!(
            keys,
            [
                ("acme/api#7".to_string(), PrGroup::ToReview),
                ("acme/app#1".to_string(), PrGroup::ToReview),
                ("acme/app#3".to_string(), PrGroup::Mine),
            ]
        );
        assert_eq!(prs[0].short(), "api#7");
        assert_eq!(prs[0].worktree_name(), "acme-api-7");
        let err = parse_search(r#"{"errors":[{"message":"Bad credentials"}]}"#).unwrap_err();
        assert_eq!(err.to_string(), "GitHub said: Bad credentials");
        assert!(parse_search("nope").is_err());
        assert!(search_query().contains("user-review-requested:@me"));
    }

    #[test]
    fn state_of_vanished_prs() {
        let keys = vec![
            "acme/app#1".to_string(),
            "acme/app#2".to_string(),
            "acme/app#3".to_string(),
        ];
        let q = state_query(&keys);
        assert!(q.contains(
            "p1: repository(owner: \"acme\", name: \"app\") { pullRequest(number: 2) { state } }"
        ));
        let answer = json!({"data": {
            "p0": {"pullRequest": {"state": "OPEN"}},
            "p1": {"pullRequest": {"state": "MERGED"}},
            "p2": null,
        }});
        assert_eq!(
            closed_from(&answer.to_string(), &keys).unwrap(),
            ["acme/app#2", "acme/app#3"]
        );
        assert!(split_key("a b/c#1").is_none());
        assert_eq!(split_key("o/r.js#12"), Some(("o", "r.js", 12)));
    }

    #[test]
    fn remotes() {
        for url in [
            "https://github.com/hevyapp/hevy.git",
            "https://github.com/hevyapp/hevy",
            "https://github.com/hevyapp/hevy/",
            "git@github.com:hevyapp/hevy.git",
            "ssh://git@github.com/hevyapp/hevy.git",
            "https://me@github.com/hevyapp/hevy.git",
            "HTTPS://GitHub.com/hevyapp/hevy",
        ] {
            assert_eq!(github_repo(url).as_deref(), Some("hevyapp/hevy"), "{url}");
        }
        for url in [
            "https://gitlab.com/a/b.git",
            "/tmp/bare.git",
            "https://github.com/hevyapp",
            "https://github.com/a/b/c",
        ] {
            assert_eq!(github_repo(url), None, "{url}");
        }
    }

    #[test]
    fn parses_the_format() {
        let text = "Verdict: has issues\n\
            What it does: Adds workout streaks to the profile.\n\
            It also caches them.\n\
            Findings:\n\
            - [bug] src/streaks.ts:42 — Off by one at midnight. Users lose a day.\n\
              Use the user's time zone.\n\
            - [risk] src/cache.ts — No eviction.\n\
            - [nit] Rename `x`.\n\
            - [question] Why drop the old endpoint?\n";
        let r = parse(text);
        assert_eq!(r.verdict, Some(Verdict::HasIssues));
        assert_eq!(
            r.what,
            "Adds workout streaks to the profile. It also caches them."
        );
        assert_eq!(r.findings.len(), 4);
        assert_eq!(r.findings[0].severity, Severity::Bug);
        assert_eq!(r.findings[0].place().as_deref(), Some("src/streaks.ts:42"));
        assert_eq!(
            r.findings[0].text,
            "Off by one at midnight. Users lose a day. Use the user's time zone."
        );
        assert_eq!(r.findings[1].place().as_deref(), Some("src/cache.ts"));
        assert_eq!(r.findings[2].file, None);
        assert_eq!(r.findings[2].text, "Rename x.");
        assert_eq!(r.findings[3].severity, Severity::Question);
        assert_eq!(r.outcome(), "2 issues · 1 question · 1 nit");
        assert!(r.has_issues());
        assert_eq!(r.other, "");
    }

    #[test]
    fn parses_loosely() {
        let text = "## Review\n**Verdict:** Looks good.\n**What it does:** Bumps RN.\n\
            **Findings:** none\n";
        let r = parse(text);
        assert_eq!(r.verdict, Some(Verdict::LooksGood));
        assert_eq!(r.what, "Bumps RN.");
        assert!(r.findings.is_empty());
        assert_eq!(r.outcome(), "looks good");
        assert!(!r.has_issues());
        assert_eq!(r.other, "Review");

        let r = parse("Verdict: needs a decision\nFindings:\n1. question: keep v1? \n2) [nit] a/b.rs:3-9 tidy\n");
        assert_eq!(r.verdict, Some(Verdict::NeedsDecision));
        assert_eq!(r.findings[0].severity, Severity::Question);
        assert_eq!(r.findings[0].text, "keep v1?");
        assert_eq!(r.findings[1].place().as_deref(), Some("a/b.rs:3"));
        assert_eq!(r.outcome(), "needs a decision · 1 question · 1 nit");
        assert!(r.has_issues());

        let r = parse("I couldn't read the diff.");
        assert_eq!(r.verdict, None);
        assert_eq!(r.other, "I couldn't read the diff.");
        assert_eq!(r.outcome(), "reviewed");
    }

    #[test]
    fn post_body_keeps_chosen_findings() {
        let r = parse(
            "Verdict: has issues\nWhat it does: X.\nFindings:\n- [bug] a.rs:1 — one\n- [nit] two\n",
        );
        let body = post_body(&r, &[0]);
        assert_eq!(
            body,
            "**Verdict:** has issues\n\nX.\n\n- **bug** `a.rs:1` — one\n\n_Reviewed with an AI agent via harness._\n"
        );
        assert!(!post_body(&r, &[]).contains("**bug**"));
    }

    #[test]
    fn list_states() {
        let pr = PullRequest {
            repo: "acme/app".into(),
            number: 1,
            head_sha: "b".into(),
            ..Default::default()
        };
        let mut r = PrReview {
            pr,
            ..Default::default()
        };
        assert!(!r.needs_review(), "no folder yet");
        assert_eq!(r.status().0, "!");
        assert!(r.status().1.contains("Choose folder"));
        r.folder = Some("/src/app".into());
        assert!(r.needs_review());
        assert_eq!(r.status(), ("·", "not reviewed yet".into()));
        r.state = ReviewState::Working;
        assert!(!r.needs_review());
        r.state = ReviewState::Ready;
        r.text = Some("Verdict: looks good\nFindings: none".into());
        r.review = Some(parse(r.text.as_deref().unwrap()));
        r.reviewed_sha = Some("b".into());
        assert!(!r.needs_review());
        assert_eq!(r.status(), ("✓", "looks good".into()));
        r.pr.head_sha = "c".into();
        assert!(r.outdated() && r.needs_review());
        assert_eq!(r.status().0, "↻");
        r.state = ReviewState::Failed;
        r.error = Some("timeout".into());
        assert_eq!(r.status(), ("!", "failed: timeout".into()));
        assert!(r.needs_review());
        let report = ReviewsReport {
            prs: vec![r],
            ..Default::default()
        };
        assert_eq!(report.to_review(), 1);
        assert!(report.find("acme/app#1").is_some());
    }

    #[test]
    fn messages() {
        assert_eq!(done_message(5, 2, 0), "5 PRs reviewed — 2 have issues");
        assert_eq!(done_message(1, 0, 0), "1 PR reviewed — all look good");
        assert_eq!(
            done_message(3, 1, 1),
            "3 PRs reviewed — 1 has issues, 1 failed"
        );
        let pr = PullRequest {
            repo: "acme/app".into(),
            number: 9,
            ..Default::default()
        };
        assert_eq!(discuss_name(&pr), "Review app#9");
        let pr = PullRequest {
            body: "x".repeat(10),
            ..pr
        };
        let big = "d".repeat(MAX_DIFF_CHARS + 10);
        let i = input(&pr, " a | 1 +", &big);
        assert!(i.contains("cut short"));
        assert!(i.contains("Merges its branch into the default branch"));
    }
}
