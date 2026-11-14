//! Shared content loading: no metadata catalog, HTTP state, or task ownership.

use super::{
    files::{FileStorage, detect_format},
    images::{ingest_parsed_book, with_stored_dims, with_stored_dims_many},
    plugins::PluginService,
};
use crate::{
    db::DieselDb,
    error::ApiError,
    rows::ChapterRow,
    schema,
    writes::{ChapterIndex, FileChapterCount},
};
use anyhow::Context as _;
use diesel::{ExpressionMethods as _, OptionalExtension as _, QueryDsl as _};
use diesel_async::RunQueryDsl as _;
use mandara_core::model::{Chapter, FileMeta};
use mandara_core::source::SourceBookFile;
use tracing::info;

pub(super) struct Content<'a> {
    db: &'a DieselDb,
    plugins: PluginService<'a>,
    files: &'a FileStorage,
}

impl<'a> Content<'a> {
    pub fn new(db: &'a DieselDb, plugins: PluginService<'a>, files: &'a FileStorage) -> Self {
        Self { db, plugins, files }
    }

    /// Store parsed plugin content using the same original/cache path for
    /// acquisition and reads. Metadata provenance is never changed here.
    pub(super) async fn materialize_file_mode(
        &self,
        file: &FileMeta,
        book_file: &SourceBookFile,
        mut parsed: mandara_formats::ParsedBook,
    ) -> Result<(FileMeta, Vec<Chapter>), ApiError> {
        let chapter_count =
            u32::try_from(parsed.chapters.len()).context("too many parsed chapters")?;
        ingest_parsed_book(self.db, self.files, &mut parsed).await?;
        let file_id = &file.id;
        let source = &file.source;
        let book_id = &file.book_id;
        let format = detect_format(&book_file.filename);
        let toc_json = serde_json::to_string(&parsed.toc).unwrap_or_else(|_| "[]".into());
        let label = format!("{source} 下载");
        // Cache the fetched bytes as the file's original: the source may
        // disappear later; download/reparse should not depend on it.
        let original = self
            .files
            .store_original(file_id, format.as_ref(), &book_file.bytes)
            .await?;

        // Rewrite the virtual row into a stored file: self-contained
        // (no content indirection), real format/toc/chapter count.
        diesel::update(schema::book_files::table.find(file_id))
            .set((
                schema::book_files::format.eq(format),
                schema::book_files::label.eq(&label),
                schema::book_files::toc.eq(toc_json),
                FileChapterCount { chapter_count },
                schema::book_files::orig_ext.eq(&original.ext),
                schema::book_files::orig_sha256.eq(&original.sha256),
                schema::book_files::orig_size.eq(i64::try_from(original.size)
                    .context("original size exceeds SQLite integer range")?),
            ))
            .execute(&mut self.db.get().await?)
            .await?;
        diesel::delete(schema::chapters::table.filter(schema::chapters::file_id.eq(file_id)))
            .execute(&mut self.db.get().await?)
            .await?;
        {
            let mut conn = self.db.get().await?;
            for (idx, chapter) in (0..chapter_count).zip(&parsed.chapters) {
                diesel::insert_into(schema::chapters::table)
                    .values((
                        schema::chapters::file_id.eq(file_id),
                        ChapterIndex { idx },
                        schema::chapters::title.eq(&chapter.title),
                        schema::chapters::content.eq(&chapter.content),
                        schema::chapters::linear.eq(chapter.linear),
                    ))
                    .execute(&mut conn)
                    .await?;
            }
        }
        info!(
            source = %source,
            book = %book_id,
            file = %file_id,
            format = %format,
            chapters = parsed.chapters.len(),
            "plugin book materialized in file mode (upload parser)"
        );

        let mut file = file.clone();
        file.format = format;
        file.label = label;
        file.chapter_count = chapter_count;
        file.original = Some(original);
        let chapters = (0..chapter_count)
            .zip(parsed.chapters)
            .map(|(idx, chapter)| Chapter {
                idx,
                title: chapter.title,
                content: chapter.content,
            })
            .collect();
        Ok((file, chapters))
    }

    /// Only provider I/O differs; parsing, caching and delivery are shared.
    pub(super) async fn source_book_file(
        &self,
        file: &FileMeta,
    ) -> Result<SourceBookFile, ApiError> {
        if file.source == "local" {
            let (bytes, ext) = self
                .files
                .get_original(file)
                .await?
                .ok_or_else(|| ApiError::not_found("book file"))?;
            return Ok(SourceBookFile {
                filename: format!("{}.{}", file.id, ext),
                mime: String::new(),
                bytes,
            });
        }
        self.plugins
            .get_book_file(&file.source, &file.external_id)
            .await?
            .ok_or_else(|| ApiError::not_found("book file"))
    }

    pub(super) async fn load_book_file(
        &self,
        file: &FileMeta,
    ) -> Result<super::downloads::DownloadedContent, ApiError> {
        use super::downloads::DownloadedContent;
        let id = &file.id;
        // A writer may have completed between the caller's cache miss and registration.
        let mut cached = schema::chapters::table
            .filter(schema::chapters::file_id.eq(id))
            .order(schema::chapters::idx.asc())
            .select((
                schema::chapters::idx,
                schema::chapters::title,
                schema::chapters::content,
            ))
            .load::<ChapterRow>(&mut self.db.get().await?)
            .await?
            .into_iter()
            .filter_map(Option::<Chapter>::from)
            .collect::<Vec<_>>();
        if file.chapter_count != 0 && cached.len() == file.chapter_count as usize {
            with_stored_dims_many(self.db, &mut cached).await;
            return Ok(DownloadedContent::Book(cached.into()));
        }
        let book_file = self.source_book_file(file).await?;
        let parsed = match mandara_formats::parse(&book_file.bytes, &book_file.filename) {
            Ok(parsed) => parsed,
            Err(error) => {
                return Err(ApiError::internal(error));
            }
        };
        let (_, chapters) = self.materialize_file_mode(file, &book_file, parsed).await?;
        Ok(DownloadedContent::Book(chapters.into()))
    }

    pub(super) async fn cached_chapter(
        &self,
        file_id: &str,
        idx: u32,
    ) -> Result<Option<Chapter>, ApiError> {
        let row: Option<ChapterRow> = schema::chapters::table
            .find((file_id, i64::from(idx)))
            .select((
                schema::chapters::idx,
                schema::chapters::title,
                schema::chapters::content,
            ))
            .first(&mut self.db.get().await?)
            .await
            .optional()?;

        if let Some(mut model) = row.and_then(Option::<Chapter>::from) {
            // Best-effort width/height on stored img tags (chapters
            // materialized before the dimensions existed lack them;
            // without them every image load re-anchors the view).
            model.content = with_stored_dims(self.db, &model.content).await;
            return Ok(Some(model));
        }

        Ok(None)
    }

    pub(super) async fn load_chapter(
        &self,
        file: &FileMeta,
        idx: u32,
    ) -> Result<super::downloads::DownloadedContent, ApiError> {
        if let Some(chapter) = self.cached_chapter(&file.id, idx).await? {
            return Ok(super::downloads::DownloadedContent::Chapter(chapter));
        }
        let (source_id, external_id) = (file.source.as_str(), file.external_id.as_str());

        // Chapter mode (acquisition or explicit refresh pulls from the content source).
        // Plugin indices are book-local. Plugin text is
        // normalized to canonical HTML at the ingest boundary (including
        // the illustration conventions; see mandara_formats::htmlize).
        let Some(chapter) = self
            .plugins
            .get_chapter(source_id, external_id, idx)
            .await?
        else {
            return Err(ApiError::not_found("chapter"));
        };
        let content = with_stored_dims(
            self.db,
            &mandara_formats::htmlize::plugin_to_html(&chapter.format, &chapter.content),
        )
        .await;
        diesel::insert_into(schema::chapters::table)
            .values((
                schema::chapters::file_id.eq(&file.id),
                ChapterIndex { idx },
                schema::chapters::title.eq(&chapter.title),
                schema::chapters::content.eq(&content),
            ))
            .on_conflict((schema::chapters::file_id, schema::chapters::idx))
            .do_update()
            .set((
                schema::chapters::title.eq(diesel::upsert::excluded(schema::chapters::title)),
                schema::chapters::linear.eq(diesel::upsert::excluded(schema::chapters::linear)),
                schema::chapters::content.eq(diesel::upsert::excluded(schema::chapters::content)),
            ))
            .execute(&mut self.db.get().await?)
            .await?;
        Ok(super::downloads::DownloadedContent::Chapter(Chapter {
            idx,
            title: chapter.title,
            content,
        }))
    }
}
