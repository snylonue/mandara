use super::*;
use serde_json::json;

#[test]
fn isbn13_passes_through_normalized() {
    assert_eq!(normalize_isbn("9787536692930").unwrap(), "9787536692930");
    // separators stripped
    assert_eq!(
        normalize_isbn("978-7-5366-9293-0").unwrap(),
        "9787536692930"
    );
}

#[test]
fn isbn10_converts_to_13() {
    // 1-55860-832-X is a valid ISBN-10 (check sum 242 ≡ 0 mod 11)
    assert_eq!(normalize_isbn("1-55860-832-X").unwrap(), "9781558608320");
    assert_eq!(normalize_isbn("0306406152").unwrap(), "9780306406157");
}

#[test]
fn isbn_rejects_bad_input() {
    for bad in [
        "",
        "abc",
        "12345678901234", // wrong length
        "9787536692931",  // bad check digit
        "0306406153",     // bad ISBN-10 checksum
        "97875366929X",   // X outside ISBN-10
    ] {
        assert!(normalize_isbn(bad).is_err(), "{bad} should fail");
    }
}

#[test]
fn book_ext_deserialization_validates_and_normalizes() {
    let ext: BookExt = serde_json::from_value(json!({
        "subtitle": "  副标题 ", "isbn": "978-7-5366-9293-0", "pages": 256,
        "translators": [" 李译者 ", "  "], "illustrators": [" "]
    }))
    .unwrap();
    assert_eq!(ext.translators(), Some(["李译者".to_owned()].as_slice()));
    assert_eq!(ext.illustrators(), None);
    assert!(serde_json::from_str::<BookExt>(r#"{"isbn":"123"}"#).is_err());
    assert_eq!(ext.subtitle.as_deref(), Some("副标题"));
    assert_eq!(ext.isbn.as_deref(), Some("9787536692930"));
}

#[test]
fn book_ext_round_trips_unknown_keys() {
    let raw = json!({
        "publisher": "电击文库",
        "future_field": {"nested": true},
        "nulled": null
    });
    let ext = BookExt::from_value(raw).unwrap();
    assert_eq!(ext.publisher.as_deref(), Some("电击文库"));
    assert_eq!(
        ext.extra.get("future_field"),
        Some(&json!({"nested": true}))
    );
    assert!(!ext.extra.contains_key("nulled"), "nulls are dropped");
    // round-trip preserves them
    let back: BookExt = serde_json::from_str(&serde_json::to_string(&ext).unwrap()).unwrap();
    assert_eq!(back, ext);
}

#[test]
fn book_ext_rejects_invalid_isbn_and_non_objects() {
    assert!(BookExt::from_value(json!({"isbn": "123"})).is_err());
    assert!(BookExt::from_value(json!([1, 2])).is_err());
    assert!(BookExt::from_value(Value::Null).is_err());
    assert!(serde_json::from_str::<BookExt>("null").is_err());
}

#[test]
fn invalid_isbn_does_not_replace_the_previous_value() {
    let mut ext = BookExt::default();
    ext.set_isbn(Some(" 1-55860-832-X ")).unwrap();
    assert!(ext.set_isbn(Some("123")).is_err());
    assert_eq!(ext.isbn(), Some("9781558608320"));
}

#[test]
fn patches_normalize_replacements_and_clear_only_requested_keys() {
    let book = BookExt::from_value(json!({
        "pages": 256, "language": "ja", "custom": true, "price": "10"
    }))
    .unwrap();
    let patch = serde_json::from_str(
        r#"{
            "pages": null, "price": " ", "isbn": "0306406152", "custom": null, "new": {"k":null}
        }"#,
    )
    .unwrap();
    assert_eq!(
        json!(book.patched(patch).unwrap()),
        json!({
            "language": "ja", "isbn": "9780306406157", "new": {"k":null}
        })
    );

    let series: SeriesExt = serde_json::from_value(json!({
        "status": "ongoing", "publisher": " 出版社 ", "custom": true
    }))
    .unwrap();
    let patch =
        serde_json::from_str(r#"{"status":null,"tags":[" 小说 ",""],"custom":null}"#).unwrap();
    assert_eq!(
        json!(series.patched(patch).unwrap()),
        json!({"publisher":"出版社", "tags":["小说"]})
    );
}

#[test]
fn book_ext_apply_override_wins_per_key() {
    let mut target =
        BookExt::from_value(json!({"publisher": "原出版社", "pages": 100, "custom": 1})).unwrap();
    let o = BookExt::from_value(
        json!({"isbn": "978-7-5366-9293-0", "pages": 200, "publisher": "  ", "custom": 2}),
    )
    .unwrap();
    target.apply_override(&o);
    assert_eq!(target.extra()["custom"], 2);
    assert_eq!(target.publisher.as_deref(), Some("原出版社")); // kept
    assert_eq!(target.pages, Some(200)); // overridden
    assert_eq!(target.isbn.as_deref(), Some("9787536692930")); // added
}

#[test]
fn series_ext_parses_status_and_from_source() {
    let ext = SeriesExt::from_value(json!({"status": "completed", "total_volumes": 12})).unwrap();
    assert_eq!(ext.status, Some(SeriesStatus::Completed));
    assert_eq!(ext.total_volumes, Some(12));

    assert!(SeriesExt::from_value(json!({"status": "dropped"})).is_err());

    let from_book = SeriesExt::from_source(Some(
        &json!({"publisher": "小学馆", "tags": ["ラノベ", " "] }),
    ))
    .unwrap();
    assert_eq!(from_book.publisher.as_deref(), Some("小学馆"));
    assert_eq!(from_book.tags, Some(vec!["ラノベ".to_string()]));
    assert_eq!(SeriesExt::from_source(None).unwrap(), SeriesExt::default());
}

#[test]
fn empty_strings_become_none() {
    let ext = BookExt::from_value(json!({"publisher": "  ", "price": ""})).unwrap();
    assert_eq!(ext, BookExt::default());
    assert_eq!(serde_json::to_value(ext).unwrap(), json!({}));
}
