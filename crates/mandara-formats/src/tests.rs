use super::*;

/// An unsupported filename extension must fail before the bytes can be mistaken for plain text.
#[test]
fn rejects_unknown_extension() {
    let err = parse(b"hello", "book.pdf").unwrap_err();
    assert!(matches!(err, Error::UnsupportedFormat));
}

/// A headingless TXT file uses its stem as the title and keeps all lines in one HTML chapter.
#[test]
fn parses_headingless_txt_as_one_chapter() {
    let book = parse("没有标题的\n一篇文字\n".as_bytes(), "book.txt").unwrap();
    assert_eq!(book.title, "book");
    assert_eq!(book.chapters.len(), 1);
    assert_eq!(book.chapters[0].content, "<p>没有标题的<br/>一篇文字</p>\n");
}
