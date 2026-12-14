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
//!
//! Upload visibility is per file: `private` = owner + admins only, `public` =
//! visible to every logged-in user. Plugin content is always public.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use anyhow::Context as _;
use futures_util::{Stream, StreamExt as _, TryStreamExt as _, stream};
use tracing::{info, warn};

use mandara_core::model::{
    Authors, BookMeta, Chapter, ChapterMeta, ContentMode, FileFormat, FileMeta, OriginalInfo, Role,
    SeriesMeta, TocNode, User, Visibility,
};
use mandara_core::source::{
    SourceBook, SourceBookFile, SourceDeclaredChapter, SourceDeclaredContent, SourceSeries,
};
use mandara_core::{BookExt, SeriesExt};

// Leave room for fixed predicates even on SQLite builds with a 999-variable limit.
const QUERY_BATCH_SIZE: usize = 500;

/// A book response with the files visible to the caller and its parent series.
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

diesel::define_sql_function! {
    #[sql_name = "COALESCE"]
    fn coalesce_visibility(
        x: diesel::sql_types::Nullable<mandara_core::model::VisibilityMapping>,
        y: mandara_core::model::VisibilityMapping,
    ) -> mandara_core::model::VisibilityMapping;
}

// `LEAST(a, b)` — declared like the other SQLite builtins Diesel lacks.
diesel::define_sql_function! {
    #[sql_name = "MIN"]
    fn least(x: diesel::sql_types::BigInt, y: diesel::sql_types::BigInt) -> diesel::sql_types::BigInt;
}

diesel::define_sql_function! {
    #[sql_name = "MIN"]
    fn least_double(x: diesel::sql_types::Double, y: diesel::sql_types::Double) -> diesel::sql_types::Double;
}

// `COALESCE(a, b)` — also declared, for the same reason.
diesel::define_sql_function! {
    #[sql_name = "COALESCE"]
    fn coalesce(
        x: diesel::sql_types::Nullable<diesel::sql_types::Text>,
        y: diesel::sql_types::Text,
    ) -> diesel::sql_types::Nullable<diesel::sql_types::Text>;
}

/// Validate and normalize a source's extended metadata object. Invalid payloads
/// fail acquisition before persistence (docs/metadata-ext-design.md).
fn source_ext(ext: Option<&serde_json::Value>) -> Result<BookExt, ApiError> {
    match ext {
        None => Ok(BookExt::default()),
        Some(v) => Ok(BookExt::from_value(v.clone())?),
    }
}

// Diesel translation (docs/sql-refactor-plan.md): module-wide traits so
// individual functions stay readable; only the async RunQueryDsl is
// imported (the sync one would be ambiguous on execute/first/load).
use super::blobs::BlobStore;
use super::downloads::{CacheKey, DownloadError, DownloadWriter, DownloadedContent};
use super::files::{self, detect_format};
use super::images::DbImageStore;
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
    BOOK_COLUMNS, CHAPTER_META_COLUMNS, ChapterRow, SERIES_COLUMNS, SeriesCount, U32Value,
    coalesce_opt_nn, file_columns,
};
use crate::service::plugins::{
    PluginRegistry, PluginService, SearchItem, SearchItemKind, SearchResponse,
};
use crate::writes::{BookVolume, ChapterIndex, FileChapterCount};

/// Where the *content* of a library addition comes from. Every addition
/// to the library is "acquire content, then attach metadata": this is the
/// content half, orthogonal to how the metadata entry is resolved (see
/// [`AcquireMetadata`]).
pub enum AcquireContent<'a> {
    /// An uploaded local file (bytes in memory).
    File { bytes: &'a [u8], filename: &'a str },
    /// Independently identified plugin content; its own declaration selects
    /// file or chapter loading without consulting book metadata.
    Plugin {
        source: &'a str,
        book_id_in_source: &'a str,
    },
    /// No content: add a metadata entry on its own (a book without any
    /// file yet). Only valid with [`AcquireMetadata::Plugin`] (metadata
    /// from a plugin catalog) or [`AcquireMetadata::New`] (a manually
    /// described entry, which needs a title); [`AcquireMetadata::Attach`]
    /// has nothing to attach and is rejected.
    None,
}

/// How the metadata entry of a library addition is resolved (the
/// metadata half; orthogonal to the content source).
pub enum AcquireMetadata<'a> {
    /// New metadata entry. For local files the entry is parsed from the
    /// file; for plugin content it is the plugin's own `book-entry`.
    /// `overrides` correct the produced metadata.
    New { overrides: &'a MetadataOverrides },
    /// Metadata from a named plugin source's `get-book` (e.g. a plugin
    /// catalog picker). The content is independent of this source: an
    /// uploaded file, another plugin's book, or none (metadata only).
    Plugin {
        source: &'a str,
        book_id_in_source: &'a str,
        overrides: &'a MetadataOverrides,
    },
    /// Attach to an existing metadata entry. The existing metadata wins;
    /// `overrides` are ignored.
    Attach { book_id: &'a str },
}

/// User-supplied fields that override the metadata produced by the file
/// parser or a plugin source. `ext` overrides per-key (see
/// [`BookExt::apply_override`]).
#[derive(Default)]
pub struct MetadataOverrides {
    pub title: Option<String>,
    pub authors: Option<Vec<String>>,
    pub description: Option<String>,
    pub cover_url: Option<String>,
    pub ext: Option<BookExt>,
}

impl MetadataOverrides {
    fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.authors.is_none()
            && self.description.is_none()
            && self.cover_url.is_none()
            && self.ext.is_none()
    }
}

// Serde calls this only for present keys. An explicit null becomes
// Some(None), while a missing key uses the field default of None.
fn present<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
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
    pub ext: Option<serde_json::Value>,
    /// Series assignment: a series id
    /// moves the book into it, `null` unassigns, absent keeps the
    /// current series.
    #[serde(default, deserialize_with = "present")]
    pub series_id: Option<Option<String>>,
    /// 1-based volume number (absent/`null` = next free volume).
    #[serde(default, deserialize_with = "present")]
    pub volume_no: Option<Option<u32>>,
}

/// Result of acquiring one independently addressable book and its parent series.
pub struct AcquireOutcome {
    pub series: Option<SeriesMeta>,
    pub book: BookMeta,
    pub file: Option<FileMeta>,
}

/// Guest calls, parsing and content-addressed storage finish before SQLite
/// takes the writer lock. Only the library graph is committed together.
struct PreparedFile {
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

enum PreparedMetadata<'a> {
    Attach(&'a str),
    Plugin(&'a str, Box<SourceBook>, &'a MetadataOverrides),
    New(&'a MetadataOverrides),
}

enum PreparedContent<'a> {
    Upload(PreparedFile, Option<String>),
    Plugin {
        source: &'a str,
        content: SourceDeclaredContent,
        file: Option<PreparedFile>,
    },
    None,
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
                    writer.mark_queued();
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

    /// Import exactly one book of a plugin source into the library
    /// (convenience used by `POST /api/plugins/{id}/books`; equivalent to
    /// the unified acquisition endpoint with plugin content + new
    /// metadata, public visibility).
    pub async fn import_plugin_book(
        &self,
        user: &User,
        instance: &str,
        book_id_in_source: &str,
    ) -> Result<BookEntry, ApiError> {
        let outcome = self
            .acquire_book(
                user,
                AcquireContent::Plugin {
                    source: instance,
                    book_id_in_source,
                },
                AcquireMetadata::New {
                    overrides: &MetadataOverrides::default(),
                },
                Visibility::Public,
                "",
            )
            .await?;
        let AcquireOutcome { book, file, .. } = outcome;
        file.ok_or_else(|| ApiError::bad_request("metadata-only acquisition produced no file"))?;
        let files = self.files_of_book(&book.id, user).await?;
        Ok(BookEntry {
            book,
            files,
            series: None,
        })
    }

    async fn prepare_file(&self, bytes: &[u8], filename: &str) -> Result<PreparedFile, ApiError> {
        let mut parsed = mandara_formats::parse(bytes, filename)?;
        store_parsed_images(&self.images, &mut parsed).await?;
        let format = detect_format(filename);
        let original = files::store_original(self.blobs, format.as_ref(), bytes).await?;
        Ok(PreparedFile {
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
            parsed,
            format,
            original,
        } = prepared;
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
        Ok(())
    }

    /// Import explicit series metadata and only the selected member books, without content.
    pub async fn import_plugin_series(
        &self,
        user: &User,
        source: &str,
        series_id: &str,
        book_ids: &[String],
    ) -> Result<SeriesMeta, ApiError> {
        if series_id.trim().is_empty() {
            return Err(ApiError::bad_request("series ID must not be empty"));
        }
        let result = self
            .plugins()
            .get_series(source, series_id)
            .await?
            .ok_or_else(|| ApiError::not_found("plugin series"))?;
        let series = SourceSeries::try_from(result.series)?;
        let members: std::collections::HashSet<_> =
            result.books.iter().map(|b| b.id.as_str()).collect();
        let mut selected = std::collections::HashSet::new();
        // Resolve metadata in request order before writing anything. Plugin calls
        // may update plugin state, so do not speculatively execute later members.
        let books: Vec<_> = stream::iter(book_ids)
            .then(|id| {
                let valid = members.contains(id.as_str()) && selected.insert(id);
                let series_id = &series.id;
                async move {
                    if !valid {
                        return Err(ApiError::bad_request(
                            "book IDs must be distinct members of the selected series",
                        ));
                    }
                    let book = self
                        .plugins()
                        .get_book(source, id)
                        .await?
                        .ok_or_else(|| ApiError::not_found("plugin member book"))?;
                    let book = SourceBook::try_from(book)?;
                    if book.id != *id || book.series.as_ref().map(|s| &s.id) != Some(series_id) {
                        return Err(ApiError::bad_request(
                            "member book does not belong to the selected series",
                        ));
                    }
                    Ok(book)
                }
            })
            .try_collect()
            .await?;
        let mut conn = self.diesel_db.get().await?;
        conn.immediate_transaction::<_, ApiError, _>(async |conn| {
            for book in &books {
                Self::resolve_plugin_metadata(conn, source, Some(&user.id), book).await?;
            }
            let id = Self::resolve_plugin_series(conn, source, Some(&user.id), &series).await?;
            // Claim previously unowned metadata, without replacing another creator.
            diesel::update(schema::series::table.find(&id))
                .set(
                    schema::series::created_by
                        .eq(coalesce(schema::series::created_by, user.id.as_str())),
                )
                .execute(conn)
                .await?;
            Ok(schema::series::table
                .find(id)
                .select(SERIES_COLUMNS)
                .first(conn)
                .await?)
        })
        .await
    }

    /// Resolve series metadata by canonical plugin-instance provenance.
    async fn resolve_plugin_series(
        conn: &mut DbConnection,
        source: &str,
        owner: Option<&str>,
        series: &SourceSeries,
    ) -> Result<String, ApiError> {
        let ext =
            SeriesExt::from_value(series.ext.clone().unwrap_or_else(|| serde_json::json!({})))?;
        let id = uuid::Uuid::new_v4().simple().to_string();
        let authors = Authors(series.authors.clone());
        diesel::insert_into(schema::series::table)
            .values((
                schema::series::created_at.eq(chrono::Utc::now()),
                schema::series::id.eq(&id),
                schema::series::title.eq(&series.title),
                schema::series::authors.eq(&authors),
                schema::series::description.eq(&series.description),
                schema::series::cover_url.eq(&series.cover_url),
                schema::series::ext.eq(&ext),
                schema::series::created_by.eq(owner),
                schema::series::meta_source.eq(source),
                schema::series::meta_external_id.eq(&series.id),
            ))
            .on_conflict((
                schema::series::meta_source,
                schema::series::meta_external_id,
            ))
            .do_update()
            .set((
                schema::series::title.eq(&series.title),
                schema::series::authors.eq(&authors),
                schema::series::description.eq(&series.description),
                schema::series::cover_url.eq(&series.cover_url),
                schema::series::ext.eq(&ext),
            ))
            .execute(conn)
            .await?;
        Ok(schema::series::table
            .filter(
                schema::series::meta_source
                    .eq(source)
                    .and(schema::series::meta_external_id.eq(&series.id)),
            )
            .select(schema::series::id)
            .first(conn)
            .await?)
    }

    /// Resolve book metadata and its explicit parent series without creating content files.
    async fn resolve_plugin_metadata(
        conn: &mut DbConnection,
        source: &str,
        owner: Option<&str>,
        book: &SourceBook,
    ) -> Result<String, ApiError> {
        let authors = Authors(book.authors.clone());
        let ext_value = source_ext(book.ext.as_ref())?;
        let series_id = match &book.series {
            Some(series) => Some(Self::resolve_plugin_series(conn, source, owner, series).await?),
            None => None,
        };

        let existing: Option<String> = schema::books::table
            .filter(
                schema::books::meta_source
                    .eq(source)
                    .and(schema::books::meta_external_id.eq(&book.id)),
            )
            .select(schema::books::id)
            .order(schema::books::created_at.asc())
            .first::<String>(conn)
            .await
            .optional()?;
        let book_id = match existing {
            Some(book_id) => book_id,
            None => {
                let book_id = uuid::Uuid::new_v4().simple().to_string();
                diesel::insert_into(schema::books::table)
                    .values((
                        schema::books::created_at.eq(chrono::Utc::now()),
                        schema::books::id.eq(&book_id),
                        schema::books::title.eq(&book.title),
                        schema::books::authors.eq(&authors),
                        schema::books::description.eq(&book.description),
                        schema::books::cover_url.eq(&book.cover_url),
                        schema::books::ext.eq(&ext_value),
                        // The metadata source is this plugin itself.
                        schema::books::meta_source.eq(source),
                        schema::books::meta_external_id.eq(&book.id),
                        schema::books::created_by.eq(owner),
                    ))
                    .execute(conn)
                    .await?;
                book_id
            }
        };

        // Keep metadata fresh on every sync/claim. When a user claims an
        // upload as this plugin book, the metadata gains that user as its
        // creator (so they can maintain and refresh it). Without an owner
        // the column is left untouched — writing `''` would violate the
        // `created_by REFERENCES users(id)` foreign key.
        diesel::update(schema::books::table.find(&book_id))
            .set((
                schema::books::title.eq(&book.title),
                schema::books::authors.eq(&authors),
                schema::books::description.eq(&book.description),
                schema::books::cover_url.eq(&book.cover_url),
                // Refresh replaces the extended metadata wholesale (same
                // overwrite rule as title/description/cover).
                schema::books::ext.eq(&ext_value),
                schema::books::series_id.eq(&series_id),
                BookVolume {
                    volume_no: book.volume_no,
                },
            ))
            .execute(conn)
            .await?;
        if let Some(owner) = owner {
            diesel::update(schema::books::table.find(&book_id))
                .set(schema::books::created_by.eq(coalesce(schema::books::created_by, owner)))
                .execute(conn)
                .await?;
        }
        Ok(book_id)
    }

    /// Apply user-supplied metadata overrides on top of a produced entry
    /// (title/authors/description/cover/ext). No-op when empty.
    async fn apply_overrides(
        conn: &mut DbConnection,
        book_id: &str,
        overrides: &MetadataOverrides,
    ) -> Result<(), ApiError> {
        if overrides.is_empty() {
            return Ok(());
        }
        Self::update_book_fields(
            conn,
            book_id,
            overrides.title.as_deref(),
            overrides.description.as_deref(),
            overrides.authors.as_ref(),
            overrides.cover_url.as_deref(),
            overrides.ext.as_ref(),
        )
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

    /// Insert a manually described, metadata-only book.
    async fn create_metadata_entry(
        conn: &mut DbConnection,
        overrides: &MetadataOverrides,
        owner_id: &str,
    ) -> Result<String, ApiError> {
        let title = overrides
            .title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| ApiError::bad_request("a metadata-only addition needs a title"))?;
        let book_id = uuid::Uuid::new_v4().simple().to_string();
        let authors = Authors(overrides.authors.clone().unwrap_or_default());
        let mut ext = overrides.ext.clone().unwrap_or_default();
        ext.sanitize()?;
        diesel::insert_into(schema::books::table)
            .values((
                schema::books::created_at.eq(chrono::Utc::now()),
                schema::books::id.eq(&book_id),
                schema::books::title.eq(title),
                schema::books::authors.eq(authors),
                schema::books::description.eq(&overrides.description),
                schema::books::cover_url.eq(&overrides.cover_url),
                schema::books::ext.eq(&ext),
                schema::books::created_by.eq(owner_id),
            ))
            .execute(conn)
            .await?;
        Ok(book_id)
    }

    // ---- acquisition (获取书籍 → 添加元数据) --------------------------------

    /// Add a book to the library: one unified flow for every content
    /// source. [`AcquireContent`] is where the book's content comes from
    /// (uploaded file or plugin source), [`AcquireMetadata`] how the
    /// metadata entry is resolved (new / from a plugin / attach to
    /// existing). Storage options (`visibility`, `label`) apply to both.
    ///
    /// Resolve both inputs before starting the transaction; plugins may
    /// themselves need to write state using another connection.
    pub async fn acquire_book(
        &self,
        user: &User,
        content: AcquireContent<'_>,
        metadata: AcquireMetadata<'_>,
        visibility: Visibility,
        label: &str,
    ) -> Result<AcquireOutcome, ApiError> {
        if matches!(content, AcquireContent::Plugin { .. }) && visibility != Visibility::Public {
            return Err(ApiError::bad_request("plugin content must be public"));
        }
        let metadata = match metadata {
            AcquireMetadata::Attach { book_id } => {
                if matches!(content, AcquireContent::None) {
                    return Err(ApiError::bad_request(
                        "a metadata-only addition has no content to attach — drop `book_id` or provide a file / plugin book",
                    ));
                }
                let book = self
                    .get_book(book_id)
                    .await?
                    .ok_or_else(|| ApiError::not_found("book"))?;
                let owns = user.role == Role::Admin
                    || book.created_by.as_deref() == Some(user.id.as_str());
                if !owns && self.files_of_book(book_id, user).await?.is_empty() {
                    return Err(ApiError::Forbidden);
                }
                PreparedMetadata::Attach(book_id)
            }
            AcquireMetadata::Plugin {
                source,
                book_id_in_source,
                overrides,
            } => {
                let book = self.plugin_book_entry(source, book_id_in_source).await?;
                PreparedMetadata::Plugin(source, Box::new(book), overrides)
            }
            AcquireMetadata::New { overrides } => match content {
                AcquireContent::Plugin {
                    source,
                    book_id_in_source,
                } => {
                    let book = self.plugin_book_entry(source, book_id_in_source).await?;
                    PreparedMetadata::Plugin(source, Box::new(book), overrides)
                }
                _ => PreparedMetadata::New(overrides),
            },
        };
        let content = match content {
            AcquireContent::File { bytes, filename } => {
                let file = self.prepare_file(bytes, filename).await?;
                let cover = match &file.parsed.cover {
                    Some(cover) if !matches!(metadata, PreparedMetadata::Plugin(..)) => {
                        Some(self.blobs.put(&cover.bytes).await?.into_string())
                    }
                    _ => None,
                };
                PreparedContent::Upload(file, cover)
            }
            AcquireContent::Plugin {
                source,
                book_id_in_source,
            } => {
                let content = self
                    .plugins()
                    .get_content(source, book_id_in_source, true)
                    .await?
                    .ok_or_else(|| ApiError::not_found("content"))?;
                let file = if content.mode.has_file() {
                    let book_file = self
                        .plugins()
                        .get_book_file(source, &content.id)
                        .await?
                        .ok_or_else(|| ApiError::not_found("book file"))?;
                    Some(
                        self.prepare_file(&book_file.bytes, &book_file.filename)
                            .await?,
                    )
                } else {
                    None
                };
                PreparedContent::Plugin {
                    source,
                    content,
                    file,
                }
            }
            AcquireContent::None => PreparedContent::None,
        };
        let outcome = self
            .diesel_db
            .get()
            .await?
            .immediate_transaction(async |conn| {
                Self::commit_acquisition(conn, user, &metadata, &content, visibility, label).await
            })
            .await?;
        if let Some(file) = &outcome.file {
            self.queue_download(file, DownloadJob::Missing);
        }
        Ok(outcome)
    }

    async fn commit_acquisition(
        conn: &mut DbConnection,
        user: &User,
        metadata: &PreparedMetadata<'_>,
        content: &PreparedContent<'_>,
        visibility: Visibility,
        label: &str,
    ) -> Result<AcquireOutcome, ApiError> {
        let book_id = match metadata {
            PreparedMetadata::Attach(id) => {
                if let PreparedContent::Upload(file, Some(digest)) = content
                    && let Some(cover) = &file.parsed.cover
                {
                    Self::store_cover_if_missing(conn, id, cover, digest).await?;
                }
                id.to_string()
            }
            PreparedMetadata::Plugin(source, book, overrides) => {
                let id = Self::resolve_plugin_metadata(conn, source, Some(&user.id), book).await?;
                Self::apply_overrides(conn, &id, overrides).await?;
                id
            }
            PreparedMetadata::New(overrides) => match content {
                PreparedContent::Upload(file, cover) => {
                    Self::create_book(conn, &file.parsed, &user.id, overrides, cover.as_deref())
                        .await?
                }
                PreparedContent::None => {
                    Self::create_metadata_entry(conn, overrides, &user.id).await?
                }
                PreparedContent::Plugin { .. } => unreachable!("plugin supplies its own metadata"),
            },
        };
        let book: BookMeta = schema::books::table
            .find(&book_id)
            .select(BOOK_COLUMNS)
            .first(conn)
            .await
            .optional()?
            .ok_or_else(|| ApiError::not_found("book"))?;
        let series = match &book.series_id {
            Some(id) => Some(
                schema::series::table
                    .find(id)
                    .select(SERIES_COLUMNS)
                    .first(conn)
                    .await?,
            ),
            None => None,
        };
        let file = match content {
            PreparedContent::Upload(file, _) => Some(
                Self::store_local_file(conn, file, &book_id, &user.id, visibility, label).await?,
            ),
            PreparedContent::Plugin {
                source,
                content,
                file,
            } => {
                let attached = Self::attach_plugin_file(
                    conn,
                    source,
                    Some(&user.id),
                    &content.id,
                    content.mode,
                    &book_id,
                    label,
                )
                .await?;
                Some(Self::import_plugin_content(conn, &attached, content, file.as_ref()).await?)
            }
            PreparedContent::None => None,
        };
        Ok(AcquireOutcome { series, book, file })
    }

    /// Fetch one entry from a plugin source by id (`lookup` capability).
    async fn plugin_book_entry(&self, source: &str, book_id: &str) -> Result<SourceBook, ApiError> {
        let entry = self.plugins().get_book(source, book_id).await?;
        entry
            .map(SourceBook::try_from)
            .transpose()?
            .ok_or_else(|| ApiError::bad_request(format!("plugin does not offer book `{book_id}`")))
    }

    /// Attach a content identity to the selected metadata entry; no metadata lookup.
    async fn attach_plugin_file(
        conn: &mut DbConnection,
        source: &str,
        owner: Option<&str>,
        content_id: &str,
        mode: ContentMode,
        book_id: &str,
        label: &str,
    ) -> Result<FileMeta, ApiError> {
        if let Some(file) = Self::plugin_file(conn, source, content_id, book_id).await? {
            return Ok(file);
        }
        let file_id = uuid::Uuid::new_v4().simple().to_string();
        diesel::insert_into(schema::book_files::table)
            .values((
                schema::book_files::created_at.eq(chrono::Utc::now()),
                schema::book_files::id.eq(&file_id),
                schema::book_files::book_id.eq(book_id),
                schema::book_files::source.eq(source),
                schema::book_files::external_id.eq(content_id),
                schema::book_files::content_mode.eq(mode),
                schema::book_files::format.eq(FileFormat::Plugin),
                schema::book_files::visibility.eq(mandara_core::Visibility::Public),
                schema::book_files::owner_id.eq(owner),
                FileChapterCount { chapter_count: 0 },
                schema::book_files::label.eq(label),
            ))
            .execute(conn)
            .await?;
        Self::file_by_id(conn, &file_id)
            .await?
            .ok_or_else(|| ApiError::not_found("file"))
    }

    /// Execute the content form declared by the plugin at acquisition.
    async fn import_plugin_content(
        conn: &mut DbConnection,
        file: &FileMeta,
        content: &SourceDeclaredContent,
        prepared: Option<&PreparedFile>,
    ) -> Result<FileMeta, ApiError> {
        if file.content_mode != content.mode {
            return Err(ApiError::bad_request("plugin content mode changed"));
        }
        if let Some(prepared) = prepared {
            Self::store_parsed_file(conn, &file.id, prepared).await?;
            return Self::file_by_id(conn, &file.id)
                .await?
                .ok_or_else(|| ApiError::not_found("file"));
        }
        let mut file = file.clone();
        file.chapter_count = Self::upsert_chapters(conn, &file.id, &content.chapters).await?;
        diesel::update(schema::book_files::table.find(&file.id))
            .set(FileChapterCount {
                chapter_count: file.chapter_count,
            })
            .execute(conn)
            .await?;
        Ok(file)
    }

    /// Create a fresh metadata entry from the parsed file, applying user
    /// overrides on top.
    async fn create_book(
        conn: &mut DbConnection,
        parsed: &mandara_formats::ParsedBook,
        owner_id: &str,
        overrides: &MetadataOverrides,
        cover_sha256: Option<&str>,
    ) -> Result<String, ApiError> {
        let book_id = uuid::Uuid::new_v4().simple().to_string();
        let authors = match &overrides.authors {
            Some(a) => Authors(a.clone()),
            None => Authors(parsed.authors.clone()),
        };
        // Extended metadata: parsed (epub OPF) first, manual overrides
        // win per-key.
        let mut ext = parsed.ext.clone();
        if let Some(o) = &overrides.ext {
            ext.apply_override(o);
        }
        ext.sanitize()?;
        diesel::insert_into(schema::books::table)
            .values((
                schema::books::created_at.eq(chrono::Utc::now()),
                schema::books::id.eq(&book_id),
                schema::books::title.eq(overrides
                    .title
                    .clone()
                    .unwrap_or_else(|| parsed.title.clone())),
                schema::books::authors.eq(authors),
                schema::books::description.eq(overrides
                    .description
                    .clone()
                    .or_else(|| parsed.description.clone())),
                schema::books::cover_url.eq(overrides
                    .cover_url
                    .clone()
                    .or_else(|| parsed.cover_url.clone())),
                schema::books::cover_sha256.eq(cover_sha256),
                schema::books::cover_mime.eq(parsed.cover.as_ref().map(|c| c.mime.clone())),
                schema::books::ext.eq(&ext),
                schema::books::created_by.eq(owner_id),
            ))
            .execute(conn)
            .await?;
        Ok(book_id)
    }

    /// Store cover bytes on the metadata entry when it has none yet
    /// (attach-mode uploads; creation always overwrites via INSERT).
    async fn store_cover_if_missing(
        conn: &mut DbConnection,
        book_id: &str,
        cover: &mandara_formats::CoverImage,
        digest: &str,
    ) -> Result<(), ApiError> {
        diesel::update(schema::books::table.find(book_id))
            .filter(schema::books::cover_sha256.is_null())
            .set((
                schema::books::cover_sha256.eq(digest),
                schema::books::cover_mime.eq(cover.mime.clone()),
            ))
            .execute(conn)
            .await?;
        Ok(())
    }

    /// Replace the cover on the metadata entry without changing its source URL.
    pub async fn replace_cover(
        &self,
        book_id: &str,
        bytes: &[u8],
        mime: &str,
    ) -> Result<(), ApiError> {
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
        owner_id: &str,
        visibility: Visibility,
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
                schema::book_files::visibility.eq(visibility),
                schema::book_files::owner_id.eq(owner_id),
            ))
            .execute(conn)
            .await?;
        Self::store_parsed_file(conn, &file_id, file).await?;
        Self::file_by_id(conn, &file_id)
            .await?
            .ok_or_else(|| ApiError::not_found("file"))
    }

    // ---- books -----------------------------------------------------------

    /// List metadata entries that own at least one file the user can see,
    /// with the visible files attached. Admins see everything.
    pub async fn list_books(
        &self,
        query: Option<&str>,
        source: Option<&str>,
        user: &User,
    ) -> Result<Vec<BookEntry>, ApiError> {
        let pattern = format!("%{}%", query.unwrap_or("").trim());
        let is_admin = user.role == mandara_core::model::Role::Admin;
        let mut conn = self.diesel_db.get().await?;

        // Books owning at least one visible file, plus metadata-only
        // entries (no files yet) owned by the caller. Optional filters are
        // assembled in Rust (type-checked builder) instead of the old
        // parameterized switches. Series first (in volume order), then
        // standalone books, newest first.
        //
        // Visibility + source are EXISTS subqueries (same shape as
        // `list_series`), never LEFT JOIN cross-table predicates: a book
        // is listed iff it owns a visible file (optionally from
        // `source`), or it is a metadata-only entry the caller created.
        // The source filter decides which books are listed, and the file
        // batch below still returns every visible file of a listed book.
        let mut book_q = schema::books::table
            .filter(schema::books::title.like(&pattern))
            .select(BOOK_COLUMNS)
            .into_boxed::<diesel::sqlite::Sqlite>();
        if let Some(source) = source {
            // A book with at least one file from the source the caller
            // can see (admins: any file from the source). Metadata-only
            // entries have no source and are excluded, as before.
            let file_q = schema::book_files::table.filter(
                schema::book_files::book_id
                    .eq(schema::books::id)
                    .and(schema::book_files::source.eq(source)),
            );
            if !is_admin {
                book_q = book_q.filter(diesel::dsl::exists(
                    file_q.filter(
                        schema::book_files::visibility
                            .eq(mandara_core::Visibility::Public)
                            .or(schema::book_files::owner_id.eq(&user.id)),
                    ),
                ));
            } else {
                book_q = book_q.filter(diesel::dsl::exists(file_q));
            }
        } else if !is_admin {
            // At least one visible file, or a metadata-only entry (no
            // files at all) the caller created — never a book whose
            // files are all invisible to the caller.
            book_q = book_q.filter(
                diesel::dsl::exists(
                    schema::book_files::table.filter(
                        schema::book_files::book_id.eq(schema::books::id).and(
                            schema::book_files::visibility
                                .eq(mandara_core::Visibility::Public)
                                .or(schema::book_files::owner_id.eq(&user.id)),
                        ),
                    ),
                )
                .or(diesel::dsl::not(diesel::dsl::exists(
                    schema::book_files::table
                        .filter(schema::book_files::book_id.eq(schema::books::id)),
                ))
                .and(schema::books::created_by.eq(&user.id))),
            );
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

        // Source filtering chooses books, not which of their visible files to attach.
        drop(conn);
        let (ids, series_ids): (Vec<_>, Vec<_>) = rows
            .iter()
            .map(|book| (book.id.clone(), book.series_id.clone()))
            .unzip();
        let files = self.files_of_books(ids.iter().map(|id| id.as_str()), user);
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

    pub async fn get_book(&self, id: &str) -> Result<Option<BookMeta>, ApiError> {
        let row: Option<BookMeta> = schema::books::table
            .find(id)
            .select(BOOK_COLUMNS)
            .first(&mut self.diesel_db.get().await?)
            .await
            .optional()?;
        Ok(row)
    }

    /// Load a complete book entry with visible files and metadata-owner access.
    pub async fn get_book_entry(&self, id: &str, user: &User) -> Result<BookEntry, ApiError> {
        let book = self
            .get_book(id)
            .await?
            .ok_or_else(|| ApiError::not_found("book"))?;
        let files = self.files_of_book(id, user).await?;
        if files.is_empty()
            && user.role != Role::Admin
            && book.created_by.as_deref() != Some(user.id.as_str())
        {
            return Err(ApiError::not_found("book"));
        }
        let series = match book.series_id.as_deref() {
            Some(id) => self.get_series(id).await?,
            None => None,
        };
        Ok(BookEntry {
            book,
            files,
            series,
        })
    }

    /// Resolve every dependent field against one snapshot and publish a single update.
    pub async fn patch_book(
        &self,
        user: &User,
        id: &str,
        patch: PatchBook,
    ) -> Result<BookMeta, ApiError> {
        if patch.volume_no == Some(Some(0)) {
            return Err(ApiError::bad_request("volume_no must be positive"));
        }
        let ext_patch = patch
            .ext
            .as_ref()
            .map(|value| {
                value
                    .as_object()
                    .ok_or_else(|| ApiError::bad_request("`ext` must be a JSON object"))
            })
            .transpose()?;
        self.diesel_db
            .get()
            .await?
            .immediate_transaction(async |conn| {
                let mut book = schema::books::table
                    .find(id)
                    .select(BOOK_COLUMNS)
                    .first::<BookMeta>(conn)
                    .await
                    .optional()?
                    .ok_or_else(|| ApiError::not_found("book"))?;
                if !user.can_manage_book_metadata(&book) {
                    return Err(ApiError::Forbidden);
                }
                if let Some(ext) = ext_patch {
                    book.ext = Self::merge_book_ext(&book.ext, ext)?;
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
                            Self::resolve_volume(conn, user, id, sid, patch.volume_no.flatten())
                                .await?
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

    async fn update_book_fields(
        conn: &mut DbConnection,
        id: &str,
        title: Option<&str>,
        description: Option<&str>,
        authors: Option<&Vec<String>>,
        cover_url: Option<&str>,
        ext: Option<&BookExt>,
    ) -> Result<(), ApiError> {
        let authors_value = authors.map(|a| Authors(a.clone()));
        // Existence check first: a missing book is a 404, never a DB
        // error (the old path surfaced `diesel::result::Error::NotFound`
        // as a 500 from the ext read).
        let stored_ext: Option<BookExt> = schema::books::table
            .find(id)
            .select(schema::books::ext)
            .first(conn)
            .await
            .optional()?;
        let stored_ext = stored_ext.ok_or_else(|| ApiError::not_found("book"))?;
        // Extended metadata merges per-key on top of the stored object
        // (create-time overrides never clear what the source produced).
        // The merge result and the field update land in ONE UPDATE, so a
        // failure cannot leave a half-updated book (ext changed but the
        // title/description not, or vice versa).
        let ext_value = match ext {
            None => None,
            Some(ext) => {
                let patch = serde_json::to_value(ext).map_err(ApiError::internal)?;
                let obj = patch.as_object().context("invalid serialized BookExt")?;
                Some(Self::merge_book_ext(&stored_ext, obj)?)
            }
        };
        diesel::update(schema::books::table.find(id))
            .set((
                schema::books::title.eq(coalesce_opt_nn(title, schema::books::title)),
                schema::books::description.eq(coalesce_opt(
                    description.map(str::to_string),
                    schema::books::description,
                )),
                schema::books::authors.eq(coalesce_opt_nn(authors_value, schema::books::authors)),
                schema::books::cover_url.eq(coalesce_opt(
                    cover_url.map(str::to_string),
                    schema::books::cover_url,
                )),
                schema::books::ext.eq(coalesce_opt_nn(ext_value, schema::books::ext)),
            ))
            .execute(conn)
            .await?;
        Ok(())
    }

    /// Merge-patch a book's extended metadata (`PATCH /api/books/{id}`):
    /// absent key = keep, `null` = clear, value = set. The merged object
    /// is re-validated (ISBN normalization etc.) before it lands.
    fn merge_book_ext(
        stored: &BookExt,
        obj: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<BookExt, ApiError> {
        let mut merged = serde_json::to_value(stored).map_err(ApiError::internal)?;
        let map = merged
            .as_object_mut()
            .context("invalid serialized BookExt")?;
        for (k, v) in obj {
            if v.is_null() {
                map.remove(k);
            } else {
                map.insert(k.clone(), v.clone());
            }
        }
        Ok(BookExt::from_value(merged)?)
    }

    /// Re-pull metadata from the plugin source(s) backing this book via
    /// `get-book` (design: refresh never scans a catalog). Title
    /// placeholders come from the *content* instance; stored
    /// chapter bodies are never overwritten. The creator of the metadata
    /// or an admin may refresh.
    pub async fn refresh_book(&self, user: &User, book_id: &str) -> Result<BookMeta, ApiError> {
        let book = self
            .get_book(book_id)
            .await?
            .ok_or_else(|| ApiError::not_found("book"))?;
        if !user.can_manage_book_metadata(&book) {
            return Err(ApiError::Forbidden);
        }

        // Files of this book backed by a plugin source.
        let plugin_files: Vec<FileMeta> = schema::book_files::table
            .filter(
                schema::book_files::book_id
                    .eq(book_id)
                    .and(schema::book_files::source.ne("local")),
            )
            .select(file_columns())
            .load(&mut self.diesel_db.get().await?)
            .await?;

        // Where the metadata comes from: the recorded metadata source
        // (migration 0013), independent of the files' content sources —
        // one metadata entry can hold files from many plugins, and
        // refreshing must never overwrite A's metadata with B's.
        let (meta_source, meta_external_id): (Option<String>, Option<String>) =
            schema::books::table
                .find(book_id)
                .select((schema::books::meta_source, schema::books::meta_external_id))
                .first(&mut self.diesel_db.get().await?)
                .await?;
        let meta_keys = meta_source.zip(meta_external_id);
        if plugin_files.is_empty() && meta_keys.is_none() {
            return Err(ApiError::bad_request(
                "book has no plugin source to refresh from",
            ));
        }

        // 1) Metadata: pulled only from the recorded metadata source.
        if let Some((meta_src, meta_ext_id)) = &meta_keys {
            let entry = self.plugins().get_book(meta_src, meta_ext_id).await?;
            let entry = entry.ok_or_else(|| {
                ApiError::NotFound(format!(
                    "source `{meta_src}` no longer offers book `{meta_ext_id}`"
                ))
            })?;
            let entry = SourceBook::try_from(entry)?;
            let authors = Authors(entry.authors.clone());
            let ext_value = source_ext(entry.ext.as_ref())?;
            self.diesel_db
                .get()
                .await?
                .immediate_transaction::<_, ApiError, _>(async |conn| {
                    let series_id = match &entry.series {
                        Some(series) => Some(
                            Self::resolve_plugin_series(conn, meta_src, Some(&user.id), series)
                                .await?,
                        ),
                        None => None,
                    };
                    let updated = diesel::update(schema::books::table.find(book_id))
                        .set((
                            schema::books::title.eq(&entry.title),
                            schema::books::authors.eq(authors),
                            schema::books::description.eq(&entry.description),
                            schema::books::cover_url.eq(&entry.cover_url),
                            // Refresh replaces the extended metadata wholesale.
                            schema::books::ext.eq(ext_value),
                            schema::books::series_id.eq(&series_id),
                            BookVolume {
                                volume_no: entry.volume_no,
                            },
                        ))
                        .execute(conn)
                        .await?;
                    if updated == 0 {
                        return Err(ApiError::not_found("book"));
                    }
                    Ok(())
                })
                .await?;
            info!(book = %book_id, source = %meta_src, "book metadata refreshed from its metadata source");
        }

        // 2) Chapter-title placeholders / content pointers per file, from
        //    each file's own (content) source. Book metadata is untouched
        //    here — a file's plugin never overwrites it.
        for mut file in plugin_files {
            if !file.content_mode.has_chapters() {
                continue;
            }
            file.chapter_count = self.refresh_titles(&file).await?;
            self.queue_download(&file, DownloadJob::Missing);
            info!(book = %book_id, source = %file.source, "file chapter titles refreshed from content source");
        }

        self.get_book(book_id)
            .await?
            .ok_or_else(|| ApiError::not_found("book"))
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

    /// Complete member entries in volume order, using the already visibility-checked series.
    pub async fn list_series_books(
        &self,
        series: &SeriesMeta,
        user: &User,
    ) -> Result<Vec<BookEntry>, ApiError> {
        let rows: Vec<BookMeta> = schema::books::table
            .filter(schema::books::series_id.eq(&series.id))
            .order(schema::books::volume_no.asc())
            .select(BOOK_COLUMNS)
            .load(&mut self.diesel_db.get().await?)
            .await?;
        let files = self
            .files_of_books(rows.iter().map(|book| book.id.as_str()), user)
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

    /// Is the series visible to the caller (creator, admin, or ≥1 member
    /// book with a visible file)?
    pub async fn series_visible_to(&self, user: &User, series_id: &str) -> Result<bool, ApiError> {
        if user.role == Role::Admin {
            return Ok(true);
        }
        let creator: Option<Option<String>> = schema::series::table
            .find(series_id)
            .select(schema::series::created_by)
            .first(&mut self.diesel_db.get().await?)
            .await
            .optional()?;
        let creator = creator.ok_or_else(|| ApiError::not_found("series"))?;
        if creator.as_deref() == Some(user.id.as_str()) {
            return Ok(true);
        }
        let count: i64 = schema::books::table
            .inner_join(schema::book_files::table)
            .filter(
                schema::books::series_id.eq(series_id).and(
                    schema::book_files::visibility
                        .eq(mandara_core::Visibility::Public)
                        .or(schema::book_files::owner_id.eq(&user.id)),
                ),
            )
            .count()
            .get_result(&mut self.diesel_db.get().await?)
            .await?;
        Ok(count > 0)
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

    /// Number of member books of a series (any visibility).
    pub async fn series_volume_count(&self, id: &str) -> Result<u32, ApiError> {
        let count: U32Value = schema::books::table
            .filter(schema::books::series_id.eq(id))
            .select((diesel::dsl::count_star(),))
            .get_result(&mut self.diesel_db.get().await?)
            .await?;
        Ok(count.0)
    }

    /// All series the caller can see (creator, or ≥1 visible member
    /// file; admins see all), each with its member count.
    pub async fn list_series(&self, user: &User) -> Result<Vec<(SeriesMeta, u32)>, ApiError> {
        let mut rows_q = schema::series::table
            .select(SERIES_COLUMNS)
            .order(schema::series::created_at.desc())
            .into_boxed();
        if user.role != Role::Admin {
            rows_q = rows_q.filter(
                schema::series::created_by
                    .eq(&user.id)
                    .or(diesel::dsl::exists(
                        schema::books::table
                            .inner_join(schema::book_files::table)
                            .filter(
                                schema::books::series_id
                                    .eq(schema::series::id.nullable())
                                    .and(
                                        schema::book_files::visibility
                                            .eq(mandara_core::Visibility::Public)
                                            .or(schema::book_files::owner_id.eq(&user.id)),
                                    ),
                            ),
                    )),
            );
        }
        let rows: Vec<SeriesMeta> = rows_q.load(&mut self.diesel_db.get().await?).await?;

        // Member counts in one grouped query (fixes the per-series COUNT
        // N+1 of the sqlx version).
        let ids: Vec<String> = rows.iter().map(|r| r.id.clone()).collect();
        let counts: Vec<SeriesCount> = schema::books::table
            .filter(schema::books::series_id.eq_any(ids))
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

    /// Create a series (any logged-in user; the creator manages it).
    pub async fn create_series(
        &self,
        user: &User,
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
                schema::series::created_by.eq(&user.id),
            ))
            .execute(&mut self.diesel_db.get().await?)
            .await?;
        self.get_series(&id)
            .await?
            .ok_or_else(|| ApiError::not_found("series"))
    }

    /// Edit series metadata (creator/admin). `ext_patch` is a JSON
    /// merge-patch over the extended metadata (absent key = keep, null =
    /// clear, value = set).
    pub async fn update_series(
        &self,
        user: &User,
        id: &str,
        title: Option<&str>,
        authors: Option<&Vec<String>>,
        description: Option<&str>,
        ext_patch: Option<&serde_json::Value>,
    ) -> Result<SeriesMeta, ApiError> {
        let series = self
            .get_series(id)
            .await?
            .ok_or_else(|| ApiError::not_found("series"))?;
        if series.created_by.as_deref() != Some(user.id.as_str()) && user.role != Role::Admin {
            return Err(ApiError::Forbidden);
        }
        if let Some(patch) = ext_patch {
            let Some(obj) = patch.as_object() else {
                return Err(ApiError::bad_request("`ext` must be a JSON object"));
            };
            let mut map = serde_json::to_value(series.ext.clone())
                .ok()
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default();
            for (k, v) in obj {
                if v.is_null() {
                    map.remove(k);
                } else {
                    map.insert(k.clone(), v.clone());
                }
            }
            let ext = SeriesExt::from_value(serde_json::Value::Object(map))?;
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
    pub async fn delete_series(&self, user: &User, id: &str) -> Result<(), ApiError> {
        let series = self
            .get_series(id)
            .await?
            .ok_or_else(|| ApiError::not_found("series"))?;
        if series.created_by.as_deref() != Some(user.id.as_str()) && user.role != Role::Admin {
            return Err(ApiError::Forbidden);
        }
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
    /// the list are unassigned. The caller must manage the series and
    /// every listed book.
    pub async fn set_series_members(
        &self,
        user: &User,
        id: &str,
        book_ids: &[String],
    ) -> Result<(), ApiError> {
        let series = self
            .get_series(id)
            .await?
            .ok_or_else(|| ApiError::not_found("series"))?;
        if series.created_by.as_deref() != Some(user.id.as_str()) && user.role != Role::Admin {
            return Err(ApiError::Forbidden);
        }
        let mut seen = std::collections::HashSet::new();
        for bid in book_ids {
            if !seen.insert(bid) {
                return Err(ApiError::bad_request(format!(
                    "book `{bid}` appears more than once"
                )));
            }
            let book = self
                .get_book(bid)
                .await?
                .ok_or_else(|| ApiError::bad_request(format!("no such book `{bid}`")))?;
            let owned = book.created_by.as_deref() == Some(user.id.as_str());
            if !owned && user.role != Role::Admin {
                return Err(ApiError::Forbidden);
            }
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

    /// Check series ownership and allocate or validate a volume under the patch writer lock.
    async fn resolve_volume(
        conn: &mut DbConnection,
        user: &User,
        book_id: &str,
        sid: &str,
        volume_no: Option<u32>,
    ) -> Result<u32, ApiError> {
        let creator: Option<String> = schema::series::table
            .find(sid)
            .select(schema::series::created_by)
            .first(conn)
            .await
            .optional()?
            .ok_or_else(|| ApiError::not_found("series"))?;
        let owned_series = creator.as_deref() == Some(user.id.as_str());
        if !owned_series && user.role != Role::Admin {
            return Err(ApiError::Forbidden);
        }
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

    /// Files of a book the user is allowed to see.
    pub async fn files_of_book(
        &self,
        book_id: &str,
        user: &User,
    ) -> Result<Vec<FileMeta>, ApiError> {
        let mut files = std::pin::pin!(self.files_of_books([book_id], user));
        Ok(files.try_next().await?.unwrap_or_default())
    }

    /// Stream visible files grouped in input order, preserving duplicates and empty groups.
    /// Files within each group are newest first.
    pub fn files_of_books<'a>(
        &'a self,
        book_ids: impl IntoIterator<Item = &'a str, IntoIter: Send> + 'a,
        user: &'a User,
    ) -> impl Stream<Item = Result<Vec<FileMeta>, ApiError>> + Send + 'a {
        stream::iter(book_ids)
            .chunks(QUERY_BATCH_SIZE)
            .then(move |batch| async move {
                let mut q = schema::book_files::table
                    .filter(schema::book_files::book_id.eq_any(batch.iter().copied()))
                    .order(schema::book_files::created_at.desc())
                    .select(file_columns())
                    .into_boxed();
                if user.role != Role::Admin {
                    q = q.filter(
                        schema::book_files::visibility
                            .eq(Visibility::Public)
                            .or(schema::book_files::owner_id.eq(&user.id)),
                    );
                }
                let rows: Vec<FileMeta> = q.load(&mut self.diesel_db.get().await?).await?;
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

    /// Load a file the user is allowed to see.
    pub async fn load_visible_file(&self, user: &User, id: &str) -> Result<FileMeta, ApiError> {
        let file = self
            .get_file(id)
            .await?
            .ok_or_else(|| ApiError::not_found("file"))?;
        if !user.can_view_file(&file) {
            return Err(ApiError::Forbidden);
        }
        Ok(file)
    }

    pub async fn update_file(
        &self,
        id: &str,
        visibility: Option<Visibility>,
        label: Option<&str>,
    ) -> Result<FileMeta, ApiError> {
        let file = self
            .get_file(id)
            .await?
            .ok_or_else(|| ApiError::not_found("file"))?;
        if file.source != "local" && visibility == Some(Visibility::Private) {
            return Err(ApiError::bad_request("plugin content must be public"));
        }
        diesel::update(schema::book_files::table.find(id))
            .set((
                schema::book_files::visibility.eq(coalesce_visibility(
                    visibility,
                    schema::book_files::visibility,
                )),
                schema::book_files::label.eq(coalesce_opt_nn(
                    label.map(str::to_string),
                    schema::book_files::label,
                )),
            ))
            .execute(&mut self.diesel_db.get().await?)
            .await?;
        self.get_file(id)
            .await?
            .ok_or_else(|| ApiError::not_found("file"))
    }

    /// Resolve the directory before accepting the job, without modifying the live cache.
    pub async fn rebuild_file_content(&self, file: &FileMeta) -> Result<(), ApiError> {
        let Some(writer) = self.downloads.join(CacheKey::File(file.id.clone())).await else {
            return Ok(());
        };
        let source = match file.content_mode {
            ContentMode::File => DownloadSource::File,
            ContentMode::Chapters => {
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
        self.queue_download(file, DownloadJob::Fetch(writer, source));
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

    /// The file's hierarchical TOC. Files stored without one (plugin
    /// books, legacy uploads) get a flat tree synthesized from the chapter
    /// title rows.
    pub async fn file_toc(&self, file_id: &str) -> Result<Vec<TocNode>, ApiError> {
        let raw: String = schema::book_files::table
            .find(file_id)
            .select(schema::book_files::toc)
            .first(&mut self.diesel_db.get().await?)
            .await?;
        if !raw.trim().is_empty()
            && let Ok(toc) = serde_json::from_str::<Vec<TocNode>>(&raw)
        {
            return Ok(toc);
        }
        Ok(self
            .chapter_titles(file_id)
            .await?
            .into_iter()
            .map(|chapter| TocNode {
                title: chapter.title,
                idx: Some(chapter.idx),
                frag: None,
                children: Vec::new(),
            })
            .collect())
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

    /// Populate content for acquisition and explicit refresh jobs.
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
            // Another writer may have committed between the initial miss and registration.
            // A file subscription can have readers waiting on different chapter indices.
            let cached = match file.content_mode {
                ContentMode::File => self.cached_book(&file.id).await?,
                ContentMode::Chapters => self
                    .cached_chapter(&file.id, idx)
                    .await?
                    .map(DownloadedContent::Chapter),
            };
            if let Some(content) = cached {
                writer.publish(Ok(content));
            } else {
                self.queue_download(file, DownloadJob::Fetch(writer, source));
            }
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

    async fn cached_book(&self, id: &str) -> Result<Option<DownloadedContent>, ApiError> {
        // A concurrent replacement may have changed the count since the caller read FileMeta.
        // Read the directory and count from the same snapshot; never compact a missing index.
        use schema::{book_files, chapters};
        let rows = chapters::table
            .inner_join(book_files::table)
            .filter(chapters::file_id.eq(id))
            .order(chapters::idx.asc())
            .select((
                (chapters::idx, chapters::title, chapters::content),
                (book_files::chapter_count,),
            ))
            .load::<(ChapterRow, U32Value)>(&mut self.diesel_db.get().await?)
            .await?;
        let Some((_, U32Value(count))) = rows.as_slice().first() else {
            return Ok(None);
        };
        if rows.len() != *count as usize {
            return Ok(None);
        }
        let chapters = rows
            .into_iter()
            .enumerate()
            .map(|(idx, (row, _))| {
                if row.idx as usize != idx {
                    return None;
                }
                Option::<Chapter>::from(row)
            })
            .collect::<Option<Arc<[Chapter]>>>();
        Ok(chapters.map(DownloadedContent::Book))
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

    /// Upsert title rows, never overwriting stored bodies.
    async fn upsert_placeholder_titles(
        &self,
        file_id: &str,
        titles: &[String],
    ) -> Result<u32, ApiError> {
        let count = u32::try_from(titles.len()).context("too many chapter titles")?;
        let mut conn = self.diesel_db.get().await?;
        // Preserve all cached bodies, including valid empty chapters.
        let has_body: std::collections::HashSet<u32> = schema::chapters::table
            .filter(
                schema::chapters::file_id
                    .eq(file_id)
                    .and(schema::chapters::content.is_not_null()),
            )
            .select((schema::chapters::idx,))
            .load::<U32Value>(&mut conn)
            .await?
            .into_iter()
            .map(|value| value.0)
            .collect();
        for (idx, title) in (0..count).zip(titles) {
            if has_body.contains(&idx) {
                continue;
            }
            diesel::insert_into(schema::chapters::table)
                .values((
                    schema::chapters::file_id.eq(file_id),
                    ChapterIndex { idx },
                    schema::chapters::title.eq(title.trim()),
                    schema::chapters::content.eq(None::<String>),
                ))
                .on_conflict((schema::chapters::file_id, schema::chapters::idx))
                .do_update()
                .set(schema::chapters::title.eq(diesel::upsert::excluded(schema::chapters::title)))
                .execute(&mut conn)
                .await?;
        }
        Ok(count)
    }

    /// Refresh stored titles from the content source after an explicit user action.
    async fn refresh_titles(&self, file: &FileMeta) -> Result<u32, ApiError> {
        let (source_id, external_id) = (file.source.as_str(), file.external_id.as_str());
        if !file.content_mode.has_chapters() {
            return Ok(file.chapter_count);
        }
        let content = self
            .plugins()
            .get_content(source_id, external_id, false)
            .await?
            .ok_or_else(|| ApiError::not_found("content"))?;
        let titles = content
            .chapters
            .into_iter()
            .map(|chapter| chapter.title)
            .collect::<Vec<_>>();
        if titles.is_empty() {
            return Ok(file.chapter_count);
        }
        // The plugin returns only this content item's chapter titles.
        let chapter_count = self.upsert_placeholder_titles(&file.id, &titles).await?;
        // Placeholder rows beyond the book's range are stale (previous
        // chapter count that shrank); drop the
        // uncached ones. Stored bodies stay untouched.
        diesel::delete(
            schema::chapters::table.filter(
                schema::chapters::file_id
                    .eq(&file.id)
                    .and(schema::chapters::content.is_null())
                    .and(schema::chapters::idx.ge(i64::from(chapter_count))),
            ),
        )
        .execute(&mut self.diesel_db.get().await?)
        .await?;
        if chapter_count != file.chapter_count {
            diesel::update(schema::book_files::table.find(&file.id))
                .set(FileChapterCount { chapter_count })
                .execute(&mut self.diesel_db.get().await?)
                .await?;
        }
        Ok(chapter_count)
    }
}

/// Store images extracted by the file parser and resolve its chapter placeholders.
async fn store_parsed_images(
    images: &DbImageStore,
    parsed: &mut mandara_formats::ParsedBook,
) -> anyhow::Result<()> {
    if parsed.images.is_empty() {
        return Ok(());
    }
    let mut ids = Vec::with_capacity(parsed.images.len());
    for image in &parsed.images {
        ids.push(images.store(&image.bytes, &image.mime).await?);
    }
    for chapter in &mut parsed.chapters {
        for (n, id) in ids.iter().enumerate() {
            let placeholder = format!("src=\"image:{n}\"");
            // width/height attributes reserve layout space before the
            // bytes load (otherwise every image load grows the page and
            // the reader view keeps re-anchoring while scrolling).
            let reference = match imagesize::blob_size(&parsed.images[n].bytes) {
                Ok(size) => format!(
                    "src=\"/api/images/{id}\" width=\"{}\" height=\"{}\"",
                    size.width, size.height,
                ),
                Err(_) => format!("src=\"/api/images/{id}\""),
            };
            if chapter.content.contains(&placeholder) {
                chapter.content = chapter.content.replace(&placeholder, &reference);
            }
        }
    }
    Ok(())
}

/// One-shot upgrade migration (`--reparse-originals`, owner decision:
/// manual, no HTTP endpoint): re-run the current parser over every
/// retained original and replace the stored chapters + toc in one
/// transaction per file. Sessions are kept; `chapter_idx` is clamped to
/// the new chapter count. Returns (reparsed, failed).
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
        if let Err(e) = store_parsed_images(images, &mut parsed).await {
            warn!(file = %file_id, ext = %ext, error = %e, "reparse: image ingest failed");
            failed += 1;
            continue;
        }
        let toc_json = serde_json::to_string(&parsed.toc)?;
        let chapter_count =
            u32::try_from(parsed.chapters.len()).context("too many parsed chapters")?;
        db.get()
            .await?
            .immediate_transaction::<_, anyhow::Error, _>(async |conn| {
                Library::replace_chapter_rows(conn, &file_id, &parsed.chapters).await?;
                diesel::update(schema::book_files::table.find(&file_id))
                    .set((
                        FileChapterCount { chapter_count },
                        schema::book_files::toc.eq(toc_json),
                    ))
                    .execute(conn)
                    .await?;
                // Keep every session; clamp positions into the new chapter range.
                diesel::update(
                    schema::sessions::table.filter(schema::sessions::file_id.eq(&file_id)),
                )
                .set((
                    schema::sessions::chapter_idx.eq(least(
                        schema::sessions::chapter_idx,
                        i64::from(chapter_count.saturating_sub(1)),
                    )),
                    schema::sessions::fraction.eq(least_double(schema::sessions::fraction, 1.0)),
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
mod tests {
    use super::*;
    use crate::service::blobs::sha256_digest;
    use crate::service::plugins::PluginRegistry;
    use mandara_formats::ParsedBook;
    use std::sync::Arc;

    struct TestLibrary {
        db: DieselDb,
        plugins: Arc<PluginRegistry>,
        blobs: BlobStore,
        images: Arc<DbImageStore>,
        downloads: Arc<super::super::downloads::Downloads>,
    }

    impl TestLibrary {
        fn new(
            db: DieselDb,
            plugins: Arc<PluginRegistry>,
            blobs: BlobStore,
            images: Arc<DbImageStore>,
        ) -> Self {
            Self {
                db,
                plugins,
                blobs,
                images,
                downloads: Arc::default(),
            }
        }
        fn library(&self) -> Library<'_> {
            Library::new(
                &self.db,
                self.plugins.clone(),
                &self.blobs,
                self.images.clone(),
                self.downloads.clone(),
            )
        }
    }
    use crate::test_support::tempdir;
    use mandara_formats::ParsedImage;

    mod collections;

    async fn plugin_fixture() -> (Arc<TestLibrary>, tempfile::TempDir) {
        let dir = tempdir("mandara-plugin-");
        let path = dir.path().join("library.db");
        crate::db::run_migrations(&path).await.unwrap();
        let db = crate::db::connect_diesel(&path).unwrap();
        let blobs = BlobStore::new(dir.path().join("files"));
        let images = DbImageStore::new(db.clone(), blobs.clone());
        let runtime = Arc::new(
            mandara_plugin::PluginRuntime::new(
                mandara_plugin::FetchPolicy::default(),
                images.clone(),
            )
            .unwrap(),
        );
        let wasm = runtime
            .compile(
                "fixture.wasm",
                include_bytes!("../../../mandara-plugin/tests/fixtures/hello.wasm"),
            )
            .unwrap();
        let plugins = Arc::new(
            PluginRegistry::load(&db, runtime, vec![wasm])
                .await
                .unwrap(),
        );
        (Arc::new(TestLibrary::new(db, plugins, blobs, images)), dir)
    }

    async fn download_fixture() -> (Arc<TestLibrary>, FileMeta, tempfile::TempDir) {
        let (resources, dir) = plugin_fixture().await;
        let library = resources.library();
        library
            .plugins()
            .register_fixture("fixture", "fixture.wasm")
            .await
            .unwrap();
        library
            .plugins()
            .set_config("fixture", serde_json::json!({"site-name": "示例"}))
            .await
            .unwrap();
        let book = SourceBook {
            id: "hello-1".into(),
            title: "示例".into(),
            authors: vec![],
            description: None,
            cover_url: None,
            ext: None,
            series: None,
            volume_no: 0,
        };
        let book_id = Library::resolve_plugin_metadata(
            &mut library.diesel_db.get().await.unwrap(),
            "fixture",
            None,
            &book,
        )
        .await
        .unwrap();
        let file = Library::attach_plugin_file(
            &mut library.diesel_db.get().await.unwrap(),
            "fixture",
            None,
            "hello-content-1",
            ContentMode::Chapters,
            &book_id,
            "",
        )
        .await
        .unwrap();
        let content = library
            .plugins()
            .get_content("fixture", "hello-content-1", true)
            .await
            .unwrap()
            .unwrap();
        let file = Library::import_plugin_content(
            &mut library.diesel_db.get().await.unwrap(),
            &file,
            &content,
            None,
        )
        .await
        .unwrap();
        (resources, file, dir)
    }

    async fn await_download(library: &Library<'_>, id: &str) {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let file = library.get_file(id).await.unwrap().unwrap();
                if cached_count(library, &file).await >= i64::from(file.chapter_count) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("background downloads populate the persistent cache");
    }

    async fn cached_count(library: &Library<'_>, file: &FileMeta) -> i64 {
        schema::chapters::table
            .filter(
                schema::chapters::file_id
                    .eq(&file.id)
                    .and(schema::chapters::content.is_not_null()),
            )
            .count()
            .get_result(&mut library.diesel_db.get().await.unwrap())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn content_attachment_does_not_require_book_metadata_from_its_provider() {
        use diesel_async::SimpleAsyncConnection as _;

        let (resources, fixture, _dir) = download_fixture().await;
        let library = resources.library();
        diesel::insert_into(schema::users::table)
            .values((
                schema::users::created_at.eq(chrono::Utc::now()),
                schema::users::id.eq("u"),
                schema::users::username.eq("示例用户"),
                schema::users::password_hash.eq("unused"),
                schema::users::role.eq(mandara_core::Role::Admin),
            ))
            .execute(&mut library.diesel_db.get().await.unwrap())
            .await
            .unwrap();
        let user = User {
            id: "u".into(),
            username: "示例用户".into(),
            role: Role::Admin,
            created_at: chrono::Utc::now(),
        };
        library
            .diesel_db
            .get()
            .await
            .unwrap()
            .batch_execute(
                "INSERT INTO series (id, title) VALUES ('parent', '父系列');
             UPDATE books SET series_id = 'parent', volume_no = 1;",
            )
            .await
            .unwrap();
        let original = library.get_book(&fixture.book_id).await.unwrap().unwrap();
        let result = library
            .acquire_book(
                &user,
                AcquireContent::Plugin {
                    source: "fixture",
                    book_id_in_source: "hello-content-2",
                },
                AcquireMetadata::Attach {
                    book_id: &fixture.book_id,
                },
                Visibility::Public,
                "正文",
            )
            .await
            .unwrap();
        assert_eq!(
            result.series.as_ref().map(|series| series.id.as_str()),
            Some("parent")
        );
        let book = result.book;
        let content = result.file.unwrap();
        assert_eq!(book.series_id, original.series_id);
        assert_eq!(book.id, original.id);
        assert_eq!(book.title, original.title);
        assert_eq!(content.external_id, "hello-content-2");
        assert_eq!(content.content_mode, ContentMode::Chapters);
        // Acquisition persists the directory before returning, independently of body downloads.
        assert_eq!(library.chapter_titles(&content.id).await.unwrap().len(), 3);
        await_download(&library, &content.id).await;
        assert_eq!(library.get_chapter(&content, 2).await.unwrap().content, "");
        library.delete_file(&content.id).await.unwrap();
        library.delete_file(&fixture.id).await.unwrap();
    }

    #[tokio::test]
    async fn downloads_use_the_supplied_content_form_without_reloading_metadata() {
        let (resources, mut file, _dir) = download_fixture().await;
        let library = resources.library();
        assert_eq!(file.content_mode, ContentMode::Chapters);
        file.content_mode = ContentMode::File;
        // The fixture offers chapters but no book file: no host fallback or requery.
        assert!(matches!(
            library.download_chapter(&file, 0).await,
            Err(ApiError::NotFound(_))
        ));
        file.content_mode = ContentMode::Chapters;
        file.chapter_count = 0;
        assert!(
            library
                .download_chapter(&file, 1)
                .await
                .unwrap()
                .content
                .contains("插件")
        );
        library.delete_file(&file.id).await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn uploaded_files_use_the_same_content_loading_path() {
        let (resources, fixture, _dir) = download_fixture().await;
        let library = resources.library();
        diesel::insert_into(schema::users::table)
            .values((
                schema::users::created_at.eq(chrono::Utc::now()),
                schema::users::id.eq("u"),
                schema::users::username.eq("示例用户"),
                schema::users::password_hash.eq("unused"),
                schema::users::role.eq(mandara_core::Role::Admin),
            ))
            .execute(&mut library.diesel_db.get().await.unwrap())
            .await
            .unwrap();
        let bytes = "第一章 空章节\n\n第二章 正文\n来自保留的原文件。".as_bytes();
        let parsed = library.prepare_file(bytes, "示例.txt").await.unwrap();
        let file = Library::store_local_file(
            &mut library.diesel_db.get().await.unwrap(),
            &parsed,
            &fixture.book_id,
            "u",
            Visibility::Public,
            "原文件",
        )
        .await
        .unwrap();
        assert_eq!(file.content_mode, ContentMode::File);
        assert_eq!(library.chapter_titles(&file.id).await.unwrap().len(), 2);
        assert_eq!(library.get_chapter(&file, 0).await.unwrap().content, "");
        diesel::update(schema::chapters::table.filter(schema::chapters::file_id.eq(&file.id)))
            .set(schema::chapters::content.eq(None::<String>))
            .execute(&mut library.diesel_db.get().await.unwrap())
            .await
            .unwrap();
        assert!(matches!(
            library.get_chapter(&file, 0).await,
            Err(ApiError::NotFound(_))
        ));
        // A retry must subscribe to the queued file, not start its own provider call.
        let permits = library.downloads.permits.acquire_many(2).await.unwrap();
        library.rebuild_file_content(&file).await.unwrap();
        let (first, duplicate) = library.downloads.subscribe(CacheKey::File(file.id.clone()));
        assert!(duplicate.is_none());
        let mut unavailable = file.clone();
        unavailable.source = "missing".into();
        let mut second = std::pin::pin!(library.download_missing(&unavailable, 1));
        assert!(futures_util::poll!(&mut second).is_pending());
        drop(permits);
        assert_eq!(
            first.await.unwrap().unwrap().chapter(0).unwrap().content,
            ""
        );
        assert!(second.await.unwrap().content.contains("原文件"));
        assert_eq!(library.get_chapter(&file, 0).await.unwrap().content, "");
        assert!(
            library
                .get_chapter(&file, 1)
                .await
                .unwrap()
                .content
                .contains("原文件")
        );
        assert_eq!(
            library
                .get_file(&file.id)
                .await
                .unwrap()
                .unwrap()
                .content_mode,
            ContentMode::File
        );
        // With a complete cache, readers still see the previous version until commit.
        diesel::update(schema::chapters::table.find((&file.id, 1_i64)))
            .set(schema::chapters::content.eq("旧正文"))
            .execute(&mut library.diesel_db.get().await.unwrap())
            .await
            .unwrap();
        let permits = library.downloads.permits.acquire_many(2).await.unwrap();
        library.rebuild_file_content(&file).await.unwrap();
        let (done, duplicate) = library.downloads.subscribe(CacheKey::File(file.id.clone()));
        assert!(duplicate.is_none());
        assert_eq!(
            library.retry_chapter(&file, 1).await.unwrap().content,
            "旧正文"
        );
        drop(permits);
        done.await.unwrap().unwrap();
        assert!(
            library
                .get_chapter(&file, 1)
                .await
                .unwrap()
                .content
                .contains("原文件")
        );
        library.delete_file(&file.id).await.unwrap();
        library.delete_file(&fixture.id).await.unwrap();
    }

    #[tokio::test]
    async fn declared_bodies_preserve_presence_through_ingestion() {
        let (resources, file, _dir) = download_fixture().await;
        let library = resources.library();
        let content = library
            .plugins()
            .get_content("fixture", "hello-content-2", true)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(content.chapters[1].content, None);
        assert_eq!(content.chapters[2].content.as_deref(), Some(""));
        Library::upsert_chapters(
            &mut library.diesel_db.get().await.unwrap(),
            &file.id,
            &content.chapters,
        )
        .await
        .unwrap();
        let original = library
            .cached_chapter(&file.id, 0)
            .await
            .unwrap()
            .unwrap()
            .content;
        assert!(original.contains("配置驱动"));
        assert!(library.cached_chapter(&file.id, 1).await.unwrap().is_none());
        assert_eq!(
            library
                .cached_chapter(&file.id, 2)
                .await
                .unwrap()
                .unwrap()
                .content,
            ""
        );
        assert_eq!(cached_count(&library, &file).await, 2);

        // A missing declaration keeps an existing body, even an empty one.
        let missing = content
            .chapters
            .iter()
            .map(|chapter| SourceDeclaredChapter {
                title: chapter.title.clone(),
                format: chapter.format.clone(),
                content: None,
            })
            .collect::<Vec<_>>();
        Library::upsert_chapters(
            &mut library.diesel_db.get().await.unwrap(),
            &file.id,
            &missing,
        )
        .await
        .unwrap();
        assert_eq!(
            library
                .cached_chapter(&file.id, 0)
                .await
                .unwrap()
                .unwrap()
                .content,
            original
        );
        assert_eq!(
            library
                .cached_chapter(&file.id, 2)
                .await
                .unwrap()
                .unwrap()
                .content,
            ""
        );

        // Supplied empty, blank and sanitized-away bodies are all stored.
        let supplied = vec![
            SourceDeclaredChapter {
                title: "空章".into(),
                format: "text".into(),
                content: Some("".into()),
            },
            SourceDeclaredChapter {
                title: "空白章".into(),
                format: "text".into(),
                content: Some(" \n\t".into()),
            },
            SourceDeclaredChapter {
                title: "过滤后空章".into(),
                format: "html".into(),
                content: Some("<script>removed</script>".into()),
            },
        ];
        Library::upsert_chapters(
            &mut library.diesel_db.get().await.unwrap(),
            &file.id,
            &supplied,
        )
        .await
        .unwrap();
        assert_eq!(cached_count(&library, &file).await, 3);
        for idx in 0..3 {
            assert_eq!(
                library
                    .cached_chapter(&file.id, idx)
                    .await
                    .unwrap()
                    .unwrap()
                    .content,
                ""
            );
        }
        assert_eq!(library.get_chapter(&file, 0).await.unwrap().content, "");
        library.delete_file(&file.id).await.unwrap();
    }

    #[tokio::test]
    async fn empty_cached_bodies_are_distinct_from_null_placeholders() {
        let (resources, file, _dir) = download_fixture().await;
        let library = resources.library();
        assert!(library.cached_chapter(&file.id, 0).await.unwrap().is_none());
        assert_eq!(cached_count(&library, &file).await, 0);
        for (idx, body) in [(0_i64, ""), (1_i64, " \n\t")] {
            diesel::update(schema::chapters::table.find((&file.id, idx)))
                .set(schema::chapters::content.eq(body))
                .execute(&mut library.diesel_db.get().await.unwrap())
                .await
                .unwrap();
        }
        assert_eq!(cached_count(&library, &file).await, 2);
        // Cache hits return empty content without contacting the source.
        assert_eq!(library.get_chapter(&file, 0).await.unwrap().content, "");
        assert_eq!(
            library.get_chapter(&file, 1).await.unwrap().content,
            " \n\t"
        );
        // Simulate a file download completing after the caller's cache miss.
        // The fixture has no file provider, so a second fetch would fail.
        let mut whole = file.clone();
        whole.content_mode = ContentMode::File;
        whole.chapter_count = 1; // The winning writer expanded the directory to two chapters.
        assert_eq!(
            library.download_missing(&whole, 0).await.unwrap().content,
            ""
        );
        assert_eq!(
            library.download_missing(&whole, 1).await.unwrap().content,
            " \n\t"
        );
        library
            .upsert_placeholder_titles(
                &file.id,
                &["新标题一".into(), "新标题二".into(), "未下载".into()],
            )
            .await
            .unwrap();
        assert_eq!(
            library.get_chapter(&file, 0).await.unwrap().title,
            "第一章 你好，书架"
        );
        assert!(library.cached_chapter(&file.id, 2).await.unwrap().is_none());
        // Lazy declarations cannot replace an already cached empty body with NULL.
        Library::upsert_chapters(
            &mut library.diesel_db.get().await.unwrap(),
            &file.id,
            &[SourceDeclaredChapter {
                title: "空章".into(),
                content: None,
                format: "text".into(),
            }],
        )
        .await
        .unwrap();
        assert_eq!(library.get_chapter(&file, 0).await.unwrap().content, "");
        assert_eq!(cached_count(&library, &file).await, 2);
        diesel::insert_into(schema::chapters::table)
            .values((
                schema::chapters::file_id.eq(&file.id),
                schema::chapters::idx.eq(3_i64),
                schema::chapters::title.eq("空附录"),
                schema::chapters::content.eq(""),
            ))
            .execute(&mut library.diesel_db.get().await.unwrap())
            .await
            .unwrap();
        library.refresh_titles(&file).await.unwrap();
        assert!(library.cached_chapter(&file.id, 2).await.unwrap().is_none());
        assert_eq!(
            library
                .cached_chapter(&file.id, 3)
                .await
                .unwrap()
                .unwrap()
                .content,
            ""
        );
        // Hold every download permit to inspect the live version while the job is queued.
        let permits = library.downloads.permits.acquire_many(2).await.unwrap();
        library.rebuild_file_content(&file).await.unwrap();
        assert_eq!(cached_count(&library, &file).await, 3);
        assert_eq!(library.get_chapter(&file, 0).await.unwrap().content, "");
        drop(permits);
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while library
                .get_chapter(&file, 0)
                .await
                .unwrap()
                .content
                .is_empty()
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(cached_count(&library, &file).await, 2);
        assert!(
            !library
                .get_chapter(&file, 1)
                .await
                .unwrap()
                .content
                .trim()
                .is_empty()
        );
        assert!(library.cached_chapter(&file.id, 3).await.unwrap().is_none());
        library.delete_file(&file.id).await.unwrap();
    }

    #[tokio::test]
    async fn rebuild_joins_a_pending_file_retry_without_waiting_for_its_result() {
        let (resources, mut file, _dir) = download_fixture().await;
        let library = resources.library();
        // The provider has no file. All subscribed readers must see the same failure.
        file.content_mode = ContentMode::File;
        let permits = library.downloads.permits.acquire_many(2).await.unwrap();
        let mut retry = std::pin::pin!(library.download_missing(&file, 0));
        assert!(futures_util::poll!(&mut retry).is_pending());
        let (reader, duplicate) = library.downloads.subscribe(CacheKey::File(file.id.clone()));
        assert!(duplicate.is_none());
        let rebuild = async {
            library.rebuild_file_content(&file).await.unwrap();
            drop(permits);
        };
        let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(retry, rebuild)
        })
        .await
        .expect("rebuild must not wait for the blocked file download");
        assert!(matches!(result, Err(ApiError::NotFound(_))));
        assert_eq!(reader.await.unwrap().unwrap_err(), DownloadError::NotFound);
    }

    #[tokio::test]
    async fn overlapping_rebuilds_reuse_the_queued_directory_and_download() {
        let (resources, file, _dir) = download_fixture().await;
        let library = resources.library();
        let mut unavailable = file.clone();
        unavailable.source = "missing".into();
        assert!(matches!(
            library.rebuild_file_content(&unavailable).await,
            Err(ApiError::NotFound(_))
        ));

        let permits = library.downloads.permits.acquire_many(2).await.unwrap();
        library.rebuild_file_content(&file).await.unwrap();
        // A fresh lookup would fail. A duplicate must return without touching
        // the provider or waiting for the blocked chapter downloads.
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            resources.library().rebuild_file_content(&unavailable),
        )
        .await
        .expect("duplicate rebuild waited for the writer")
        .unwrap();
        assert_eq!(cached_count(&library, &file).await, 0);
        drop(permits);
        await_download(&library, &file.id).await;
        assert_eq!(cached_count(&library, &file).await, 2);
    }

    #[tokio::test]
    async fn missing_late_body_does_not_publish_a_partial_rebuild() {
        let (resources, file, _dir) = download_fixture().await;
        let library = resources.library();
        diesel::update(schema::chapters::table.filter(schema::chapters::file_id.eq(&file.id)))
            .set((
                schema::chapters::title.eq("旧标题"),
                schema::chapters::content.eq("旧正文"),
            ))
            .execute(&mut library.diesel_db.get().await.unwrap())
            .await
            .unwrap();
        // The fixture serves indices 0 and 1 but not 2.
        let directory = (0..3)
            .map(|_| SourceDeclaredChapter {
                title: "新标题".into(),
                content: None,
                format: "text".into(),
            })
            .collect();
        assert!(matches!(
            library.rebuild_chapters(&file, directory).await,
            Err(ApiError::NotFound(_))
        ));
        assert_eq!(
            library
                .get_file(&file.id)
                .await
                .unwrap()
                .unwrap()
                .chapter_count,
            2
        );
        assert_eq!(library.chapter_titles(&file.id).await.unwrap().len(), 2);
        for idx in 0..2 {
            let old = library.get_chapter(&file, idx).await.unwrap();
            assert_eq!(old.title, "旧标题");
            assert_eq!(old.content, "旧正文");
        }
    }

    #[tokio::test]
    async fn cached_reads_bypass_inflight_fetches_and_other_chapters_can_load() {
        let (resources, file, _dir) = download_fixture().await;
        let library = resources.library();
        let key = CacheKey::Chapter(file.id.clone(), 0);
        let (pending, writer) = library.downloads.subscribe(key.clone());
        let (waiting, duplicate) = library.downloads.subscribe(key);
        assert!(duplicate.is_none());
        assert!(matches!(
            library.get_chapter(&file, 0).await,
            Err(ApiError::NotFound(_))
        ));
        let mut reader = {
            let resources = resources.clone();
            let file = file.clone();
            tokio::spawn(async move { resources.library().download_chapter(&file, 0).await })
        };
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), &mut reader)
                .await
                .is_err()
        );
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            // A different missing chapter must not wait for chapter zero.
            assert_eq!(library.download_chapter(&file, 1).await.unwrap().idx, 1);
            diesel::update(schema::chapters::table.find((&file.id, 0_i64)))
                .set(schema::chapters::content.eq("<p>已缓存</p>"))
                .execute(&mut library.diesel_db.get().await.unwrap())
                .await
                .unwrap();
            assert_eq!(
                library.get_chapter(&file, 0).await.unwrap().content,
                "<p>已缓存</p>"
            );
        })
        .await
        .expect("cached reads and different chapters bypass the slow fetch");
        // The waiter must return the delivered content, even if the cache changes.
        let delivered = library.cached_chapter(&file.id, 0).await.unwrap().unwrap();
        diesel::update(schema::chapters::table.find((&file.id, 0_i64)))
            .set(schema::chapters::content.eq(None::<String>))
            .execute(&mut library.diesel_db.get().await.unwrap())
            .await
            .unwrap();
        writer
            .unwrap()
            .publish(Ok(DownloadedContent::Chapter(delivered)));
        pending.await.unwrap().unwrap();
        waiting.await.unwrap().unwrap();
        assert_eq!(reader.await.unwrap().unwrap().content, "<p>已缓存</p>");
        library.delete_file(&file.id).await.unwrap();
        assert!(library.get_file(&file.id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn background_downloads_reuse_cache_and_keep_content_items_independent() {
        let (resources, first, _dir) = download_fixture().await;
        let library = resources.library();
        assert_eq!(first.content_mode, ContentMode::Chapters);
        diesel::update(schema::chapters::table.find((&first.id, 0_i64)))
            .set(schema::chapters::content.eq("<p>保留缓存</p>"))
            .execute(&mut library.diesel_db.get().await.unwrap())
            .await
            .unwrap();
        library
            .plugins()
            .register_fixture("second", "fixture.wasm")
            .await
            .unwrap();
        library
            .plugins()
            .set_config("second", serde_json::json!({"site-name":"示例", "mode":1}))
            .await
            .unwrap();
        let second = Library::attach_plugin_file(
            &mut library.diesel_db.get().await.unwrap(),
            "second",
            None,
            "hello-content-1",
            ContentMode::Chapters,
            &first.book_id,
            "校对版",
        )
        .await
        .unwrap();
        let content = library
            .plugins()
            .get_content("second", "hello-content-1", true)
            .await
            .unwrap()
            .unwrap();
        let second = Library::import_plugin_content(
            &mut library.diesel_db.get().await.unwrap(),
            &second,
            &content,
            None,
        )
        .await
        .unwrap();
        assert_ne!(first.id, second.id);
        assert_eq!(first.book_id, second.book_id);
        library.plugins().rename("second", "新来源").await.unwrap();
        assert_eq!(
            library.get_file(&second.id).await.unwrap().unwrap().label,
            "校对版"
        );
        library.queue_download(&first, DownloadJob::Missing);
        library.queue_download(&first, DownloadJob::Missing);
        library.queue_download(&second, DownloadJob::Missing);
        await_download(&library, &first.id).await;
        await_download(&library, &second.id).await;
        assert_eq!(cached_count(&library, &first).await, 2);
        assert_eq!(cached_count(&library, &second).await, 2);
        assert_eq!(
            library.get_chapter(&first, 0).await.unwrap().content,
            "<p>保留缓存</p>"
        );
        let alternate = library.get_chapter(&second, 0).await.unwrap().content;
        assert!(alternate.contains("alt"));
        library.rebuild_file_content(&second).await.unwrap();
        await_download(&library, &second.id).await;
        assert_eq!(cached_count(&library, &second).await, 2);
        library.delete_file(&first.id).await.unwrap();
        assert!(library.get_file(&first.id).await.unwrap().is_none());
        assert_eq!(
            library.get_chapter(&second, 0).await.unwrap().content,
            alternate
        );
    }

    #[tokio::test]
    async fn completed_guest_calls_cannot_create_references_after_unregistration() {
        let (resources, file, _dir) = download_fixture().await;
        let library = resources.library();
        let plugins = library.plugins();
        let source = plugins.register("fixture.wasm", None).await.unwrap().id;
        let entry = plugins.get_book(&source, "hello-1").await.unwrap().unwrap();
        let book = SourceBook::try_from(entry).unwrap();
        let content = plugins
            .get_content(&source, "hello-1", true)
            .await
            .unwrap()
            .unwrap();
        let mut importer = library.diesel_db.get().await.unwrap();
        // Delete through another connection, leaving the in-process registry stale.
        diesel::delete(schema::sources::table.find(&source))
            .execute(&mut library.diesel_db.get().await.unwrap())
            .await
            .unwrap();
        assert!(
            Library::resolve_plugin_metadata(&mut importer, &source, None, &book)
                .await
                .is_err()
        );
        assert!(
            Library::attach_plugin_file(
                &mut importer,
                &source,
                None,
                &content.id,
                content.mode,
                &file.book_id,
                ""
            )
            .await
            .is_err()
        );

        use diesel::dsl::exists;
        let references = diesel::select((
            exists(schema::books::table.filter(schema::books::meta_source.eq(&source))),
            exists(schema::book_files::table.filter(schema::book_files::source.eq(&source))),
        ))
        .get_result::<(bool, bool)>(&mut importer)
        .await
        .unwrap();
        assert_eq!(references, (false, false));
    }

    #[tokio::test]
    async fn explicit_series_groups_books_by_instance_and_opaque_series_id() {
        let (resources, _dir) = plugin_fixture().await;
        let db = &resources.db;
        let library = resources.library();
        for id in ["source-a", "source-b"] {
            library
                .plugins()
                .register_fixture(id, "fixture.wasm")
                .await
                .unwrap();
        }
        let mut book = SourceBook {
            id: "opaque-volume-alpha".into(),
            title: "第一卷".into(),
            authors: vec![],
            description: None,
            cover_url: None,
            ext: None,
            series: Some(SourceSeries {
                id: "opaque-series".into(),
                title: "系列".into(),
                authors: vec![],
                description: None,
                cover_url: None,
                ext: None,
            }),
            volume_no: 1,
        };
        let first = Library::resolve_plugin_metadata(
            &mut library.diesel_db.get().await.unwrap(),
            "source-a",
            None,
            &book,
        )
        .await
        .unwrap();
        book.id = "opaque-volume-beta".into();
        book.title = "第二卷".into();
        book.volume_no = 2;
        let second = Library::resolve_plugin_metadata(
            &mut library.diesel_db.get().await.unwrap(),
            "source-a",
            None,
            &book,
        )
        .await
        .unwrap();
        let other = Library::resolve_plugin_metadata(
            &mut library.diesel_db.get().await.unwrap(),
            "source-b",
            None,
            &book,
        )
        .await
        .unwrap();
        let first = library.get_book(&first).await.unwrap().unwrap();
        let second = library.get_book(&second).await.unwrap().unwrap();
        let other = library.get_book(&other).await.unwrap().unwrap();
        assert_ne!(first.id, second.id);
        assert_eq!(first.series_id, second.series_id);
        assert_ne!(first.series_id, other.series_id);
        assert_ne!(first.id, "opaque-volume-alpha");
        assert_eq!(second.volume_no, 2);
        let count: i64 = schema::book_files::table
            .filter(schema::book_files::book_id.eq(&second.id))
            .count()
            .get_result(&mut db.get().await.unwrap())
            .await
            .unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn chapter_linear_migration_preserves_legacy_rows_and_auxiliary_flags() {
        use diesel_async::SimpleAsyncConnection as _;
        let dir = tempdir("mandara-linear-test-");
        let db = crate::db::connect_diesel(&dir.path().join("test.db")).unwrap();
        let mut conn = db.get().await.unwrap();
        conn.batch_execute("CREATE TABLE chapters (file_id TEXT NOT NULL, idx INTEGER NOT NULL, title TEXT NOT NULL, content TEXT NOT NULL, PRIMARY KEY(file_id,idx)); INSERT INTO chapters VALUES ('f',0,'正文','<p>正文</p>');").await.unwrap();
        conn.batch_execute(include_str!("../../migrations/0015_chapter_linear.sql"))
            .await
            .unwrap();
        diesel::insert_into(schema::chapters::table)
            .values((
                schema::chapters::file_id.eq("f"),
                schema::chapters::idx.eq(1_i64),
                schema::chapters::title.eq("注释"),
                schema::chapters::content.eq("<p>注释</p>"),
                schema::chapters::linear.eq(false),
            ))
            .execute(&mut conn)
            .await
            .unwrap();
        let metas: Vec<ChapterMeta> = schema::chapters::table
            .order(schema::chapters::idx.asc())
            .select(CHAPTER_META_COLUMNS)
            .load(&mut conn)
            .await
            .unwrap();
        assert!(metas[0].linear);
        assert!(!metas[1].linear);
        assert_eq!(metas[0].title, "正文");
        assert!(
            conn.batch_execute("UPDATE chapters SET linear=2 WHERE idx=1")
                .await
                .is_err()
        );
        drop(conn);
        drop(db);
    }

    #[tokio::test]
    async fn ingest_stores_images_and_rewrites_placeholders() {
        let dir = tempdir("mandara-ingest-test-");
        let path = dir.path().join("t.db");
        crate::db::run_migrations(&path).await.unwrap();
        let db = crate::db::connect_diesel(&path).unwrap();

        // The first image has a readable PNG header with width 0 and height 1.
        // It is referenced twice and deduplicated by id.
        let img_a = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\0\0\0\0\x01".to_vec();
        let img_b = vec![9u8, 8, 7];
        let mut parsed = ParsedBook {
            title: "t".into(),
            authors: vec![],
            description: None,
            cover_url: None,
            cover: None,
            images: vec![
                ParsedImage {
                    bytes: img_a.clone(),
                    mime: "image/png".into(),
                },
                ParsedImage {
                    bytes: img_b,
                    mime: "image/jpeg".into(),
                },
            ],
            ext: Default::default(),
            chapters: vec![mandara_formats::ParsedChapter {
                linear: true,
                title: "c0".into(),
                content: "<p><img src=\"image:1\"/></p><figure><img src=\"image:0\"/></figure>\
                     <p><img src=\"image:0\"/></p>"
                    .into(),
            }],
            toc: vec![],
        };
        let images = DbImageStore::new(db.clone(), BlobStore::new(dir.path().join("files")));
        store_parsed_images(&images, &mut parsed).await.unwrap();

        // Both placeholders rewritten to the canonical reference form.
        let content = &parsed.chapters[0].content;
        assert!(!content.contains("src=\"image:"));
        assert_eq!(content.matches("/api/images/").count(), 3);

        // Rows + bytes stored, deduped by content (two ids total).
        use diesel_async::RunQueryDsl as _;
        let rows: Vec<(String, String, i64)> = schema::images::table
            .order(schema::images::id.asc())
            .select((
                schema::images::id,
                schema::images::mime,
                schema::images::size,
            ))
            .load(&mut db.get().await.unwrap())
            .await
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|(_, _, size)| *size > 0));
        for row in &rows {
            let id = row.0.parse().unwrap();
            let (bytes, mime) = images.get(&id).await.unwrap().unwrap();
            assert_eq!(mime, row.1);
            assert_eq!(i64::try_from(bytes.len()).unwrap(), row.2);
        }
        let id_a = sha256_digest(&img_a);
        assert!(content.contains(&format!("/api/images/{id_a}\" width=\"0\" height=\"1\"")));
        let dimensions: (Option<i64>, Option<i64>) = schema::images::table
            .find(id_a.as_str())
            .select((schema::images::width, schema::images::height))
            .first(&mut db.get().await.unwrap())
            .await
            .unwrap();
        assert_eq!(dimensions, (Some(0), Some(1)));

        // Orphaned bytes are not an image without their stored metadata.
        diesel::delete(schema::images::table.find(id_a.as_str()))
            .execute(&mut db.get().await.unwrap())
            .await
            .unwrap();
        assert!(images.get(&id_a).await.unwrap().is_none());
    }
}
