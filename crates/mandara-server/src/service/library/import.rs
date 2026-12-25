//! Prepare all provider I/O and parsing before taking the SQLite writer lock.
//! Only explicit refresh may replace an existing book's catalog fields.

use super::*;
use crate::schema::{books, series};

#[cfg(test)]
mod tests;

struct PreparedImport<'a> {
    metadata: PreparedMetadata<'a>,
    editions: Vec<PreparedEdition<'a>>,
}

struct PreparedEdition<'a> {
    label: String,
    content: PreparedContent<'a>,
}

enum PreparedContent<'a> {
    Upload(PreparedFile),
    Plugin {
        source: &'a str,
        declaration: SourceDeclaredContent,
        file: Option<PreparedFile>,
    },
}

struct PreparedMetadata<'a> {
    fields: BookFields,
    cover: Option<(String, String)>,
    catalog: Option<CatalogBook<'a>>,
}

struct CatalogBook<'a> {
    source: &'a str,
    book_id: String,
    series: Option<SourceSeries>,
    volume_no: u32,
}

/// Complete manual or resolved metadata. Refresh replaces these fields wholesale,
/// including nullable fields, but never local cover bytes or provenance.
#[derive(serde::Deserialize, diesel::Insertable, diesel::AsChangeset)]
#[serde(deny_unknown_fields)]
#[diesel(table_name = books, treat_none_as_null = true)]
pub struct BookFields {
    title: NonBlankString,
    #[serde(default)]
    authors: Authors,
    #[serde(default, deserialize_with = "present")]
    description: Option<String>,
    #[serde(default, deserialize_with = "present")]
    cover_url: Option<String>,
    #[serde(default)]
    ext: BookExt,
}

impl BookFields {
    fn from_source(
        title: String,
        authors: Vec<String>,
        description: Option<String>,
        cover_url: Option<String>,
        mut ext: BookExt,
        overrides: MetadataOverrides,
    ) -> Result<Self, ApiError> {
        // A valid override can supply a missing source title.
        let title = match overrides.title {
            Some(title) => title,
            None => NonBlankString::try_from(title).map_err(ApiError::invalid_input)?,
        };
        if let Some(fields) = overrides.ext {
            ext.apply_override(&fields);
        }
        Ok(Self {
            title,
            authors: Authors(overrides.authors.unwrap_or(authors)),
            description: overrides.description.or(description),
            cover_url: overrides.cover_url.or(cover_url),
            ext,
        })
    }
}

impl<'a> PreparedMetadata<'a> {
    fn plugin(
        source: &'a str,
        book: SourceBook,
        overrides: MetadataOverrides,
    ) -> Result<Self, ApiError> {
        Ok(Self {
            fields: BookFields::from_source(
                book.title,
                book.authors,
                book.description,
                book.cover_url,
                book.ext,
                overrides,
            )?,
            cover: None,
            catalog: Some(CatalogBook {
                source,
                book_id: book.id,
                series: book.series,
                volume_no: book.volume_no,
            }),
        })
    }

    async fn assignment(
        &self,
        conn: &mut DbConnection,
        id: &str,
        resolved_parent: Option<&SeriesMeta>,
    ) -> Result<(Option<String>, BookVolume), ApiError> {
        let Some(CatalogBook {
            source,
            series: Some(parent),
            volume_no,
            ..
        }) = &self.catalog
        else {
            return Ok((None, BookVolume { volume_no: 0 }));
        };
        let series_id = match resolved_parent {
            Some(series) => series.id.clone(),
            None => {
                Library::resolve_plugin_series(conn, source, parent)
                    .await?
                    .id
            }
        };
        let volume_no = Library::resolve_volume(conn, id, &series_id, Some(*volume_no)).await?;
        Ok((Some(series_id), BookVolume { volume_no }))
    }

    /// Use the same deterministic target for file preflight and the final write.
    async fn existing_id(&self, conn: &mut DbConnection) -> Result<Option<String>, ApiError> {
        let Some(book) = &self.catalog else {
            return Ok(None);
        };
        Ok(books::table
            .filter(books::meta_source.eq(book.source))
            .filter(books::meta_external_id.eq(&book.book_id))
            .select(books::id)
            .order((books::created_at.asc(), books::id.asc()))
            .first(conn)
            .await
            .optional()?)
    }

    /// Must run under BEGIN IMMEDIATE: book provenance is indexed, not unique.
    /// Check before resolving the parent so reuse cannot create a new association
    /// (or even an unused series) after a reader has edited the book.
    async fn create_or_reuse(
        &self,
        conn: &mut DbConnection,
        resolved_parent: Option<&SeriesMeta>,
    ) -> Result<String, ApiError> {
        if let Some(id) = self.existing_id(conn).await? {
            return Ok(id);
        }
        let source = self.catalog.as_ref().map(|book| book.source);
        let external_id = self.catalog.as_ref().map(|book| book.book_id.as_str());
        let id = uuid::Uuid::new_v4().simple().to_string();
        let (series_id, volume) = self.assignment(conn, &id, resolved_parent).await?;
        diesel::insert_into(books::table)
            .values((
                books::created_at.eq(chrono::Utc::now()),
                books::id.eq(&id),
                &self.fields,
                books::cover_sha256.eq(self.cover.as_ref().map(|(digest, _)| digest)),
                books::cover_mime.eq(self.cover.as_ref().map(|(_, mime)| mime)),
                books::meta_source.eq(source),
                books::meta_external_id.eq(external_id),
                books::series_id.eq(series_id),
                volume,
            ))
            .execute(conn)
            .await?;
        Ok(id)
    }
}

impl Library<'_> {
    async fn prepare_import<'a>(
        &self,
        request: ImportBook<'a>,
    ) -> Result<PreparedImport<'a>, ApiError> {
        let mut editions = Vec::new();
        let metadata = match request {
            ImportBook::Manual(fields) => PreparedMetadata {
                fields,
                cover: None,
                catalog: None,
            },
            ImportBook::File {
                bytes,
                filename,
                overrides,
                edition,
            } => {
                let mut parsed = mandara_formats::parse(bytes, filename)?;
                let fields = BookFields::from_source(
                    std::mem::take(&mut parsed.title),
                    std::mem::take(&mut parsed.authors),
                    parsed.description.take(),
                    parsed.cover_url.take(),
                    std::mem::take(&mut parsed.ext),
                    overrides,
                )?;
                let cover = match parsed.cover.take() {
                    Some(cover) => Some((
                        self.blobs.put(&cover.bytes).await?.into_string(),
                        cover.mime,
                    )),
                    None => None,
                };
                // Do not register chapter images or retain the original for a
                // metadata-only import. Otherwise reuse this exact parse.
                if let Some(label) = edition {
                    let file = self.prepare_parsed_file(parsed, bytes, filename).await?;
                    editions.push(PreparedEdition {
                        label,
                        content: PreparedContent::Upload(file),
                    });
                }
                PreparedMetadata {
                    fields,
                    cover,
                    catalog: None,
                }
            }
            ImportBook::Plugin {
                source,
                book_id,
                overrides,
                selected_contents,
            } => {
                let source = source.as_str();
                let book_id = book_id.as_str();
                let book = self
                    .plugins()
                    .get_book(source, book_id)
                    .await?
                    .ok_or_else(|| {
                        ApiError::bad_request(format!("plugin does not offer book `{book_id}`"))
                    })?;
                let metadata =
                    PreparedMetadata::plugin(source, SourceBook::try_from(book)?, overrides)?;
                let target = if selected_contents.is_empty() {
                    None
                } else {
                    let mut conn = self.diesel_db.get().await?;
                    metadata.existing_id(&mut conn).await?
                };
                let mut seen = HashSet::new();
                for SelectedContent { content_id, label } in selected_contents {
                    let declaration = self.declare_content(source, content_id.as_str()).await?;
                    // Validate every supplied ID, but prepare a canonical file only once.
                    if seen.insert(declaration.id.clone()) {
                        let content = self
                            .prepare_plugin_content(target.as_deref(), source, declaration)
                            .await?;
                        editions.push(PreparedEdition { label, content });
                    }
                }
                metadata
            }
        };
        Ok(PreparedImport { metadata, editions })
    }

    async fn declare_content(
        &self,
        source: &str,
        content_id: &str,
    ) -> Result<SourceDeclaredContent, ApiError> {
        self.plugins()
            .get_content(source, content_id, true)
            .await?
            .ok_or_else(|| ApiError::not_found("content"))
    }

    async fn prepare_plugin_content<'a>(
        &self,
        book_id: Option<&str>,
        source: &'a str,
        declaration: SourceDeclaredContent,
    ) -> Result<PreparedContent<'a>, ApiError> {
        // This read only decides whether to fetch bytes. The writer rechecks
        // the canonical identity and mode against the final local target.
        let needs_download = match (declaration.mode, book_id) {
            (ContentMode::Chapters, _) => false,
            (ContentMode::File, None) => true,
            (ContentMode::File, Some(id)) => {
                let mut conn = self.diesel_db.get().await?;
                Self::plugin_file(&mut conn, source, &declaration.id, id)
                    .await?
                    .is_none()
            }
        };
        let file = if needs_download {
            let file = self
                .plugins()
                .get_book_file(source, &declaration.id)
                .await?
                .ok_or_else(|| ApiError::not_found("book file"))?;
            Some(self.prepare_file(&file.bytes, &file.filename).await?)
        } else {
            None
        };
        Ok(PreparedContent::Plugin {
            source,
            declaration,
            file,
        })
    }

    pub async fn import_book(&self, request: ImportBook<'_>) -> Result<BookEntry, ApiError> {
        let prepared = self.prepare_import(request).await?;
        self.commit_import(prepared).await
    }

    async fn commit_import(&self, prepared: PreparedImport<'_>) -> Result<BookEntry, ApiError> {
        let (entry, pending) = self
            .diesel_db
            .get()
            .await?
            .immediate_transaction::<_, ApiError, _>(async |conn| {
                let id = prepared.metadata.create_or_reuse(conn, None).await?;
                let mut pending = Vec::new();
                for edition in &prepared.editions {
                    let file =
                        Self::attach_prepared(conn, &id, &edition.content, &edition.label).await?;
                    if file.content_mode == ContentMode::Chapters {
                        pending.push(file);
                    }
                }
                Ok((Self::book_entry(conn, &id).await?, pending))
            })
            .await?;
        for file in pending {
            self.queue_download(&file, DownloadJob::Missing);
        }
        Ok(entry)
    }

    pub async fn attach_content(
        &self,
        book_id: &str,
        content: AttachContent<'_>,
        label: &str,
    ) -> Result<FileMeta, ApiError> {
        self.ensure_book_exists(book_id).await?;
        let prepared = match content {
            AttachContent::File { bytes, filename } => {
                PreparedContent::Upload(self.prepare_file(bytes, filename).await?)
            }
            AttachContent::Plugin { source, content_id } => {
                let source = source.as_str();
                let declaration = self.declare_content(source, content_id.as_str()).await?;
                self.prepare_plugin_content(Some(book_id), source, declaration)
                    .await?
            }
        };
        let file = self
            .diesel_db
            .get()
            .await?
            .immediate_transaction(async |conn| {
                // The target might have disappeared during provider I/O.
                Self::check_book_exists(conn, book_id).await?;
                Self::attach_prepared(conn, book_id, &prepared, label).await
            })
            .await?;
        if file.content_mode == ContentMode::Chapters {
            self.queue_download(&file, DownloadJob::Missing);
        }
        Ok(file)
    }

    async fn attach_prepared(
        conn: &mut DbConnection,
        book_id: &str,
        content: &PreparedContent<'_>,
        label: &str,
    ) -> Result<FileMeta, ApiError> {
        let label = label.trim();
        match content {
            PreparedContent::Upload(file) => {
                Self::store_local_file(conn, file, book_id, label).await
            }
            PreparedContent::Plugin {
                source,
                declaration,
                file,
            } => {
                Self::attach_plugin_file(conn, source, declaration, file.as_ref(), book_id, label)
                    .await
            }
        }
    }

    /// Refresh exactly the recorded local book. Reusing its parent does not
    /// grant permission to overwrite the series or rebuild any edition.
    pub async fn refresh_book(&self, book_id: &str) -> Result<BookMeta, ApiError> {
        let (source, external_id) = books::table
            .find(book_id)
            .select((books::meta_source, books::meta_external_id))
            .first::<(Option<String>, Option<String>)>(&mut self.diesel_db.get().await?)
            .await
            .optional()?
            .ok_or_else(|| ApiError::not_found("book"))?;
        let (source, external_id) = source
            .zip(external_id)
            .ok_or_else(|| ApiError::bad_request("book has no plugin metadata source"))?;
        let book = self
            .plugins()
            .get_book(&source, &external_id)
            .await?
            .ok_or_else(|| ApiError::not_found("plugin book"))?;
        let metadata = PreparedMetadata::plugin(
            &source,
            SourceBook::try_from(book)?,
            MetadataOverrides::default(),
        )?;
        self.diesel_db
            .get()
            .await?
            .immediate_transaction(async |conn| {
                let (series_id, volume) = metadata.assignment(conn, book_id, None).await?;
                let updated = diesel::update(books::table.find(book_id))
                    .set((&metadata.fields, books::series_id.eq(series_id), volume))
                    .execute(conn)
                    .await?;
                if updated == 0 {
                    return Err(ApiError::not_found("book"));
                }
                Self::book_by_id(conn, book_id)
                    .await?
                    .ok_or_else(|| ApiError::not_found("book"))
            })
            .await
    }

    pub async fn import_plugin_series(
        &self,
        source: &str,
        series_id: &str,
        book_ids: &[String],
    ) -> Result<(SeriesMeta, Vec<ImportedMember>), ApiError> {
        if series_id.trim().is_empty() {
            return Err(ApiError::bad_request("series ID must not be empty"));
        }
        let result = self
            .plugins()
            .get_series(source, series_id)
            .await?
            .ok_or_else(|| ApiError::not_found("plugin series"))?;
        let series = SourceSeries::try_from(result.series)?;
        let mut members: HashSet<_> = result.books.into_iter().map(|book| book.id).collect();
        let mut selected = Vec::with_capacity(book_ids.len());
        // Resolve in request order: guest calls can change plugin state.
        for id in book_ids {
            if !members.remove(id) {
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
            if book.id != *id || book.series.as_ref().map(|s| &s.id) != Some(&series.id) {
                return Err(ApiError::bad_request(
                    "member book does not belong to the selected series",
                ));
            }
            let metadata = PreparedMetadata::plugin(source, book, MetadataOverrides::default())?;
            selected.push((id.as_str(), metadata));
        }
        self.commit_series(source, &series, &selected).await
    }

    async fn commit_series(
        &self,
        source: &str,
        series: &SourceSeries,
        selected: &[(&str, PreparedMetadata<'_>)],
    ) -> Result<(SeriesMeta, Vec<ImportedMember>), ApiError> {
        self.diesel_db
            .get()
            .await?
            .immediate_transaction(async |conn| {
                let series = Self::resolve_plugin_series(conn, source, series).await?;
                let mut members = Vec::with_capacity(selected.len());
                for (external_id, metadata) in selected {
                    let book_id = metadata.create_or_reuse(conn, Some(&series)).await?;
                    members.push(ImportedMember {
                        external_id: (*external_id).to_owned(),
                        book_id,
                    });
                }
                Ok((series, members))
            })
            .await
    }

    /// Called under the writer lock. The explicit series result takes precedence
    /// over a member's embedded parent when first importing an entire series.
    async fn resolve_plugin_series(
        conn: &mut DbConnection,
        source: &str,
        parent: &SourceSeries,
    ) -> Result<SeriesMeta, ApiError> {
        if let Some(saved) = series::table
            .filter(series::meta_source.eq(source))
            .filter(series::meta_external_id.eq(&parent.id))
            .select(SERIES_COLUMNS)
            .first(conn)
            .await
            .optional()?
        {
            return Ok(saved);
        }
        let id = uuid::Uuid::new_v4().simple().to_string();
        diesel::insert_into(series::table)
            .values((
                series::created_at.eq(chrono::Utc::now()),
                series::id.eq(&id),
                series::title.eq(&parent.title),
                series::authors.eq(Authors(parent.authors.clone())),
                series::description.eq(&parent.description),
                series::cover_url.eq(&parent.cover_url),
                series::ext.eq(&parent.ext),
                series::meta_source.eq(source),
                series::meta_external_id.eq(&parent.id),
            ))
            .execute(conn)
            .await?;
        Ok(series::table
            .find(id)
            .select(SERIES_COLUMNS)
            .first(conn)
            .await?)
    }
}
