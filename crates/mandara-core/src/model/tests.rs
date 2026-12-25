use super::*;

#[test]
fn nonblank_strings_trim_outer_whitespace_at_construction() {
    for blank in ["", " \t\n", "\u{3000}\u{a0}"] {
        assert_eq!(
            blank.parse::<NonBlankString>(),
            Err(ModelError::BlankString)
        );
        assert!(serde_json::from_value::<NonBlankString>(serde_json::json!(blank)).is_err());
    }
    let raw = "  卷 一　";
    let value: NonBlankString = serde_json::from_value(serde_json::json!(raw)).unwrap();
    assert_eq!(value.as_str(), "卷 一");
    assert_eq!(raw.parse::<NonBlankString>().unwrap(), value);
    assert_eq!(NonBlankString::try_from(raw.to_owned()).unwrap(), value);
    assert_eq!(serde_json::to_value(&value).unwrap(), "卷 一");
}

/// Parsing and JSON decoding enforce the same 64-character lowercase digest representation.
#[test]
fn digest_accepts_only_lowercase_sha256_hex() {
    let hex = "ab".repeat(32);
    let digest = Sha256Digest::from([0xab; 32]);
    assert_eq!(digest.as_str(), hex);
    assert_eq!(hex.parse::<Sha256Digest>().unwrap(), digest);
    let json = serde_json::to_string(&digest).unwrap();
    assert_eq!(json, format!("\"{hex}\""));
    assert_eq!(serde_json::from_str::<Sha256Digest>(&json).unwrap(), digest);

    for invalid in [&"A".repeat(64), &"a".repeat(63), "../../etc/passwd", ""] {
        assert!(invalid.parse::<Sha256Digest>().is_err());
        let json = serde_json::to_string(invalid).unwrap();
        assert!(serde_json::from_str::<Sha256Digest>(&json).is_err());
    }
}

/// Chapter metadata requires an explicit reading-order flag.
#[test]
fn chapter_metadata_requires_linear() {
    assert!(serde_json::from_str::<ChapterMeta>(r#"{"idx":0,"title":"正文"}"#).is_err());
    let aux: ChapterMeta =
        serde_json::from_str(r#"{"idx":1,"title":"注释","linear":false}"#).unwrap();
    assert!(!aux.linear);
    assert_eq!(serde_json::to_value(aux).unwrap()["linear"], false);
}

/// The wire format is the documented one (docs/api/openapi.yaml):
/// `in_chapter` is `{"fraction": 0.5}` or `{"offset": 120}`, never a
/// bare number (which cannot tell the two channels apart).
#[test]
fn in_chapter_wire_format() {
    let fraction: InChapter =
        serde_json::from_str(r#"{"fraction":0.5}"#).expect("fraction accepted");
    assert_eq!(fraction, InChapter::Fraction { fraction: 0.5 });
    assert_eq!(
        serde_json::to_string(&fraction).unwrap(),
        r#"{"fraction":0.5}"#
    );

    let offset: InChapter = serde_json::from_str(r#"{"offset":120}"#).expect("offset accepted");
    assert_eq!(offset, InChapter::CharOffset { offset: 120 });
    assert_eq!(serde_json::to_string(&offset).unwrap(), r#"{"offset":120}"#);

    // both channels, a bare number and an unknown key are all rejected
    assert!(serde_json::from_str::<InChapter>(r#"{"fraction":0.5,"offset":120}"#).is_err());
    assert!(serde_json::from_str::<InChapter>("0.5").is_err());
    assert!(serde_json::from_str::<InChapter>(r#"{"nope":1}"#).is_err());

    assert!(serde_json::from_str::<Position>(r#"{"chapter_idx":3}"#).is_err());
    assert!(serde_json::from_str::<Position>(r#"{"in_chapter":{"fraction":0.25}}"#).is_err());
    let pos: Position = serde_json::from_str(r#"{"chapter_idx":3,"in_chapter":{"fraction":0.25}}"#)
        .expect("position accepted");
    assert_eq!(pos.chapter_idx, 3);
    assert_eq!(pos.fraction(), 0.25);
    assert_eq!(
        serde_json::to_string(&pos).unwrap(),
        r#"{"chapter_idx":3,"in_chapter":{"fraction":0.25}}"#
    );
}
