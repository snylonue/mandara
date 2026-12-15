use super::*;
use std::io::Write;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

/// Replace/add entries in a generated fixture without shipping real books.
fn patch_epub(bytes: &[u8], replacements: &[(&str, &[u8])]) -> Vec<u8> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    let mut writer = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).unwrap();
        let mut data = Vec::new();
        entry.read_to_end(&mut data).unwrap();
        if let Some((_, replacement)) = replacements.iter().find(|(p, _)| *p == entry.name()) {
            data = replacement.to_vec();
        }
        writer.start_file(entry.name(), opts).unwrap();
        writer.write_all(&data).unwrap();
    }
    for (path, data) in replacements {
        if archive.by_name(path).is_err() {
            writer.start_file(*path, opts).unwrap();
            writer.write_all(data).unwrap();
        }
    }
    writer.finish().unwrap().into_inner()
}

/// Self-closing active elements must not swallow later XHTML when the reader strips unsafe markup.
#[test]
fn preserves_xhtml_after_self_closing_active_elements() {
    let bytes = build_epub(&Fixture {
        version: "3.0",
        metadata_extra: "",
        spine: vec![("cover.xhtml".into(), true), ("ch.xhtml".into(), true)],
        toc: vec![],
    });
    let mut doc = EpubDoc::from_reader(std::io::Cursor::new(&bytes)).unwrap();
    let opf = doc.get_resource_str_by_path("OEBPS/content.opf").unwrap()
        .replace("</manifest>", r#"<item id="notes" href="notes.xhtml" media-type="application/xhtml+xml"/></manifest>"#);
    let cover = r#"<?xml version="1.0"?><!DOCTYPE html><html xmlns="http://www.w3.org/1999/xhtml"><head><script src="kobo.js"/></head><body><svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 1 1"><image width="1" height="1" xlink:href="images/pic.png"/></svg></body></html>"#;
    let chapter = r#"<!DOCTYPE html><html xmlns="http://www.w3.org/1999/xhtml"><head><style/><script src="kobo.js" data-note="&gt; /&gt;"/></head><body><iframe src="https://tracker.test/"/><h1>正文标题</h1><p>正文保留<a href="notes.xhtml#note">注释</a></p></body></html>"#;
    let notes = r#"<html><body><p id="note">注释正文</p></body></html>"#;
    let nav = r#"<!DOCTYPE html><html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><head><script src="kobo.js"/></head><body><nav epub:type="toc"><ol><li><a href="cover.xhtml">封面</a></li><li><a href="ch.xhtml">正文目录</a></li></ol></nav></body></html>"#;
    let bytes = patch_epub(
        &bytes,
        &[
            ("OEBPS/content.opf", opf.as_bytes()),
            ("OEBPS/cover.xhtml", cover.as_bytes()),
            ("OEBPS/ch.xhtml", chapter.as_bytes()),
            ("OEBPS/notes.xhtml", notes.as_bytes()),
            ("OEBPS/nav.xhtml", nav.as_bytes()),
        ],
    );
    for policy in [ParsePolicy::Strict, ParsePolicy::Compatible] {
        let (book, diagnostics) = parse_with_policy(&bytes, policy).unwrap();
        assert_eq!(book.chapters.len(), 3);
        assert_eq!(book.toc.len(), 2);
        assert_eq!(book.toc[1].title, "正文目录");
        assert!(book.chapters[0].content.contains("<svg"));
        assert!(book.chapters[0].content.contains("data:image/png;base64,"));
        assert!(book.chapters[1].content.contains("正文保留"));
        assert!(book.chapters[1].content.contains("epub:chapter/2#note"));
        assert!(!book.chapters[2].linear);
        assert!(book.chapters[2].content.contains("注释正文"));
        for chapter in &book.chapters {
            assert!(!chapter.content.contains("<script"));
            assert!(!chapter.content.contains("<iframe"));
            assert!(!chapter.content.contains("tracker.test"));
        }
        assert!(
            diagnostics
                .iter()
                .any(|d| d.reason == "blocked-active-content")
        );
        assert!(
            !diagnostics
                .iter()
                .any(|d| d.reason == "missing-navigation-resource")
        );
    }
    assert_eq!(extract_heading(chapter).as_deref(), Some("正文标题"));
}

/// Preserve passive HTML semantics and diagnose presentation features the reader cannot reproduce.
#[test]
fn bridges_native_passive_html_semantics_and_reports_unsupported_presentation() {
    let bytes = build_epub(&Fixture {
        version: "3.0",
        metadata_extra: "",
        spine: vec![("ch.xhtml".into(), true), ("end.xhtml".into(), true)],
        toc: vec![],
    });
    let html = r#"<html xmlns="http://www.w3.org/1999/xhtml" xml:lang="zh-CN"><body><hr/><p hidden="">隐藏内容</p><ol reversed="" type="A" start="3"><li tabindex="0">第三项</li></ol><svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink"><a xlink:href="end.xhtml#end"><text>下一章</text></a></svg><a href="HTTPS://example.test/">外部链接</a><wbr/><abbr title="全称">缩写</abbr><video><p>备用说明</p></video><img src="images/pic.png" srcset="images/pic.png 1x, images/pic.png 2x" onerror="alert(1)"/></body></html>"#;
    let bytes = patch_epub(&bytes, &[("OEBPS/ch.xhtml", html.as_bytes())]);
    let (book, diagnostics) = parse_with_diagnostics(&bytes).unwrap();
    let content = &book.chapters[0].content;
    for expected in [
        "lang=\"zh-CN\"",
        "<hr",
        "<wbr",
        "hidden=\"\"",
        "reversed=\"\"",
        "type=\"A\"",
        "tabindex=\"0\"",
        "备用说明",
        "epub:chapter/1#end",
        "HTTPS://example.test/",
    ] {
        assert!(content.contains(expected), "{expected}");
    }
    assert!(!content.contains("onerror"));
    assert!(
        diagnostics
            .iter()
            .any(|d| d.reason == "unsupported-media" && d.reference.as_deref() == Some("video"))
    );
    assert!(
        diagnostics
            .iter()
            .any(|d| d.reason == "unsupported-responsive-image-set")
    );
    assert!(
        diagnostics
            .iter()
            .any(|d| d.reason == "blocked-active-attribute")
    );
}

/// Multiple titles, descriptions, languages and refinements
/// must not collapse into one metadata value.
#[test]
fn retains_alternate_titles_descriptions_languages_and_refinements() {
    let bytes = build_epub(&Fixture {
        version: "3.0",
        metadata_extra: r##"<dc:title id="alternate" xml:lang="zh-Hant">備用標題</dc:title><meta refines="#alternate" property="title-type">short</meta><dc:description xml:lang="zh-Hans">说明正文</dc:description><dc:description xml:lang="zh-Hant">備用說明</dc:description>"##,
        spine: vec![("ch.xhtml".into(), true)],
        toc: vec![],
    });
    let book = parse(&bytes).unwrap();
    assert_eq!(book.title, "测试书");
    assert_eq!(book.description.as_deref(), Some("说明正文"));
    let metadata = book.ext.extra()["epub_metadata"].as_array().unwrap();
    let titles: Vec<_> = metadata
        .iter()
        .filter(|m| m["property"] == "title")
        .collect();
    assert_eq!(titles.len(), 2);
    assert_eq!(titles[1]["value"], "備用標題");
    assert_eq!(titles[1]["language"], "zh-Hant");
    assert_eq!(titles[1]["refinements"][0]["value"], "short");
    assert_eq!(
        metadata
            .iter()
            .filter(|m| m["property"] == "description")
            .count(),
        2
    );
}

/// Infer vertical layout only for compatible recovery of missing styles, never over publisher CSS.
#[test]
fn empty_css_vertical_recovery_is_compatible_only_and_never_overrides_publisher_styles() {
    let bytes = build_epub(&Fixture {
        version: "3.0",
        metadata_extra: "",
        spine: vec![("ch.xhtml".into(), true)],
        toc: vec![],
    });
    let mut doc = EpubDoc::from_reader(std::io::Cursor::new(&bytes)).unwrap();
    let opf = doc
        .get_resource_str_by_path("OEBPS/content.opf")
        .unwrap()
        .replace(
            "</manifest>",
            r#"<item id="css" href="style.css" media-type="text/css"/></manifest>"#,
        );
    let html = r#"<html class="vrtl"><head><link rel="stylesheet" href="style.css"/></head><body><p>竖排正文</p></body></html>"#;
    let bytes = patch_epub(
        &bytes,
        &[
            ("OEBPS/content.opf", opf.as_bytes()),
            ("OEBPS/ch.xhtml", html.as_bytes()),
            ("OEBPS/style.css", b""),
        ],
    );
    let (strict, diagnostics) = parse_with_policy(&bytes, ParsePolicy::Strict).unwrap();
    assert!(!strict.chapters[0].content.contains("data-mandara-compat"));
    assert!(
        diagnostics
            .iter()
            .all(|d| !d.reason.starts_with("compatibility-"))
    );
    let (compatible, diagnostics) = parse_with_diagnostics(&bytes).unwrap();
    assert!(
        compatible.chapters[0]
            .content
            .contains("writing-mode:vertical-rl")
    );
    assert!(
        diagnostics
            .iter()
            .any(|d| d.reason == "compatibility-empty-css-vrtl")
    );
    let css = patch_epub(
        &bytes,
        &[("OEBPS/style.css", b"html{writing-mode:horizontal-tb}")],
    );
    assert!(
        !parse(&css).unwrap().chapters[0]
            .content
            .contains("data-mandara-compat")
    );
    let inline = patch_epub(
        &bytes,
        &[(
            "OEBPS/ch.xhtml",
            html.replace(
                "<head>",
                "<head><style>html{writing-mode:horizontal-tb}</style>",
            )
            .as_bytes(),
        )],
    );
    assert!(
        !parse(&inline).unwrap().chapters[0]
            .content
            .contains("data-mandara-compat")
    );
    let fixed = patch_epub(
        &bytes,
        &[(
            "OEBPS/content.opf",
            opf.replace(
                "</metadata>",
                r#"<meta property="rendition:layout">pre-paginated</meta></metadata>"#,
            )
            .as_bytes(),
        )],
    );
    assert!(
        !parse(&fixed).unwrap().chapters[0]
            .content
            .contains("data-mandara-compat")
    );
    let missing = patch_epub(
        &bytes,
        &[(
            "OEBPS/content.opf",
            opf.replace("href=\"style.css\"", "href=\"missing.css\"")
                .as_bytes(),
        )],
    );
    assert!(
        !parse(&missing).unwrap().chapters[0]
            .content
            .contains("data-mandara-compat")
    );
}

/// Only retry broken producer links relative to the package when standard resolution fails.
#[test]
fn recovers_package_relative_producer_links_only_after_exact_resolution_fails() {
    for version in ["2.0", "3.0"] {
        let bytes = build_epub(&Fixture {
            version,
            metadata_extra: "",
            spine: vec![
                ("text/main.xhtml".into(), true),
                ("text/end.xhtml".into(), true),
            ],
            toc: vec![e("正文", "text/main.xhtml", vec![])],
        });
        let mut doc = EpubDoc::from_reader(std::io::Cursor::new(&bytes)).unwrap();
        let nav_name = if version == "2.0" {
            "toc.ncx"
        } else {
            "nav.xhtml"
        };
        let nav = doc
            .get_resource_str_by_path(format!("OEBPS/{nav_name}"))
            .unwrap();
        let opf = doc
            .get_resource_str_by_path("OEBPS/content.opf")
            .unwrap()
            .replace(
                &format!("href=\"{nav_name}\""),
                &format!("href=\"text/{nav_name}\""),
            )
            .replace(
                "</manifest>",
                r#"<item id="css" href="style.css" media-type="text/css"/></manifest>"#,
            );
        let main = r#"<html><head><link rel="stylesheet" href="style.css"/></head><body><p>正文<img src="images/pic.png"/><a href="text/end.xhtml#end">下一章</a></p></body></html>"#;
        let bytes = patch_epub(
            &bytes,
            &[
                ("OEBPS/content.opf", opf.as_bytes()),
                (&format!("OEBPS/text/{nav_name}"), nav.as_bytes()),
                ("OEBPS/text/main.xhtml", main.as_bytes()),
                (
                    "OEBPS/style.css",
                    b"body { margin:7em; background-image:url(images/pic.png) }",
                ),
            ],
        );
        let (strict, diagnostics) = parse_with_policy(&bytes, ParsePolicy::Strict).unwrap();
        assert!(strict.images.is_empty());
        assert!(
            diagnostics
                .iter()
                .any(|d| d.reason == "missing-manifest-resource")
        );
        assert!(
            diagnostics
                .iter()
                .all(|d| !d.reason.starts_with("compatibility-"))
        );
        let (compatible, diagnostics) = parse_with_diagnostics(&bytes).unwrap();
        assert_eq!(compatible.chapters.len(), 2);
        assert_eq!(compatible.images.len(), 1);
        assert_eq!(compatible.toc[0].idx, Some(0));
        assert_eq!(compatible.toc[0].title, "正文");
        assert!(compatible.chapters[0].content.contains("margin:7em"));
        assert!(
            compatible.chapters[0]
                .content
                .contains("epub:chapter/1#end")
        );
        assert!(
            diagnostics
                .iter()
                .any(|d| d.reason == "compatibility-opf-relative-reference")
        );
        assert!(
            diagnostics
                .iter()
                .all(|d| d.reason != "missing-manifest-resource"
                    && d.reason != "missing-navigation-resource")
        );
    }
}

/// Follow foreign spine fallbacks and map navigation aliases to the same readable document.
#[test]
fn resolves_foreign_spine_fallback_chains_and_navigation_aliases() {
    let bytes = build_epub(&Fixture {
        version: "3.0",
        metadata_extra: "",
        spine: vec![("foreign.bin".into(), true)],
        toc: vec![e("正文", "foreign.bin", vec![])],
    });
    let mut doc = EpubDoc::from_reader(std::io::Cursor::new(&bytes)).unwrap();
    let opf = doc.get_resource_str_by_path("OEBPS/content.opf").unwrap()
        .replace(r#"href="foreign.bin" media-type="application/xhtml+xml""#, r#"href="foreign.bin" media-type="application/octet-stream" fallback="mid""#)
        .replace("</manifest>", r#"<item id="mid" href="middle.bin" media-type="application/octet-stream" fallback="final"/><item id="final" href="fallback.xhtml" media-type="application/xhtml+xml"/></manifest>"#);
    let bytes = patch_epub(
        &bytes,
        &[
            ("OEBPS/content.opf", opf.as_bytes()),
            ("OEBPS/middle.bin", b"foreign resource"),
            (
                "OEBPS/fallback.xhtml",
                "<html><body><p>备用正文</p><a href=\"foreign.bin\">回到正文</a></body></html>"
                    .as_bytes(),
            ),
        ],
    );
    let book = parse(&bytes).unwrap();
    assert_eq!(book.chapters.len(), 1);
    assert!(book.chapters[0].linear);
    assert!(book.chapters[0].content.contains("备用正文"));
    assert!(book.chapters[0].content.contains("epub:chapter/0"));
    assert_eq!(book.toc[0].idx, Some(0));
    let cycle = patch_epub(
        &bytes,
        &[(
            "OEBPS/content.opf",
            opf.replace(r#"fallback="final""#, r#"fallback="c0""#)
                .as_bytes(),
        )],
    );
    assert!(parse(&cycle).is_err());
}

/// Keep contributor roles and creator order instead of flattening every credit into one author.
#[test]
fn preserves_multiple_creators_and_contributor_roles_in_package_order() {
    for version in ["2.0", "3.0"] {
        let extra = if version == "2.0" {
            r#"<dc:creator opf:role="aut">第二作者</dc:creator><dc:creator opf:role="aut">测试作者</dc:creator><dc:contributor opf:role="trl">译者</dc:contributor><dc:contributor opf:role="ill">画师</dc:contributor>"#
        } else {
            r##"<dc:creator id="author2">第二作者</dc:creator><meta refines="#author2" property="role" scheme="marc:relators">  aut  </meta><dc:contributor id="translator">译者</dc:contributor><meta refines="#translator" property="role" scheme="marc:relators">  trl  </meta><dc:creator id="illustrator">画师</dc:creator><meta refines="#illustrator" property="role" scheme="marc:relators">  ill  </meta>"##
        };
        let bytes = build_epub(&Fixture {
            version,
            metadata_extra: extra,
            toc: vec![],
            spine: vec![("ch.xhtml".into(), true)],
        });
        let book = parse(&bytes).unwrap();
        assert_eq!(book.authors, vec!["测试作者", "第二作者"]);
        assert_eq!(book.ext.translators().unwrap(), ["译者"]);
        assert_eq!(book.ext.illustrators().unwrap(), ["画师"]);
        let contributors = book.ext.extra()["epub_contributors"].as_array().unwrap();
        assert_eq!(contributors[0]["name"], "测试作者");
        assert!(contributors.iter().any(|c| {
            c["roles"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["value"] == "ill")
        }));
    }
}

/// Cross-document footnotes remain reachable without inserting auxiliary pages into linear reading.
#[test]
fn links_across_documents_and_auxiliary_footnotes_without_changing_linear_order() {
    for version in ["2.0", "3.0"] {
        let bytes = build_epub(&Fixture {
            version,
            metadata_extra: "",
            spine: vec![
                ("Notes/foot.xhtml".into(), false),
                ("Text/main.xhtml".into(), true),
                ("Text/end.xhtml".into(), true),
            ],
            toc: vec![e(
                "正文",
                "Text/main.xhtml",
                vec![e("注释", "Notes/foot.xhtml#note%20one", vec![])],
            )],
        });
        let mut doc = EpubDoc::from_reader(std::io::Cursor::new(&bytes)).unwrap();
        let opf = doc.get_resource_str_by_path("OEBPS/content.opf").unwrap()
            .replace("</manifest>", r#"<item id="extra" href="Notes/extra.xhtml" media-type="application/xhtml+xml"/></manifest>"#);
        let main = r##"<html><body><p id="back">正文<a href="../Notes/foot.xhtml?reader=1#note%20one">注释</a><a href="../Notes/extra.xhtml">附录</a><a href="#back">本页</a><a href="missing.xhtml">不存在</a></p></body></html>"##;
        let foot = r#"<html><body><p id="note one">注释<a href="../Text/main.xhtml#back">返回</a></p></body></html>"#;
        let bytes = patch_epub(
            &bytes,
            &[
                ("OEBPS/content.opf", opf.as_bytes()),
                ("OEBPS/Text/main.xhtml", main.as_bytes()),
                ("OEBPS/Notes/foot.xhtml", foot.as_bytes()),
                (
                    "OEBPS/Notes/extra.xhtml",
                    "<html><body>附录</body></html>".as_bytes(),
                ),
            ],
        );
        let (book, diagnostics) = parse_with_diagnostics(&bytes).unwrap();
        assert_eq!(
            book.chapters.iter().map(|c| c.linear).collect::<Vec<_>>(),
            vec![true, true, false, false]
        );
        assert!(
            book.chapters[0]
                .content
                .contains("epub:chapter/2#note%20one")
        );
        assert!(book.chapters[0].content.contains("epub:chapter/3"));
        assert!(book.chapters[0].content.contains("href=\"#back\""));
        assert!(book.chapters[2].content.contains("epub:chapter/0#back"));
        assert_eq!(book.toc[0].children[0].idx, Some(2));
        assert_eq!(book.toc[0].children[0].frag.as_deref(), Some("note one"));
        assert!(
            diagnostics
                .iter()
                .any(|d| d.reason == "unreachable-internal-link")
        );
    }
}

/// Preserve passive styles, SVG and math while preventing active or remote resource loading.
#[test]
fn preserves_css_semantics_svg_math_and_blocks_active_resources() {
    let bytes = build_epub(&Fixture {
        version: "3.0",
        metadata_extra: "",
        toc: vec![],
        spine: vec![("Text/ch.xhtml".into(), true), ("art.svg".into(), true)],
    });
    let mut doc = EpubDoc::from_reader(std::io::Cursor::new(&bytes)).unwrap();
    let opf = doc.get_resource_str_by_path("OEBPS/content.opf").unwrap()
        .replace(r#"href="art.svg" media-type="application/xhtml+xml""#, r#"href="art.svg" media-type="image/svg+xml""#)
        .replace("</manifest>", r#"<item id="style" href="Styles/main.css" media-type="text/css"/><item id="import" href="Styles/nested.css" media-type="text/css"/><item id="font" href="Fonts/test.woff2" media-type="font/woff2"/><item id="art" href="image.svg" media-type="image/svg+xml"/></manifest>"#);
    let xhtml = r##"<html lang="zh-CN" dir="rtl" class="book"><head><link rel="stylesheet" href="../Styles/main.css"/><style>.inline { letter-spacing:0.2em }</style><meta http-equiv="refresh" content="0;url=https://tracker.test"/></head><body><section class="inline" aria-label="正文" style="text-indent:2em"><p>正文<ruby>字<rt>zì</rt></ruby></p><img src="../image.svg"/><svg viewBox="0 0 10 10"><defs><path id="shape" d="M0,0L10,10"/></defs><use href="#shape"/><image href="../images/pic.png"/></svg><math xmlns="http://www.w3.org/1998/Math/MathML"><mfrac><mi>a</mi><mi>b</mi></mfrac></math><script>evil()</script><iframe src="https://tracker.test"/><form><input/></form><img onerror="evil()" src="https://tracker.test/a.png"/></section></body></html>"##;
    let css = r#"@import "nested.css"; @import url(https://tracker.test/t.css); @font-face{font-family:book;src:url('../Fonts/test.woff2')} body{writing-mode:vertical-rl} .book p{text-indent:2em;background-image:url('../images/pic.png?size=1')} .remote{background:url(https://tracker.test/p.png)}"#;
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="red"/><script>evil()</script><image href="image.svg"/><foreignObject><p>unsafe</p></foreignObject></svg>"##;
    let bytes = patch_epub(
        &bytes,
        &[
            ("OEBPS/content.opf", opf.as_bytes()),
            ("OEBPS/Text/ch.xhtml", xhtml.as_bytes()),
            ("OEBPS/Styles/main.css", css.as_bytes()),
            (
                "OEBPS/Styles/nested.css",
                b"p{margin-bottom:2em} @import 'main.css';",
            ),
            ("OEBPS/Fonts/test.woff2", b"test-font"),
            ("OEBPS/image.svg", svg.as_bytes()),
            ("OEBPS/art.svg", svg.as_bytes()),
        ],
    );
    let (book, diagnostics) = parse_with_diagnostics(&bytes).unwrap();
    assert_eq!(book.chapters.len(), 2);
    let content = &book.chapters[0].content;
    assert!(content.starts_with("<!doctype html>"));
    assert!(content.contains("writing-mode:vertical-rl"));
    assert!(content.contains("margin-bottom:2em"));
    assert!(content.contains("data:font/woff2;base64,"));
    assert!(content.contains("data:image/png;base64,"));
    assert!(content.contains("aria-label=\"正文\""));
    assert!(content.contains("style=\"text-indent:2em\""));
    assert!(content.contains("viewBox=\"0 0 10 10\""));
    assert!(content.contains("<mfrac>"));
    assert!(content.contains("image:0"));
    assert!(!content.contains("tracker.test"));
    assert!(!content.contains("evil()"));
    assert!(!content.contains("http-equiv"));
    assert!(book.chapters[1].content.contains("<rect"));
    assert!(book.images.iter().any(|i| i.mime == "image/svg+xml"));
    let svg = std::str::from_utf8(&book.images[0].bytes).unwrap();
    roxmltree::Document::parse(svg).unwrap();
    assert!(!svg.contains("evil"));
    assert!(
        diagnostics
            .iter()
            .any(|d| d.reason == "blocked-active-content")
    );
    assert!(
        diagnostics
            .iter()
            .any(|d| d.reason == "cyclic-stylesheet-import")
    );
    assert!(
        diagnostics
            .iter()
            .any(|d| d.reason == "cyclic-resource-reference")
    );
}

/// Select the namespaced TOC token rather than the first navigation block in the document.
#[test]
fn selects_toc_tokens_and_namespace_not_first_landmarks_nav() {
    for tokens in ["toc", "toc landmarks", "landmarks toc"] {
        let xml = format!(
            r#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:e="http://www.idpf.org/2007/ops"><body><nav e:type="landmarks"><ol><li><a href="cover.xhtml">封面</a></li></ol></nav><nav e:type="{tokens}"><ol><li><a href="../Text/ch.xhtml#section">章节</a></li></ol></nav></body></html>"#
        );
        let branches = parse_nav_branches(&xml, Path::new("OPS/Nav/nav.xhtml"));
        assert_eq!(branches.len(), 1);
        assert_eq!(branches[0].title, "章节");
        assert_eq!(branches[0].path.as_ref().unwrap().path, "OPS/Text/ch.xhtml");
    }
    let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:e="http://www.idpf.org/2007/ops"><body><nav e:type="page-list"><ol><li><a href="a.xhtml">页码</a></li></ol></nav></body></html>"#;
    assert!(parse_nav_branches(xml, Path::new("OPS/nav.xhtml")).is_empty());
}

/// Honor the spine's NCX choice and use a stable fallback
/// when the package declaration is malformed.
#[test]
fn selects_spine_ncx_and_deterministic_malformed_package_fallback() {
    let bytes = build_epub(&Fixture {
        version: "2.0",
        metadata_extra: "",
        spine: vec![("ch.xhtml".into(), true)],
        toc: vec![e("指定目录", "ch.xhtml", vec![])],
    });
    let mut doc = EpubDoc::from_reader(std::io::Cursor::new(&bytes)).unwrap();
    let opf = doc
        .get_resource_str_by_path("OEBPS/content.opf")
        .unwrap()
        .replace(
            "</manifest>",
            r#"<item id="other" href="aaa.ncx" media-type="application/x-dtbncx+xml"/></manifest>"#,
        );
    let other = r#"<ncx><navMap><navPoint><navLabel><text>备用目录</text></navLabel><content src="ch.xhtml"/></navPoint></navMap></ncx>"#;
    let selected = patch_epub(
        &bytes,
        &[
            ("OEBPS/content.opf", opf.as_bytes()),
            ("OEBPS/aaa.ncx", other.as_bytes()),
        ],
    );
    assert_eq!(parse(&selected).unwrap().chapters[0].title, "指定目录");
    let fallback = patch_epub(
        &selected,
        &[(
            "OEBPS/content.opf",
            opf.replace(r#"toc="ncx""#, r#"toc="missing""#).as_bytes(),
        )],
    );
    for _ in 0..8 {
        assert_eq!(parse(&fallback).unwrap().chapters[0].title, "备用目录");
    }
}

/// A fragment-only navigation link targets the navigation document itself, not the package root.
#[test]
fn local_navigation_fragments_resolve_against_the_navigation_document() {
    let xml = r##"<html><body><nav epub:type="toc"><ol><li><a href="#section">小节</a></li></ol></nav></body></html>"##;
    let branches = parse_nav_branches(xml, Path::new("OPS/nav.xhtml"));
    assert_eq!(branches[0].path.as_ref().unwrap().path, "OPS/nav.xhtml");
    assert_eq!(
        branches[0].path.as_ref().unwrap().fragment.as_deref(),
        Some("section")
    );
    let ncx = r##"<ncx><navMap><navPoint><navLabel><text>小节</text></navLabel><content src="#section"/></navPoint></navMap></ncx>"##;
    assert_eq!(
        parse_ncx_branches(ncx, Path::new("OPS/toc.ncx"))[0]
            .path
            .as_ref()
            .unwrap()
            .path,
        "OPS/toc.ncx"
    );
}

/// Linear spine entries must not be discarded just because they lack headings or substantial prose.
#[test]
fn preserves_headingless_short_blank_and_image_only_linear_documents() {
    for version in ["2.0", "3.0"] {
        let bytes = build_epub(&Fixture {
            version,
            metadata_extra: "",
            toc: vec![],
            spine: vec![
                ("title.xhtml".into(), true),
                ("short.xhtml".into(), true),
                ("blank.xhtml".into(), true),
                ("pic.xhtml".into(), true),
                ("cover.xhtml".into(), false),
            ],
        });
        let bytes = patch_epub(
            &bytes,
            &[
                (
                    "OEBPS/short.xhtml",
                    "<html><body><p>短篇。</p></body></html>".as_bytes(),
                ),
                ("OEBPS/blank.xhtml", b"<html><body></body></html>"),
            ],
        );
        let book = parse(&bytes).unwrap();
        assert_eq!(book.chapters.len(), 5);
        assert!(book.chapters[0].content.contains("测试作者"));
        assert!(book.chapters[1].content.contains("短篇。"));
        assert!(book.chapters[2].content.contains("<body></body>"));
        assert!(book.chapters[3].content.contains("image:0"));
        assert_eq!(book.toc.len(), 4);
    }
}

/// Resolve relative paths from nested documents without
/// treating queries or escapes as ZIP name text.
#[test]
fn resolves_nested_nav_images_queries_and_encoded_names() {
    let bytes = build_epub(&Fixture {
        version: "3.0",
        spine: vec![("Text/chapter one.xhtml".into(), true)],
        toc: vec![],
        metadata_extra: "",
    });
    let mut doc = EpubDoc::from_reader(std::io::Cursor::new(&bytes)).unwrap();
    let opf = doc
        .get_resource_str_by_path("OEBPS/content.opf")
        .unwrap()
        .replace(
            "Text/chapter one.xhtml",
            "Text/./chapter%20one.xhtml?edition=1",
        )
        .replace("nav.xhtml", "Navigation/nav.xhtml");
    let bytes = patch_epub(&bytes, &[
        ("OEBPS/content.opf", opf.as_bytes()),
        ("OEBPS/Navigation/nav.xhtml", r#"<html><body><nav epub:type="toc"><ol><li><a href="../Text/chapter%20one.xhtml?reader=1#part%20two">测试章节</a></li></ol></nav></body></html>"#.as_bytes()),
        ("OEBPS/Text/chapter one.xhtml", r#"<html><body><h1>测试章节</h1><p id="part two">正文</p><img src="../images/./pic.png?size=1#xywh=0,0,1,1"/></body></html>"#.as_bytes()),
    ]);
    let book = parse(&bytes).unwrap();
    assert_eq!(book.chapters[0].title, "测试章节");
    assert_eq!(book.toc[0].idx, Some(0));
    assert_eq!(book.toc[0].frag.as_deref(), Some("part two"));
    assert_eq!(book.images.len(), 1);
    assert!(book.chapters[0].content.contains("image:0"));
}

/// Only compatible parsing may recover a raster image missing from the manifest.
#[test]
fn recovers_undeclared_raster_images_only_in_compatible_mode() {
    for version in ["2.0", "3.0"] {
        let bytes = build_epub(&Fixture {
            version,
            metadata_extra: "",
            spine: vec![("Text/ch.xhtml".into(), true), ("pic.xhtml".into(), true)],
            toc: vec![e("旧目录标题", "Text/ch.xhtml", vec![])],
        });
        let href = "../images/%E5%9B%BE%25%20one.bin?size=1#part";
        let chapter = format!(
            r#"<html><body><p style="background-image:url('{href}')">第一章正文</p><img src="{href}"/><img src="{href}"/></body></html>"#
        );
        let bytes = patch_epub(
            &bytes,
            &[
                ("OEBPS/Text/ch.xhtml", chapter.as_bytes()),
                (
                    "OEBPS/pic.xhtml",
                    br#"<html><body><img src="images/%E5%9B%BE%25%20one.bin"/></body></html>"#,
                ),
                ("OEBPS/images/图% one.bin", PNG_1PX),
            ],
        );
        let (strict, strict_issues) = parse_with_policy(&bytes, ParsePolicy::Strict).unwrap();
        assert!(strict.images.is_empty());
        assert!(
            strict_issues
                .iter()
                .any(|d| d.reason == "missing-manifest-resource")
        );
        let (book, issues) = parse_with_diagnostics(&bytes).unwrap();
        assert_eq!(book.chapters.len(), 2);
        assert_eq!(book.images.len(), 1);
        assert_eq!(book.images[0].bytes, PNG_1PX);
        assert_eq!(book.images[0].mime, "image/png");
        assert_eq!(
            book.chapters[0].content.matches("src=\"image:0\"").count(),
            2
        );
        assert!(book.chapters[0].content.contains("data:image/png;base64,"));
        assert!(book.chapters[1].content.contains("src=\"image:0\""));
        assert_eq!(book.chapters[0].title, "旧目录标题");
        assert_eq!(book.toc[0].title, "旧目录标题");
        assert!(book.chapters[0].content.contains("第一章正文"));
        assert_eq!(
            issues
                .iter()
                .filter(|d| d.reason == "compatibility-undeclared-raster-image")
                .count(),
            4
        );
    }
}

// Header-only synthetic samples exercise MIME inference, not image decoding.
const JPEG_HEADER: &[u8] = &[0xff, 0xd8, 0xff, 0xc0, 0, 17, 8, 0, 1, 0, 1, 3];
const GIF_HEADER: &[u8] = b"GIF89a\x01\x00\x01\x00\x00\x00";
const WEBP_HEADER: &[u8] =
    b"RIFF\x16\x00\x00\x00WEBPVP8X\x0a\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00";

/// Identify recovered image formats from their bytes rather than trusting the filename extension.
#[test]
fn infers_undeclared_raster_mime_from_headers_not_extensions() {
    let bytes = build_epub(&Fixture {
        version: "2.0",
        metadata_extra: "",
        spine: vec![("ch.xhtml".into(), true)],
        toc: vec![],
    });
    let bytes = patch_epub(&bytes, &[
        ("OEBPS/ch.xhtml", br#"<html><body><img src="a.jpg"/><img src="b.png"/><img src="c.bin"/><img src="d.gif"/></body></html>"#),
        ("OEBPS/a.jpg", PNG_1PX), ("OEBPS/b.png", JPEG_HEADER),
        ("OEBPS/c.bin", GIF_HEADER), ("OEBPS/d.gif", WEBP_HEADER),
    ]);
    let (book, issues) = parse_with_diagnostics(&bytes).unwrap();
    let mimes: Vec<_> = book
        .images
        .iter()
        .map(|image| image.mime.as_str())
        .collect();
    assert_eq!(
        mimes,
        ["image/png", "image/jpeg", "image/gif", "image/webp"]
    );
    assert_eq!(
        issues
            .iter()
            .filter(|d| d.reason == "compatibility-undeclared-raster-image")
            .count(),
        4
    );
}

/// An exact image path outranks a declared image found only by package-relative recovery.
#[test]
fn undeclared_exact_image_wins_over_manifested_package_relative_alternative() {
    let bytes = build_epub(&Fixture {
        version: "3.0",
        metadata_extra: "",
        spine: vec![("Text/ch.xhtml".into(), true)],
        toc: vec![],
    });
    let bytes = patch_epub(&bytes, &[
        ("OEBPS/Text/ch.xhtml", br#"<html><body><img src="images/pic.png"/><img src="../images/pic.png"/></body></html>"#),
        ("OEBPS/Text/images/pic.png", GIF_HEADER),
    ]);
    let (book, issues) = parse_with_diagnostics(&bytes).unwrap();
    assert_eq!(book.images.len(), 2);
    assert_eq!(book.images[0].bytes, GIF_HEADER);
    assert_eq!(book.images[0].mime, "image/gif");
    assert_eq!(book.images[1].bytes, PNG_1PX);
    assert!(
        !issues
            .iter()
            .any(|d| d.reason == "compatibility-opf-relative-reference")
    );
}

/// Missing files, active content and unrecognized bytes
/// cannot be recovered as raster illustrations.
#[test]
fn undeclared_recovery_rejects_active_missing_and_unrecognized_resources() {
    let bytes = build_epub(&Fixture {
        version: "3.0",
        metadata_extra: "",
        spine: vec![("ch.xhtml".into(), true)],
        toc: vec![],
    });
    let mut zero_size_png = PNG_1PX.to_vec();
    zero_size_png[16..20].fill(0);
    let bytes = patch_epub(&bytes, &[
        ("OEBPS/ch.xhtml", br#"<html><head><link rel="stylesheet" href="undeclared.css"/><style>@font-face { font-family: missing; src: url('font.woff'); }</style></head><body><img src="absent.png"/><img src="active.jpg"/><img src="vector.jpg"/><img src="truncated.png"/><img src="zero.png"/><img src="https://epub.invalid/OEBPS/images/pic.png"/><img src="//tracker.test/a.png"/><img src="javascript:alert(1)"/><img src="file:///etc/passwd"/></body></html>"#),
        ("OEBPS/active.jpg", b"<html><script>alert(1)</script></html>"),
        ("OEBPS/vector.jpg", br#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#),
        ("OEBPS/truncated.png", b"\x89PNG\r\n\x1a\n"),
        ("OEBPS/zero.png", &zero_size_png),
        ("OEBPS/undeclared.css", b"body { color: red; }"),
        ("OEBPS/font.woff", b"wOFF font data"),
    ]);
    let (book, issues) = parse_with_diagnostics(&bytes).unwrap();
    assert_eq!(book.images.len(), 2);
    for (idx, (reference, data)) in [
        ("truncated.png", b"\x89PNG\r\n\x1a\n".as_slice()),
        ("zero.png", zero_size_png.as_slice()),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(book.images[idx].bytes, data);
        assert_eq!(book.images[idx].mime, "image/png");
        assert!(
            book.chapters[0]
                .content
                .contains(&format!("src=\"image:{idx}\""))
        );
        assert!(issues.iter().any(|d| {
            d.reason == "compatibility-undeclared-raster-image"
                && d.reference.as_deref() == Some(reference)
        }));
    }
    assert_eq!(book.chapters[0].content.matches("src=").count(), 2);
    assert!(!book.chapters[0].content.contains("color: red"));
    assert!(
        issues
            .iter()
            .any(|d| d.reason == "blocked-non-container-url")
    );
    for reference in [
        "absent.png",
        "active.jpg",
        "vector.jpg",
        "undeclared.css",
        "font.woff",
    ] {
        assert!(
            issues
                .iter()
                .any(|d| d.reason == "missing-manifest-resource"
                    && d.reference.as_deref() == Some(reference)),
            "{reference}"
        );
    }
}

/// Recovery must not reinterpret an explicit or contradictory manifest media type.
#[test]
fn undeclared_recovery_never_overrides_declared_or_conflicting_media_types() {
    let bytes = build_epub(&Fixture {
        version: "2.0",
        metadata_extra: "",
        spine: vec![("ch.xhtml".into(), true)],
        toc: vec![],
    });
    let mut doc = EpubDoc::from_reader(std::io::Cursor::new(&bytes)).unwrap();
    let opf = doc.get_resource_str_by_path("OEBPS/content.opf").unwrap();
    for declaration in [
        r#"<item id="pic" href="images/pic.png" media-type="text/html"/>"#,
        r#"<item id="pic" href="images/pic.png" media-type="image/png"/><item id="duplicate" href="images/pic.png" media-type="image/jpeg"/>"#,
    ] {
        let opf = opf.replace(
            r#"<item id="pic" href="images/pic.png" media-type="image/png"/>"#,
            declaration,
        );
        let bytes = patch_epub(
            &bytes,
            &[
                ("OEBPS/content.opf", opf.as_bytes()),
                (
                    "OEBPS/ch.xhtml",
                    br#"<html><body><img src="images/pic.png"/></body></html>"#,
                ),
            ],
        );
        let (book, issues) = parse_with_diagnostics(&bytes).unwrap();
        assert!(book.images.is_empty());
        assert!(
            !issues
                .iter()
                .any(|d| d.reason == "compatibility-undeclared-raster-image")
        );
        assert!(issues.iter().any(|d| matches!(
            d.reason,
            "unsupported-image-media-type" | "conflicting-manifest-media-types"
        )));
    }
}

const PNG_1PX: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x62, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

/// A TOC entry fixture: `label`, the spine file it links to
/// ("" = pure group without a link), and its nested entries
/// (arbitrary depth).
struct TocFixture {
    label: String,
    file: String,
    children: Vec<TocFixture>,
}

/// Shorthand for building [`TocFixture`] trees.
fn e(label: &str, file: &str, children: Vec<TocFixture>) -> TocFixture {
    TocFixture {
        label: label.into(),
        file: file.into(),
        children,
    }
}

struct Fixture {
    version: &'static str,
    spine: Vec<(String, bool)>, // (file name, linear)
    toc: Vec<TocFixture>,
    /// Raw XML injected into `<metadata>` (extra dc elements for the
    /// extended-metadata tests).
    metadata_extra: &'static str,
}

/// Minimal but spec-shaped EPUB: container.xml + OPF + (NCX or nav) +
/// XHTML chapter documents. Written with Stored entries (no compression).
fn build_epub(fx: &Fixture) -> Vec<u8> {
    let mut buf = Vec::new();
    {
        let mut w = ZipWriter::new(std::io::Cursor::new(&mut buf));
        let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        let add = |w: &mut ZipWriter<_>, path: &str, data: &str| {
            w.start_file(path, opts).unwrap();
            w.write_all(data.as_bytes()).unwrap();
        };
        add(&mut w, "mimetype", "application/epub+zip");
        add(
            &mut w,
            "META-INF/container.xml",
            r#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles>
</container>"#,
        );

        {
            w.start_file("OEBPS/images/pic.png", opts).unwrap();
            w.write_all(PNG_1PX).unwrap();
        }

        let mut manifest = String::new();
        let mut spine = String::new();
        for (i, (file, linear)) in fx.spine.iter().enumerate() {
            manifest.push_str(&format!(
                r#"<item id="c{i}" href="{file}" media-type="application/xhtml+xml"/>"#
            ));
            spine.push_str(&format!(
                r#"<itemref idref="c{i}"{} />"#,
                if *linear { "" } else { r#" linear="no""# }
            ));
        }
        let toc_file = if fx.version == "3.0" {
            "nav.xhtml"
        } else {
            "toc.ncx"
        };
        if fx.version == "3.0" {
            manifest.push_str(&format!(
                r#"<item id="nav" href="{toc_file}" media-type="application/xhtml+xml" properties="nav"/>"#
            ));
            // EPUB 3 cover: exactly one manifest item carries the
            // `cover-image` property.
            manifest.push_str(
                r#"<item id="cover-image" href="images/pic.png" media-type="image/png" properties="cover-image"/>"#,
            );
        } else {
            manifest.push_str(&format!(
                r#"<item id="ncx" href="{toc_file}" media-type="application/x-dtbncx+xml"/><item id="pic" href="images/pic.png" media-type="image/png"/>"#
            ));
        }
        let spine_xml = if fx.version == "3.0" {
            format!(r#"<spine>{spine}</spine>"#)
        } else {
            // EPUB 2: spine declares its TOC via the `toc` attribute.
            format!(r#"<spine toc="ncx">{spine}</spine>"#)
        };
        add(
            &mut w,
            "OEBPS/content.opf",
            &format!(
                r#"<?xml version="1.0"?>
<package xmlns="http://www.idpf.org/2007/opf" version="{v}" unique-identifier="uid">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:opf="http://www.idpf.org/2007/opf">
    <dc:identifier id="uid">test-{v}</dc:identifier>
    <dc:title>测试书</dc:title>
    <dc:creator>测试作者</dc:creator>
    {extra}
  </metadata>
  <manifest>{manifest}</manifest>
  {spine_xml}
</package>"#,
                v = fx.version,
                extra = fx.metadata_extra,
            ),
        );

        if fx.version == "3.0" {
            fn nav_li(entry: &TocFixture) -> String {
                let head = if entry.file.is_empty() {
                    format!("<span>{}</span>", entry.label)
                } else {
                    format!(r#"<a href="{}">{}</a>"#, entry.file, entry.label)
                };
                let inner = if entry.children.is_empty() {
                    String::new()
                } else {
                    format!(
                        "<ol>{}</ol>",
                        entry.children.iter().map(nav_li).collect::<String>()
                    )
                };
                format!("<li>{head}{inner}</li>")
            }
            let nav_items = fx.toc.iter().map(nav_li).collect::<String>();
            add(
                &mut w,
                "OEBPS/nav.xhtml",
                &format!(
                    r#"<?xml version="1.0"?>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
<head><title>目录</title></head>
<body><nav epub:type="toc"><ol>{nav_items}</ol></nav></body>
</html>"#
                ),
            );
        } else {
            fn ncx_points(entries: &[TocFixture], order: &mut usize) -> String {
                let mut out = String::new();
                for entry in entries {
                    let id = *order;
                    *order += 1;
                    let content = if entry.file.is_empty() {
                        String::new()
                    } else {
                        format!(r#"<content src="{}"/>"#, entry.file)
                    };
                    out.push_str(&format!(
                        r#"<navPoint id="np{id}" playOrder="{id}"><navLabel><text>{}</text></navLabel>{content}{}</navPoint>"#,
                        entry.label,
                        ncx_points(&entry.children, order)
                    ));
                }
                out
            }
            let mut order = 0usize;
            let nav_points = ncx_points(&fx.toc, &mut order);
            add(
                &mut w,
                "OEBPS/toc.ncx",
                &format!(
                    r#"<?xml version="1.0"?>
<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/" version="2005-1">
  <navMap>{nav_points}</navMap>
</ncx>"#
                ),
            );
        }

        let chapter_body = r##"<body>
  <script>alert("xss")</script>
  <h1>正文标题 {i}</h1>
  <p>第一段，内有<ruby>注音<rt>zhùyīn</rt></ruby>和<strong>强调</strong>。</p>
  <p><img src="images/pic.png" alt="插图"/></p>
  <p onclick="alert(1)" style="color:red">干净段落</p>
  <a href="#sec1">段内锚点</a> <a href="ch2.xhtml">跨章链接</a> <a href="https://example.com">外部</a>
  <svg><circle r="1"/><text>svg 文本</text></svg>
  <table><tr><th>列</th></tr><tr><td>值</td></tr></table>
</body>"##;
        for (i, (file, _)) in fx.spine.iter().enumerate() {
            let doc = if file.starts_with("pic") {
                // Illustration plate: image only, no text.
                r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><title>插图</title></head><body><p><img src="images/pic.png" alt="插图"/></p></body></html>"#
            } else if file.starts_with("cover") {
                r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><title>封面</title></head><body><p>封面图片</p></body></html>"#
            } else if file.starts_with("title") {
                // Front matter page: linked in the spine but not in the
                // TOC, no heading of its own.
                r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><title>书名页</title></head><body><p>测试书</p><p>测试作者 著</p></body></html>"#
            } else if file.starts_with("main") {
                // Main-content page without a heading, as produced by the
                // affected EPUB.
                r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><title>未知</title></head><body><p>正文内容正文内容正文内容正文内容正文内容正文内容正文内容正文内容正文内容正文内容正文内容正文内容正文内容正文内容正文内容正文内容正文内容正文内容正文内容正文内容</p></body></html>"#
            } else if file.starts_with("note") {
                // Auxiliary footnote page incorrectly listed in the NCX.
                r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><title>未知</title></head><body><dl><dt>[<a>←</a>]</dt><dd><p>注</p></dd></dl></body></html>"#
            } else {
                &format!(
                    r###"<html xmlns="http://www.w3.org/1999/xhtml"><head><title>章节</title></head>{chapter_body}"###
                )
            };
            let doc = doc.replace("{i}", &i.to_string());
            add(&mut w, &format!("OEBPS/{file}"), &doc);
        }
        w.finish().unwrap();
    }
    buf
}

/// EPUB 2 combines spine order with NCX labels and rewrites embedded images for the reader.
#[test]
fn parses_epub2_spine_toc_and_html() {
    let bytes = build_epub(&Fixture {
        version: "2.0",
        spine: vec![
            ("cover.xhtml".into(), false),
            ("title.xhtml".into(), true), // front matter: no TOC entry, no heading
            ("ch1.xhtml".into(), true),
            ("ch2.xhtml".into(), true),
            ("ch2b.xhtml".into(), true),
        ],
        metadata_extra: "",
        toc: vec![
            e("第一章 起点", "ch1.xhtml", vec![]),
            e(
                "第二章 风起",
                "ch2.xhtml",
                vec![e("第二章之二", "ch2b.xhtml", vec![])],
            ),
        ],
    });
    let book = parse(&bytes).unwrap();
    // Only the non-linear cover is excluded; front matter remains in order.
    assert_eq!(book.chapters.len(), 5);
    assert_eq!(book.chapters[0].title, "第 1 章");
    assert_eq!(book.chapters[1].title, "第一章 起点");
    assert_eq!(book.chapters[2].title, "第二章 风起");

    // TOC stays a tree: 第二章 风起 groups its 第二章之二 child; the
    // same-document fragment entry is deduped against its parent.
    assert_eq!(book.toc.len(), 2);
    assert_eq!(book.toc[0].title, "第一章 起点");
    assert_eq!(book.toc[0].idx, Some(1));
    assert!(book.toc[0].children.is_empty());
    assert_eq!(book.toc[1].title, "第二章 风起");
    assert_eq!(book.toc[1].idx, Some(2));
    assert_eq!(book.toc[1].children.len(), 1);
    assert_eq!(book.toc[1].children[0].title, "第二章之二");
    assert_eq!(book.toc[1].children[0].idx, Some(3));

    // HTML structure preserved, junk stripped.
    let c0 = &book.chapters[1];
    assert!(c0.content.contains("<p>第一段"));
    assert!(c0.content.contains("<ruby>注音<rt>zhùyīn</rt></ruby>"));
    assert!(c0.content.contains("<strong>强调</strong>"));
    assert!(!c0.content.contains("<script"));
    assert!(!c0.content.contains("onclick"));
    assert!(c0.content.contains("style=\"color:red\""));
    assert!(c0.content.contains("<svg>"));
    assert!(c0.content.contains("<table>"));

    // Embedded image becomes an ingest placeholder; the bytes land in
    // `book.images` for the server's image store.
    let placeholder = "image:0";
    assert!(c0.content.contains(&format!(r#"src="{placeholder}""#)));
    assert_eq!(book.images.len(), 1);
    assert!(book.images[0].mime.starts_with("image/"));
    assert!(!book.images[0].bytes.is_empty());
    // Links: in-page anchor and http survive; cross-chapter href is
    // dropped (the reader renders one chapter at a time).
    assert!(c0.content.contains(r##"<a href="#sec1">"##));
    assert!(
        c0.content
            .contains(r#"<a href="https://example.com">外部</a>"#)
    );
    assert!(
        c0.content
            .contains("<a href=\"epub:chapter/2\">跨章链接</a>")
    );
}

/// EPUB 3 navigation preserves a linked illustration page and the child of a linked volume.
#[test]
fn parses_epub3_nav_toc() {
    let bytes = build_epub(&Fixture {
        version: "3.0",
        spine: vec![
            ("pic.xhtml".into(), true), // image-only 插图 page, linked in TOC
            ("ch1.xhtml".into(), true),
            ("ch2.xhtml".into(), true),
            ("ch2b.xhtml".into(), true),
        ],
        metadata_extra: "",
        toc: vec![
            e("插图", "pic.xhtml", vec![]),
            e("序章", "ch1.xhtml", vec![]),
            e("第二卷", "ch2.xhtml", vec![e("终章", "ch2b.xhtml", vec![])]),
        ],
    });
    let book = parse(&bytes).unwrap();
    // Image-only linear pages are content, not auxiliary material.
    assert_eq!(book.chapters.len(), 4);
    assert_eq!(book.chapters[0].title, "插图");
    assert_eq!(book.chapters[1].title, "序章");
    assert_eq!(book.chapters[2].title, "第二卷");
    // Nested nav items keep their hierarchy.
    assert_eq!(book.toc.len(), 3);
    assert_eq!(book.toc[0].title, "插图");
    assert_eq!(book.toc[0].idx, Some(0));
    assert_eq!(book.toc[2].title, "第二卷");
    assert_eq!(book.toc[2].idx, Some(2));
    assert_eq!(book.toc[2].children.len(), 1);
    assert_eq!(book.toc[2].children[0].title, "终章");
    assert_eq!(book.toc[2].children[0].idx, Some(3));
    assert!(book.chapters[1].content.contains("<h1>正文标题 1</h1>"));
    assert!(book.chapters[1].content.contains("src=\"image:0\""));
    assert!(!book.images.is_empty());
}

/// Deep fixture: 卷 spans (href-less groups) at every level above the
/// chapters — the typical Chinese light-novel TOC shape.
fn deep_fixture(version: &'static str) -> Fixture {
    Fixture {
        version,
        spine: vec![
            ("h1.xhtml".into(), true),
            ("c1.xhtml".into(), true),
            ("c2.xhtml".into(), true),
            ("h2.xhtml".into(), true),
            ("c3.xhtml".into(), true),
            ("h3.xhtml".into(), true),
            ("c4.xhtml".into(), true),
        ],
        metadata_extra: "",
        toc: vec![
            e(
                "第一卷",
                "",
                vec![
                    e(
                        "第一话",
                        "h1.xhtml",
                        vec![
                            e("第一章", "c1.xhtml", vec![]),
                            e("第二章", "c2.xhtml", vec![]),
                        ],
                    ),
                    e("第二话", "h2.xhtml", vec![e("第三章", "c3.xhtml", vec![])]),
                ],
            ),
            e(
                "第二卷",
                "",
                vec![e(
                    "第一话",
                    "h3.xhtml",
                    vec![e("第四章", "c4.xhtml", vec![])],
                )],
            ),
        ],
    }
}

/// A notes-only NCX must not displace the main reading sequence supplied by the spine.
#[test]
fn recovers_spine_when_ncx_only_lists_footnotes() {
    let bytes = build_epub(&Fixture {
        version: "2.0",
        spine: vec![
            ("title.xhtml".into(), true),
            ("main-1.xhtml".into(), true),
            ("main-2.xhtml".into(), true),
            ("note-1.xhtml".into(), true),
            ("note-2.xhtml".into(), true),
        ],
        metadata_extra: "",
        toc: vec![
            e("1", "note-1.xhtml", vec![]),
            e("2", "note-2.xhtml", vec![]),
        ],
    });
    let book = parse(&bytes).unwrap();

    assert_eq!(book.chapters.len(), 5);
    assert!(book.chapters[0].content.contains("测试作者"));
    assert!(book.chapters[1].content.contains("正文内容"));
    assert!(book.chapters[2].content.contains("正文内容"));
    assert!(book.chapters[3].content.contains("注"));
    assert_eq!(book.toc[0].idx, Some(3));
    assert_eq!(book.toc[1].idx, Some(4));
}

/// Both navigation formats preserve unlinked volume labels
/// and nested chapter indices across volumes.
#[test]
fn nav_and_ncx_preserve_three_level_toc_groups() {
    for version in ["2.0", "3.0"] {
        let book = parse(&build_epub(&deep_fixture(version))).unwrap();
        assert_eq!(book.chapters.len(), 7);
        // 卷 → 话 → 章: every level survives, href-less groups included.
        assert_eq!(book.toc.len(), 2);
        let vol1 = &book.toc[0];
        assert_eq!(vol1.title, "第一卷");
        assert_eq!(vol1.idx, None);
        assert_eq!(vol1.children.len(), 2);
        let hua1 = &vol1.children[0];
        assert_eq!(hua1.title, "第一话");
        assert_eq!(hua1.idx, Some(0));
        assert_eq!(
            hua1.children
                .iter()
                .map(|c| c.title.as_str())
                .collect::<Vec<_>>(),
            vec!["第一章", "第二章"]
        );
        assert_eq!(hua1.children[0].idx, Some(1));
        assert_eq!(hua1.children[1].idx, Some(2));
        let hua2 = &vol1.children[1];
        assert_eq!(hua2.title, "第二话");
        assert_eq!(hua2.children[0].idx, Some(4)); // 第三章
        let vol2 = &book.toc[1];
        assert_eq!(vol2.title, "第二卷");
        assert_eq!(vol2.idx, None);
        assert_eq!(vol2.children[0].title, "第一话");
        assert_eq!(vol2.children[0].children[0].idx, Some(6)); // 第四章
    }
}

/// Auxiliary dividers keep their own targets and children after the linear chapters.
#[test]
fn part_pages_become_group_nodes() {
    let bytes = build_epub(&Fixture {
        version: "3.0",
        spine: vec![
            ("part1.xhtml".into(), false), // 第一编 divider, auxiliary
            ("e1.xhtml".into(), true),
            ("e2.xhtml".into(), true),
            ("part2.xhtml".into(), false), // 第二编 divider, auxiliary
            ("e3.xhtml".into(), true),
            ("pic.xhtml".into(), true), // linear illustration plate
        ],
        metadata_extra: "",
        toc: vec![
            e("序言", "e1.xhtml", vec![]),
            e(
                "第一编 去政治化的政治",
                "part1.xhtml",
                vec![
                    e("去政治化的政治", "e1.xhtml", vec![]),
                    e("当代中国的思想状况", "e2.xhtml", vec![]),
                ],
            ),
            e(
                "第二编",
                "part2.xhtml",
                vec![e("韦伯与中国的现代性", "e3.xhtml", vec![])],
            ),
            e("插图", "pic.xhtml", vec![]),
        ],
    });
    let book = parse(&bytes).unwrap();
    assert_eq!(book.chapters.len(), 6);
    assert_eq!(book.toc.len(), 4);
    assert_eq!(book.toc[3].idx, Some(3));
    assert_eq!(book.toc[0].title, "序言");
    assert_eq!(book.toc[0].idx, Some(0));
    let part1 = &book.toc[1];
    assert_eq!(part1.title, "第一编 去政治化的政治");
    assert_eq!(part1.idx, Some(4));
    assert_eq!(
        part1
            .children
            .iter()
            .map(|c| (c.title.as_str(), c.idx))
            .collect::<Vec<_>>(),
        vec![("去政治化的政治", Some(0)), ("当代中国的思想状况", Some(1))]
    );
    let part2 = &book.toc[2];
    assert_eq!(part2.title, "第二编");
    assert_eq!(part2.idx, Some(5));
    assert_eq!(part2.children[0].title, "韦伯与中国的现代性");
    assert_eq!(part2.children[0].idx, Some(2));
}

/// Keep distinct navigation targets that refer to fragments of the same spine file.
#[test]
fn keeps_fragment_sections() {
    // Calibre-style epub: one real file per chapter plus fragment
    // navPoints for the sections inside it (汪晖 epub: 61 of its 84
    // navPoints are `file.html#section` entries, up to 4 levels deep).
    for version in ["2.0", "3.0"] {
        let bytes = build_epub(&Fixture {
            version,
            spine: vec![
                ("e1.xhtml".into(), true),
                ("e2.xhtml".into(), true),
                ("e3.xhtml".into(), true),
            ],
            metadata_extra: "",
            toc: vec![
                e("序章", "e1.xhtml", vec![]),
                e(
                    "去政治化的政治",
                    "e2.xhtml",
                    vec![
                        e("一、中国与60年代的终结", "e2.xhtml#sec1", vec![]),
                        e(
                            "二、去政治化的政治",
                            "e2.xhtml#sec2",
                            vec![
                                e("去政治化与政党政治的转变", "e2.xhtml#sec2a", vec![]),
                                e("去政治化与理论辩论的终结", "e2.xhtml#sec2b", vec![]),
                            ],
                        ),
                        e("三、去政治化的政治与现代社会", "e2.xhtml#sec3", vec![]),
                    ],
                ),
                e("韦伯", "e3.xhtml", vec![]),
            ],
        });
        let book = parse(&bytes).unwrap();
        // Real files stay chapters; the sections resolve into them.
        assert_eq!(book.chapters.len(), 3);
        assert_eq!(book.toc.len(), 3);
        let essay = &book.toc[1];
        assert_eq!(essay.title, "去政治化的政治");
        assert_eq!(essay.idx, Some(1));
        assert_eq!(essay.frag, None);
        assert_eq!(essay.children.len(), 3);
        let s1 = &essay.children[0];
        assert_eq!(s1.title, "一、中国与60年代的终结");
        assert_eq!(s1.idx, Some(1));
        assert_eq!(s1.frag.as_deref(), Some("sec1"));
        let s2 = &essay.children[1];
        assert_eq!(s2.frag.as_deref(), Some("sec2"));
        assert_eq!(s2.children.len(), 2);
        assert_eq!(s2.children[0].title, "去政治化与政党政治的转变");
        assert_eq!(s2.children[0].idx, Some(1));
        assert_eq!(s2.children[0].frag.as_deref(), Some("sec2a"));
        assert_eq!(s2.children[1].frag.as_deref(), Some("sec2b"));
        assert_eq!(essay.children[2].frag.as_deref(), Some("sec3"));
        // Chapter title still comes from the file-level entry.
        assert_eq!(book.chapters[1].title, "去政治化的政治");
    }
}

/// With no usable TOC, the first heading supplies both the
/// chapter label and a flat navigation entry.
#[test]
fn falls_back_to_first_heading_without_toc() {
    let bytes = build_epub(&Fixture {
        version: "2.0",
        spine: vec![("ch1.xhtml".into(), true)],
        metadata_extra: "",
        toc: vec![],
    });
    let book = parse(&bytes).unwrap();
    assert_eq!(book.chapters.len(), 1);
    assert_eq!(book.chapters[0].title, "正文标题 0");
    // No usable TOC → flat synthesized TOC from the chapters.
    assert_eq!(book.toc.len(), 1);
    assert_eq!(book.toc[0].idx, Some(0));
    assert_eq!(book.toc[0].title, "正文标题 0");
}

/// Non-ZIP input must produce a container error rather than an empty book.
#[test]
fn rejects_non_epub() {
    let err = parse(b"not a zip").unwrap_err();
    assert!(matches!(err, Error::Container(_)));
}

/// The EPUB 3 cover-image declaration yields the original PNG bytes and media type.
#[test]
fn extracts_epub3_cover_image() {
    let bytes = build_epub(&Fixture {
        version: "3.0",
        spine: vec![("ch1.xhtml".into(), true)],
        metadata_extra: "",
        toc: vec![e("第一章", "ch1.xhtml", vec![])],
    });
    let book = parse(&bytes).unwrap();
    let cover = book.cover.expect("epub3 cover-image property");
    assert_eq!(cover.mime, "image/png");
    assert_eq!(cover.bytes, PNG_1PX);
}

/// Read EPUB 2 role and scheme attributes, normalizing the
/// ISBN while retaining publication details.
#[test]
fn extracts_extended_metadata_epub2() {
    let bytes = build_epub(&Fixture {
        version: "2.0",
        spine: vec![("ch1.xhtml".into(), true)],
        metadata_extra: r#"
                <dc:identifier opf:scheme="ISBN">1-55860-832-X</dc:identifier>
                <dc:publisher>新潮社</dc:publisher>
                <dc:date>2012-5</dc:date>
                <dc:language>ja</dc:language>
                <dc:creator opf:role="trl">李译者</dc:creator>"#,
        toc: vec![e("第一章", "ch1.xhtml", vec![])],
    });
    let book = parse(&bytes).unwrap();
    assert_eq!(book.ext.isbn(), Some("9781558608320"));
    assert_eq!(book.ext.publisher(), Some("新潮社"));
    assert_eq!(book.ext.pub_date(), Some("2012-5"));
    assert_eq!(book.ext.language(), Some("ja"));
    assert_eq!(book.ext.translators().unwrap(), ["李译者"]);
}

/// Find a valid case-insensitive ISBN URN among unrelated
/// identifiers without losing publisher or language.
#[test]
fn extracts_extended_metadata_epub3() {
    let bytes = build_epub(&Fixture {
        version: "3.0",
        spine: vec![("ch1.xhtml".into(), true)],
        metadata_extra: r##"
                <dc:identifier>urn:isbn:</dc:identifier>
                <dc:identifier>urn:other:9781558608320</dc:identifier>
                <dc:identifier>UrN:IsBn:9787536692930</dc:identifier>
                <dc:publisher>重庆出版社</dc:publisher>
                <dc:language>zh-CN</dc:language>
                <meta property="role" refines="#creator" scheme="marc:relators">trl</meta>"##,
        toc: vec![e("第一章", "ch1.xhtml", vec![])],
    });
    let book = parse(&bytes).unwrap();
    // urn:isbn prefix stripped, checksum verified, stored canonically
    assert_eq!(book.ext.isbn(), Some("9787536692930"));
    assert_eq!(book.ext.publisher(), Some("重庆出版社"));
    assert_eq!(book.ext.language(), Some("zh-CN"));
}

/// A bad ISBN checksum drops only that field and must not
/// prevent import of the rest of the metadata.
#[test]
fn invalid_isbn_in_opf_is_skipped() {
    let bytes = build_epub(&Fixture {
        version: "2.0",
        spine: vec![("ch1.xhtml".into(), true)],
        metadata_extra: r#"
                <dc:identifier opf:scheme="ISBN">1234567890123</dc:identifier>
                <dc:publisher>出版社</dc:publisher>"#,
        toc: vec![e("第一章", "ch1.xhtml", vec![])],
    });
    let book = parse(&bytes).unwrap();
    assert_eq!(book.ext.isbn(), None, "invalid ISBN never lands");
    assert_eq!(book.ext.publisher(), Some("出版社"));
}
