use super::*;
use std::io::{Cursor, Write};

/// ZIP lookup must distinguish a literal percent escape in an entry name from a decoded space.
#[test]
fn canonical_paths_are_not_percent_decoded_again() {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file(
        "OEBPS/name space.xhtml",
        zip::write::SimpleFileOptions::default(),
    )
    .unwrap();
    zip.write_all(b"space").unwrap();
    zip.start_file(
        "OEBPS/name%20literal.xhtml",
        zip::write::SimpleFileOptions::default(),
    )
    .unwrap();
    zip.write_all(b"literal percent").unwrap();
    let mut container = Container::new(zip.finish().unwrap()).unwrap();
    assert_eq!(
        container
            .text(Path::new("OEBPS/name space.xhtml"))
            .as_deref(),
        Some("space")
    );
    assert_eq!(
        container
            .text(Path::new("OEBPS/name%20literal.xhtml"))
            .as_deref(),
        Some("literal percent")
    );
    assert!(
        container
            .text(Path::new("OEBPS/name%20space.xhtml"))
            .is_none()
    );
}

/// Decode UTF-8 and both UTF-16 byte orders, rejecting malformed input instead of losing text.
#[test]
fn decodes_utf8_and_utf16_without_lossy_replacement() {
    let text = "<p>中文正文</p>";
    for (bom, little) in [(vec![0xff, 0xfe], true), (vec![0xfe, 0xff], false)] {
        let mut bytes = bom;
        bytes.extend(text.encode_utf16().flat_map(|n| {
            if little {
                n.to_le_bytes()
            } else {
                n.to_be_bytes()
            }
        }));
        assert_eq!(decode_text(&bytes).as_deref(), Some(text));
    }
    assert_eq!(decode_text(text.as_bytes()).as_deref(), Some(text));
    assert_eq!(
        decode_text(b"\xef\xbb\xbf<p>text</p>").as_deref(),
        Some("<p>text</p>")
    );
    assert!(decode_text(&[0xff, 0xfe, 0x01]).is_none());
    assert!(decode_text(&[0xff]).is_none());
}
