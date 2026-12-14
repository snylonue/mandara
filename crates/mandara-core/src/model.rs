//! Domain models: users, book metadata, files, chapters, reading sessions,
//! shares.

use crate::ext::{BookExt, SeriesExt};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Authors stored as a JSON array and exposed as the same array on the wire.
#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    diesel::AsExpression,
    diesel::FromSqlRow,
)]
#[serde(transparent)]
#[diesel(sql_type = diesel::sql_types::Text)]
pub struct Authors(pub Vec<String>);

impl From<Vec<String>> for Authors {
    fn from(authors: Vec<String>) -> Self {
        Self(authors)
    }
}

impl std::ops::Deref for Authors {
    type Target = [String];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// Invalid textual representations of domain values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ModelError {
    #[error("unknown role")]
    Role,
    #[error("unknown file format")]
    FileFormat,
    #[error("unknown content mode")]
    ContentMode,
    #[error("unknown share kind")]
    ShareKind,
    #[error("invalid SHA-256 digest")]
    Sha256Digest,
}

/// User role. Administrators can manage every book and every file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(diesel_derive_enum::DbEnum)]
pub enum Role {
    Admin,
    User,
}

impl AsRef<str> for Role {
    fn as_ref(&self) -> &str {
        match self {
            Role::Admin => "admin",
            Role::User => "user",
        }
    }
}

impl std::fmt::Display for Role {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_ref())
    }
}

impl std::str::FromStr for Role {
    type Err = ModelError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "admin" => Ok(Role::Admin),
            "user" => Ok(Role::User),
            _ => Err(ModelError::Role),
        }
    }
}

/// Visibility of a file. `Private` files are only visible to their owner
/// (and admins); `Public` files are visible to every logged-in user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(diesel_derive_enum::DbEnum)]
pub enum Visibility {
    Private,
    Public,
}

impl AsRef<str> for Visibility {
    fn as_ref(&self) -> &str {
        match self {
            Visibility::Private => "private",
            Visibility::Public => "public",
        }
    }
}

impl std::fmt::Display for Visibility {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_ref())
    }
}

#[derive(Debug, thiserror::Error)]
#[error("visibility must be 'public' or 'private'")]
pub struct VisibilityParseError;

impl std::str::FromStr for Visibility {
    type Err = VisibilityParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "private" => Ok(Self::Private),
            "public" => Ok(Self::Public),
            _ => Err(VisibilityParseError),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, diesel::Queryable)]
pub struct User {
    pub id: String,
    pub username: String,
    pub role: Role,
    pub created_at: DateTime<Utc>,
}

impl User {
    /// Only the book's metadata creator or an administrator can manage it.
    pub fn can_manage_book_metadata(&self, book: &BookMeta) -> bool {
        self.role == Role::Admin || book.created_by.as_deref() == Some(self.id.as_str())
    }

    /// Public files are visible to any user; private files require management access.
    pub fn can_view_file(&self, file: &FileMeta) -> bool {
        file.visibility == Visibility::Public || self.can_manage_file(file)
    }

    /// Only the file's owner or an administrator can manage it.
    pub fn can_manage_file(&self, file: &FileMeta) -> bool {
        self.role == Role::Admin || file.owner_id.as_deref() == Some(self.id.as_str())
    }
}

/// A series: metadata grouping for the volumes of one publication family
/// (e.g. a light-novel series split from a multi-volume source). Member
/// books carry `series_id` + `volume_no` (1-based order).
#[derive(Debug, Clone, Serialize, Deserialize, diesel::Queryable)]
pub struct SeriesMeta {
    pub id: String,
    pub title: String,
    pub authors: Authors,
    pub description: Option<String>,
    pub cover_url: Option<String>,
    /// Extended metadata (publisher/status/tags/…; see [`SeriesExt`]).
    #[serde(default = "SeriesExt::default")]
    pub ext: SeriesExt,
    pub created_by: Option<String>,
    pub created_at: DateTime<Utc>,
}

/// Pure book metadata. One entry can be linked to many
/// [`FileMeta`]s (formats/editions). When the entry is one volume of a
/// series, `series_id` points to it and `volume_no` is its 1-based
/// ordinal (`0` = standalone).
#[derive(Debug, Clone, Serialize, Deserialize, diesel::Queryable)]
pub struct BookMeta {
    pub id: String,
    pub title: String,
    pub authors: Authors,
    pub description: Option<String>,
    pub cover_url: Option<String>,
    /// Extended metadata (ISBN/publisher/…; see [`BookExt`]).
    #[serde(default = "BookExt::default")]
    pub ext: BookExt,
    pub created_by: Option<String>,
    pub created_at: DateTime<Utc>,
    /// Series this book is a volume of (`None` = standalone).
    pub series_id: Option<String>,
    /// 1-based volume ordinal inside the series (`0` = standalone).
    #[diesel(deserialize_as = i64)]
    pub volume_no: u32,
    /// A recorded plugin metadata source, independent of any attached files.
    pub has_metadata_source: bool,
}

/// Loading operations selected when a content item is added.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(diesel_derive_enum::DbEnum)]
pub enum ContentMode {
    Chapters,
    File,
}

impl ContentMode {
    pub fn has_file(self) -> bool {
        matches!(self, Self::File)
    }

    pub fn has_chapters(self) -> bool {
        matches!(self, Self::Chapters)
    }
}

impl AsRef<str> for ContentMode {
    fn as_ref(&self) -> &str {
        match self {
            Self::Chapters => "chapters",
            Self::File => "file",
        }
    }
}

impl std::str::FromStr for ContentMode {
    type Err = ModelError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "chapters" => Ok(Self::Chapters),
            "file" => Ok(Self::File),
            _ => Err(ModelError::ContentMode),
        }
    }
}

/// One actual book file (a local upload or a virtual plugin book).
/// Chapters, sessions and shares attach to files.
#[derive(Debug, Clone, Serialize, Deserialize, diesel::Queryable)]
pub struct FileMeta {
    pub id: String,
    pub book_id: String,
    /// `"local"` for uploads, otherwise the plugin id that provides it.
    pub source: String,
    /// Id of the book inside its source (for local files, same as `id`).
    pub external_id: String,
    /// Real format for uploads (`epub`/`txt`), `plugin` for virtual
    /// plugin books.
    pub format: FileFormat,
    /// Short human label for this edition.
    pub label: String,
    pub visibility: Visibility,
    pub owner_id: Option<String>,
    #[diesel(deserialize_as = i64)]
    pub chapter_count: u32,
    pub created_at: DateTime<Utc>,
    /// Immutable loading operations selected at acquisition.
    pub content_mode: ContentMode,
    /// Reference to retained original bytes, when the content came with one
    /// (uploads, plugin file-mode pulls). Enables
    /// `GET /api/files/{id}/download` and `--reparse-originals`.
    /// `None` = plugin chapter-mode files and pre-retention uploads.
    pub original: Option<OriginalInfo>,
}

/// Metadata of a file's retained original bytes.
#[derive(Debug, Clone, Serialize, Deserialize, diesel::Queryable)]
pub struct OriginalInfo {
    /// Original file extension without the dot (`epub` / `txt`).
    pub ext: String,
    #[diesel(deserialize_as = i64)]
    pub size: u64,
    pub sha256: String,
}

/// SHA-256 digest encoded as exactly 64 lowercase hex digits, safe to use as
/// a path component. Text input is validated at construction.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct Sha256Digest(String);

impl Sha256Digest {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }
}

impl From<[u8; 32]> for Sha256Digest {
    fn from(bytes: [u8; 32]) -> Self {
        Self(hex::encode(bytes))
    }
}

impl TryFrom<String> for Sha256Digest {
    type Error = ModelError;

    fn try_from(hex: String) -> Result<Self, Self::Error> {
        if hex.len() == 64
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        {
            Ok(Self(hex))
        } else {
            Err(ModelError::Sha256Digest)
        }
    }
}

impl std::fmt::Display for Sha256Digest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::str::FromStr for Sha256Digest {
    type Err = ModelError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::try_from(s.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    /// The wire format is the documented one (docs/api/openapi.yaml):
    /// `in_chapter` is `{"fraction": 0.5}` or `{"offset": 120}`, never a
    /// bare number (which cannot tell the two channels apart).
    #[test]
    fn chapter_metadata_defaults_to_linear() {
        let meta: ChapterMeta = serde_json::from_str(r#"{"idx":0,"title":"正文"}"#).unwrap();
        assert!(meta.linear);
        let aux: ChapterMeta =
            serde_json::from_str(r#"{"idx":1,"title":"注释","linear":false}"#).unwrap();
        assert!(!aux.linear);
        assert_eq!(serde_json::to_value(aux).unwrap()["linear"], false);
    }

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

        let pos: Position =
            serde_json::from_str(r#"{"chapter_idx":3,"in_chapter":{"fraction":0.25}}"#)
                .expect("position accepted");
        assert_eq!(pos.chapter_idx, 3);
        assert_eq!(pos.fraction(), 0.25);
        assert_eq!(
            serde_json::to_string(&pos).unwrap(),
            r#"{"chapter_idx":3,"in_chapter":{"fraction":0.25}}"#
        );
    }
}

/// Content format of a book file. Uploads keep their real format
/// (`Epub`/`Txt`); plugin chapter-mode books are `Plugin`, until a file-mode
/// pull materializes them into their actual format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(diesel_derive_enum::DbEnum)]
pub enum FileFormat {
    Epub,
    Txt,
    Plugin,
}

impl AsRef<str> for FileFormat {
    fn as_ref(&self) -> &str {
        match self {
            FileFormat::Epub => "epub",
            FileFormat::Txt => "txt",
            FileFormat::Plugin => "plugin",
        }
    }
}

impl std::fmt::Display for FileFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_ref())
    }
}

impl std::str::FromStr for FileFormat {
    type Err = ModelError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "epub" => Ok(FileFormat::Epub),
            "txt" => Ok(FileFormat::Txt),
            "plugin" => Ok(FileFormat::Plugin),
            _ => Err(ModelError::FileFormat),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, diesel::Queryable)]
pub struct ChapterMeta {
    #[diesel(deserialize_as = i64)]
    pub idx: u32,
    pub title: String,
    /// Auxiliary EPUB documents are addressable, but excluded from default navigation.
    #[serde(default = "default_linear")]
    pub linear: bool,
}

fn default_linear() -> bool {
    true
}

/// One node of a hierarchical table of contents.
///
/// `idx` is the chapter index this entry points to (`None` for pure group
/// entries); the book's spine order stays the flat reading order in
/// `ChapterMeta` lists, this tree adds the author's structure.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TocNode {
    pub title: String,
    pub idx: Option<u32>,
    /// Leading fragment of the source href (`file.html#section`), when
    /// this entry points into the middle of its chapter. The web reader
    /// scrolls to the element with that id after loading the chapter.
    #[serde(default)]
    pub frag: Option<String>,
    pub children: Vec<TocNode>,
}

/// One chapter of a stored book: canonical sanitized HTML (epub
/// chapters, txt paragraphs, plugin text with the illustration
/// conventions expanded at the ingest boundary).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Chapter {
    pub idx: u32,
    pub title: String,
    pub content: String,
}

impl ShareKind {
    /// The share view mode implied by the kind (`"read"` for file shares,
    /// `"progress"` for session shares).
    pub fn mode(self) -> &'static str {
        match self {
            ShareKind::Book => "read",
            ShareKind::Session => "progress",
        }
    }
}

impl AsRef<str> for ShareKind {
    fn as_ref(&self) -> &str {
        match self {
            ShareKind::Book => "book",
            ShareKind::Session => "session",
        }
    }
}

impl std::fmt::Display for ShareKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_ref())
    }
}

impl std::str::FromStr for ShareKind {
    type Err = ModelError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "book" => Ok(ShareKind::Book),
            "session" => Ok(ShareKind::Session),
            _ => Err(ModelError::ShareKind),
        }
    }
}

/// How far inside a chapter a reading position is. The web reader tracks
/// a 0..1 scroll `Fraction`; non-web readers track a character `CharOffset`.
/// Exactly one of the two is set on the wire (`{"fraction": 0.5}` or
/// `{"offset": 120}`, see `docs/api/openapi.yaml`); a payload carrying
/// both is rejected at deserialization.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(untagged)]
pub enum InChapter {
    /// Scroll fraction within the chapter, 0..1 (web reader).
    Fraction {
        /// 0..1 scroll position inside the chapter.
        fraction: f64,
    },
    /// Character offset within the chapter (non-web readers).
    CharOffset {
        /// Character offset inside the chapter.
        offset: u32,
    },
}

impl<'de> Deserialize<'de> for InChapter {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Wire {
            Fraction(FractionWire),
            CharOffset(OffsetWire),
        }

        // `deny_unknown_fields` makes each channel reject the other's key,
        // so sending both (or a stray key) fails instead of silently
        // dropping one of them.
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct FractionWire {
            fraction: f64,
        }

        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct OffsetWire {
            offset: u32,
        }

        Ok(match Wire::deserialize(deserializer)? {
            Wire::Fraction(f) => InChapter::Fraction {
                fraction: f.fraction,
            },
            Wire::CharOffset(o) => InChapter::CharOffset { offset: o.offset },
        })
    }
}

impl Default for InChapter {
    fn default() -> Self {
        InChapter::Fraction { fraction: 0.0 }
    }
}

/// A reading position inside a file.
///
/// `chapter_idx` selects the chapter; `in_chapter` is the progress inside
/// it (scroll fraction or character offset — see [`InChapter`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Position {
    pub chapter_idx: u32,
    pub in_chapter: InChapter,
}

impl Position {
    /// The web-reader progress fraction within the chapter (0.0 when the
    /// position is a character offset).
    pub fn fraction(&self) -> f64 {
        match self.in_chapter {
            InChapter::Fraction { fraction } => fraction,
            InChapter::CharOffset { .. } => 0.0,
        }
    }

    /// The non-web-reader character offset within the chapter (0 when the
    /// position is a scroll fraction).
    pub fn offset(&self) -> u32 {
        match self.in_chapter {
            InChapter::Fraction { .. } => 0,
            InChapter::CharOffset { offset } => offset,
        }
    }

    pub fn percent(&self) -> u8 {
        (self.fraction().clamp(0.0, 1.0) * 100.0).round() as u8
    }

    /// Clamp the position so it is valid for a file with `chapter_count`
    /// chapters.
    pub fn clamped(mut self, chapter_count: u32) -> Self {
        self.chapter_idx = if chapter_count > 0 {
            self.chapter_idx.min(chapter_count - 1)
        } else {
            0
        };
        self.in_chapter = match self.in_chapter {
            InChapter::Fraction { fraction } => InChapter::Fraction {
                fraction: fraction.clamp(0.0, 1.0),
            },
            c => c,
        };
        self
    }
}

/// A user-owned reading context containing independent progress for every file.
#[derive(Debug, Clone, Serialize, Deserialize, diesel::Queryable)]
pub struct ReadingSession {
    pub id: String,
    pub user_id: String,
    pub label: String,
    pub created_at: DateTime<Utc>,
}

/// Discriminator for the persisted columns backing an in-chapter position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, diesel_derive_enum::DbEnum)]
pub enum PositionKind {
    Fraction,
    Offset,
}

/// Progress for one file in a reading context. Its id also identifies public
/// progress links, independently of the context id.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadingProgress {
    pub session_id: String,
    pub id: String,
    pub user_id: String,
    pub file_id: String,
    pub label: String,
    pub position: Position,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(diesel_derive_enum::DbEnum)]
pub enum ShareKind {
    /// Share of a file: anyone with the link can read it.
    Book,
    /// Share of a session: anyone with the link can follow that session's
    /// progress (e.g. to keep in sync with a friend or another device).
    Session,
}

#[derive(Debug, Clone, Serialize, Deserialize, diesel::Queryable)]
pub struct Share {
    pub token: String,
    pub kind: ShareKind,
    pub file_id: String,
    pub session_id: Option<String>,
    pub created_by: Option<String>,
    pub expires_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}
