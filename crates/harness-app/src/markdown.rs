//! The agent's answers (Markdown) as HTML for the chat view. Rendered here, not in the
//! page, so what reaches the page is safe by construction: the agent's own HTML is shown as
//! text, links go only to `http`, `https` and `mailto` addresses (and open in the browser,
//! not in the app), and images are shown as links (nothing is fetched).

use pulldown_cmark::{html, CodeBlockKind, CowStr, Event, Options, Parser, Tag, TagEnd};

fn allowed(url: &str) -> bool {
    let u = url.trim_start().to_ascii_lowercase();
    u.starts_with("https://") || u.starts_with("http://") || u.starts_with("mailto:")
}

/// A code block's language, as a class name (letters, digits, `+`, `-`, `_` only).
fn lang_class(lang: &str) -> String {
    let lang: String = lang
        .split(|c: char| c.is_whitespace() || c == ',' || c == '{')
        .next()
        .unwrap_or("")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '_'))
        .take(24)
        .collect();
    lang.to_ascii_lowercase()
}

/// `md` as HTML that's safe to put in the page.
pub fn to_html(md: &str) -> String {
    let opts = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    // For each open link or image: whether it's kept as a link.
    let mut links: Vec<bool> = Vec::new();
    let events = Parser::new_ext(md, opts).filter_map(|ev| match ev {
        // The agent's own HTML is shown as text.
        Event::Html(s) | Event::InlineHtml(s) => Some(Event::Text(s)),
        Event::Start(Tag::HtmlBlock) => Some(Event::Html(CowStr::from("<p class=\"raw\">"))),
        Event::End(TagEnd::HtmlBlock) => Some(Event::Html(CowStr::from("</p>"))),
        Event::Start(Tag::Link {
            link_type,
            dest_url,
            title,
            id,
        }) => {
            let keep = allowed(&dest_url);
            links.push(keep);
            keep.then_some(Event::Start(Tag::Link {
                link_type,
                dest_url,
                title,
                id,
            }))
        }
        // An image becomes a link to it (its alt text is the link's text).
        Event::Start(Tag::Image {
            link_type,
            dest_url,
            title,
            id,
        }) => {
            let keep = allowed(&dest_url);
            links.push(keep);
            keep.then_some(Event::Start(Tag::Link {
                link_type,
                dest_url,
                title,
                id,
            }))
        }
        Event::End(TagEnd::Link) | Event::End(TagEnd::Image) => {
            let keep = links.pop().unwrap_or(false);
            keep.then_some(Event::End(TagEnd::Link))
        }
        Event::Start(Tag::CodeBlock(kind)) => {
            let lang = match &kind {
                CodeBlockKind::Fenced(l) => lang_class(l),
                CodeBlockKind::Indented => String::new(),
            };
            let class = if lang.is_empty() {
                String::new()
            } else {
                format!(" class=\"lang-{lang}\"")
            };
            Some(Event::Html(CowStr::from(format!(
                "<div class=\"code\"><button class=\"copy\" title=\"Copy\">Copy</button><pre><code{class}>"
            ))))
        }
        Event::End(TagEnd::CodeBlock) => Some(Event::Html(CowStr::from("</code></pre></div>"))),
        other => Some(other),
    });
    let mut out = String::with_capacity(md.len() * 3 / 2);
    html::push_html(&mut out, events);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_headings_lists_tables_and_code() {
        let h = to_html("## Done\n\n- one\n- **two**\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n```rust\nfn main() {}\n```\n\nuse `x`");
        assert!(h.contains("<h2>Done</h2>"), "{h}");
        assert!(h.contains("<li><strong>two</strong></li>"), "{h}");
        assert!(h.contains("<table>") && h.contains("<td>2</td>"), "{h}");
        assert!(
            h.contains("<div class=\"code\"><button class=\"copy\" title=\"Copy\">Copy</button><pre><code class=\"lang-rust\">fn main() {}\n</code></pre></div>"),
            "{h}"
        );
        assert!(h.contains("<code>x</code>"), "{h}");
    }

    #[test]
    fn the_agents_html_is_shown_as_text() {
        let h = to_html("hi <script>alert(1)</script>\n\n<img src=x onerror=alert(1)>\n\n<div onclick=\"x()\">block</div>");
        assert!(!h.contains("<script"), "{h}");
        assert!(!h.contains("<img"), "{h}");
        assert!(!h.contains("<div onclick"), "{h}");
        assert!(h.contains("&lt;script&gt;alert(1)&lt;/script&gt;"), "{h}");
        assert!(h.contains("&lt;img src=x onerror=alert(1)&gt;"), "{h}");
        // Code is text too.
        let h = to_html("```\n<script>x</script>\n```");
        assert!(h.contains("&lt;script&gt;x&lt;/script&gt;"), "{h}");
        // A language that tries to break out of its class.
        let h = to_html("```\"><script>\nx\n```");
        assert!(!h.contains("<script"), "{h}");
    }

    #[test]
    fn only_web_and_mail_links() {
        let h = to_html("[ok](https://example.com/a?b=1&c=2) [mail](mailto:a@b.c) [bad](javascript:alert(1)) [sneaky]( JAVASCRIPT:alert(1)) [file](file:///etc/passwd) [rel](./x.md)");
        assert!(
            h.contains("<a href=\"https://example.com/a?b=1&amp;c=2\">ok</a>"),
            "{h}"
        );
        assert!(h.contains("<a href=\"mailto:a@b.c\">mail</a>"), "{h}");
        assert!(!h.to_lowercase().contains("javascript"), "{h}");
        assert!(!h.contains("file://"), "{h}");
        assert!(
            h.contains("bad") && h.contains("sneaky") && h.contains("rel"),
            "{h}"
        );
        assert_eq!(h.matches("<a ").count(), 2, "{h}");
        assert_eq!(h.matches("</a>").count(), 2, "{h}");
        // Autolinks too.
        let h = to_html("<javascript:alert(1)> <https://ok.example>");
        assert!(!h.to_lowercase().contains("href=\"javascript"), "{h}");
        assert!(h.contains("href=\"https://ok.example\""), "{h}");
    }

    #[test]
    fn images_become_links() {
        let h = to_html("![chart](https://example.com/c.png) ![x](data:image/png;base64,AAAA)");
        assert!(!h.contains("<img"), "{h}");
        assert!(
            h.contains("<a href=\"https://example.com/c.png\">chart</a>"),
            "{h}"
        );
        assert!(!h.contains("data:"), "{h}");
    }
}
