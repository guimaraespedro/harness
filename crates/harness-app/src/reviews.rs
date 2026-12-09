//! PR reviews (M12) in the app: what the Reviews tab shows, from the daemon's report. The
//! rules (which PRs, their groups, what a review says, what needs reviewing) are in
//! `harness_core::review`; this lays them out for the page, which only draws them.

use harness_core::format_age;
use harness_core::review::{
    post_body, PrGroup, PrReview, ReviewState, ReviewsReport, Severity, Verdict,
};
use serde::Serialize;

/// The Reviews tab.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ReviewsView {
    /// The daemon answered at least once.
    pub loaded: bool,
    /// `@me`, once known.
    pub login: String,
    /// `checked 2m ago`, `checking…`, `not checked yet`.
    pub checked: String,
    pub checking: bool,
    /// Why there's no list (`gh` missing, not logged in…).
    pub problem: Option<String>,
    /// How many PRs are listed (the tab's badge).
    pub count: usize,
    /// How many "Review all" would review.
    pub to_review: usize,
    /// Reviews running or waiting.
    pub busy: usize,
    pub groups: Vec<ReviewGroup>,
    /// The selected PR, shown on the right.
    pub detail: Option<ReviewDetail>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReviewGroup {
    pub title: &'static str,
    pub rows: Vec<ReviewRow>,
}

/// One PR in the list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReviewRow {
    /// `owner/name#n`.
    pub key: String,
    pub repo: String,
    /// `name#n`.
    pub short: String,
    pub title: String,
    pub author: String,
    pub draft: bool,
    /// `✓`, `◐`, `!`, `↻`, `·`.
    pub mark: &'static str,
    /// Colour of the mark and status: `good`, `warn`, `bad`, `busy`, `dim`.
    pub class: &'static str,
    /// `2 issues · 1 question`, `reviewing…`, `no folder for … — Choose folder…`.
    pub status: String,
    /// The PR has no local folder yet: show "Choose folder…".
    pub needs_folder: bool,
    /// Since it last changed on GitHub: `12m`.
    pub age: String,
    pub selected: bool,
}

/// The selected PR and its review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReviewDetail {
    pub key: String,
    pub repo: String,
    pub short: String,
    pub title: String,
    pub url: String,
    pub author: String,
    /// `feature/x → main`.
    pub branches: String,
    pub group: &'static str,
    pub draft: bool,
    /// `none`, `waiting`, `working`, `ready`, `failed`.
    pub state: &'static str,
    pub mark: &'static str,
    pub class: &'static str,
    pub status: String,
    pub needs_folder: bool,
    pub folder: Option<String>,
    /// `has issues`, `looks good`, `needs a decision` (empty: none, or not said).
    pub verdict: String,
    /// `good`, `bad`, `warn`.
    pub verdict_class: &'static str,
    pub what: String,
    pub findings: Vec<FindingView>,
    /// What the reviewer said outside the format.
    pub other: String,
    pub error: Option<String>,
    /// `reviewed 5m ago at 1a2b3c4` (+ `· new commits since`).
    pub reviewed: String,
    pub outdated: bool,
    /// `posted 3m ago` when it was posted to GitHub.
    pub posted: Option<String>,
    /// "Review" / "Review again" (empty: can't now).
    pub review_label: String,
    pub can_review: bool,
    pub can_discuss: bool,
    pub can_post: bool,
    /// A session is already discussing it.
    pub discussing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FindingView {
    /// `bug`, `risk`, `question`, `nit`.
    pub severity: &'static str,
    /// `src/a.rs:12` (empty: not about a place).
    pub place: String,
    pub text: String,
}

/// The colour of a status mark.
pub fn mark_class(r: &PrReview) -> &'static str {
    let (mark, _) = r.status();
    match mark {
        "✓" if r.review.as_ref().is_some_and(|v| v.has_issues()) => "warn",
        "✓" => "good",
        "◐" => "busy",
        "!" => "bad",
        "↻" => "warn",
        _ => "dim",
    }
}

fn verdict_class(v: Option<Verdict>) -> &'static str {
    match v {
        Some(Verdict::LooksGood) => "good",
        Some(Verdict::HasIssues) => "bad",
        Some(Verdict::NeedsDecision) => "warn",
        None => "dim",
    }
}

fn state_name(s: ReviewState) -> &'static str {
    match s {
        ReviewState::None => "none",
        ReviewState::Waiting => "waiting",
        ReviewState::Working => "working",
        ReviewState::Ready => "ready",
        ReviewState::Failed => "failed",
    }
}

/// `2026-12-05T10:00:00Z` → Unix seconds (GitHub's timestamps; `None` if it isn't one).
pub fn parse_time(s: &str) -> Option<u64> {
    let s = s.trim();
    let (date, time) = s.split_once('T')?;
    let mut d = date.split('-').map(|p| p.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let time = time.trim_end_matches('Z');
    let time = time.split(['+', '.']).next()?;
    let mut t = time.split(':').map(|p| p.parse::<i64>().ok());
    let (hh, mm, ss) = (t.next()??, t.next()??, t.next().flatten().unwrap_or(0));
    if !(1..=12).contains(&m) || !(1..=31).contains(&day) {
        return None;
    }
    // Days since 1970-01-01 (Howard Hinnant's days_from_civil).
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days * 86_400 + hh * 3600 + mm * 60 + ss).ok()
}

/// What the tab shows, for the PR `selected` (the first one if it's gone or none).
pub fn view(report: Option<&ReviewsReport>, selected: Option<&str>, now: u64) -> ReviewsView {
    let Some(report) = report else {
        return ReviewsView {
            checked: "not checked yet".into(),
            ..Default::default()
        };
    };
    let selected = selected
        .filter(|k| report.find(k).is_some())
        .map(String::from)
        .or_else(|| report.prs.first().map(|r| r.pr.key()));
    let mut groups: Vec<ReviewGroup> = Vec::new();
    for group in [PrGroup::ToReview, PrGroup::Mine] {
        let rows: Vec<ReviewRow> = report
            .prs
            .iter()
            .filter(|r| r.pr.group == group)
            .map(|r| {
                let (mark, status) = r.status();
                let key = r.pr.key();
                ReviewRow {
                    selected: selected.as_deref() == Some(key.as_str()),
                    key,
                    repo: r.pr.repo.clone(),
                    short: r.pr.short(),
                    title: r.pr.title.clone(),
                    author: r.pr.author.clone(),
                    draft: r.pr.draft,
                    mark,
                    class: mark_class(r),
                    status,
                    needs_folder: r.folder.is_none(),
                    age: parse_time(&r.pr.updated_at)
                        .map(|t| format_age(now.saturating_sub(t)))
                        .unwrap_or_default(),
                }
            })
            .collect();
        if !rows.is_empty() {
            groups.push(ReviewGroup {
                title: group.title(),
                rows,
            });
        }
    }
    let checked = if report.checking {
        "checking…".to_string()
    } else if report.checked_at == 0 {
        "not checked yet".to_string()
    } else {
        format!(
            "checked {} ago",
            format_age(now.saturating_sub(report.checked_at))
        )
    };
    ReviewsView {
        loaded: true,
        login: report.login.clone().unwrap_or_default(),
        checked,
        checking: report.checking,
        problem: report.problem.clone(),
        count: report.prs.len(),
        to_review: report.to_review(),
        busy: report.busy(),
        groups,
        detail: selected
            .as_deref()
            .and_then(|k| report.find(k))
            .map(|r| detail(r, now)),
    }
}

fn detail(r: &PrReview, now: u64) -> ReviewDetail {
    let (mark, status) = r.status();
    let review = r.review.clone().unwrap_or_default();
    let busy = matches!(r.state, ReviewState::Waiting | ReviewState::Working);
    let has_review = r.text.is_some();
    let short_sha = |s: &str| s.chars().take(7).collect::<String>();
    let reviewed = match &r.reviewed_sha {
        Some(sha) if has_review => {
            let mut s = format!(
                "reviewed {} ago at {}",
                format_age(now.saturating_sub(r.at)),
                short_sha(sha)
            );
            if r.outdated() {
                s.push_str(" · new commits since");
            }
            s
        }
        _ => String::new(),
    };
    let branches = match (r.pr.head_ref.as_str(), r.pr.base_ref.as_str()) {
        ("", "") => String::new(),
        (h, b) => format!("{h} → {b}"),
    };
    ReviewDetail {
        key: r.pr.key(),
        repo: r.pr.repo.clone(),
        short: r.pr.short(),
        title: r.pr.title.clone(),
        url: r.pr.url.clone(),
        author: r.pr.author.clone(),
        branches,
        group: r.pr.group.title(),
        draft: r.pr.draft,
        state: state_name(r.state),
        mark,
        class: mark_class(r),
        status,
        needs_folder: r.folder.is_none(),
        folder: r.folder.as_ref().map(|f| f.display().to_string()),
        verdict: review
            .verdict
            .map(|v| v.label().to_string())
            .unwrap_or_default(),
        verdict_class: verdict_class(review.verdict),
        what: review.what.clone(),
        findings: review
            .findings
            .iter()
            .map(|f| FindingView {
                severity: f.severity.label(),
                place: f.place().unwrap_or_default(),
                text: f.text.clone(),
            })
            .collect(),
        other: review.other.clone(),
        error: r.error.clone().filter(|_| r.state == ReviewState::Failed),
        reviewed,
        outdated: r.outdated(),
        posted: r
            .posted_at
            .map(|t| format!("posted {} ago", format_age(now.saturating_sub(t)))),
        review_label: if has_review {
            "Review again".into()
        } else {
            "Review".into()
        },
        can_review: r.folder.is_some() && !busy,
        can_discuss: has_review,
        can_post: has_review,
        discussing: r.session.is_some(),
    }
}

/// What "Post…" posts for PR `key`, with the findings whose index is in `keep`.
pub fn post_text(report: Option<&ReviewsReport>, key: &str, keep: &[usize]) -> Option<String> {
    let r = report?.find(key)?;
    let review = r.review.as_ref()?;
    Some(post_body(review, keep))
}

/// The severities in the order the page shows their chips (for tests and the legend).
pub const SEVERITIES: [Severity; 4] = [
    Severity::Bug,
    Severity::Risk,
    Severity::Question,
    Severity::Nit,
];

/// The PR after (`delta` > 0) or before `current` in the list order (↑/↓ in the list).
pub fn step(report: Option<&ReviewsReport>, current: Option<&str>, delta: i32) -> Option<String> {
    let report = report?;
    let mut keys: Vec<String> = Vec::new();
    for group in [PrGroup::ToReview, PrGroup::Mine] {
        keys.extend(
            report
                .prs
                .iter()
                .filter(|r| r.pr.group == group)
                .map(|r| r.pr.key()),
        );
    }
    if keys.is_empty() {
        return None;
    }
    let i = current
        .and_then(|c| keys.iter().position(|k| k == c))
        .unwrap_or(0) as i64;
    let j = (i + i64::from(delta)).clamp(0, keys.len() as i64 - 1) as usize;
    Some(keys[j].clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use harness_core::review::{parse, PullRequest};

    fn pr(n: u64, group: PrGroup) -> PullRequest {
        PullRequest {
            repo: "acme/app".into(),
            number: n,
            title: format!("PR {n}"),
            url: format!("https://github.com/acme/app/pull/{n}"),
            author: "ana".into(),
            head_sha: format!("{n}abcdef0123"),
            base_ref: "main".into(),
            head_ref: format!("feature/{n}"),
            updated_at: "2026-12-05T10:00:00Z".into(),
            group,
            ..Default::default()
        }
    }

    fn reviewed(n: u64, group: PrGroup, text: &str) -> PrReview {
        let p = pr(n, group);
        PrReview {
            reviewed_sha: Some(p.head_sha.clone()),
            pr: p,
            state: ReviewState::Ready,
            text: Some(text.into()),
            review: Some(parse(text)),
            at: 1_000,
            folder: Some("/src/app".into()),
            ..Default::default()
        }
    }

    fn report() -> ReviewsReport {
        let issues = reviewed(
            1,
            PrGroup::ToReview,
            "Verdict: has issues\nWhat it does: Adds X.\nFindings:\n- [bug] src/a.rs:3 — off by one\n- [nit] tidy",
        );
        let good = reviewed(
            2,
            PrGroup::Mine,
            "Verdict: looks good\nWhat it does: Y.\nFindings: none",
        );
        let no_folder = PrReview {
            pr: PullRequest {
                repo: "acme/api".into(),
                ..pr(3, PrGroup::ToReview)
            },
            ..Default::default()
        };
        let failed = PrReview {
            pr: pr(4, PrGroup::ToReview),
            state: ReviewState::Failed,
            error: Some("timeout".into()),
            folder: Some("/src/app".into()),
            ..Default::default()
        };
        let working = PrReview {
            pr: pr(5, PrGroup::Mine),
            state: ReviewState::Working,
            folder: Some("/src/app".into()),
            ..Default::default()
        };
        ReviewsReport {
            login: Some("me".into()),
            checked_at: 1_000,
            prs: vec![issues, no_folder, failed, good, working],
            ..Default::default()
        }
    }

    #[test]
    fn times() {
        assert_eq!(parse_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_time("2026-12-05T10:00:00Z"), Some(1_796_464_800));
        assert_eq!(
            parse_time("2024-02-29T23:59:59.123+00:00"),
            Some(1_709_251_199)
        );
        assert_eq!(parse_time("yesterday"), None);
    }

    #[test]
    fn list_groups_marks_and_detail() {
        let r = report();
        let v = view(Some(&r), None, 1_120);
        assert!(v.loaded);
        assert_eq!(v.login, "me");
        assert_eq!(v.checked, "checked 2m ago");
        assert_eq!((v.count, v.to_review, v.busy), (5, 1, 1));
        let titles: Vec<_> = v.groups.iter().map(|g| g.title).collect();
        assert_eq!(titles, ["For me to review", "Mine"]);
        let marks: Vec<(&str, &str)> = v
            .groups
            .iter()
            .flat_map(|g| g.rows.iter().map(|r| (r.mark, r.class)))
            .collect();
        assert_eq!(
            marks,
            [
                ("✓", "warn"),
                ("!", "bad"),
                ("!", "bad"),
                ("✓", "good"),
                ("◐", "busy")
            ]
        );
        let first = &v.groups[0].rows[0];
        assert!(first.selected, "the first PR is selected by default");
        assert_eq!(first.status, "1 issue · 1 nit");
        let nf = &v.groups[0].rows[1];
        assert!(nf.needs_folder);
        assert!(nf.status.contains("Choose folder"));

        let d = v.detail.unwrap();
        assert_eq!(d.key, "acme/app#1");
        assert_eq!((d.verdict.as_str(), d.verdict_class), ("has issues", "bad"));
        assert_eq!(d.what, "Adds X.");
        assert_eq!(d.findings[0].severity, "bug");
        assert_eq!(d.findings[0].place, "src/a.rs:3");
        assert_eq!(d.findings[1].place, "");
        assert_eq!(d.branches, "feature/1 → main");
        assert_eq!(d.reviewed, "reviewed 2m ago at 1abcdef");
        assert_eq!(d.review_label, "Review again");
        assert!(d.can_review && d.can_discuss && d.can_post && !d.discussing);

        let failed = view(Some(&r), Some("acme/app#4"), 1_120).detail.unwrap();
        assert_eq!(failed.state, "failed");
        assert_eq!(failed.error.as_deref(), Some("timeout"));
        assert_eq!(failed.review_label, "Review");
        assert!(failed.can_review && !failed.can_post);

        let busy = view(Some(&r), Some("acme/app#5"), 1_120).detail.unwrap();
        assert!(!busy.can_review);
        let nf = view(Some(&r), Some("acme/api#3"), 1_120).detail.unwrap();
        assert!(nf.needs_folder && !nf.can_review);

        // A selection that's gone falls back to the first PR.
        let v = view(Some(&r), Some("acme/app#99"), 1_120);
        assert_eq!(v.detail.unwrap().key, "acme/app#1");
    }

    #[test]
    fn outdated_and_posted() {
        let mut r = report();
        r.prs[0].pr.head_sha = "fff".into();
        r.prs[0].posted_at = Some(1_060);
        let d = view(Some(&r), None, 1_120).detail.unwrap();
        assert!(d.outdated);
        assert_eq!(d.reviewed, "reviewed 2m ago at 1abcdef · new commits since");
        assert_eq!(d.posted.as_deref(), Some("posted 1m ago"));
        assert_eq!(d.mark, "↻");
        assert_eq!(d.class, "warn");
    }

    #[test]
    fn nothing_yet_and_problems() {
        let v = view(None, None, 5);
        assert!(!v.loaded && v.groups.is_empty());
        assert_eq!(v.checked, "not checked yet");
        let r = ReviewsReport {
            problem: Some("`gh` isn't logged in".into()),
            checking: true,
            ..Default::default()
        };
        let v = view(Some(&r), None, 5);
        assert_eq!(v.checked, "checking…");
        assert_eq!(v.problem.as_deref(), Some("`gh` isn't logged in"));
        assert!(v.detail.is_none());
    }

    #[test]
    fn post_text_and_stepping() {
        let r = report();
        let all = post_text(Some(&r), "acme/app#1", &[0, 1]).unwrap();
        assert!(all.contains("**bug** `src/a.rs:3` — off by one"));
        assert!(all.contains("**nit**"));
        let some = post_text(Some(&r), "acme/app#1", &[0]).unwrap();
        assert!(!some.contains("**nit**"));
        assert_eq!(post_text(Some(&r), "acme/app#4", &[]), None, "no review");
        // List order: the to-review group, then mine.
        assert_eq!(
            step(Some(&r), Some("acme/app#4"), 1).as_deref(),
            Some("acme/app#2")
        );
        assert_eq!(
            step(Some(&r), Some("acme/app#1"), -1).as_deref(),
            Some("acme/app#1")
        );
        assert_eq!(
            step(Some(&r), Some("acme/app#5"), 1).as_deref(),
            Some("acme/app#5")
        );
        assert_eq!(SEVERITIES.len(), 4);
    }
}
