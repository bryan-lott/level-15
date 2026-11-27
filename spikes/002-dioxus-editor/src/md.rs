//! Markdown -> HTML for the preview pane.

/// Render Markdown to HTML. ```` ```mermaid ```` fences become `<pre class="mermaid">` (escaped
/// source) so a client-side mermaid can draw them; other code keeps pulldown-cmark's output.
/// Raw HTML in the input is escaped, not passed through.
pub fn render(markdown: &str) -> String {
    use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd, html};
    let opts = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut in_mermaid = false;
    let events = Parser::new_ext(markdown, opts).map(|ev| match ev {
        Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(l))) if &*l == "mermaid" => {
            in_mermaid = true;
            Event::Html("<pre class=\"mermaid\">".into())
        }
        Event::End(TagEnd::CodeBlock) if in_mermaid => {
            in_mermaid = false;
            Event::Html("</pre>\n".into())
        }
        Event::Text(t) if in_mermaid => Event::Html(escape(&t).into()),
        Event::Html(h) | Event::InlineHtml(h) => Event::Text(h),
        e => e,
    });
    let mut out = String::new();
    html::push_html(&mut out, events);
    out
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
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
    fn mermaid_fence_becomes_pre_mermaid() {
        let h = render("```mermaid\ngraph TD; A-->B;\n```\n");
        assert!(
            h.contains("<pre class=\"mermaid\">graph TD; A--&gt;B;\n</pre>"),
            "{h}"
        );
    }
    #[test]
    fn other_fences_untouched() {
        let h = render("```rust\nfn main() {}\n```\n");
        assert!(h.contains("<code class=\"language-rust\">"), "{h}");
        assert!(!h.contains("mermaid"));
    }
    #[test]
    fn raw_html_is_escaped() {
        let h = render("<script>alert(1)</script>");
        assert!(!h.contains("<script>"), "{h}");
    }
    #[test]
    fn tables_and_strikethrough() {
        let h = render("|a|b|\n|-|-|\n|1|2|\n\n~~x~~");
        assert!(h.contains("<table>"), "{h}");
        assert!(h.contains("<del>x</del>"), "{h}");
    }
}
