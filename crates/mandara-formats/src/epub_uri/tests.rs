use super::*;

/// Resolve relative ZIP paths and decode fragments separately, keeping queries out of filenames.
#[test]
fn resolves_url_components_without_mixing_zip_paths_and_fragments() {
    let r = resolve(
        Path::new("OPS/nav/toc.xhtml"),
        "../Text/chapter%20one.xhtml?reader=1#节%20二",
    )
    .unwrap();
    assert_eq!(r.path, "OPS/Text/chapter one.xhtml");
    assert_eq!(r.query.as_deref(), Some("reader=1"));
    assert_eq!(r.fragment.as_deref(), Some("节 二"));
    assert_eq!(
        resolve(Path::new("OPS/ch.xhtml"), "#local").unwrap().path,
        "OPS/ch.xhtml"
    );
    assert_eq!(
        resolve(Path::new("OPS/ch.xhtml"), "./../Images/p.png#xywh=1")
            .unwrap()
            .path,
        "Images/p.png"
    );
    assert_eq!(
        resolve(Path::new("OPS/100%.xhtml"), "#a%23b")
            .unwrap()
            .fragment
            .as_deref(),
        Some("a#b")
    );
}

/// Reject absolute URLs, active schemes and encoded path hazards even on the synthetic EPUB origin.
#[test]
fn rejects_non_container_references() {
    for href in [
        "https://tracker.test/p.png",
        "https://epub.invalid/OPS/p.png",
        "https://user:password@epub.invalid/OPS/p.png",
        "//tracker.test/p.png",
        "javascript:alert(1)",
        "data:image/png;base64,x",
        "file:///etc/passwd",
        "a%00.png",
        "a%5cb.png",
    ] {
        assert!(resolve(Path::new("OPS/ch.xhtml"), href).is_none(), "{href}");
    }
}
