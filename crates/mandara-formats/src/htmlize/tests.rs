use super::*;

#[test]
fn text_paragraphs_are_wrapped_and_escaped() {
    let html = text_to_html("第一段。<>&\n\n第二段。");
    assert_eq!(html, "<p>第一段。&lt;&gt;&amp;</p>\n<p>第二段。</p>\n");
}

#[test]
fn single_newlines_become_breaks() {
    let html = text_to_html("对话一。\n对话二。");
    assert_eq!(html, "<p>对话一。<br/>对话二。</p>\n");
}

#[test]
fn blank_runs_collapse() {
    let html = text_to_html("甲。\n\n\n\n\n乙。");
    assert_eq!(html, "<p>甲。</p>\n<p>乙。</p>\n");
}

#[test]
fn empty_text_stays_empty() {
    assert_eq!(text_to_html(""), "");
    assert_eq!(text_to_html("\n \n"), "");
}

#[test]
fn text_format_goes_through_the_text_converter() {
    assert_eq!(
        plugin_to_html("text", "a < b\n\nc"),
        text_to_html("a < b\n\nc")
    );
}

#[test]
fn html_format_is_sanitized() {
    // Safe structure survives (self-closing `<img/>` is re-serialized in
    // HTML5 void form).
    let html = "<p>第一段。</p>\n<figure><img src=\"/api/images/abc\"/></figure>\n";
    assert_eq!(
        plugin_to_html("html", html),
        "<p>第一段。</p>\n<figure><img src=\"/api/images/abc\"></figure>\n"
    );
}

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

#[test]
fn html_format_strips_script_and_handlers() {
    // A broken or malicious plugin cannot inject scripts, event
    // handlers, styles or foreign-content markup into the reader.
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

#[test]
fn html_format_unwraps_unknown_tags_and_filters_hrefs() {
    // Unknown tags lose their markup but keep their text; `href`s
    // must be in-page anchors / http(s) / mailto.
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

#[test]
fn unknown_format_falls_back_to_text() {
    assert_eq!(plugin_to_html("markdown", "a < b"), text_to_html("a < b"));
}
