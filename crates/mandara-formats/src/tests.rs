use super::*;

#[test]
fn rejects_unknown_extension() {
    let err = parse(b"hello", "book.pdf").unwrap_err();
    assert!(matches!(err, Error::UnsupportedFormat));
}

#[test]
fn parses_plain_txt() {
    let book = parse(b"hello world", "book.txt").unwrap();
    assert_eq!(book.title, "book");
    assert_eq!(book.chapters.len(), 1);
    assert_eq!(book.chapters[0].content, "<p>hello world</p>\n");
}
