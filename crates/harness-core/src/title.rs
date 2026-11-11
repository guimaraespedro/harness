//! Session titles from the first prompt.

/// Longest title, in characters.
const MAX_TITLE: usize = 40;

/// A short session title from a prompt: its first non-empty line, whitespace collapsed,
/// cut at a word boundary to at most 40 characters (with `…`). `None` for prompts that
/// make poor titles: slash commands (`/model`, `/clear`) and ones without a letter or
/// digit (e.g. answering `y` / `1` to a question).
pub fn title_from_prompt(prompt: &str) -> Option<String> {
    let line = prompt.lines().map(str::trim).find(|l| !l.is_empty())?;
    if line.starts_with('/') {
        return None;
    }
    let words: Vec<&str> = line.split_whitespace().collect();
    let text = words.join(" ");
    if text.chars().filter(|c| c.is_alphanumeric()).count() < 2 {
        return None;
    }
    if text.chars().count() <= MAX_TITLE {
        return Some(text);
    }
    let mut out = String::new();
    for w in &words {
        let extra = if out.is_empty() { 0 } else { 1 };
        if out.chars().count() + extra + w.chars().count() > MAX_TITLE - 1 {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(w);
    }
    if out.is_empty() {
        // One very long word.
        out = text.chars().take(MAX_TITLE - 1).collect();
    }
    out.push('…');
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles() {
        assert_eq!(
            title_from_prompt("  fix the   login bug\nsecond line").as_deref(),
            Some("fix the login bug")
        );
        assert_eq!(
            title_from_prompt("\n\nadd tests").as_deref(),
            Some("add tests")
        );
        let long = title_from_prompt(
            "please refactor the authentication middleware so that expired tokens are refreshed",
        )
        .unwrap();
        assert_eq!(long, "please refactor the authentication…");
        assert!(long.chars().count() <= 40);
        let word = title_from_prompt(&"x".repeat(100)).unwrap();
        assert_eq!(word.chars().count(), 40);
        for bad in ["/model opus", "y", "1", "  ", "", "?!"] {
            assert_eq!(title_from_prompt(bad), None, "{bad:?}");
        }
    }
}
