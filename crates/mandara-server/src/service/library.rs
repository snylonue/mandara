//! The library service: central storage for book metadata, files and
//! chapters.
//!
//! Two-level model: `books` are pure metadata entries, `book_files` are
//! the actual books (uploads or virtual plugin books). Files from every
//! source are catalogued here; plugin chapters are stored into the
//! same tables by background downloads, so readers see one unified store.
//!
//! Plugin sources are *instances* registered in
//! `sources` (see [`PluginService`]). Users browse catalogs on
//! demand and import individual books through acquisition. A book can hold multiple content items from
//! different instances; each item has its own immutable source identity.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use anyhow::Context as _;
use futures_util::{Stream, StreamExt as _, TryStreamExt as _, stream};
use tracing::{info, warn};

use mandara_core::model::{
    Authors, BookMeta, Chapter, ChapterMeta, ContentMode, FileFormat, FileMeta, OriginalInfo,
    SeriesMeta, TocNode,
};
use mandara_core::source::{
    SourceBook, SourceBookFile, SourceDeclaredChapter, SourceDeclaredContent, SourceSeries,
};
use mandara_core::{BookExt, SeriesExt};

// Leave room for fixed predicates even on SQLite builds with a 999-variable limit.
const QUERY_BATCH_SIZE: usize = 500;

/// A book with all of its editions and its parent series.
#[derive(serde::Serialize)]
pub struct BookEntry {
    pub book: BookMeta,
    pub files: Vec<FileMeta>,
    pub series: Option<SeriesMeta>,
}

// `COALESCE(?, col)` for optional string updates: `None` keeps the
// stored value (nullable target column).
diesel::define_sql_function! {
    #[sql_name = "COALESCE"]
    fn coalesce_opt(
        x: diesel::sql_types::Nullable<diesel::sql_types::Text>,
        y: diesel::sql_types::Nullable<diesel::sql_types::Text>,
    ) -> diesel::sql_types::Nullable<diesel::sql_types::Text>;
}

// Diesel translation (docs/sql-refactor-plan.md): module-wide traits so
// individual functions stay readable; only the async RunQueryDsl is
// imported (the sync one would be ambiguous on execute/first/load).
use super::blobs::BlobStore;
use super::downloads::{CacheKey, DownloadError, DownloadWriter, DownloadedContent};
use super::files::{self, detect_format};
use super::images::{DbImageStore, PreparedImage};
use crate::db::{DbConnection, DieselDb};
use crate::schema;
use diesel::BoolExpressionMethods as _;
use diesel::ExpressionMethods as _;
use diesel::OptionalExtension as _;
use diesel::QueryDsl as _;
use diesel::expression_methods::NullableExpressionMethods as _;
use diesel::expression_methods::TextExpressionMethods as _;
use diesel_async::RunQueryDsl as _;

use crate::error::ApiError;
use crate::rows::{
    CHAPTER_META_COLUMNS, ChapterRow, SERIES_COLUMNS, SeriesCount, U32Value, book_columns,
    coalesce_opt_nn, file_columns,
};
use crate::service::plugins::{
    PluginRegistry, PluginService, SearchItem, SearchItemKind, SearchResponse,
};
use crate::writes::{BookVolume, ChapterIndex, FileChapterCount, SessionCoordinates};

mod import;
pub use import::{BookFields, BookTitle};

/// Only editions selected from the metadata source belong to an import.
pub enum ImportBook<'a> {
    Manual(BookFields),
    File {
        bytes: &'a [u8],
        filename: &'a str,
        overrides: MetadataOverrides,
        edition: Option<String>,
    },
    Plugin {
        source: &'a str,
        book_id: &'a str,
        overrides: MetadataOverrides,
        selected_contents: Vec<SelectedContent>,
    },
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectedContent {
    #[serde(deserialize_with = "nonblank_id")]
    pub content_id: String,
    #[serde(default)]
    pub label: String,
}

/// An independently chosen edition for an existing local book.
pub enum AttachContent<'a> {
    File {
        bytes: &'a [u8],
        filename: &'a str,
    },
    Plugin {
        source: &'a str,
        content_id: &'a str,
    },
}

#[derive(serde::Serialize)]
pub struct ImportedMember {
    pub external_id: String,
    pub book_id: String,
}

/// User-supplied fields that override the metadata produced by the file
/// parser or a plugin source. `ext` overrides per-key (see
/// [`BookExt::apply_override`]).
#[derive(Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetadataOverrides {
    #[serde(default, deserialize_with = "present")]
    pub title: Option<BookTitle>,
    #[serde(default, deserialize_with = "present")]
    pub authors: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present")]
    pub description: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub cover_url: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub ext: Option<BookExt>,
}

/// Provider IDs are opaque: reject whitespace-only input without rewriting IDs.
pub(crate) fn nonblank_id<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<String, D::Error> {
    let id = <String as serde::Deserialize>::deserialize(deserializer)?;
    if id.trim().is_empty() {
        return Err(serde::de::Error::custom("source IDs must not be blank"));
    }
    Ok(id)
}

/// Deserialize present keys as T, distinguishing omission from explicit null.
/// Only nullable fields (T = Option<_>) accept null.
pub(crate) fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    serde::Deserialize::deserialize(deserializer).map(Some)
}

#[derive(serde::Deserialize)]
pub struct PatchBook {
    pub title: Option<String>,
    pub description: Option<String>,
    /// Extended-metadata merge patch (JSON object): absent key = keep,
    /// `null` = clear, value = set. Re-validated on merge.
    pub ext: Option<serde_json::Map<String, serde_json::Value>>,
    /// Series assignment: a series id
    /// moves the book into it, `null` unassigns, absent keeps the
    /// current series.
    #[serde(default, deserialize_with = "present")]
    pub series_id: Option<Option<String>>,
    /// 1-based volume number (absent/`null` = next free volume).
    #[serde(default, deserialize_with = "present")]
    pub volume_no: Option<Option<u32>>,
}

/// Guest calls, parsing and content-addressed storage finish before SQLite
/// takes the writer lock. Only the library graph is committed together.
struct PreparedFile {
    images: Vec<PreparedImage>,
    parsed: mandara_formats::ParsedBook,
    format: FileFormat,
    original: OriginalInfo,
}

enum DownloadJob {
    Missing,
    Fetch(DownloadWriter, DownloadSource),
}

enum DownloadSource {
    File,
    Chapter(u32),
    Chapters(Vec<SourceDeclaredChapter>),
}

/// A use-case context borrowing storage inputs and owning shared background-task handles.
pub struct Library<'a> {
    diesel_db: &'a DieselDb,
    plugins: Arc<PluginRegistry>,
    blobs: &'a BlobStore,
    images: Arc<DbImageStore>,
    downloads: Arc<super::downloads::Downloads>,
}

impl<'resources> Library<'resources> {
    pub fn new(
        diesel_db: &'resources DieselDb,
        plugins: Arc<PluginRegistry>,
        blobs: &'resources BlobStore,
        images: Arc<DbImageStore>,
        downloads: Arc<super::downloads::Downloads>,
    ) -> Self {
        Self {
            diesel_db,
            plugins,
            blobs,
            images,
            downloads,
        }
    }

    fn plugins(&self) -> PluginService<'_> {
        self.plugins.service(self.diesel_db)
    }

    fn queue_download(&self, file: &FileMeta, job: DownloadJob) {
        let db = self.diesel_db.clone();
        let plugins = Arc::clone(&self.plugins);
        let blobs = self.blobs.clone();
        let images = Arc::clone(&self.images);
        let downloads = Arc::clone(&self.downloads);
        let file = file.clone();
        tokio::spawn(async move {
            let library = Library::new(&db, plugins, &blobs, images, downloads);
            match job {
                DownloadJob::Missing => {
                    for idx in 0..file.chapter_count.max(1) {
                        if let Err(error) = library.download_chapter(&file, idx).await {
                            warn!(file = %file.id, idx, %error, "chapter download failed");
                        }
                    }
                }
                DownloadJob::Fetch(writer, source) => {
                    let result = library.fetch(&file, source).await.map_err(|error| {
                        warn!(file = %file.id, %error, "content download failed");
                        match error {
                            ApiError::NotFound(_) => DownloadError::NotFound,
                            _ => DownloadError::Failed,
                        }
                    });
                    writer.publish(result);
                }
            }
        });
    }

    /// Only a writer performing provider I/O needs a permit, never a subscriber.
    async fn fetch(
        &self,
        file: &FileMeta,
        source: DownloadSource,
    ) -> Result<DownloadedContent, ApiError> {
        match source {
            DownloadSource::File => {
                let _permit = self.downloads.permit().await;
                self.load_book_file(file).await
            }
            DownloadSource::Chapter(idx) => {
                let _permit = self.downloads.permit().await;
                self.load_chapter(file, idx).await
            }
            DownloadSource::Chapters(directory) => self.rebuild_chapters(file, directory).await,
        }
    }

    // ---- plugin catalog / import ----------------------------------

    /// Search one instance's catalog and attach matching library book IDs.
    pub async fn search_plugin(
        &self,
        instance: &str,
        query: &str,
        offset: u32,
        limit: u32,
    ) -> Result<SearchResponse, ApiError> {
        let mut result = self
            .plugins()
            .search_books(instance, query, offset, limit)
            .await?;
        self.annotate_search_items(instance, &mut result.items)
            .await?;
        Ok(result)
    }

    /// Complete the final search read model without rebuilding its entries.
    async fn annotate_search_items(
        &self,
        instance: &str,
        items: &mut [SearchItem],
    ) -> Result<(), ApiError> {
        let ids: HashSet<_> = items
            .iter()
            .filter(|item| matches!(item.kind, SearchItemKind::Book))
            .map(|item| item.id.as_str())
            .collect();
        let book_ids = self
            .book_ids_by_source_ids(instance, ids)
            .try_fold(HashMap::new(), |mut by_id, (external_id, id)| async move {
                by_id.entry(external_id).or_insert(id);
                Ok(by_id)
            })
            .await?;
        for item in items {
            item.book_id = match item.kind {
                SearchItemKind::Book => book_ids.get(&item.id).cloned(),
                SearchItemKind::Series => None,
            };
        }
        Ok(())
    }

    /// Lazily query matching metadata identities in batches.
    /// Only ID pairs leave the query layer; missing IDs produce no rows.
    fn book_ids_by_source_ids<'a>(
        &'a self,
        instance: &'a str,
        ids: impl IntoIterator<Item = &'a str, IntoIter: Send> + 'a,
    ) -> impl Stream<Item = Result<(String, String), ApiError>> + Send + 'a {
        stream::iter(ids)
            .chunks(QUERY_BATCH_SIZE)
            .then(move |batch| async move {
                let rows: Vec<(Option<String>, String)> = schema::books::table
                    .filter(schema::books::meta_source.eq(instance))
                    .filter(schema::books::meta_external_id.eq_any(batch.iter().copied()))
                    .select((schema::books::meta_external_id, schema::books::id))
                    .load(&mut self.diesel_db.get().await?)
                    .await?;
                Ok::<_, ApiError>(stream::iter(rows.into_iter().filter_map(
                    |(external_id, id)| external_id.map(|external_id| Ok((external_id, id))),
                )))
            })
            .try_flatten()
    }

    async fn prepare_file(&self, bytes: &[u8], filename: &str) -> Result<PreparedFile, ApiError> {
        let parsed = mandara_formats::parse(bytes, filename)?;
        self.prepare_parsed_file(parsed, bytes, filename).await
    }

    async fn prepare_parsed_file(
        &self,
        mut parsed: mandara_formats::ParsedBook,
        bytes: &[u8],
        filename: &str,
    ) -> Result<PreparedFile, ApiError> {
        let images = prepare_parsed_images(&self.images, &mut parsed).await?;
        let format = detect_format(filename);
        let original = files::store_original(self.blobs, format.as_ref(), bytes).await?;
        Ok(PreparedFile {
            images,
            parsed,
            format,
            original,
        })
    }

    /// Original metadata and its chapter cache must describe the same file.
    async fn store_parsed_file(
        conn: &mut DbConnection,
        file_id: &str,
        prepared: &PreparedFile,
    ) -> Result<(), ApiError> {
        let PreparedFile {
            images,
            parsed,
            format,
            original,
        } = prepared;
        for image in images {
            image.register(conn).await?;
        }
        let chapter_count =
            u32::try_from(parsed.chapters.len()).context("too many parsed chapters")?;
        let toc_json = serde_json::to_string(&parsed.toc).unwrap_or_else(|_| "[]".into());
        // Rewrite the virtual row into a stored file: self-contained
        // (no content indirection), real format/toc/chapter count.
        diesel::update(schema::book_files::table.find(file_id))
            .set((
                schema::book_files::format.eq(format),
                schema::book_files::toc.eq(toc_json),
                FileChapterCount { chapter_count },
                schema::book_files::orig_ext.eq(&original.ext),
                schema::book_files::orig_sha256.eq(&original.sha256),
                schema::book_files::orig_size.eq(i64::try_from(original.size)
                    .context("original size exceeds SQLite integer range")?),
            ))
            .execute(conn)
            .await?;
        Self::replace_chapter_rows(conn, file_id, &parsed.chapters).await?;
        Ok(())
    }

    /// Replace the entire directory inside the caller's file transaction.
    async fn replace_chapter_rows(
        conn: &mut DbConnection,
        file_id: &str,
        chapters: &[mandara_formats::ParsedChapter],
    ) -> anyhow::Result<()> {
        diesel::delete(schema::chapters::table.filter(schema::chapters::file_id.eq(file_id)))
            .execute(conn)
            .await?;
        for (idx, chapter) in (0..).zip(chapters) {
            diesel::insert_into(schema::chapters::table)
                .values((
                    schema::chapters::file_id.eq(file_id),
                    ChapterIndex { idx },
                    schema::chapters::title.eq(&chapter.title),
                    schema::chapters::content.eq(&chapter.content),
                    schema::chapters::linear.eq(chapter.linear),
                ))
                .execute(conn)
                .await?;
        }
        // Keep session identities, position kinds and reading timestamps intact.
        // A position whose chapter disappeared restarts at the beginning of the file.
        use schema::sessions;
        diesel::update(
            sessions::table
                .filter(sessions::file_id.eq(file_id))
                .filter(sessions::chapter_idx.ge(i64::try_from(chapters.len())?)),
        )
        .set((
            SessionCoordinates {
                chapter_idx: 0,
                offset: 0,
            },
            sessions::fraction.eq(0.0),
        ))
        .execute(conn)
        .await?;
        Ok(())
    }

    /// Store declared chapter rows; missing bodies remain lazy placeholders.
    async fn upsert_chapters(
        conn: &mut DbConnection,
        file_id: &str,
        chapters: &[SourceDeclaredChapter],
    ) -> Result<u32, ApiError> {
        let count = u32::try_from(chapters.len()).context("too many declared chapters")?;
        for (idx, chapter) in (0..count).zip(chapters) {
            let content = chapter
                .content
                .as_ref()
                .map(|body| mandara_formats::htmlize::plugin_to_html(&chapter.format, body));
            // Missing bodies never overwrite stored content: keep the
            // stored text when the incoming chapter is a lazy placeholder.
            diesel::insert_into(schema::chapters::table)
                .values((
                    schema::chapters::file_id.eq(file_id),
                    ChapterIndex { idx },
                    schema::chapters::title.eq(chapter.title.trim()),
                    schema::chapters::content.eq(&content),
                ))
                .on_conflict((schema::chapters::file_id, schema::chapters::idx))
                .do_update()
                .set((
                    schema::chapters::title.eq(diesel::upsert::excluded(schema::chapters::title)),
                    schema::chapters::linear.eq(diesel::upsert::excluded(schema::chapters::linear)),
                    schema::chapters::content.eq(coalesce_opt(
                        diesel::upsert::excluded(schema::chapters::content),
                        schema::chapters::content,
                    )),
                ))
                .execute(conn)
                .await?;
        }
        Ok(count)
    }

    /// The virtual file row of a plugin book.
    async fn plugin_file(
        conn: &mut DbConnection,
        source: &str,
        external_id: &str,
        book_id: &str,
    ) -> Result<Option<FileMeta>, ApiError> {
        let row: Option<FileMeta> = schema::book_files::table
            .filter(
                schema::book_files::source
                    .eq(source)
                    .and(schema::book_files::external_id.eq(external_id))
                    .and(schema::book_files::book_id.eq(book_id)),
            )
            .select(file_columns())
            .first(conn)
            .await
            .optional()?;
        Ok(row)
    }

    /// Canonical content identity is scoped to the local book. Reusing an edition
    /// must not rebuild its cache, reset progress, or change its saved label.
    async fn attach_plugin_file(
        conn: &mut DbConnection,
        source: &str,
        content: &SourceDeclaredContent,
        prepared: Option<&PreparedFile>,
        book_id: &str,
        label: &str,
    ) -> Result<FileMeta, ApiError> {
        if let Some(file) = Self::plugin_file(conn, source, &content.id, book_id).await? {
            if file.content_mode != content.mode {
                return Err(ApiError::bad_request("plugin content mode changed"));
            }
            return Ok(file);
        }
        let file_id = uuid::Uuid::new_v4().simple().to_string();
        let chapter_count =
            u32::try_from(content.chapters.len()).context("too many declared chapters")?;
        diesel::insert_into(schema::book_files::table)
            .values((
                schema::book_files::created_at.eq(chrono::Utc::now()),
                schema::book_files::id.eq(&file_id),
                schema::book_files::book_id.eq(book_id),
                schema::book_files::source.eq(source),
                schema::book_files::external_id.eq(&content.id),
                schema::book_files::content_mode.eq(content.mode),
                schema::book_files::format.eq(FileFormat::Plugin),
                FileChapterCount { chapter_count },
                schema::book_files::label.eq(label),
            ))
            .execute(conn)
            .await?;
        if let Some(prepared) = prepared {
            Self::store_parsed_file(conn, &file_id, prepared).await?;
        } else {
            Self::upsert_chapters(conn, &file_id, &content.chapters).await?;
        }
        Self::file_by_id(conn, &file_id)
            .await?
            .ok_or_else(|| ApiError::not_found("file"))
    }

    /// Replace the cover on the metadata entry without changing its source URL.
    pub async fn replace_cover(
        &self,
        book_id: &str,
        bytes: &[u8],
        mime: &str,
    ) -> Result<(), ApiError> {
        self.ensure_book_exists(book_id).await?;
        let digest = self.blobs.put(bytes).await?;
        let updated = diesel::update(schema::books::table.find(book_id))
            .set((
                schema::books::cover_sha256.eq(digest.as_str()),
                schema::books::cover_mime.eq(mime),
            ))
            .execute(&mut self.diesel_db.get().await?)
            .await?;
        if updated == 0 {
            return Err(ApiError::not_found("book"));
        }
        Ok(())
    }

    /// The stored cover image of a metadata entry (bytes, mime), if any.
    pub async fn get_cover(&self, book_id: &str) -> Result<Option<(Vec<u8>, String)>, ApiError> {
        let row: Option<(Option<String>, Option<String>)> = schema::books::table
            .find(book_id)
            .select((schema::books::cover_sha256, schema::books::cover_mime))
            .first(&mut self.diesel_db.get().await?)
            .await
            .optional()?;
        let Some((Some(digest), Some(mime))) = row else {
            return Ok(None);
        };
        let digest = digest.parse().context("invalid stored cover digest")?;
        Ok(self
            .blobs
            .get(&digest)
            .await?
            .filter(|bytes| !bytes.is_empty())
            .map(|bytes| (bytes, mime)))
    }

    pub async fn get_original(
        &self,
        file: &FileMeta,
    ) -> Result<Option<(Vec<u8>, String)>, ApiError> {
        files::get_original(self.blobs, file).await
    }

    /// Store an uploaded file (chapters + TOC) under the given metadata
    /// entry. The file's `external_id` equals its own id for local files.
    /// The raw upload bytes are retained on disk (original retention).
    async fn store_local_file(
        conn: &mut DbConnection,
        file: &PreparedFile,
        book_id: &str,
        label: &str,
    ) -> Result<FileMeta, ApiError> {
        let file_id = uuid::Uuid::new_v4().simple().to_string();
        diesel::insert_into(schema::book_files::table)
            .values((
                schema::book_files::created_at.eq(chrono::Utc::now()),
                schema::book_files::id.eq(&file_id),
                schema::book_files::book_id.eq(book_id),
                schema::book_files::source.eq("local"),
                schema::book_files::content_mode.eq(ContentMode::File),
                schema::book_files::external_id.eq(&file_id),
                schema::book_files::format.eq(file.format),
                schema::book_files::label.eq(label),
            ))
            .execute(conn)
            .await?;
        Self::store_parsed_file(conn, &file_id, file).await?;
        Self::file_by_id(conn, &file_id)
            .await?
            .ok_or_else(|| ApiError::not_found("file"))
    }

    // ---- books -----------------------------------------------------------

    /// List shared books, including entries without files unless filtering by file source.
    pub async fn list_books(
        &self,
        query: Option<&str>,
        source: Option<&str>,
    ) -> Result<Vec<BookEntry>, ApiError> {
        let pattern = format!("%{}%", query.unwrap_or("").trim());
        let mut conn = self.diesel_db.get().await?;

        let mut book_q = schema::books::table
            .filter(schema::books::title.like(&pattern))
            .select(book_columns())
            .into_boxed::<diesel::sqlite::Sqlite>();
        if let Some(source) = source {
            let file_q = schema::book_files::table.filter(
                schema::book_files::book_id
                    .eq(schema::books::id)
                    .and(schema::book_files::source.eq(source)),
            );
            book_q = book_q.filter(diesel::dsl::exists(file_q));
        }
        let rows: Vec<BookMeta> = book_q
            .order((
                schema::books::series_id.is_not_null().desc(),
                schema::books::series_id.asc(),
                schema::books::volume_no.asc(),
                schema::books::created_at.desc(),
            ))
            .load(&mut conn)
            .await?;

        // A source filter selects books, not which editions to include.
        drop(conn);
        let (ids, series_ids): (Vec<_>, Vec<_>) = rows
            .iter()
            .map(|book| (book.id.clone(), book.series_id.clone()))
            .unzip();
        let files = self.files_of_books(ids.iter().map(|id| id.as_str()));
        let series = self.series_by_ids(
            series_ids
                .iter()
                .filter_map(|series_id| series_id.as_deref()),
        );
        let books = std::pin::pin!(stream::iter(rows).zip(files));
        let series = std::pin::pin!(series);
        stream::try_unfold((books, series), |(mut books, mut series)| async move {
            let Some((book, files)) = books.next().await else {
                return Ok(None);
            };
            let files = files?;
            let parent = if book.series_id.is_some() {
                series.try_next().await?.flatten()
            } else {
                None
            };
            Ok(Some((
                BookEntry {
                    book,
                    files,
                    series: parent,
                },
                (books, series),
            )))
        })
        .try_collect()
        .await
    }

    async fn ensure_book_exists(&self, id: &str) -> Result<(), ApiError> {
        let mut conn = self.diesel_db.get().await?;
        Self::check_book_exists(&mut conn, id).await
    }

    async fn check_book_exists(conn: &mut DbConnection, id: &str) -> Result<(), ApiError> {
        let exists = diesel::select(diesel::dsl::exists(schema::books::table.find(id)))
            .get_result::<bool>(conn)
            .await?;
        if !exists {
            return Err(ApiError::not_found("book"));
        }
        Ok(())
    }

    pub async fn get_book(&self, id: &str) -> Result<Option<BookMeta>, ApiError> {
        let mut conn = self.diesel_db.get().await?;
        Self::book_by_id(&mut conn, id).await
    }

    async fn book_by_id(conn: &mut DbConnection, id: &str) -> Result<Option<BookMeta>, ApiError> {
        Ok(schema::books::table
            .find(id)
            .select(book_columns())
            .first(conn)
            .await
            .optional()?)
    }

    pub async fn get_book_entry(&self, id: &str) -> Result<BookEntry, ApiError> {
        let mut conn = self.diesel_db.get().await?;
        Self::book_entry(&mut conn, id).await
    }

    // Also used inside the import transaction, so a failed projection rolls back
    // the write and a successful response includes every pre-existing edition.
    async fn book_entry(conn: &mut DbConnection, id: &str) -> Result<BookEntry, ApiError> {
        let book = Self::book_by_id(conn, id)
            .await?
            .ok_or_else(|| ApiError::not_found("book"))?;
        let files = schema::book_files::table
            .filter(schema::book_files::book_id.eq(id))
            .order(schema::book_files::created_at.desc())
            .select(file_columns())
            .load(conn)
            .await?;
        let series = match &book.series_id {
            Some(id) => schema::series::table
                .find(id)
                .select(SERIES_COLUMNS)
                .first(conn)
                .await
                .optional()?,
            None => None,
        };
        Ok(BookEntry {
            book,
            files,
            series,
        })
    }

    /// Resolve every dependent field against one snapshot and publish a single update.
    pub async fn patch_book(&self, id: &str, patch: PatchBook) -> Result<BookMeta, ApiError> {
        if patch.volume_no == Some(Some(0)) {
            return Err(ApiError::bad_request("volume_no must be positive"));
        }
        self.diesel_db
            .get()
            .await?
            .immediate_transaction(async |conn| {
                let mut book = schema::books::table
                    .find(id)
                    .select(book_columns())
                    .first::<BookMeta>(conn)
                    .await
                    .optional()?
                    .ok_or_else(|| ApiError::not_found("book"))?;
                if let Some(ext) = patch.ext {
                    book.ext = book.ext.patched(ext)?;
                }
                if patch.series_id.is_some() || patch.volume_no.is_some() {
                    if patch.series_id.is_none()
                        && book.series_id.is_none()
                        && patch.volume_no.flatten().is_some()
                    {
                        return Err(ApiError::bad_request(
                            "book is not part of a series; pass `series_id` to assign it",
                        ));
                    }
                    book.series_id = patch.series_id.unwrap_or(book.series_id);
                    book.volume_no = match &book.series_id {
                        None => 0,
                        Some(sid) => {
                            Self::resolve_volume(conn, id, sid, patch.volume_no.flatten()).await?
                        }
                    };
                }
                if let Some(title) = patch.title {
                    book.title = title;
                }
                if let Some(description) = patch.description {
                    book.description = Some(description);
                }
                diesel::update(schema::books::table.find(id))
                    .set((
                        schema::books::title.eq(&book.title),
                        schema::books::description.eq(&book.description),
                        schema::books::ext.eq(&book.ext),
                        schema::books::series_id.eq(&book.series_id),
                        BookVolume {
                            volume_no: book.volume_no,
                        },
                    ))
                    .execute(conn)
                    .await?;
                Ok(book)
            })
            .await
    }

    /// Delete a metadata entry. File deletion is deliberately a separate
    /// operation: while the book still owns files this returns a conflict
    /// listing them, so metadata deletion never cascades silently.
    pub async fn delete_book(&self, id: &str) -> Result<(), ApiError> {
        self.diesel_db
            .get()
            .await?
            .immediate_transaction(async |conn| {
                let files: Vec<String> = schema::book_files::table
                    .filter(schema::book_files::book_id.eq(id))
                    .select(schema::book_files::id)
                    .load(conn)
                    .await?;
                if !files.is_empty() {
                    return Err(ApiError::ConflictWithFiles(files));
                }
                let deleted = diesel::delete(schema::books::table.find(id))
                    .execute(conn)
                    .await?;
                if deleted == 0 {
                    return Err(ApiError::not_found("book"));
                }
                Ok(())
            })
            .await
    }

    // ---- series -----------------------------------------------------------

    /// Complete member entries in volume order.
    pub async fn list_series_books(&self, series: &SeriesMeta) -> Result<Vec<BookEntry>, ApiError> {
        let rows: Vec<BookMeta> = schema::books::table
            .filter(schema::books::series_id.eq(&series.id))
            .order(schema::books::volume_no.asc())
            .select(book_columns())
            .load(&mut self.diesel_db.get().await?)
            .await?;
        let files = self
            .files_of_books(rows.iter().map(|book| book.id.as_str()))
            .try_collect::<Vec<_>>()
            .await?;
        Ok(rows
            .into_iter()
            .zip(files)
            .map(|(book, files)| BookEntry {
                book,
                files,
                series: Some(series.clone()),
            })
            .collect())
    }

    pub async fn get_series(&self, id: &str) -> Result<Option<SeriesMeta>, ApiError> {
        let mut series = std::pin::pin!(self.series_by_ids([id]));
        Ok(series.try_next().await?.flatten())
    }

    /// Stream series in input order, preserving duplicates and missing ids as `None`.
    /// Each batch is queried only when polled, without retaining a connection between batches.
    pub fn series_by_ids<'a>(
        &'a self,
        ids: impl IntoIterator<Item = &'a str, IntoIter: Send> + 'a,
    ) -> impl Stream<Item = Result<Option<SeriesMeta>, ApiError>> + Send + 'a {
        stream::iter(ids)
            .chunks(QUERY_BATCH_SIZE)
            .then(move |batch| async move {
                let rows: Vec<SeriesMeta> = schema::series::table
                    .filter(schema::series::id.eq_any(batch.iter().copied()))
                    .select(SERIES_COLUMNS)
                    .load(&mut self.diesel_db.get().await?)
                    .await?;
                let by_id: HashMap<_, _> =
                    rows.into_iter().map(|row| (row.id.clone(), row)).collect();
                Ok::<_, ApiError>(stream::iter(
                    batch.into_iter().map(move |id| Ok(by_id.get(id).cloned())),
                ))
            })
            .try_flatten()
    }

    /// Number of member books in a series.
    pub async fn series_volume_count(&self, id: &str) -> Result<u32, ApiError> {
        let count: U32Value = schema::books::table
            .filter(schema::books::series_id.eq(id))
            .select((diesel::dsl::count_star(),))
            .get_result(&mut self.diesel_db.get().await?)
            .await?;
        Ok(count.0)
    }

    pub async fn list_series(&self) -> Result<Vec<(SeriesMeta, u32)>, ApiError> {
        let rows: Vec<SeriesMeta> = schema::series::table
            .select(SERIES_COLUMNS)
            .order(schema::series::created_at.desc())
            .load(&mut self.diesel_db.get().await?)
            .await?;

        // The list includes every series, so there is no need to bind a set of IDs.
        let counts: Vec<SeriesCount> = schema::books::table
            .filter(schema::books::series_id.is_not_null())
            .group_by(schema::books::series_id)
            .select((schema::books::series_id, diesel::dsl::count_star()))
            .load(&mut self.diesel_db.get().await?)
            .await?;
        let mut by_series: std::collections::HashMap<String, u32> = counts
            .into_iter()
            .filter_map(|row| row.series_id.map(|sid| (sid, row.count)))
            .collect();

        Ok(rows
            .into_iter()
            .map(|row| {
                let count = by_series.remove(&row.id).unwrap_or(0);
                (row, count)
            })
            .collect())
    }

    pub async fn create_series(
        &self,
        title: &str,
        authors: Option<&Vec<String>>,
        description: Option<&str>,
        ext: Option<SeriesExt>,
    ) -> Result<SeriesMeta, ApiError> {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let authors_value = authors.map(|a| Authors(a.clone()));
        diesel::insert_into(schema::series::table)
            .values((
                schema::series::created_at.eq(chrono::Utc::now()),
                schema::series::id.eq(&id),
                schema::series::title.eq(title),
                schema::series::authors.eq(authors_value.unwrap_or_default()),
                schema::series::description.eq(description),
                schema::series::cover_url.eq(Option::<String>::None),
                schema::series::ext.eq(ext.unwrap_or_default()),
            ))
            .execute(&mut self.diesel_db.get().await?)
            .await?;
        self.get_series(&id)
            .await?
            .ok_or_else(|| ApiError::not_found("series"))
    }

    /// Edit series metadata. `ext_patch` is a JSON
    /// merge-patch over the extended metadata (absent key = keep, null =
    /// clear, value = set).
    pub async fn update_series(
        &self,
        id: &str,
        title: Option<&str>,
        authors: Option<&Vec<String>>,
        description: Option<&str>,
        ext_patch: Option<serde_json::Map<String, serde_json::Value>>,
    ) -> Result<SeriesMeta, ApiError> {
        let series = self
            .get_series(id)
            .await?
            .ok_or_else(|| ApiError::not_found("series"))?;
        if let Some(patch) = ext_patch {
            let ext = series.ext.patched(patch)?;
            diesel::update(schema::series::table.find(id))
                .set(schema::series::ext.eq(&ext))
                .execute(&mut self.diesel_db.get().await?)
                .await?;
        }
        let authors_value = authors.map(|a| Authors(a.clone()));
        diesel::update(schema::series::table.find(id))
            .set((
                schema::series::title.eq(coalesce_opt_nn(title, schema::series::title)),
                schema::series::description.eq(coalesce_opt(
                    description.map(str::to_string),
                    schema::series::description,
                )),
                schema::series::authors.eq(coalesce_opt_nn(authors_value, schema::series::authors)),
            ))
            .execute(&mut self.diesel_db.get().await?)
            .await?;
        self.get_series(id)
            .await?
            .ok_or_else(|| ApiError::not_found("series"))
    }

    /// Delete a series: member books are unassigned (their entries stay).
    pub async fn delete_series(&self, id: &str) -> Result<(), ApiError> {
        self.get_series(id)
            .await?
            .ok_or_else(|| ApiError::not_found("series"))?;
        let mut conn = self.diesel_db.get().await?;
        diesel::update(schema::books::table.filter(schema::books::series_id.eq(id)))
            .set((
                schema::books::series_id.eq(Option::<String>::None),
                BookVolume { volume_no: 0 },
            ))
            .execute(&mut conn)
            .await?;
        diesel::delete(schema::series::table.find(id))
            .execute(&mut conn)
            .await?;
        Ok(())
    }

    /// Replace the member set + order of a series in one call: the given
    /// books (in order) become the volumes 1..N; former members not in
    /// the list are unassigned.
    pub async fn set_series_members(&self, id: &str, book_ids: &[String]) -> Result<(), ApiError> {
        self.get_series(id)
            .await?
            .ok_or_else(|| ApiError::not_found("series"))?;
        let mut seen = std::collections::HashSet::new();
        for bid in book_ids {
            if !seen.insert(bid) {
                return Err(ApiError::bad_request(format!(
                    "book `{bid}` appears more than once"
                )));
            }
            self.get_book(bid)
                .await?
                .ok_or_else(|| ApiError::bad_request(format!("no such book `{bid}`")))?;
        }
        let volume_count = u32::try_from(book_ids.len()).map_err(ApiError::invalid_input)?;
        let mut conn = self.diesel_db.get().await?;
        diesel::update(schema::books::table.filter(schema::books::series_id.eq(id)))
            .set((
                schema::books::series_id.eq(Option::<String>::None),
                BookVolume { volume_no: 0 },
            ))
            .execute(&mut conn)
            .await?;
        for (volume, bid) in (1..=volume_count).zip(book_ids) {
            diesel::update(schema::books::table.find(bid))
                .set((
                    schema::books::series_id.eq(id),
                    BookVolume { volume_no: volume },
                ))
                .execute(&mut conn)
                .await?;
        }
        Ok(())
    }

    /// Allocate or validate a volume under the writer lock.
    async fn resolve_volume(
        conn: &mut DbConnection,
        book_id: &str,
        sid: &str,
        volume_no: Option<u32>,
    ) -> Result<u32, ApiError> {
        schema::series::table
            .find(sid)
            .select(schema::series::id)
            .first::<String>(conn)
            .await
            .optional()?
            .ok_or_else(|| ApiError::not_found("series"))?;
        let vol = match volume_no {
            Some(n) => n,
            None => {
                let max: Option<U32Value> = schema::books::table
                    .filter(
                        schema::books::series_id
                            .eq(sid)
                            .and(schema::books::id.ne(book_id)),
                    )
                    .order(schema::books::volume_no.desc())
                    .select((schema::books::volume_no,))
                    .first(conn)
                    .await
                    .optional()?;
                max.map_or(0, |value| value.0)
                    .checked_add(1)
                    .ok_or_else(|| ApiError::bad_request("series volume number limit reached"))?
            }
        };
        // Volume numbers within a series are unique.
        let taken: Option<String> = schema::books::table
            .filter(
                schema::books::series_id
                    .eq(sid)
                    .and(schema::books::volume_no.eq(i64::from(vol)))
                    .and(schema::books::id.ne(book_id)),
            )
            .select(schema::books::id)
            .first(conn)
            .await
            .optional()?;
        if let Some(other) = taken {
            return Err(ApiError::Conflict(format!(
                "第{vol}卷 already belongs to book `{other}`; pick another volume number"
            )));
        }
        Ok(vol)
    }

    // ---- files -----------------------------------------------------------

    /// Stream files grouped in input order, preserving duplicates and empty groups.
    /// Files within each group are newest first.
    pub fn files_of_books<'a>(
        &'a self,
        book_ids: impl IntoIterator<Item = &'a str, IntoIter: Send> + 'a,
    ) -> impl Stream<Item = Result<Vec<FileMeta>, ApiError>> + Send + 'a {
        stream::iter(book_ids)
            .chunks(QUERY_BATCH_SIZE)
            .then(move |batch| async move {
                let rows: Vec<FileMeta> = schema::book_files::table
                    .filter(schema::book_files::book_id.eq_any(batch.iter().copied()))
                    .order(schema::book_files::created_at.desc())
                    .select(file_columns())
                    .load(&mut self.diesel_db.get().await?)
                    .await?;
                let mut by_book: HashMap<String, Vec<FileMeta>> = HashMap::new();
                for file in rows {
                    by_book.entry(file.book_id.clone()).or_default().push(file);
                }
                Ok::<_, ApiError>(stream::iter(
                    batch
                        .into_iter()
                        .map(move |id| Ok(by_book.get(id).cloned().unwrap_or_default())),
                ))
            })
            .try_flatten()
    }

    pub async fn get_file(&self, id: &str) -> Result<Option<FileMeta>, ApiError> {
        let mut conn = self.diesel_db.get().await?;
        Self::file_by_id(&mut conn, id).await
    }

    async fn file_by_id(conn: &mut DbConnection, id: &str) -> Result<Option<FileMeta>, ApiError> {
        let row: Option<FileMeta> = schema::book_files::table
            .find(id)
            .select(file_columns())
            .first(conn)
            .await
            .optional()?;
        Ok(row)
    }

    pub async fn load_file(&self, id: &str) -> Result<FileMeta, ApiError> {
        self.get_file(id)
            .await?
            .ok_or_else(|| ApiError::not_found("file"))
    }

    pub async fn update_file(&self, id: &str, label: &str) -> Result<FileMeta, ApiError> {
        diesel::update(schema::book_files::table.find(id))
            .set(schema::book_files::label.eq(label))
            .execute(&mut self.diesel_db.get().await?)
            .await?;
        self.load_file(id).await
    }

    /// Resolve the directory before accepting the job, without modifying the live cache.
    pub async fn rebuild_file_content(&self, file: &FileMeta) -> Result<(), ApiError> {
        let key = CacheKey::File(file.id.clone());
        let source = match file.content_mode {
            ContentMode::File => DownloadSource::File,
            ContentMode::Chapters => {
                // Skip redundant directory I/O. Only join below elects the writer.
                if self.downloads.is_in_flight(&key) {
                    return Ok(());
                }
                let content = self
                    .plugins()
                    .get_content(&file.source, &file.external_id, false)
                    .await?
                    .ok_or_else(|| ApiError::not_found("content"))?;
                if content.chapters.is_empty() {
                    return Err(ApiError::bad_request("empty chapter directory"));
                }
                DownloadSource::Chapters(content.chapters)
            }
        };
        if let Some(writer) = self.downloads.join(key) {
            self.queue_download(file, DownloadJob::Fetch(writer, source));
        }
        Ok(())
    }

    /// Stage every body before taking the writer lock. A missing chapter must
    /// leave the previous directory and all its bodies readable together.
    async fn rebuild_chapters(
        &self,
        file: &FileMeta,
        directory: Vec<SourceDeclaredChapter>,
    ) -> Result<DownloadedContent, ApiError> {
        let chapter_count = u32::try_from(directory.len()).context("too many declared chapters")?;
        let mut chapters = Vec::with_capacity(directory.len());
        for (idx, declared) in (0..chapter_count).zip(directory) {
            let chapter = match declared.content {
                Some(body) => mandara_formats::ParsedChapter {
                    title: declared.title.trim().to_owned(),
                    content: mandara_formats::htmlize::plugin_to_html(&declared.format, &body),
                    linear: true,
                },
                None => {
                    let _permit = self.downloads.permit().await;
                    self.source_chapter(file, idx).await?
                }
            };
            chapters.push(chapter);
        }
        self.diesel_db
            .get()
            .await?
            .immediate_transaction::<_, ApiError, _>(async |conn| {
                Self::replace_chapter_rows(conn, &file.id, &chapters).await?;
                // Chapter providers use the flat TOC synthesized from the new rows.
                diesel::update(schema::book_files::table.find(&file.id))
                    .set((
                        FileChapterCount { chapter_count },
                        schema::book_files::toc.eq(""),
                    ))
                    .execute(conn)
                    .await?;
                Ok(())
            })
            .await?;
        Ok(Self::downloaded_book(chapters))
    }

    pub async fn delete_file(&self, id: &str) -> Result<(), ApiError> {
        // A blob may still be referenced by another edition or an image.
        // Only unlink the logical file; object reclamation is separate.
        let deleted = diesel::delete(schema::book_files::table.find(id))
            .execute(&mut self.diesel_db.get().await?)
            .await?;
        if deleted == 0 {
            return Err(ApiError::not_found("file"));
        }
        Ok(())
    }

    // ---- chapters --------------------------------------------------------

    pub async fn chapter_titles(&self, file_id: &str) -> Result<Vec<ChapterMeta>, ApiError> {
        let rows: Vec<ChapterMeta> = schema::chapters::table
            .filter(schema::chapters::file_id.eq(file_id))
            .order(schema::chapters::idx.asc())
            .select(CHAPTER_META_COLUMNS)
            .load(&mut self.diesel_db.get().await?)
            .await?;
        Ok(rows)
    }

    /// Chapter providers declare a flat directory. File providers store the parsed TOC.
    pub async fn chapter_directory(
        &self,
        file: &FileMeta,
    ) -> Result<(Vec<ChapterMeta>, Vec<TocNode>), ApiError> {
        let chapters = self.chapter_titles(&file.id).await?;
        let toc = match file.content_mode {
            ContentMode::Chapters => chapters
                .iter()
                .map(|chapter| TocNode {
                    title: chapter.title.clone(),
                    idx: Some(chapter.idx),
                    frag: None,
                    children: Vec::new(),
                })
                .collect(),
            ContentMode::File => {
                let raw: String = schema::book_files::table
                    .find(&file.id)
                    .select(schema::book_files::toc)
                    .first(&mut self.diesel_db.get().await?)
                    .await?;
                // A damaged navigation tree must not block access to the chapters.
                serde_json::from_str(&raw).unwrap_or_else(|error| {
                    tracing::warn!(file_id = %file.id, %error, "invalid stored table of contents");
                    Vec::new()
                })
            }
        };
        Ok((chapters, toc))
    }

    /// Read only persisted content; never contact the source or wait for a download.
    pub async fn get_chapter(&self, file: &FileMeta, idx: u32) -> Result<Chapter, ApiError> {
        self.cached_chapter(&file.id, idx)
            .await?
            .ok_or_else(|| ApiError::not_found("stored chapter"))
    }

    /// Explicitly retry a declared missing body through the acquisition-time loader.
    pub async fn retry_chapter(&self, file: &FileMeta, idx: u32) -> Result<Chapter, ApiError> {
        if let Some(chapter) = self.cached_chapter(&file.id, idx).await? {
            return Ok(chapter);
        }
        // Only declared chapters may trigger provider I/O; never discover a directory here.
        let declared = schema::chapters::table
            .find((&file.id, i64::from(idx)))
            .select(schema::chapters::idx)
            .first::<i64>(&mut self.diesel_db.get().await?)
            .await
            .optional()?;
        if declared.is_none() {
            return Err(ApiError::not_found("chapter"));
        }
        self.download_missing(file, idx).await
    }

    /// Populate missing content after acquisition.
    async fn download_chapter(&self, file: &FileMeta, idx: u32) -> Result<Chapter, ApiError> {
        if let Some(chapter) = self.cached_chapter(&file.id, idx).await? {
            return Ok(chapter);
        }
        self.download_missing(file, idx).await
    }

    fn download_error(error: DownloadError) -> ApiError {
        match error {
            DownloadError::NotFound => ApiError::not_found("chapter"),
            DownloadError::Failed => ApiError::internal(error),
        }
    }

    async fn download_missing(&self, file: &FileMeta, idx: u32) -> Result<Chapter, ApiError> {
        let (key, source) = match file.content_mode {
            ContentMode::File => (CacheKey::File(file.id.clone()), DownloadSource::File),
            ContentMode::Chapters => (
                CacheKey::Chapter(file.id.clone(), idx),
                DownloadSource::Chapter(idx),
            ),
        };
        let (completed, writer) = self.downloads.subscribe(key);
        if let Some(writer) = writer {
            self.queue_download(file, DownloadJob::Fetch(writer, source));
        }
        completed
            .await
            .unwrap_or(Err(DownloadError::Failed))
            .and_then(|content| content.chapter(idx))
            .map_err(Self::download_error)
    }

    /// Only provider I/O differs; parsing, caching and delivery are shared.
    async fn source_book_file(&self, file: &FileMeta) -> Result<SourceBookFile, ApiError> {
        if file.source == "local" {
            let (bytes, ext) = self
                .get_original(file)
                .await?
                .ok_or_else(|| ApiError::not_found("book file"))?;
            return Ok(SourceBookFile {
                filename: format!("{}.{}", file.id, ext),
                mime: String::new(),
                bytes,
            });
        }
        self.plugins()
            .get_book_file(&file.source, &file.external_id)
            .await?
            .ok_or_else(|| ApiError::not_found("book file"))
    }

    fn downloaded_book(chapters: Vec<mandara_formats::ParsedChapter>) -> DownloadedContent {
        DownloadedContent::Book(
            (0..)
                .zip(chapters)
                .map(|(idx, chapter)| Chapter {
                    idx,
                    title: chapter.title,
                    content: chapter.content,
                })
                .collect(),
        )
    }

    async fn load_book_file(&self, file: &FileMeta) -> Result<DownloadedContent, ApiError> {
        let book_file = self.source_book_file(file).await?;
        let prepared = self
            .prepare_file(&book_file.bytes, &book_file.filename)
            .await?;
        self.diesel_db
            .get()
            .await?
            .immediate_transaction(async |conn| {
                Self::store_parsed_file(conn, &file.id, &prepared).await
            })
            .await?;
        Ok(Self::downloaded_book(prepared.parsed.chapters))
    }

    async fn cached_chapter(&self, file_id: &str, idx: u32) -> Result<Option<Chapter>, ApiError> {
        let row: Option<ChapterRow> = schema::chapters::table
            .find((file_id, i64::from(idx)))
            .select((
                schema::chapters::idx,
                schema::chapters::title,
                schema::chapters::content,
            ))
            .first(&mut self.diesel_db.get().await?)
            .await
            .optional()?;

        Ok(row.and_then(Option::<Chapter>::from))
    }

    async fn load_chapter(&self, file: &FileMeta, idx: u32) -> Result<DownloadedContent, ApiError> {
        let chapter = self.source_chapter(file, idx).await?;
        // A rebuild may have replaced or removed this placeholder during I/O.
        let written = diesel::update(
            schema::chapters::table
                .find((&file.id, i64::from(idx)))
                .filter(schema::chapters::content.is_null()),
        )
        .set((
            schema::chapters::title.eq(&chapter.title),
            schema::chapters::content.eq(&chapter.content),
        ))
        .execute(&mut self.diesel_db.get().await?)
        .await?;
        if written == 0 {
            return self
                .get_chapter(file, idx)
                .await
                .map(DownloadedContent::Chapter);
        }
        Ok(DownloadedContent::Chapter(Chapter {
            idx,
            title: chapter.title,
            content: chapter.content,
        }))
    }

    async fn source_chapter(
        &self,
        file: &FileMeta,
        idx: u32,
    ) -> Result<mandara_formats::ParsedChapter, ApiError> {
        let chapter = self
            .plugins()
            .get_chapter(&file.source, &file.external_id, idx)
            .await?
            .ok_or_else(|| ApiError::not_found("chapter"))?;
        Ok(mandara_formats::ParsedChapter {
            title: chapter.title,
            content: mandara_formats::htmlize::plugin_to_html(&chapter.format, &chapter.content),
            linear: true,
        })
    }
}

/// Resolve placeholders now, but publish images only with their chapter rows.
async fn prepare_parsed_images(
    images: &DbImageStore,
    parsed: &mut mandara_formats::ParsedBook,
) -> anyhow::Result<Vec<PreparedImage>> {
    let mut prepared = Vec::with_capacity(parsed.images.len());
    for (n, image) in parsed.images.drain(..).enumerate() {
        let image = images.prepare(&image.bytes, &image.mime).await?;
        let placeholder = format!(r#"src="image:{n}""#);
        // Reserve layout space before the image loads to keep reading positions stable.
        let id = &image.id;
        let reference = match image.dimensions {
            Some(size) => format!(
                r#"src="/api/images/{id}" width="{}" height="{}""#,
                size.width, size.height,
            ),
            None => format!(r#"src="/api/images/{id}""#),
        };
        for chapter in &mut parsed.chapters {
            if chapter.content.contains(&placeholder) {
                chapter.content = chapter.content.replace(&placeholder, &reference);
            }
        }
        prepared.push(image);
    }
    Ok(prepared)
}

/// One-shot upgrade migration (`--reparse-originals`, owner decision:
/// manual, no HTTP endpoint): re-run the current parser over every
/// retained original and replace the stored chapters + toc in one
/// transaction per file. Only sessions beyond the new chapter range restart
/// at the beginning of the file. Returns (reparsed, failed).
pub async fn reparse_originals(
    db: &DieselDb,
    blobs: &BlobStore,
    images: &DbImageStore,
) -> anyhow::Result<(usize, usize)> {
    let rows: Vec<(String, String, String)> = schema::book_files::table
        .filter(schema::book_files::orig_ext.is_not_null())
        .order(schema::book_files::created_at.asc())
        .select((
            schema::book_files::id,
            schema::book_files::orig_ext.assume_not_null(),
            schema::book_files::orig_sha256.assume_not_null(),
        ))
        .load(&mut db.get().await?)
        .await?;
    let mut ok = 0usize;
    let mut failed = 0usize;
    for (file_id, ext, digest) in rows {
        let result = match digest.parse() {
            Ok(digest) => blobs.get(&digest).await,
            Err(error) => Err(anyhow::Error::new(error).context("invalid stored original digest")),
        };
        let bytes = match result {
            Ok(Some(bytes)) => bytes,
            result => {
                warn!(file = %file_id, %digest, error = ?result.err(), "reparse: original unreadable");
                failed += 1;
                continue;
            }
        };
        let mut parsed = match mandara_formats::parse(&bytes, &format!("original.{ext}")) {
            Ok(parsed) => parsed,
            Err(e) => {
                warn!(file = %file_id, ext = %ext, error = %e, "reparse: parse failed");
                failed += 1;
                continue;
            }
        };
        let prepared = match prepare_parsed_images(images, &mut parsed).await {
            Ok(prepared) => prepared,
            Err(e) => {
                warn!(file = %file_id, ext = %ext, error = %e, "reparse: image ingest failed");
                failed += 1;
                continue;
            }
        };
        let toc_json = serde_json::to_string(&parsed.toc)?;
        let chapter_count =
            u32::try_from(parsed.chapters.len()).context("too many parsed chapters")?;
        db.get()
            .await?
            .immediate_transaction::<_, anyhow::Error, _>(async |conn| {
                for image in &prepared {
                    image.register(conn).await?;
                }
                Library::replace_chapter_rows(conn, &file_id, &parsed.chapters).await?;
                diesel::update(schema::book_files::table.find(&file_id))
                    .set((
                        FileChapterCount { chapter_count },
                        schema::book_files::toc.eq(toc_json),
                    ))
                    .execute(conn)
                    .await?;
                Ok(())
            })
            .await?;
        info!(file = %file_id, ext = %ext, chapters = chapter_count, "reparse: replaced chapters + toc");
        ok += 1;
    }
    Ok((ok, failed))
}

#[cfg(test)]
mod tests;
