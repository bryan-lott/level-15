//! Markdown -> HTML for the preview pane.
use pulldown_cmark::{CowStr, Event, Options, Parser, Tag, html};

/// Render Markdown to HTML. Raw HTML in the input is escaped, not passed through, and link and
/// image targets with any scheme but http, https or mailto are dropped, so a card cannot script
/// the WebView. Fenced code (including ```` ```mermaid ````) keeps pulldown-cmark's
/// `<pre><code class="language-…">`, which a client-side diagram renderer can pick up later.
pub fn render(markdown: &str) -> String {
    let opts = {
        let mut o = Options::empty();
        o.insert(Options::ENABLE_TABLES);
        o.insert(Options::ENABLE_STRIKETHROUGH);
        o.insert(Options::ENABLE_TASKLISTS);
        o
    };
    let events = Parser::new_ext(markdown, opts).map(|ev| match ev {
        Event::Html(h) | Event::InlineHtml(h) => Event::Text(h),
        Event::Start(Tag::Link {
            link_type,
            dest_url,
            title,
            id,
        }) => Event::Start(Tag::Link {
            link_type,
            dest_url: safe_url(dest_url),
            title,
            id,
        }),
        Event::Start(Tag::Image {
            link_type,
            dest_url,
            title,
            id,
        }) => Event::Start(Tag::Image {
            link_type,
            dest_url: safe_url(dest_url),
            title,
            id,
        }),
        e => e,
    });
    let mut out = String::new();
    html::push_html(&mut out, events);
    out
}

/// `url` if it is relative or http(s)/mailto, else empty. Browsers ignore ASCII whitespace and
/// control characters inside a scheme (`java\nscript:`), so those are removed before looking.
fn safe_url(url: CowStr<'_>) -> CowStr<'_> {
    let compact: String = url
        .chars()
        .filter(|c| !c.is_ascii_whitespace() && !c.is_ascii_control())
        .collect();
    let end = compact.find(['/', '?', '#']).unwrap_or(compact.len());
    match compact[..end].split_once(':') {
        None => url,
        Some((scheme, _)) => match scheme.to_ascii_lowercase().as_str() {
            "http" | "https" | "mailto" => url,
            _ => CowStr::Borrowed(""),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heading_and_emphasis() {
        let h = render("# Hi\n\nsome *em*");
        assert!(h.contains("<h1>Hi</h1>"), "{h}");
        assert!(h.contains("<em>em</em>"), "{h}");
    }
    #[test]
    fn code_fences_keep_their_language_class() {
        let h = render("```mermaid\ngraph TD; A-->B;\n```\n");
        assert!(h.contains("<code class=\"language-mermaid\">"), "{h}");
        assert!(h.contains("A--&gt;B"), "{h}");
        let h = render("```rust\nfn main() {}\n```\n");
        assert!(h.contains("<code class=\"language-rust\">"), "{h}");
    }
    #[test]
    fn block_html_is_escaped() {
        let h = render("<script>alert(1)</script>");
        assert!(!h.contains("<script>"), "{h}");
        assert!(h.contains("&lt;script&gt;"), "{h}");
    }
    #[test]
    fn inline_html_is_escaped() {
        let h = render("a <img src=x onerror=alert(1)> b");
        assert!(!h.contains("<img"), "{h}");
        assert!(h.contains("&lt;img"), "{h}");
    }
    #[test]
    fn tables_strikethrough_and_task_lists() {
        let h = render("|a|b|\n|-|-|\n|1|2|\n\n~~x~~\n\n- [x] done\n");
        assert!(h.contains("<table>"), "{h}");
        assert!(h.contains("<del>x</del>"), "{h}");
        assert!(h.contains("type=\"checkbox\""), "{h}");
    }
    #[test]
    fn empty_input_renders_nothing() {
        assert_eq!(render(""), "");
    }
    #[test]
    fn safe_links_and_images_keep_their_target() {
        for url in [
            "https://example.com/a?b=c#d",
            "HTTP://example.com",
            "mailto:me@example.com",
            "/relative/path",
            "relative.md",
            "#frag",
            "?q=a:b",
            "a/b:c",
        ] {
            let h = render(&format!("[t]({url}) ![i]({url})"));
            let n = h.matches(&format!("=\"{url}\"")).count();
            assert_eq!(n, 2, "{url}: {h}");
        }
    }
    #[test]
    fn script_schemes_are_dropped_from_links_and_images() {
        for url in [
            "javascript:alert(1)",
            "JaVaScRiPt:alert(1)",
            "data:text/html,x",
            "vbscript:x",
            "file:///etc/passwd",
            "java%0Ascript:alert(1)",
            " javascript:alert(1)",
            "ja&#x09;vascript:alert(1)",
        ] {
            let h = render(&format!("[t](<{url}>) ![i](<{url}>)"));
            assert!(!h.to_lowercase().contains("script:"), "{url}: {h}");
            assert!(!h.contains("data:"), "{url}: {h}");
            assert!(!h.contains("file:"), "{url}: {h}");
            assert!(h.contains("href=\"\""), "{url}: {h}");
            assert!(h.contains("src=\"\""), "{url}: {h}");
        }
    }
    #[test]
    fn safe_url_ignores_whitespace_inside_the_scheme() {
        assert_eq!(&*safe_url("java\tscript:x".into()), "");
        assert_eq!(&*safe_url("java\nscript:x".into()), "");
        assert_eq!(&*safe_url("ht tp://x".into()), "ht tp://x");
    }
}
