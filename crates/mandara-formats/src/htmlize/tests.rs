use super::*;

/// Escape literal markup, keep single line breaks and
/// collapse blank runs into one paragraph boundary.
#[test]
fn text_escapes_markup_and_distinguishes_line_and_paragraph_breaks() {
    let html = text_to_html("第一段。<>&\n续行。\n\n\n\n第二段。");
    assert_eq!(
        html,
        "<p>第一段。&lt;&gt;&amp;<br/>续行。</p>\n<p>第二段。</p>\n"
    );
}

/// Empty or whitespace-only text must not produce an empty paragraph.
#[test]
fn empty_text_stays_empty() {
    assert_eq!(text_to_html(""), "");
    assert_eq!(text_to_html("\n \n"), "");
}

/// Only an explicit HTML format may interpret tags; unknown plugin formats use the plain text path.
#[test]
fn text_and_unknown_formats_treat_markup_as_prose() {
    for format in ["text", "markdown"] {
        assert_eq!(
            plugin_to_html(format, "<b>正文</b>\n\n下一段"),
            "<p>&lt;b&gt;正文&lt;/b&gt;</p>\n<p>下一段</p>\n",
            "format: {format}"
        );
    }
}

/// Safe paragraphs and figures survive sanitization, with images serialized as HTML void elements.
#[test]
fn html_format_preserves_safe_figure_markup() {
    let html = "<p>第一段。</p>\n<figure><img src=\"/api/images/abc\"/></figure>\n";
    assert_eq!(
        plugin_to_html("html", html),
        "<p>第一段。</p>\n<figure><img src=\"/api/images/abc\"></figure>\n"
    );
}

/// Keep image dimensions for layout but discard executable attributes on the same element.
#[test]
fn html_format_preserves_plugin_image_dimensions() {
    let html = plugin_to_html(
        "html",
        r#"<img src="/api/images/abc" width="800" height="600" onerror="alert(1)">"#,
    );
    assert!(html.contains("width=\"800\""));
    assert!(html.contains("height=\"600\""));
    assert!(!html.contains("onerror"));
}

/// Remove active subtrees, forms and inline styling without losing adjacent prose.
#[test]
fn html_format_strips_script_and_handlers() {
    let html = concat!(
        "<p>正文</p>",
        "<script>alert(1)</script>",
        "<p onclick=\"alert(2)\" style=\"color:red\">干净</p>",
        "<svg><text>svg 文本</text></svg>",
        "<iframe src=\"https://evil.example\"></iframe>",
        "<form><input name=\"x\"></form>",
    );
    let out = plugin_to_html("html", html);
    assert_eq!(out, "<p>正文</p><p>干净</p>");
}

/// Keep text inside unknown elements and strip script URLs without breaking anchors or HTTPS links.
#[test]
fn html_format_unwraps_unknown_tags_and_filters_hrefs() {
    let html = concat!(
        "<p>a <custom>文字</custom></p>",
        "<a href=\"javascript:alert(1)\">坏</a> ",
        "<a href=\"https://example.com\">好</a> ",
        "<a href=\"#sec1\">锚</a>",
    );
    let out = plugin_to_html("html", html);
    assert_eq!(
        out,
        "<p>a 文字</p><a>坏</a> <a href=\"https://example.com\">好</a> <a href=\"#sec1\">锚</a>"
    );
}
