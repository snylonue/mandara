//! Bridge XML empty-element syntax into the HTML parser without changing text.
use std::borrow::Cow;

use scraper::Html;

pub(crate) fn parse_document(source: &str) -> Html {
    Html::parse_document(&html_source(source))
}

fn html_source(source: &str) -> Cow<'_, str> {
    // Permit publication DOCTYPEs, but never resolve external DTDs or expand
    // custom entities. Malformed/unsupported XML retains the HTML recovery path.
    if !source.contains("/>") || source.contains("<!ENTITY") {
        return Cow::Borrowed(source);
    }
    let options = roxmltree::ParsingOptions {
        allow_dtd: true,
        nodes_limit: 1_000_000,
        entity_resolver: None,
    };
    let Ok(xml) = roxmltree::Document::parse_with_options(source, options) else {
        return Cow::Borrowed(source);
    };
    let mut out = String::new();
    let mut copied = 0;
    for node in xml.descendants().filter(|n| n.is_element()) {
        let tag = node.tag_name();
        if !matches!(tag.namespace(), None | Some("http://www.w3.org/1999/xhtml"))
            || matches!(
                tag.name(),
                "area"
                    | "base"
                    | "br"
                    | "col"
                    | "embed"
                    | "hr"
                    | "img"
                    | "input"
                    | "link"
                    | "meta"
                    | "param"
                    | "source"
                    | "track"
                    | "wbr"
            )
        {
            continue;
        }
        let range = node.range();
        let element = &source[range.clone()];
        if !element.ends_with("/>") {
            continue;
        }
        // XML supplies element boundaries: do not match lookalikes in comments,
        // CDATA, text, or attribute values, and retain qualified closing names.
        let name = element[1..]
            .split(|c: char| c.is_whitespace() || c == '/' || c == '>')
            .next()
            .unwrap();
        out.push_str(&source[copied..range.end - 2]);
        out.push_str("></");
        out.push_str(name);
        out.push('>');
        copied = range.end;
    }
    if copied == 0 {
        Cow::Borrowed(source)
    } else {
        out.push_str(&source[copied..]);
        Cow::Owned(out)
    }
}

#[cfg(test)]
mod tests;
