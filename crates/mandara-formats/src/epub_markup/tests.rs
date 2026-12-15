use super::*;

/// Close empty non-void XHTML tags before HTML parsing, even with quoted delimiters and a doctype.
#[test]
fn expands_empty_html_elements_with_doctype_and_quoted_delimiters() {
    let source = r#"<!DOCTYPE html><html xmlns="http://www.w3.org/1999/xhtml"><head><script data-note="> />" src="kobo.js" /><style/></head><body><iframe/><p/><p>正文</p></body></html>"#;
    let normalized = html_source(source);
    assert!(normalized.contains(r#"src="kobo.js" ></script><style></style>"#));
    assert!(normalized.contains("<iframe></iframe><p></p><p>正文</p>"));
    let html = parse_document(source);
    assert_eq!(
        html.select(&scraper::Selector::parse("p").unwrap()).count(),
        2
    );
}

/// Leave SVG, MathML, void elements and apparent tags in comments or CDATA alone.
#[test]
fn leaves_foreign_elements_void_tags_and_lookalikes_unchanged() {
    let source = r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><meta charset="utf-8"/></head><body><!-- <script/> --><p title="&lt;script/&gt;"><![CDATA[<script/>]]></p><br/><img src="pic.png"/><svg xmlns="http://www.w3.org/2000/svg"><path d="M0,0"/></svg><math xmlns="http://www.w3.org/1998/Math/MathML"><mi/></math></body></html>"#;
    assert!(matches!(html_source(source), Cow::Borrowed(_)));
    let with_empty_span = source.replace("<body>", "<body><span/>");
    assert_eq!(
        html_source(&with_empty_span),
        with_empty_span.replace("<span/>", "<span></span>")
    );
}

/// Leave malformed XML and custom entities untouched for the tolerant HTML parser.
#[test]
fn retains_html_recovery_for_non_xml_input_and_custom_entities() {
    for source in [
        "<html><head><script></script></head><body><p>正文<br/></body></html>",
        r#"<!DOCTYPE html [<!ENTITY text "<script/>">]><html><body>&text;<p>正文</p></body></html>"#,
    ] {
        assert!(matches!(html_source(source), Cow::Borrowed(_)));
    }
}

/// Do not load external DTDs or expand external entities while rewriting empty elements.
#[test]
fn does_not_fetch_external_doctypes_or_entities() {
    let source = r#"<!DOCTYPE html SYSTEM "file:///nonexistent/mandara.dtd"><html><head><script/></head><body><p>正文</p></body></html>"#;
    assert!(html_source(source).contains("<script></script>"));
    let entity = r#"<!DOCTYPE html [<!ENTITY secret SYSTEM "file:///etc/passwd">]><html><body><script/>&secret;</body></html>"#;
    assert!(matches!(html_source(entity), Cow::Borrowed(_)));
}
