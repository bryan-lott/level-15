//! Markdown -> HTML for the preview pane.
use pulldown_cmark::{CowStr, Event, Options, Parser, Tag, TagEnd, html};

/// Render Markdown to HTML. Raw HTML in the input is escaped, not passed through, and link
/// targets with any scheme but http, https or mailto are dropped (as are `//host` ones), so a
/// card cannot script the WebView. Images are never loaded: a remote image would be a tracking
/// beacon (and a way to send GET requests to loopback services), so each one is shown as a
/// link whose text is its alt text. Fenced code (including ```` ```mermaid ````) keeps
/// pulldown-cmark's `<pre><code class="language-…">`, which a client-side diagram renderer can
/// pick up later.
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
        })
        | Event::Start(Tag::Image {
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
        Event::End(TagEnd::Image) => Event::End(TagEnd::Link),
        e => e,
    });
    let mut out = String::new();
    html::push_html(&mut out, events);
    out
}

/// `url` if it is relative or http(s)/mailto, else empty. Browsers ignore ASCII whitespace and
/// control characters inside a scheme (`java\nscript:`), so those are removed before looking.
/// A scheme-relative `//host` (or `/\host`, which browsers read the same way) is not relative
/// to this app but to wherever the page came from, so it is dropped too.
fn safe_url(url: CowStr<'_>) -> CowStr<'_> {
    let compact: String = url
        .chars()
        .filter(|c| !c.is_ascii_whitespace() && !c.is_ascii_control())
        .collect();
    let mut head = compact.chars();
    if matches!(head.next(), Some('/' | '\\')) && matches!(head.next(), Some('/' | '\\')) {
        return CowStr::Borrowed("");
    }
    let end = compact.find(['/', '?', '#']).unwrap_or(compact.len());
    match compact[..end].split_once(':') {
        None => url,
        Some((scheme, _)) => match scheme.to_ascii_lowercase().as_str() {
            "http" | "https" | "mailto" => url,
            _ => CowStr::Borrowed(""),
        },
    }
}

/// Whether a clicked link leaves the app for the system browser: an absolute http, https or
/// mailto URL. Anything else (relative, `#frag`, `//host`, other schemes) is not opened.
pub fn is_external(url: &str) -> bool {
    let t = url.trim();
    let scheme = t.split_once(':').map(|(s, _)| s.to_ascii_lowercase());
    matches!(scheme.as_deref(), Some("http" | "https" | "mailto")) && !safe_url(t.into()).is_empty()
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
    fn safe_links_keep_their_target() {
        for url in [
            "https://example.com/a?b=c#d",
            "HTTP://example.com",
            "mailto:me@example.com",
            "/relative/path",
            "relative.md",
            "#frag",
            "?q=a:b",
            "a/b:c",
            "/a//b",
        ] {
            let h = render(&format!("[t]({url})"));
            assert!(
                h.contains(&format!("<a href=\"{url}\">t</a>")),
                "{url}: {h}"
            );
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
            assert_eq!(h.matches("href=\"\"").count(), 2, "{url}: {h}");
            assert!(!h.contains("src="), "{url}: {h}");
        }
    }
    #[test]
    fn images_are_never_loaded_their_alt_text_becomes_a_link() {
        for url in [
            "https://tracker.example/pixel.png",
            "http://127.0.0.1:8080/admin",
            "relative.png",
            "mailto:a@b.c",
        ] {
            let h = render(&format!("![the alt]({url} \"ttl\")"));
            assert!(!h.contains("<img"), "{url}: {h}");
            assert!(!h.contains("src="), "{url}: {h}");
            assert_eq!(
                h,
                format!("<p><a href=\"{url}\" title=\"ttl\">the alt</a></p>\n"),
                "{url}"
            );
        }
    }
    #[test]
    fn an_image_inside_a_link_keeps_its_text_in_one_link() {
        let h = render("[![alt](https://x.example/i.png)](https://y.example)");
        assert!(!h.contains("<img"), "{h}");
        assert_eq!(h.matches("</a>").count(), h.matches("<a ").count(), "{h}");
        assert!(h.contains("alt"), "{h}");
    }
    #[test]
    fn protocol_relative_urls_are_dropped() {
        for url in ["//evil.example/x", "/\\evil.example", " / /evil.example"] {
            let h = render(&format!("[t](<{url}>)"));
            assert!(!h.contains("evil"), "{url}: {h}");
            assert!(h.contains("href=\"\""), "{url}: {h}");
        }
    }
    #[test]
    fn is_external_accepts_only_absolute_web_and_mail_urls() {
        for url in [
            "http://a.example",
            "https://a.example/x?y#z",
            "HTTPS://A.example",
            "mailto:a@b.c",
            "  https://a.example ",
        ] {
            assert!(is_external(url), "{url}");
        }
        for url in [
            "",
            "#frag",
            "relative.md",
            "/abs",
            "//a.example",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "data:text/html,x",
            "ftp://a.example",
            "https//a.example",
            "http\n://x",
        ] {
            assert!(!is_external(url), "{url:?}");
        }
    }
    #[test]
    fn safe_url_ignores_whitespace_inside_the_scheme() {
        assert_eq!(&*safe_url("java\tscript:x".into()), "");
        assert_eq!(&*safe_url("java\nscript:x".into()), "");
        assert_eq!(&*safe_url("ht tp://x".into()), "ht tp://x");
    }
}
