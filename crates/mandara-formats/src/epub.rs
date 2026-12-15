//! EPUB parsing per the EPUB standard (OPF spine + NCX/nav TOC).
//!
//! What this does, and why:
//!
//! - **Reading order = OPF spine** ([EPUB 3.3 § 3.17](https://www.w3.org/TR/epub-33/#sec-spine));
//!   items with `linear="no"` (cover pages, nav docs, …) are auxiliary and
//!   remain addressable auxiliary documents outside the default reading order.
//! - **Chapter titles come from the table of contents**: the EPUB 3 nav
//!   document (`<nav epub:type="toc">`) or, for EPUB 2, the NCX `navMap`.
//!   Entries map to spine documents by resource path; documents without a
//!   TOC entry fall back to their first heading, then to a numbered title.
//! - **Passive presentation is preserved**: chapters are full sanitized
//!   documents for isolated script-free frames. CSS imports and resource URLs
//!   are resolved against their containing documents; extracted images use
//!   ingest placeholders and CSS resources are embedded passive data URLs.
//! - Scripts, forms, event handlers and remote resources are blocked. SVG,
//!   MathML, document semantics and publication styles remain supported.
//!   The audit entry point reports blocked and unsupported behavior.

use crate::epub_uri::{Reference, resolve};
use std::collections::HashMap;
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};

use crate::ParsedImage;
use crate::error::{Error, Result};
use epub::doc::{EpubDoc, NavPoint};
use mandara_core::ext::BookExt;
use mandara_core::model::TocNode;
use scraper::node::Node;
use scraper::{ElementRef, Html, Selector};

pub use crate::epub_render::Diagnostic;
use crate::epub_render::Renderer;
use crate::{CoverImage, ParsedBook, ParsedChapter};

/// XHTML / HTML content types accepted as spine documents.
const XHTML_MIMES: [&str; 2] = ["application/xhtml+xml", "text/html"];
/// Manifest media type of an EPUB 2 NCX TOC document.
const NCX_MIME: &str = "application/x-dtbncx+xml";

struct SpineDocument {
    spine_idx: usize,
    resource_path: PathBuf,
    content: String,
    heading: Option<String>,
    linear: bool,
    layout: String,
}

/// Parse EPUB bytes using the safe passive-presentation policy.
pub fn parse(bytes: &[u8]) -> Result<ParsedBook> {
    parse_with_diagnostics(bytes).map(|(book, _)| book)
}

/// Read-only audit entry point: distinguish broken references, unsupported
/// media and blocked active content from publication content that is retained.
pub fn parse_with_diagnostics(bytes: &[u8]) -> Result<(ParsedBook, Vec<Diagnostic>)> {
    parse_with_policy(bytes, ParsePolicy::Compatible)
}

/// Strict reference interpretation or bounded, diagnostic producer recovery.
#[derive(Clone, Copy, Debug)]
pub enum ParsePolicy {
    Strict,
    Compatible,
}

pub fn parse_with_policy(
    bytes: &[u8],
    policy: ParsePolicy,
) -> Result<(ParsedBook, Vec<Diagnostic>)> {
    let mut diagnostics = Vec::new();
    let mut container = crate::epub_container::Container::new(std::io::Cursor::new(bytes))?;
    let mut doc = epub::doc::EpubDoc::from_reader(std::io::Cursor::new(bytes))?;

    // epub-rs stores manifest hrefs as filesystem joins. Canonicalize them
    // once as URLs before any resource access (including covers and nav).
    for resource in doc.resources.values_mut() {
        if let Some(reference) = resolve(Path::new(""), &resource.path.to_string_lossy()) {
            resource.path = PathBuf::from(reference.path);
        }
    }

    let title = doc
        .metadata
        .iter()
        .find(|m| m.property.eq_ignore_ascii_case("title") && !m.value.trim().is_empty())
        .map(|m| m.value.trim().to_owned())
        .unwrap_or_else(|| "Untitled".into());

    let mut authors = Vec::new();
    for creator in doc
        .metadata
        .iter()
        .filter(|m| m.property.eq_ignore_ascii_case("creator"))
    {
        let roles: Vec<_> = creator
            .refined
            .iter()
            .filter(|r| r.property.eq_ignore_ascii_case("role"))
            .collect();
        let name = creator.value.trim();
        let author = roles.is_empty()
            || roles.iter().any(|r| {
                matches!(
                    r.value.trim().to_ascii_lowercase().as_str(),
                    "aut" | "author"
                )
            });
        if author && !name.is_empty() && !authors.iter().any(|a| a == name) {
            authors.push(name.to_owned());
        }
    }

    let description = doc.mdata("description").map(|m| m.value.trim().to_string());

    // Extended metadata from the OPF dc elements (bangumi/douban-style;
    // docs/metadata-ext-design.md). Values are stored verbatim except the
    // ISBN, which is validated + canonicalized; anything unparseable or
    // invalid is skipped — a broken field never fails the upload.
    let ext = extract_opf_ext(&doc)?;
    // Producer-class recovery is not EPUB semantics. Apply it only when the
    // entire declared publisher CSS set is genuinely present but zero-length.
    let stylesheets: Vec<_> = doc
        .resources
        .values()
        .filter(|r| r.mime == "text/css")
        .map(|r| r.path.clone())
        .collect();
    let empty_publisher_css = matches!(policy, ParsePolicy::Compatible)
        && !stylesheets.is_empty()
        && stylesheets
            .iter()
            .all(|p| container.bytes(p).is_some_and(|b| b.is_empty()));

    // TOC (nav doc / NCX) → tree, with a flattened path → label map for
    // chapter titles (leaf entries win for documents with nested entries).
    let references = crate::epub_reference::ReferenceResolver::new(
        doc.root_file.clone(),
        doc.resources
            .values()
            .map(|r| (path_key(&r.path), r.mime.clone())),
        matches!(policy, ParsePolicy::Compatible),
        &mut diagnostics,
    );
    let mut branches = extract_toc_tree(&mut doc, &mut container);
    recover_navigation(&mut branches, &references, &container, &mut diagnostics);
    let mut flat = Vec::new();
    flatten_branches(&branches, &mut flat);
    for (reference, _) in &flat {
        if doc.get_resource_mime_by_path(&reference.path).is_none() {
            diagnostics.push(Diagnostic {
                document: path_key(&doc.root_file),
                reference: Some(reference.path.clone()),
                reason: "missing-navigation-resource",
            });
        }
    }
    for item in &doc.spine {
        if !doc.resources.contains_key(&item.idref) {
            diagnostics.push(Diagnostic {
                document: path_key(&doc.root_file),
                reference: Some(item.idref.clone()),
                reason: "undefined-spine-idref",
            });
        }
    }
    let mut title_by_path: HashMap<String, String> = flat
        .iter()
        .filter(|(p, _)| p.fragment.is_none())
        .map(|(p, l)| (p.path.clone(), l.clone()))
        .collect();
    // Fragment-only TOCs still name their containing document. Prefer the
    // first section only when no document-level label is available.
    for (reference, label) in flat {
        title_by_path.entry(reference.path).or_insert(label);
    }

    // Spine order is the reading order; `linear="no"` items (cover, nav,
    // acknowledgements, …) remain addressable outside the default order.
    let package = container.text(&doc.root_file);
    let fallback_ids: HashMap<String, String> = package
        .as_deref()
        .and_then(|s| roxmltree::Document::parse(s).ok())
        .map(|xml| {
            xml.descendants()
                .filter(|n| n.has_tag_name("item"))
                .filter_map(|n| {
                    Some((
                        n.attribute("id")?.to_owned(),
                        n.attribute("fallback")?.to_owned(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    let mut aliases = HashMap::new();
    let mut fallback_spine = Vec::new();
    for item in &doc.spine {
        let mut id = item.idref.clone();
        let mut visited = std::collections::HashSet::new();
        while let Some(resource) = doc.resources.get(&id) {
            if XHTML_MIMES.contains(&resource.mime.as_str()) || resource.mime == "image/svg+xml" {
                break;
            }
            if !visited.insert(id.clone()) {
                diagnostics.push(Diagnostic {
                    document: path_key(&doc.root_file),
                    reference: Some(item.idref.clone()),
                    reason: "cyclic-manifest-fallback",
                });
                break;
            }
            let Some(fallback) = fallback_ids.get(&id) else {
                break;
            };
            let Some(target) = doc.resources.get(fallback) else {
                diagnostics.push(Diagnostic {
                    document: path_key(&doc.root_file),
                    reference: Some(fallback.clone()),
                    reason: "missing-manifest-fallback",
                });
                break;
            };
            aliases.insert(path_key(&resource.path), path_key(&target.path));
            id = fallback.clone();
        }
        let mut resolved = item.clone();
        resolved.idref = id;
        fallback_spine.push(resolved);
    }
    let spine: Vec<(String, String, PathBuf, String, bool)> = fallback_spine
        .iter()
        .filter_map(|s| {
            doc.resources.get(&s.idref).map(|r| {
                let override_layout = s
                    .properties
                    .as_deref()
                    .unwrap_or("")
                    .split_ascii_whitespace()
                    .find_map(|p| p.strip_prefix("rendition:layout-"));
                let layout = override_layout
                    .or_else(|| doc.mdata("rendition:layout").map(|m| m.value.as_str()))
                    .unwrap_or("reflowable")
                    .to_owned();
                (
                    s.idref.clone(),
                    r.mime.clone(),
                    r.path.clone(),
                    layout,
                    s.linear,
                )
            })
        })
        .collect();
    let mut spine_pos: HashMap<String, usize> = spine
        .iter()
        .enumerate()
        .map(|(i, (_, _, p, _, _))| (path_key(p), i))
        .collect();

    // Embedded images, in first-reference order; the same container
    // resource referenced from several documents becomes one entry.
    let mut images: Vec<ParsedImage> = Vec::new();
    let mut seen_images: HashMap<String, usize> = HashMap::new();
    let mut documents = Vec::new();
    for (spine_idx, (_id, mime, resource_path, layout, linear)) in spine.iter().cloned().enumerate()
    {
        if !XHTML_MIMES.contains(&mime.as_str()) && mime != "image/svg+xml" {
            diagnostics.push(Diagnostic {
                document: path_key(&resource_path),
                reference: Some(mime),
                reason: "unsupported-spine-media-type",
            });
            continue;
        }
        let Some(html) = container.text(&resource_path) else {
            diagnostics.push(Diagnostic {
                document: path_key(&resource_path),
                reference: None,
                reason: if container.contains(&resource_path) {
                    "invalid-spine-text-encoding"
                } else {
                    "missing-spine-resource"
                },
            });
            continue;
        };
        let content = html.clone();
        documents.push(SpineDocument {
            spine_idx,
            resource_path,
            content,
            heading: extract_heading(&html),
            linear,
            layout,
        });
    }

    // Preserve explicitly linked publication documents outside the spine as
    // auxiliary resources. Navigation documents can legally live there.
    let mut queue: Vec<Reference> = title_by_path
        .keys()
        .map(|path| Reference {
            path: path.clone(),
            query: None,
            fragment: None,
        })
        .collect();
    let selector = Selector::parse("a").expect("static selector");
    let mut scanned = 0;
    let mut known: std::collections::HashSet<String> = documents
        .iter()
        .map(|d| path_key(&d.resource_path))
        .collect();
    loop {
        while scanned < documents.len() {
            let d = &documents[scanned];
            let parsed = crate::epub_markup::parse_document(&d.content);
            queue.extend(parsed.select(&selector).filter_map(|a| {
                a.value()
                    .attrs()
                    .find(|(name, _)| matches!(*name, "href" | "xlink:href"))
                    .map(|(_, value)| value)
                    .and_then(|h| {
                        references.resolve(&container, &d.resource_path, h, &mut diagnostics)
                    })
            }));
            scanned += 1;
        }
        if queue.is_empty() {
            break;
        }
        queue.sort_by(|a, b| a.path.cmp(&b.path));
        let references = std::mem::take(&mut queue);
        for reference in references {
            if known.contains(&reference.path) {
                continue;
            }
            let Some(mime) = doc.get_resource_mime_by_path(&reference.path) else {
                continue;
            };
            if !XHTML_MIMES.contains(&mime.as_str()) && mime != "image/svg+xml" {
                continue;
            }
            known.insert(reference.path.clone());
            let Some(html) = container.text(Path::new(&reference.path)) else {
                continue;
            };
            let pos = spine.len() + documents.len();
            spine_pos.insert(reference.path.clone(), pos);
            documents.push(SpineDocument {
                spine_idx: pos,
                resource_path: PathBuf::from(reference.path),
                heading: extract_heading(&html),
                content: html,
                linear: false,
                layout: "reflowable".into(),
            });
        }
    }
    // Auxiliary resources remain addressable but never join the default order.
    documents.sort_by_key(|d| !d.linear);
    let mut chapter_by_path: HashMap<String, u32> = documents
        .iter()
        .enumerate()
        .map(|(idx, d)| (path_key(&d.resource_path), idx as u32))
        .collect();
    // Repeatedly propagate chained foreign-resource aliases onto the final
    // supported document; unresolved/cyclic chains stay diagnostic failures.
    for _ in 0..aliases.len() {
        let mut ordered: Vec<_> = aliases.iter().collect();
        ordered.sort_by(|a, b| a.0.cmp(b.0));
        for (source, target) in ordered {
            if let Some(title) = title_by_path.get(source).cloned() {
                title_by_path.entry(target.clone()).or_insert(title);
            }
            if let Some(idx) = chapter_by_path.get(target).copied() {
                chapter_by_path.insert(source.clone(), idx);
            }
            if let Some(pos) = spine_pos.get(target).copied() {
                spine_pos.insert(source.clone(), pos);
            }
        }
    }
    let mut chapters = Vec::new();
    let mut kept_spine = Vec::new(); // spine positions that became chapters
    for document in documents {
        let normalized = path_key(&document.resource_path);
        let title = title_by_path
            .get(&normalized)
            .cloned()
            .or(document.heading)
            .unwrap_or_else(|| format!("第 {} 章", chapters.len() + 1));

        chapters.push(ParsedChapter {
            title,
            linear: document.linear,
            content: Renderer::new(
                &mut doc,
                &mut container,
                &mut images,
                &mut seen_images,
                &mut diagnostics,
            )
            .with_targets(&chapter_by_path)
            .with_references(&references)
            .with_empty_publisher_css(empty_publisher_css)
            .document(&document.content, &document.resource_path, &document.layout),
        });
        kept_spine.push(document.spine_idx);
    }

    if chapters.is_empty() {
        return Err(Error::EmptySpine);
    }

    // Map the TOC tree onto the final chapter list; synthesize a flat TOC
    // when the ebook ships no usable TOC.
    let mut toc = remap_branches(&branches, &spine_pos, &kept_spine, None);
    if toc.is_empty() {
        toc = chapters
            .iter()
            .enumerate()
            .filter(|(_, c)| c.linear)
            .map(|(i, c)| TocNode {
                title: c.title.clone(),
                idx: Some(i as u32),
                frag: None,
                children: Vec::new(),
            })
            .collect();
    }

    // Cover image: EPUB3 `cover-image` property, EPUB2 `<meta name="cover">`.
    let cover = doc
        .get_cover_id()
        .and_then(|id| doc.resources.get(&id))
        .and_then(|resource| {
            container
                .bytes(&resource.path)
                .map(|bytes| (bytes, resource.mime.clone()))
        })
        .filter(|(bytes, _)| !bytes.is_empty())
        .map(|(bytes, mime)| CoverImage { bytes, mime });

    Ok((
        ParsedBook {
            title,
            authors,
            description,
            cover_url: None,
            cover,
            images,
            chapters,
            toc,
            ext,
        },
        diagnostics,
    ))
}

/// Extended metadata from the OPF's Dublin Core elements: ISBN (first
/// `dc:identifier` that validates, `urn:isbn:` prefix allowed), publisher,
/// date, language, and translator-credited creators (`opf:role="trl"` /
/// EPUB3 `role` refinement).
fn extract_opf_ext<R: Read + Seek>(doc: &epub::doc::EpubDoc<R>) -> Result<BookExt> {
    use serde_json::{Map, Value};

    let mut fields = Map::new();
    let md = &doc.metadata;
    // The primary display fields are projections, not the complete package
    // metadata. Keep repeated titles, descriptions, identifiers and refinements.
    let metadata: Vec<_> = md.iter().map(|m| serde_json::json!({ "property": m.property, "value": m.value, "language": m.lang,
        "refinements": m.refined.iter().map(|r| serde_json::json!({ "property": r.property, "value": r.value, "language": r.lang, "scheme": r.scheme })).collect::<Vec<_>>() })).collect();
    fields.insert("epub_metadata".into(), Value::Array(metadata));
    for (property, key) in [
        ("publisher", "publisher"),
        ("date", "pub_date"),
        ("language", "language"),
    ] {
        if let Some(item) = md
            .iter()
            .find(|d| d.property.eq_ignore_ascii_case(property))
        {
            fields.insert(key.into(), Value::String(item.value.clone()));
        }
    }
    let translators = md
        .iter()
        .filter(|d| {
            d.property.eq_ignore_ascii_case("creator")
                || d.property.eq_ignore_ascii_case("contributor")
        })
        .filter(|d| {
            d.refined.iter().any(|r| {
                r.property.eq_ignore_ascii_case("role")
                    && matches!(r.value.trim().to_lowercase().as_str(), "trl" | "translator")
            })
        })
        .map(|d| Value::String(d.value.clone()))
        .collect();
    fields.insert("translators".into(), Value::Array(translators));
    let mut illustrators = Vec::new();
    let mut contributors = Vec::new();
    for item in md.iter().filter(|d| {
        d.property.eq_ignore_ascii_case("creator") || d.property.eq_ignore_ascii_case("contributor")
    }) {
        let name = item.value.trim();
        if name.is_empty() {
            continue;
        }
        let roles: Vec<_> = item
            .refined
            .iter()
            .filter(|r| r.property.eq_ignore_ascii_case("role"))
            .collect();
        if roles.iter().any(|r| {
            matches!(
                r.value.trim().to_ascii_lowercase().as_str(),
                "ill" | "illustrator"
            )
        }) && !illustrators.iter().any(|i| i == name)
        {
            illustrators.push(name.to_owned());
        }
        contributors.push(serde_json::json!({ "name": name, "kind": item.property,
            "language": item.lang, "roles": roles.iter().map(|r| serde_json::json!({ "value": r.value.trim(), "scheme": r.scheme })).collect::<Vec<_>>() }));
    }
    fields.insert("illustrators".into(), Value::from(illustrators));
    if !contributors.is_empty() {
        fields.insert("epub_contributors".into(), Value::Array(contributors));
    }
    let mut ext = BookExt::try_from(fields)?;
    for ident in md
        .iter()
        .filter(|d| d.property.eq_ignore_ascii_case("identifier"))
    {
        let raw = ident.value.trim();
        let candidate = match raw.rsplit_once(':') {
            Some((prefix, isbn)) if prefix.eq_ignore_ascii_case("urn:isbn") => isbn,
            Some(_) => continue,
            None => raw,
        };
        if ext.set_isbn(Some(candidate)).is_ok() && ext.isbn().is_some() {
            break;
        }
    }
    Ok(ext)
}

// ---- table of contents ------------------------------------------------

/// TOC tree branch while parsing; `path` is the container path of the
/// target document (`None` for pure group entries).
struct TocBranch {
    title: String,
    path: Option<Reference>,
    source: Option<(PathBuf, String)>,
    children: Vec<TocBranch>,
}

/// Extract the book's table of contents per the EPUB standard: the EPUB 3
/// nav document when present, otherwise the NCX `navMap`, finally the
/// flattened `EpubDoc` NCX parse. Returns the tree with hierarchy intact
/// (`playOrder` respected for NCX).
fn extract_toc_tree<R: Read + Seek>(
    doc: &mut EpubDoc<R>,
    container: &mut crate::epub_container::Container<R>,
) -> Vec<TocBranch> {
    // EPUB 3: the nav document listed in the manifest with the `nav` property.
    if doc.version == epub::doc::EpubVersion::Version3_0
        && let Some(nav_id) = doc.get_nav_id()
        && let Some(html) = doc
            .resources
            .get(&nav_id)
            .and_then(|r| container.text(&r.path))
    {
        let nav_path = doc
            .resources
            .get(&nav_id)
            .map(|r| r.path.clone())
            .unwrap_or_default();
        let branches = parse_nav_branches(&html, &nav_path);
        if !branches.is_empty() {
            return branches;
        }
    }

    // EPUB 2 selects the NCX through spine@toc, not HashMap iteration.
    let package = container.text(&doc.root_file);
    let toc_id = package
        .as_deref()
        .and_then(|xml| roxmltree::Document::parse(xml).ok())
        .and_then(|xml| {
            xml.descendants()
                .find(|n| n.has_tag_name("spine"))
                .and_then(|n| n.attribute("toc"))
                .map(str::to_owned)
        });
    let ncx_path = toc_id
        .as_ref()
        .and_then(|id| doc.resources.get(id))
        .filter(|r| r.mime == NCX_MIME)
        .map(|r| r.path.clone())
        .or_else(|| {
            doc.resources
                .values()
                .filter(|r| r.mime == NCX_MIME)
                .map(|r| r.path.clone())
                .min()
        });
    if let Some(ncx_path) = ncx_path
        && let Some(xml) = container.text(&ncx_path)
    {
        let branches = parse_ncx_branches(&xml, &ncx_path);
        if !branches.is_empty() {
            return branches;
        }
    }

    // Last resort: epub-rs' own NCX parse.
    navpoint_branches(&doc.toc)
}

/// Select the EPUB 3 TOC by namespace and semantic token list. A typed
/// landmarks/page-list navigation is never a substitute for the TOC.
fn parse_nav_branches(html: &str, nav_path: &Path) -> Vec<TocBranch> {
    if let Ok(xml) = roxmltree::Document::parse(html) {
        let nav = xml.descendants().find(|n| {
            n.has_tag_name(("http://www.w3.org/1999/xhtml", "nav"))
                && n.attribute(("http://www.idpf.org/2007/ops", "type"))
                    .is_some_and(|v| v.split_ascii_whitespace().any(|v| v == "toc"))
        });
        let nav = nav.or_else(|| {
            xml.descendants().find(|n| {
                n.has_tag_name("nav")
                    && n.attribute(("http://www.idpf.org/2007/ops", "type"))
                        .is_none()
            })
        });
        return nav
            .map(|n| collect_xml_nav(n, nav_path))
            .unwrap_or_default();
    }
    // Recovery for producer HTML that is not namespace-well-formed XML.
    let parsed = crate::epub_markup::parse_document(html);
    let selector = Selector::parse("nav").expect("static selector");
    let navs: Vec<_> = parsed.select(&selector).collect();
    let nav = navs
        .iter()
        .copied()
        .find(|n| {
            n.value()
                .attr("epub:type")
                .is_some_and(|v| v.split_ascii_whitespace().any(|v| v == "toc"))
        })
        .or_else(|| {
            navs.iter()
                .copied()
                .find(|n| n.value().attr("epub:type").is_none())
        });
    nav.map(|nav| collect_nav_branches(nav, nav_path))
        .unwrap_or_default()
}

fn xml_text(node: roxmltree::Node<'_, '_>) -> String {
    node.descendants()
        .filter(|n| n.is_text())
        .filter_map(|n| n.text())
        .collect::<String>()
        .trim()
        .to_owned()
}

fn collect_xml_nav(root: roxmltree::Node<'_, '_>, base: &Path) -> Vec<TocBranch> {
    root.children()
        .filter(|n| n.has_tag_name("ol"))
        .flat_map(|ol| ol.children().filter(|n| n.has_tag_name("li")))
        .map(|li| {
            let own = li
                .children()
                .take_while(|n| !n.has_tag_name("ol"))
                .find_map(|n| {
                    n.descendants()
                        .find(|n| n.has_tag_name("a") && n.attribute("href").is_some())
                });
            let (title, path, source) = if let Some(a) = own {
                (
                    xml_text(a),
                    a.attribute("href").and_then(|h| resolve(base, h)),
                    a.attribute("href")
                        .map(|h| (base.to_path_buf(), h.to_owned())),
                )
            } else {
                (
                    li.children()
                        .filter(|n| !n.has_tag_name("ol"))
                        .map(xml_text)
                        .collect::<String>(),
                    None,
                    None,
                )
            };
            TocBranch {
                title,
                path,
                source,
                children: collect_xml_nav(li, base),
            }
        })
        .collect()
}

#[allow(clippy::only_used_in_recursion)]
fn collect_nav_branches(root: scraper::ElementRef<'_>, base: &Path) -> Vec<TocBranch> {
    let a_sel = Selector::parse("a[href]").expect("static selector");
    let mut out = Vec::new();
    // Iterate `li` at exactly one depth level: the direct `li` children of
    // a nested `ol` (`root` is the nav element or a `li`; recursion into a
    // `li` visits its sub-list).
    for li in root
        .child_elements()
        .filter(|e| e.value().name() == "ol")
        .flat_map(|ol| ol.child_elements())
        .filter(|e| e.value().name() == "li")
    {
        // The entry's own link is the first `a[href]` before the nested
        // list: a direct-child `a`, or one inside a non-`ol` wrapper.
        // (Searching all descendants would grab the first *child* entry's
        // link for href-less group `<li>`s.)
        let own_link = li
            .child_elements()
            .take_while(|e| e.value().name() != "ol")
            .find_map(|e| {
                if e.value().name() == "a" {
                    Some(e)
                } else {
                    // `select` excludes the element itself; a link inside
                    // a non-list wrapper is still this entry's own link.
                    e.select(&a_sel).next()
                }
            });
        let (title, path, source) = match own_link {
            Some(a) => {
                let t: String = a.text().collect::<String>().trim().to_string();
                let href = a.value().attr("href").unwrap_or("");
                (
                    t,
                    resolve(base, href),
                    Some((base.to_path_buf(), href.to_owned())),
                )
            }
            None => {
                // No link: a group entry. Take the li's own text but
                // exclude the nested list, so the group title is not the
                // concatenation of all its descendant entries.
                let mut txt = String::new();
                for child in li.children() {
                    match child.value() {
                        Node::Text(x) => txt.push_str(&x.text),
                        Node::Element(e) if e.name() != "ol" => {
                            if let Some(c) = ElementRef::wrap(child) {
                                txt.push_str(&c.text().collect::<String>());
                            }
                        }
                        _ => {}
                    }
                }
                (txt.trim().to_string(), None, None)
            }
        };
        if title.is_empty() && path.is_none() {
            continue;
        }
        // A `li` may contain a nested `ol`; recurse into the `li` itself
        // (its sub-lists are its `ol` children).
        let children: Vec<TocBranch> = collect_nav_branches(li, base);
        out.push(TocBranch {
            title,
            path,
            source,
            children,
        });
    }
    out
}

/// Branch tree of an EPUB 2 NCX `navMap`. `src` values are relative to the
/// NCX document's directory; sibling order follows `playOrder`.
fn parse_ncx_branches(xml: &str, ncx_path: &Path) -> Vec<TocBranch> {
    if let Ok(parsed) = roxmltree::Document::parse(xml)
        && let Some(map) = parsed.descendants().find(|n| n.has_tag_name("navMap"))
    {
        return collect_xml_ncx(map, ncx_path);
    }
    let frag = Html::parse_fragment(xml);
    let base = ncx_path;
    // The top-level `navPoint` elements live inside `navMap`; start there
    // so `collect_ncx_branches` sees exactly one level per call.
    let parent = frag
        .select(&Selector::parse("navmap").expect("static selector"))
        .next()
        .unwrap_or(frag.root_element());
    collect_ncx_branches(&parent, base)
}

fn collect_xml_ncx(parent: roxmltree::Node<'_, '_>, base: &Path) -> Vec<TocBranch> {
    let mut points: Vec<_> = parent
        .children()
        .filter(|n| n.has_tag_name("navPoint"))
        .map(|point| {
            let order = point
                .attribute("playOrder")
                .and_then(|o| o.parse::<usize>().ok())
                .unwrap_or(usize::MAX);
            let title = point
                .children()
                .find(|n| n.has_tag_name("navLabel"))
                .map(xml_text)
                .unwrap_or_default();
            let href = point
                .children()
                .find(|n| n.has_tag_name("content"))
                .and_then(|n| n.attribute("src"));
            let path = href.and_then(|h| resolve(base, h));
            let source = href.map(|h| (base.to_path_buf(), h.to_owned()));
            (
                order,
                TocBranch {
                    title,
                    path,
                    source,
                    children: collect_xml_ncx(point, base),
                },
            )
        })
        .collect();
    points.sort_by_key(|(order, _)| *order);
    points.into_iter().map(|(_, branch)| branch).collect()
}

fn collect_ncx_branches(parent: &scraper::ElementRef<'_>, base: &Path) -> Vec<TocBranch> {
    let navlabel_sel = Selector::parse("navlabel text").expect("static selector");
    let content_sel = Selector::parse("content").expect("static selector");
    let mut ordered: Vec<(usize, TocBranch)> = Vec::new();
    // NCX is XML, but html5ever parses it as HTML: `<content …/>` does not
    // self-close there, so nested `navPoint`s end up inside their
    // ancestor's `<content>`. Descendant selection still sees them;
    // entries whose nearest `navPoint` ancestor is not the recursion root
    // belong to that ancestor's subtree and are skipped at this level
    // (they are collected by the recursion below).
    for np in parent.select(&Selector::parse("navpoint").expect("static selector")) {
        if let Some(anc) = nearest_navpoint_ancestor(np)
            && anc != *parent
        {
            continue;
        }
        let order = np
            .value()
            .attr("playorder")
            .and_then(|o| o.parse::<usize>().ok())
            .unwrap_or(usize::MAX);
        let title: String = np
            .select(&navlabel_sel)
            .next()
            .map(|t| t.text().collect::<String>().trim().to_string())
            .unwrap_or_default();
        // The entry's own `<content>` is the first one before any nested
        // `navPoint`: html5ever (HTML mode) hoists nested navPoints into
        // the previous `<content/>`, so a descendant search would make
        // group navPoints steal their first child's target.
        let href = np
            .child_elements()
            .take_while(|e| e.value().name() != "navpoint")
            .find_map(|e| {
                if e.value().name() == "content" {
                    e.value().attr("src").map(|s| s.to_string())
                } else {
                    e.select(&content_sel)
                        .next()
                        .and_then(|c| c.value().attr("src").map(|s| s.to_string()))
                }
            });
        let path = href.as_deref().and_then(|h| resolve(base, h));
        let source = href.map(|h| (base.to_path_buf(), h));
        let children = collect_ncx_branches(&np, base);
        ordered.push((
            order,
            TocBranch {
                title,
                path,
                source,
                children,
            },
        ));
    }
    ordered.sort_by_key(|(o, _)| *o);
    ordered.into_iter().map(|(_, b)| b).collect()
}

/// Nearest ancestor element named `navpoint`, if any.
fn nearest_navpoint_ancestor(el: scraper::ElementRef<'_>) -> Option<scraper::ElementRef<'_>> {
    let mut cur = el.parent();
    while let Some(p) = cur {
        if let Node::Element(e) = p.value()
            && e.name() == "navpoint"
        {
            return ElementRef::wrap(p);
        }
        cur = p.parent();
    }
    None
}

/// Branch tree from epub-rs' parsed NCX (`NavPoint.content` is already
/// joined with the root base dir).
fn navpoint_branches(points: &[NavPoint]) -> Vec<TocBranch> {
    points
        .iter()
        .map(|p| TocBranch {
            title: p.label.clone(),
            path: resolve(Path::new(""), &p.content.to_string_lossy()),
            source: Some((PathBuf::new(), p.content.to_string_lossy().into_owned())),
            children: navpoint_branches(&p.children),
        })
        .collect()
}

fn recover_navigation<R: Read + Seek>(
    branches: &mut [TocBranch],
    references: &crate::epub_reference::ReferenceResolver,
    container: &crate::epub_container::Container<R>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    for branch in branches {
        if let Some((base, href)) = &branch.source {
            branch.path = references.resolve(container, base, href, diagnostics);
        }
        recover_navigation(&mut branch.children, references, container, diagnostics);
    }
}

/// Flatten a branch tree into `(path, label)` pairs, depth-first,
/// **children last** so document-level title lookups prefer the deepest
/// (most specific) entry for a document.
fn flatten_branches(branches: &[TocBranch], out: &mut Vec<(Reference, String)>) {
    for b in branches {
        if let Some(path) = &b.path {
            out.push((path.clone(), b.title.clone()));
        }
        flatten_branches(&b.children, out);
    }
}

/// Key for a container path already canonicalized by the URL resolver.
fn path_key(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// Map the parsed branch tree onto the final chapter list.
///
/// - a branch whose document became a chapter keeps its title and gets the
///   chapter's index;
/// - fragment entries (`file.html#section`) resolve to their containing
///   file's chapter and stay in the tree with the fragment attached, so
///   calibre-style per-section navPoints survive as structure (the reader
///   jumps into the section); exact duplicates of an ancestor entry's
///   target are dropped;
/// - branches without a chapter of their own (no target at all, or their
///   document was not kept — auxiliary `linear="no"` part pages, pages
///   absent from the spine, image-only leaves) stay as pure structure
///   groups (`idx = null`) when their children survive; only empty junk
///   (cover pages, blank sheets, …) disappears entirely.
fn remap_branches(
    branches: &[TocBranch],
    spine_pos: &HashMap<String, usize>,
    kept: &[usize],
    parent_key: Option<&Reference>,
) -> Vec<TocNode> {
    let mut out = Vec::new();
    for b in branches {
        let key = b.path.as_ref();
        let this_idx: Option<u32> = key.and_then(|k| {
            let pos = spine_pos.get(&k.path)?;
            kept.iter().position(|kept| kept == pos).map(|i| i as u32)
        });
        match this_idx {
            None => {
                // The branch has no chapter of its own: keep it as a
                // structure node when it still has children.
                let children = remap_branches(&b.children, spine_pos, kept, parent_key);
                if !children.is_empty() {
                    out.push(TocNode {
                        title: b.title.clone(),
                        idx: None,
                        frag: None,
                        children,
                    });
                }
            }
            Some(i) => {
                // Exact duplicate of an ancestor entry (same target):
                // already reachable, drop it.
                if key == parent_key {
                    out.extend(remap_branches(&b.children, spine_pos, kept, parent_key));
                    continue;
                }
                let frag = key.and_then(|k| k.fragment.clone());
                let children = remap_branches(&b.children, spine_pos, kept, key);
                out.push(TocNode {
                    title: b.title.clone(),
                    idx: Some(i),
                    frag,
                    children,
                });
            }
        }
    }
    out
}

/// Best-effort chapter heading extraction: the first non-empty heading in
/// document order (per EPUB semantics the chapter title is the first
/// heading element of the document).
fn extract_heading(html: &str) -> Option<String> {
    let frag = crate::epub_markup::parse_document(html);
    let Ok(selector) = Selector::parse("h1, h2, h3, h4, h5, h6") else {
        return None;
    };
    for el in frag.select(&selector) {
        let text: String = el.text().collect();
        let text = text.trim();
        if !text.is_empty() {
            return Some(text.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests;
