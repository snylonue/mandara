//! Extended metadata for books and series (bangumi/douban-style fields).
//!
//! One JSON object column per table (`books.ext`, `series.ext`)
//! holds a [`BookExt`] / [`SeriesExt`] object: every field is optional,
//! unknown keys round-trip verbatim through the `extra` passthrough map,
//! so adding future fields is a Rust-only change (no migration).
//! See `docs/metadata-ext-design.md`.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum IsbnError {
    #[error("invalid ISBN digits")]
    InvalidDigits,
    #[error("ISBN checksum mismatch")]
    Checksum,
    #[error("ISBN must contain 10 or 13 characters")]
    InvalidLength,
}

/// Validation failures for extended metadata, retaining parser errors.
#[derive(Debug, thiserror::Error)]
pub enum MetadataError {
    #[error("extended metadata must be a JSON object")]
    ExpectedObject,
    #[error("invalid extended metadata object: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Isbn(#[from] IsbnError),
    #[error("unknown series status (ongoing | completed | hiatus)")]
    SeriesStatus,
}

/// Normalize an ISBN for storage: strip separators, verify the checksum,
/// convert valid ISBN-10 to its canonical ISBN-13 form. Returns the
/// hyphenless ISBN-13 or a descriptive error — invalid input never lands.
pub fn normalize_isbn(raw: &str) -> Result<String, IsbnError> {
    let cleaned: String = raw.chars().filter(|c| !matches!(c, '-' | ' ')).collect();
    match cleaned.len() {
        13 => {
            if !cleaned.bytes().all(|b| b.is_ascii_digit()) {
                return Err(IsbnError::InvalidDigits);
            }
            if isbn13_check(&cleaned) != cleaned.as_bytes()[12] - b'0' {
                return Err(IsbnError::Checksum);
            }
            Ok(cleaned)
        }
        10 => {
            let bytes = cleaned.as_bytes();
            let digits: Result<Vec<u8>, IsbnError> = bytes[..9]
                .iter()
                .map(|b| {
                    b.checked_sub(b'0')
                        .filter(|d| *d <= 9)
                        .ok_or(IsbnError::InvalidDigits)
                })
                .collect();
            let digits = digits?;
            let check = match bytes[9] {
                b'X' => 10,
                b if b.is_ascii_digit() => b - b'0',
                _ => {
                    return Err(IsbnError::InvalidDigits);
                }
            };
            let sum: u32 = digits
                .iter()
                .enumerate()
                .map(|(i, d)| ((10 - i) as u32) * (*d as u32))
                .sum::<u32>()
                + check as u32;
            if !sum.is_multiple_of(11) {
                return Err(IsbnError::Checksum);
            }
            // Canonicalize to ISBN-13: 978 prefix + first 9 digits + new check.
            let mut base = format!("978{}", &cleaned[..9]);
            base.push_str(&(isbn13_check(&base)).to_string());
            Ok(base)
        }
        _ => Err(IsbnError::InvalidLength),
    }
}

/// The ISBN-13 check digit of the first 12 digits.
fn isbn13_check(first12: &str) -> u8 {
    let sum: u32 = first12
        .bytes()
        .take(12)
        .enumerate()
        .map(|(i, b)| if i % 2 == 0 { 1 } else { 3 } * (b - b'0') as u32)
        .sum();
    ((10 - sum % 10) % 10) as u8
}

fn text(value: Value) -> Result<Option<String>, MetadataError> {
    let value: Option<String> = serde_json::from_value(value)?;
    Ok(value
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned))
}

fn strings(value: Value) -> Result<Option<Vec<String>>, MetadataError> {
    let items: Option<Vec<String>> = serde_json::from_value(value)?;
    let items: Vec<_> = items
        .unwrap_or_default()
        .into_iter()
        .filter_map(|s| {
            let s = s.trim();
            (!s.is_empty()).then(|| s.to_owned())
        })
        .collect();
    Ok((!items.is_empty()).then_some(items))
}

fn patch_extra(extra: &mut Map<String, Value>, key: String, value: Value) {
    if value.is_null() {
        extra.remove(&key);
    } else {
        extra.insert(key, value);
    }
}

/// Extended book metadata. Every known key is optional; unknown keys are
/// preserved verbatim (`extra`).
#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    Serialize,
    Deserialize,
    diesel::AsExpression,
    diesel::FromSqlRow,
)]
#[diesel(sql_type = diesel::sql_types::Text)]
#[serde(try_from = "Map<String, Value>")]
pub struct BookExt {
    /// 副标题
    #[serde(skip_serializing_if = "Option::is_none")]
    subtitle: Option<String>,
    /// 原作名
    #[serde(skip_serializing_if = "Option::is_none")]
    original_title: Option<String>,
    /// Canonical hyphenless ISBN-13 (inputs are normalized on storage).
    #[serde(skip_serializing_if = "Option::is_none")]
    isbn: Option<String>,
    /// 出版社
    #[serde(skip_serializing_if = "Option::is_none")]
    publisher: Option<String>,
    /// 出版时间, stored exactly as supplied ("2012-5" style included)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub_date: Option<String>,
    /// 译者
    #[serde(skip_serializing_if = "Option::is_none")]
    translators: Option<Vec<String>>,
    /// 插画师
    #[serde(skip_serializing_if = "Option::is_none")]
    illustrators: Option<Vec<String>>,
    /// 页数
    #[serde(skip_serializing_if = "Option::is_none")]
    pages: Option<u32>,
    /// 定价, currency as printed
    #[serde(skip_serializing_if = "Option::is_none")]
    price: Option<String>,
    /// 装帧 (文库/单行本/…)
    #[serde(skip_serializing_if = "Option::is_none")]
    binding: Option<String>,
    /// BCP-47 language hint ("zh-CN", "ja")
    #[serde(skip_serializing_if = "Option::is_none")]
    language: Option<String>,
    /// Anything not modeled yet — preserved round-trip.
    #[serde(flatten, skip_serializing_if = "Map::is_empty")]
    extra: Map<String, Value>,
}

impl TryFrom<Map<String, Value>> for BookExt {
    type Error = MetadataError;

    fn try_from(object: Map<String, Value>) -> Result<Self, Self::Error> {
        Self::default().patched(object)
    }
}

impl BookExt {
    pub fn from_value(value: Value) -> Result<Self, MetadataError> {
        match value {
            Value::Object(object) => Self::try_from(object),
            _ => Err(MetadataError::ExpectedObject),
        }
    }

    /// Apply a partial object: omitted keys stay unchanged and null clears a key.
    /// Consume the old value so a failed patch cannot expose a partial update.
    pub fn patched(mut self, patch: Map<String, Value>) -> Result<Self, MetadataError> {
        for (key, value) in patch {
            match key.as_str() {
                "subtitle" => self.subtitle = text(value)?,
                "original_title" => self.original_title = text(value)?,
                "isbn" => {
                    self.set_isbn(serde_json::from_value::<Option<String>>(value)?.as_deref())?
                }
                "publisher" => self.publisher = text(value)?,
                "pub_date" => self.pub_date = text(value)?,
                "translators" => self.translators = strings(value)?,
                "illustrators" => self.illustrators = strings(value)?,
                "pages" => self.pages = serde_json::from_value(value)?,
                "price" => self.price = text(value)?,
                "binding" => self.binding = text(value)?,
                "language" => self.language = text(value)?,
                _ => patch_extra(&mut self.extra, key, value),
            }
        }
        Ok(self)
    }

    pub fn subtitle(&self) -> Option<&str> {
        self.subtitle.as_deref()
    }

    pub fn original_title(&self) -> Option<&str> {
        self.original_title.as_deref()
    }

    pub fn isbn(&self) -> Option<&str> {
        self.isbn.as_deref()
    }

    pub fn set_isbn(&mut self, raw: Option<&str>) -> Result<(), IsbnError> {
        self.isbn = raw
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(normalize_isbn)
            .transpose()?;
        Ok(())
    }

    pub fn publisher(&self) -> Option<&str> {
        self.publisher.as_deref()
    }

    pub fn pub_date(&self) -> Option<&str> {
        self.pub_date.as_deref()
    }

    pub fn translators(&self) -> Option<&[String]> {
        self.translators.as_deref()
    }

    pub fn illustrators(&self) -> Option<&[String]> {
        self.illustrators.as_deref()
    }

    pub fn pages(&self) -> Option<u32> {
        self.pages
    }

    pub fn price(&self) -> Option<&str> {
        self.price.as_deref()
    }

    pub fn binding(&self) -> Option<&str> {
        self.binding.as_deref()
    }

    pub fn language(&self) -> Option<&str> {
        self.language.as_deref()
    }

    pub fn extra(&self) -> &Map<String, Value> {
        &self.extra
    }

    /// Apply manual overrides: every `Some` key replaces the
    /// target's value; passthrough keys present in `o` win too.
    pub fn apply_override(&mut self, o: &Self) {
        if o.subtitle.is_some() {
            self.subtitle = o.subtitle.clone();
        }
        if o.original_title.is_some() {
            self.original_title = o.original_title.clone();
        }
        if o.isbn.is_some() {
            self.isbn = o.isbn.clone();
        }
        if o.publisher.is_some() {
            self.publisher = o.publisher.clone();
        }
        if o.pub_date.is_some() {
            self.pub_date = o.pub_date.clone();
        }
        if o.translators.is_some() {
            self.translators = o.translators.clone();
        }
        if o.illustrators.is_some() {
            self.illustrators = o.illustrators.clone();
        }
        if o.pages.is_some() {
            self.pages = o.pages;
        }
        if o.price.is_some() {
            self.price = o.price.clone();
        }
        if o.binding.is_some() {
            self.binding = o.binding.clone();
        }
        if o.language.is_some() {
            self.language = o.language.clone();
        }
        for (k, v) in &o.extra {
            self.extra.insert(k.clone(), v.clone());
        }
    }
}

/// Publication status of a series.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SeriesStatus {
    Ongoing,
    Completed,
    Hiatus,
}

impl AsRef<str> for SeriesStatus {
    fn as_ref(&self) -> &str {
        match self {
            SeriesStatus::Ongoing => "ongoing",
            SeriesStatus::Completed => "completed",
            SeriesStatus::Hiatus => "hiatus",
        }
    }
}

impl std::fmt::Display for SeriesStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_ref())
    }
}

impl std::str::FromStr for SeriesStatus {
    type Err = MetadataError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "ongoing" => Ok(SeriesStatus::Ongoing),
            "completed" => Ok(SeriesStatus::Completed),
            "hiatus" => Ok(SeriesStatus::Hiatus),
            _ => Err(MetadataError::SeriesStatus),
        }
    }
}

/// Extended series metadata (edition-independent facts that belong to the
/// publication family, not to one volume).
#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    Serialize,
    Deserialize,
    diesel::AsExpression,
    diesel::FromSqlRow,
)]
#[diesel(sql_type = diesel::sql_types::Text)]
#[serde(try_from = "Map<String, Value>")]
pub struct SeriesExt {
    /// 原作名
    #[serde(skip_serializing_if = "Option::is_none")]
    original_title: Option<String>,
    /// 出版社 (usually constant across a series)
    #[serde(skip_serializing_if = "Option::is_none")]
    publisher: Option<String>,
    /// 首卷发售时间, verbatim
    #[serde(skip_serializing_if = "Option::is_none")]
    pub_date: Option<String>,
    /// BCP-47 language hint
    #[serde(skip_serializing_if = "Option::is_none")]
    language: Option<String>,
    /// Publication status
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<SeriesStatus>,
    /// Planned volume count
    #[serde(skip_serializing_if = "Option::is_none")]
    total_volumes: Option<u32>,
    /// 类型标签
    #[serde(skip_serializing_if = "Option::is_none")]
    tags: Option<Vec<String>>,
    /// Anything not modeled yet — preserved round-trip.
    #[serde(flatten, skip_serializing_if = "Map::is_empty")]
    extra: Map<String, Value>,
}

impl TryFrom<Map<String, Value>> for SeriesExt {
    type Error = MetadataError;

    fn try_from(object: Map<String, Value>) -> Result<Self, Self::Error> {
        Self::default().patched(object)
    }
}

impl SeriesExt {
    pub fn from_value(value: Value) -> Result<Self, MetadataError> {
        match value {
            Value::Object(object) => Self::try_from(object),
            _ => Err(MetadataError::ExpectedObject),
        }
    }

    /// Apply a partial object: omitted keys stay unchanged and null clears a key.
    /// Consume the old value so a failed patch cannot expose a partial update.
    pub fn patched(mut self, patch: Map<String, Value>) -> Result<Self, MetadataError> {
        for (key, value) in patch {
            match key.as_str() {
                "original_title" => self.original_title = text(value)?,
                "publisher" => self.publisher = text(value)?,
                "pub_date" => self.pub_date = text(value)?,
                "language" => self.language = text(value)?,
                "status" => self.status = serde_json::from_value(value)?,
                "total_volumes" => self.total_volumes = serde_json::from_value(value)?,
                "tags" => self.tags = strings(value)?,
                _ => patch_extra(&mut self.extra, key, value),
            }
        }
        Ok(self)
    }

    pub fn original_title(&self) -> Option<&str> {
        self.original_title.as_deref()
    }

    pub fn publisher(&self) -> Option<&str> {
        self.publisher.as_deref()
    }

    pub fn pub_date(&self) -> Option<&str> {
        self.pub_date.as_deref()
    }

    pub fn language(&self) -> Option<&str> {
        self.language.as_deref()
    }

    pub fn status(&self) -> Option<SeriesStatus> {
        self.status
    }

    pub fn total_volumes(&self) -> Option<u32> {
        self.total_volumes
    }

    pub fn tags(&self) -> Option<&[String]> {
        self.tags.as_deref()
    }

    pub fn extra(&self) -> &Map<String, Value> {
        &self.extra
    }

    /// Apply create-time manual overrides (every `Some` key wins).
    pub fn apply_override(&mut self, o: &Self) {
        if o.original_title.is_some() {
            self.original_title = o.original_title.clone();
        }
        if o.publisher.is_some() {
            self.publisher = o.publisher.clone();
        }
        if o.pub_date.is_some() {
            self.pub_date = o.pub_date.clone();
        }
        if o.language.is_some() {
            self.language = o.language.clone();
        }
        if o.status.is_some() {
            self.status = o.status;
        }
        if o.total_volumes.is_some() {
            self.total_volumes = o.total_volumes;
        }
        if o.tags.is_some() {
            self.tags = o.tags.clone();
        }
        for (k, v) in &o.extra {
            self.extra.insert(k.clone(), v.clone());
        }
    }

    /// Extract the series-relevant subset from a plugin source's ext
    /// object (the same object a book entry carries; keys resolve through
    /// both shapes' shared passthrough).
    pub fn from_source(value: Option<&Value>) -> Result<Self, MetadataError> {
        match value {
            None => Ok(Self::default()),
            Some(v) => Self::from_value(v.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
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
            BookExt::from_value(json!({"publisher": "原出版社", "pages": 100, "custom": 1}))
                .unwrap();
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
        let ext =
            SeriesExt::from_value(json!({"status": "completed", "total_volumes": 12})).unwrap();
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
}
