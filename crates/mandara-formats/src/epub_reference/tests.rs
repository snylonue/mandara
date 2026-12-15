use super::*;
use std::io::{Cursor, Write};

/// Prefer exact container entries; fallback resolution must
/// not guess among ambiguous or active targets.
#[test]
fn prefers_standard_references_and_refuses_ambiguous_or_active_recovery() {
    let paths = [
        "OPS/text/image.png",
        "OPS/image.png",
        "image.png",
        "OPS/text/ch.xhtml",
        "photo.png",
        "OPS/photo.png",
    ];
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for path in paths {
        zip.start_file(path, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"resource").unwrap();
    }
    let container = Container::new(zip.finish().unwrap()).unwrap();
    let mut diagnostics = Vec::new();
    let resolver = ReferenceResolver::new(
        PathBuf::from("OPS/book.opf"),
        paths.into_iter().map(|p| (p.into(), "image/png".into())),
        true,
        &mut diagnostics,
    );
    assert_eq!(
        resolver
            .resolve(
                &container,
                Path::new("OPS/text/ch.xhtml"),
                "image.png",
                &mut diagnostics
            )
            .unwrap()
            .path,
        "OPS/text/image.png"
    );
    assert!(diagnostics.is_empty());
    let ambiguous = resolver
        .resolve(
            &container,
            Path::new("OPS/text/nav.xhtml"),
            "../../image.png",
            &mut diagnostics,
        )
        .unwrap();
    // A legal exact root target wins even when alternative package targets exist.
    assert_eq!(ambiguous.path, "image.png");
    let ambiguous = resolver
        .resolve(
            &container,
            Path::new("OPS/text/nav.xhtml"),
            "../image.png",
            &mut diagnostics,
        )
        .unwrap();
    assert_eq!(ambiguous.path, "OPS/image.png");
    let ambiguous = resolver
        .resolve(
            &container,
            Path::new("OPS/text/deep/nav.xhtml"),
            "../photo.png",
            &mut diagnostics,
        )
        .unwrap();
    assert_eq!(ambiguous.path, "OPS/text/photo.png");
    assert!(
        diagnostics
            .iter()
            .any(|d| d.reason == "ambiguous-compatibility-reference")
    );
    assert!(
        resolver
            .resolve(
                &container,
                Path::new("OPS/text/nav.xhtml"),
                "javascript:alert(1)",
                &mut diagnostics
            )
            .is_none()
    );
    assert!(
        resolver
            .resolve(
                &container,
                Path::new("OPS/text/nav.xhtml"),
                "//example.com/image.png",
                &mut diagnostics
            )
            .is_none()
    );
    assert_eq!(
        resolver
            .resolve(
                &container,
                Path::new("OPS/text/nav.xhtml"),
                "text/ch.xhtml?mode=1#%E6%B3%A8%E9%87%8A",
                &mut diagnostics
            )
            .unwrap()
            .fragment
            .as_deref(),
        Some("注释")
    );
    assert!(
        diagnostics
            .iter()
            .any(|d| d.reason == "compatibility-opf-relative-reference")
    );
}
