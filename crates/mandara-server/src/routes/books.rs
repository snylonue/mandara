//! Book metadata endpoints: catalog, upload (attach / auto / manual
//! metadata), metadata edit, refresh-from-plugin, deletion, and attaching
//! files to an existing metadata entry.

use axum::Json;
use axum::extract::{Multipart, Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use serde::{Deserialize, Serialize};

use mandara_core::BookExt;
use mandara_core::model::{BookMeta, Visibility};

use crate::error::ApiError;
use crate::extractors::AuthenticatedUser;
use crate::routes::series::SeriesBrief;
use crate::routes::{ListParams, St};
use crate::service::library::{AcquireContent, AcquireMetadata, BookEntry, MetadataOverrides};

/// Response of acquiring one volume book (`POST /api/books`), including
/// its parent series when present. `books` contains exactly one entry.
#[derive(Serialize)]
pub struct AcquireResult {
    pub series: Option<SeriesBrief>,
    pub books: Vec<BookEntry>,
}

fn parse_visibility(value: Option<&str>, default: Visibility) -> Result<Visibility, ApiError> {
    match value {
        None => Ok(default),
        Some("public") => Ok(Visibility::Public),
        Some("private") => Ok(Visibility::Private),
        Some(other) => Err(ApiError::bad_request(format!(
            "visibility must be 'public' or 'private', got `{other}`"
        ))),
    }
}

/// Metadata fields of an addition form, besides the content itself.
///
/// The unified acquisition model (获取书籍 → 添加元数据): the *content*
/// comes either from an uploaded `file` or from a plugin source
/// (`plugin_source` + `plugin_book_id`); the *metadata* is attached via
/// `book_id` (existing entry), taken from a plugin catalog
/// (`meta_plugin_source` + `meta_plugin_book_id`, or the bare
/// `plugin_source` when no plugin content was named), or generated
/// automatically (parsed/identified). The two sources are independent:
/// metadata may come from plugin A while the content comes from plugin
/// B. `title`/`authors`/`description`/`cover_url` override the produced
/// metadata (never applied when attaching).
#[derive(Default)]
struct UploadFields {
    book_id: Option<String>,
    plugin_source: Option<String>,
    plugin_book_id: Option<String>,
    /// Metadata source (a different plugin than the content source is
    /// fine). When absent, the metadata resolves automatically unless
    /// `plugin_source` named no content either (then it *is* the
    /// metadata source — the self-describing single-plugin form).
    meta_plugin_source: Option<String>,
    meta_plugin_book_id: Option<String>,
    title: Option<String>,
    authors: Option<Vec<String>>,
    description: Option<String>,
    cover_url: Option<String>,
    /// Extended metadata (JSON object; ISBN/publisher/…, see
    /// `BookExt`). Overrides the parsed/plugin value per-key.
    ext: Option<serde_json::Value>,
    /// Metadata-only addition: create the entry without any content
    /// (`AcquireContent::None`); `plugin_source` + `plugin_book_id` then
    /// name the metadata source, manual fields describe it directly.
    metadata_only: bool,
}

/// The fully resolved acquisition request: content source and metadata
/// source as a single product type. Constructed from the parsed fields
/// right after parsing — the two axes are resolved there, so illegal
/// field combinations are rejected at construction rather than by later
/// hand-rolled mode functions.
///
/// Borrows from the field/file/override buffers it is built from, so it
/// lives in the handler scope that owns them.
struct AcquisitionRequest<'a> {
    content: AcquireContent<'a>,
    metadata: AcquireMetadata<'a>,
    visibility: Visibility,
    label: String,
}

impl<'a> AcquisitionRequest<'a> {
    /// Resolve the parsed fields into the orthogonal content/metadata modes.
    fn resolve(
        fields: &'a UploadFields,
        file: &'a Option<(Vec<u8>, String)>,
        overrides: &'a MetadataOverrides,
        visibility: Option<Visibility>,
        label: String,
    ) -> Result<Self, ApiError> {
        let content = if fields.metadata_only {
            AcquireContent::None
        } else if let Some((bytes, filename)) = &file {
            AcquireContent::File { bytes, filename }
        } else if let (Some(source), Some(book_id_in_source)) =
            (&fields.plugin_source, &fields.plugin_book_id)
        {
            AcquireContent::Plugin {
                source,
                book_id_in_source,
            }
        } else {
            AcquireContent::None
        };

        let metadata = if let Some(book_id) = &fields.book_id {
            AcquireMetadata::Attach { book_id }
        } else if let Some(source) = &fields.meta_plugin_source {
            // Explicit metadata source: independent of where the content
            // comes from (metadata from plugin A + content from plugin B is
            // valid).
            let book_id_in_source = fields.meta_plugin_book_id.as_deref().ok_or_else(|| {
                ApiError::bad_request(
                    "`meta_plugin_book_id` is required together with `meta_plugin_source`",
                )
            })?;
            AcquireMetadata::Plugin {
                source,
                book_id_in_source,
                overrides,
            }
        } else if fields.meta_plugin_book_id.is_some() {
            return Err(ApiError::bad_request(
                "`meta_plugin_book_id` requires `meta_plugin_source`",
            ));
        } else if let Some(source) = &fields.plugin_source {
            // Self-describing form: `plugin_source` names the metadata source
            // only when it does not name the content (an upload whose metadata
            // comes from a plugin, or a metadata-only catalog entry). When it
            // names the content, the metadata is that plugin's own entry — auto.
            let book_id_in_source = fields.plugin_book_id.as_deref().ok_or_else(|| {
                ApiError::bad_request("`plugin_book_id` is required together with `plugin_source`")
            })?;
            let names_content = !fields.metadata_only && file.is_none();
            if names_content {
                AcquireMetadata::New { overrides }
            } else {
                AcquireMetadata::Plugin {
                    source,
                    book_id_in_source,
                    overrides,
                }
            }
        } else if fields.plugin_book_id.is_some() {
            return Err(ApiError::bad_request(
                "`plugin_book_id` requires `plugin_source`",
            ));
        } else {
            AcquireMetadata::New { overrides }
        };

        let visibility = visibility.unwrap_or(match &content {
            AcquireContent::Plugin { .. } => Visibility::Public,
            _ => Visibility::Private,
        });
        Ok(AcquisitionRequest {
            content,
            metadata,
            visibility,
            label,
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum UploadError {
    #[error("multipart: {0}")]
    Multipart(#[from] axum::extract::multipart::MultipartError),
    #[error("authors must be a JSON string array: {0}")]
    Authors(#[source] serde_json::Error),
    #[error("`ext` must be a JSON object: {0}")]
    Ext(#[source] serde_json::Error),
}

async fn field_text(field: axum::extract::multipart::Field<'_>) -> Result<String, UploadError> {
    Ok(field.text().await?.trim().to_string())
}

/// Read a multipart addition form: `file` (optional — plugin sources
/// supply the content without one), `visibility`, `label` and the
/// optional metadata fields. Returns the raw parsed fields; the caller
/// resolves them into an [`AcquisitionRequest`] in its own scope (where
/// the borrowed buffers live). `None` as the file when the form has no
/// `file` field (the content then comes from a plugin source).
async fn read_upload(
    mut multipart: Multipart,
) -> Result<
    (
        UploadFields,
        Option<(Vec<u8>, String)>,
        Option<Visibility>,
        String,
    ),
    ApiError,
> {
    let mut bytes: Option<Vec<u8>> = None;
    let mut filename: Option<String> = None;
    let mut visibility = None;
    let mut label = String::new();
    let mut fields = UploadFields::default();

    while let Some(mut field) = multipart.next_field().await? {
        match field.name() {
            Some("file") => {
                filename = field.file_name().map(|s| s.to_string());
                let mut buf: Vec<u8> = Vec::new();
                while let Some(chunk) = field.chunk().await? {
                    buf.extend_from_slice(&chunk);
                }
                bytes = Some(buf);
            }
            Some("visibility") => {
                let v = field_text(field).await?;
                visibility = Some(parse_visibility(Some(&v), Visibility::Private)?);
            }
            Some("label") => label = field_text(field).await?,
            Some("book_id") => fields.book_id = Some(field_text(field).await?),
            Some("plugin_source") => fields.plugin_source = Some(field_text(field).await?),
            Some("plugin_book_id") => fields.plugin_book_id = Some(field_text(field).await?),
            Some("meta_plugin_source") => {
                fields.meta_plugin_source = Some(field_text(field).await?)
            }
            Some("meta_plugin_book_id") => {
                fields.meta_plugin_book_id = Some(field_text(field).await?)
            }
            Some("metadata_only") => fields.metadata_only = true,
            Some("title") => fields.title = Some(field_text(field).await?),
            Some("authors") => {
                let raw = field_text(field).await?;
                if !raw.is_empty() {
                    fields.authors =
                        Some(serde_json::from_str(&raw).map_err(UploadError::Authors)?);
                }
            }
            Some("description") => {
                let v = field_text(field).await?;
                if !v.is_empty() {
                    fields.description = Some(v);
                }
            }
            Some("cover_url") => {
                let v = field_text(field).await?;
                if !v.is_empty() {
                    fields.cover_url = Some(v);
                }
            }
            Some("ext") => {
                let raw = field_text(field).await?;
                if !raw.is_empty() {
                    let value: serde_json::Value =
                        serde_json::from_str(&raw).map_err(UploadError::Ext)?;
                    if !value.is_object() {
                        return Err(ApiError::bad_request("`ext` must be a JSON object"));
                    }
                    fields.ext = Some(value);
                }
            }
            Some(other) => {
                // Unknown fields are ignored per the HTTP contract; log them
                // so a typo'd field name (e.g. `visibilty`) is not silently
                // dropped without trace.
                tracing::debug!(field = other, "ignoring unknown upload field");
            }
            None => {}
        }
    }

    let file = match (bytes, filename) {
        (Some(bytes), filename) => Some((bytes, filename.unwrap_or_else(|| "book.unknown".into()))),
        (None, _) => None,
    };
    Ok((fields, file, visibility, label))
}

/// Build the user-supplied metadata overrides from the parsed fields.
/// Kept tiny on purpose: the mode resolution itself lives in
/// [`AcquisitionRequest::resolve`].
fn overrides(fields: &UploadFields) -> Result<MetadataOverrides, ApiError> {
    Ok(MetadataOverrides {
        title: fields.title.clone(),
        authors: fields.authors.clone(),
        description: fields.description.clone(),
        cover_url: fields.cover_url.clone(),
        ext: match &fields.ext {
            None => None,
            Some(raw) => Some(BookExt::from_value(raw.clone())?),
        },
    })
}

// GET /api/books -----------------------------------------------------------

pub async fn list_books(
    AuthenticatedUser(user): AuthenticatedUser,
    State(st): State<St>,
    Query(params): Query<ListParams>,
) -> Result<impl IntoResponse, ApiError> {
    let entries = st
        .library()
        .list_books(params.q.as_deref(), params.source.as_deref(), &user)
        .await?;
    Ok(Json(entries))
}

// POST /api/books (multipart) ------------------------------------------------
//
// The single library acquisition endpoint (获取书籍 → 添加元数据): the
// content is either an uploaded `file` or a plugin book
// (`plugin_source` + `plugin_book_id`); the metadata entry is created
// automatically, taken from the plugin catalog, or attached to an
// existing entry (`book_id`). Manual `title`/`authors`/`description`/
// `cover_url` override the produced metadata (never when attaching).

pub async fn upload_book(
    AuthenticatedUser(user): AuthenticatedUser,
    State(st): State<St>,
    multipart: Multipart,
) -> Result<impl IntoResponse, ApiError> {
    let (fields, file, visibility, label) = read_upload(multipart).await?;
    let overrides = overrides(&fields)?;
    let request = AcquisitionRequest::resolve(&fields, &file, &overrides, visibility, label)?;
    let outcome = st
        .library()
        .acquire_book(
            &user,
            request.content,
            request.metadata,
            request.visibility,
            &request.label,
        )
        .await?;
    // `series` is a full brief (with the member count) per the contract.
    let series = match outcome.series {
        Some(s) => Some(SeriesBrief::from_meta(&st, s).await?),
        None => None,
    };
    Ok((
        StatusCode::CREATED,
        Json(AcquireResult {
            series,
            books: vec![BookEntry {
                series: None,
                book: outcome.book,
                files: outcome.file.into_iter().collect(),
            }],
        }),
    ))
}

// POST /api/books/{id}/files (multipart: attach another edition) -------------

pub async fn attach_file(
    AuthenticatedUser(user): AuthenticatedUser,
    State(st): State<St>,
    Path(book_id): Path<String>,
    multipart: Multipart,
) -> Result<impl IntoResponse, ApiError> {
    // The book itself must exist. Visibility of the new file follows the
    // global upload rule: private unless the caller explicitly picks
    // public (the old "most visible existing file" default could silently
    // publish a private library when attaching to a public book).
    st.library().files_of_book(&book_id, &user).await?;

    // Only file content here — the target metadata is the URL's book. The
    // parsed request is still resolved (so a malformed combination fails
    // loudly), but its metadata mode is ignored in favour of `Attach`.
    let (fields, file, visibility, label) = read_upload(multipart).await?;
    let overrides = overrides(&fields)?;
    let request = AcquisitionRequest::resolve(&fields, &file, &overrides, visibility, label)?;
    let some_file = match request.content {
        AcquireContent::File { bytes, filename } => (bytes, filename),
        _ => return Err(ApiError::bad_request("missing `file` field")),
    };
    let outcome = st
        .library()
        .acquire_book(
            &user,
            AcquireContent::File {
                bytes: some_file.0,
                filename: some_file.1,
            },
            AcquireMetadata::Attach { book_id: &book_id },
            request.visibility,
            &request.label,
        )
        .await?;
    let file = outcome
        .file
        .ok_or_else(|| ApiError::bad_request("metadata-only acquisition produced no file"))?;
    Ok((StatusCode::CREATED, Json(file)))
}

// GET /api/books/{id} -------------------------------------------------------

pub async fn get_book(
    AuthenticatedUser(user): AuthenticatedUser,
    State(st): State<St>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(st.library().get_book_entry(&id, &user).await?))
}

/// Check the caller may manage the book's metadata (its creator or admin).
fn can_manage_metadata(user: &mandara_core::model::User, book: &BookMeta) -> bool {
    user.role == mandara_core::model::Role::Admin
        || book.created_by.as_deref() == Some(user.id.as_str())
}

// GET /api/books/{id}/cover --------------------------------------------------
//
// Serves the stored cover image bytes. Deliberately unauthenticated:
// `<img>` tags cannot send the Authorization header, and book ids are
// unguessable uuids (same capability-like model as share tokens). A book
// without a stored cover answers 404 so callers fall back to a placeholder.
pub async fn get_book_cover(
    State(st): State<St>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let response = match st.library().get_cover(&id).await? {
        Some((bytes, mime)) => (
            [(header::CONTENT_TYPE, mime)],
            [
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                (
                    header::CONTENT_SECURITY_POLICY,
                    "sandbox; default-src 'none'; img-src data:; style-src 'unsafe-inline'; font-src data:",
                ),
            ],
            bytes,
        )
            .into_response(),
        None => ApiError::not_found("cover").into_response(),
    };
    // The same URL can gain a cover or serve a replacement at any time.
    Ok(([(header::CACHE_CONTROL, "no-store")], response))
}

// PUT /api/books/{id}/cover --------------------------------------------------

pub async fn put_book_cover(
    AuthenticatedUser(user): AuthenticatedUser,
    State(st): State<St>,
    Path(id): Path<String>,
    mut form: Multipart,
) -> Result<StatusCode, ApiError> {
    let library = st.library();
    let book = library
        .get_book(&id)
        .await?
        .ok_or_else(|| ApiError::not_found("book"))?;
    if !can_manage_metadata(&user, &book) {
        return Err(ApiError::Forbidden);
    }

    let invalid_form = || ApiError::bad_request("expected one file field named `file`");
    let field = form.next_field().await?.ok_or_else(invalid_form)?;
    if field.name() != Some("file") || field.file_name().is_none() {
        return Err(invalid_form());
    }
    let bytes = field.bytes().await?;
    if form.next_field().await?.is_some() {
        return Err(invalid_form());
    }
    let mime = infer::get(&bytes)
        .map(|kind| kind.mime_type())
        .filter(|mime| {
            matches!(
                *mime,
                "image/jpeg" | "image/png" | "image/webp" | "image/gif"
            )
        })
        .ok_or_else(|| ApiError::bad_request("cover must be a JPEG, PNG, WebP, or GIF image"))?;
    library.replace_cover(&id, bytes.to_vec(), mime).await?;
    Ok(StatusCode::NO_CONTENT)
}

// PATCH /api/books/{id} ------------------------------------------------------

#[derive(Deserialize)]
pub struct PatchBook {
    pub title: Option<String>,
    pub description: Option<String>,
    /// Extended-metadata merge patch (JSON object): absent key = keep,
    /// `null` = clear, value = set. Re-validated on merge.
    pub ext: Option<serde_json::Value>,
    /// Series assignment (see `library::set_book_series`): a series id
    /// moves the book into it, `null` unassigns, absent keeps the
    /// current series.
    #[serde(default)]
    pub series_id: Option<Option<String>>,
    /// 1-based volume number (absent/`null` = next free volume).
    #[serde(default)]
    pub volume_no: Option<Option<u32>>,
}

pub async fn patch_book(
    AuthenticatedUser(user): AuthenticatedUser,
    State(st): State<St>,
    Path(id): Path<String>,
    Json(req): Json<PatchBook>,
) -> Result<impl IntoResponse, ApiError> {
    let book = st
        .library()
        .get_book(&id)
        .await?
        .ok_or_else(|| ApiError::not_found("book"))?;
    if !can_manage_metadata(&user, &book) {
        return Err(ApiError::Forbidden);
    }
    // Series membership (assign / move / unassign) is orthogonal to the
    // metadata fields; both may be sent in one request.
    if req.series_id.is_some() || req.volume_no.is_some() {
        st.library()
            .set_book_series(&user, &id, req.series_id, req.volume_no)
            .await?;
    }
    // Extended metadata merge-patch (three-state per key).
    if let Some(patch) = &req.ext {
        st.library().merge_book_ext(&id, patch).await?;
    }
    let updated = st
        .library()
        .update_book(
            &id,
            req.title.as_deref(),
            req.description.as_deref(),
            None,
            None,
            None,
        )
        .await?;
    Ok(Json(updated))
}

// POST /api/books/{id}/refresh -------------------------------------------------
//
// Re-pull metadata from the plugin source(s) backing this book.

pub async fn refresh_book(
    AuthenticatedUser(user): AuthenticatedUser,
    State(st): State<St>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let book = st.library().refresh_book(&user, &id).await?;
    Ok(Json(book))
}

// DELETE /api/books/{id} -----------------------------------------------------
//
// Metadata deletion is distinct from file deletion: it only succeeds once
// every file of the book has been deleted explicitly (409 otherwise).

pub async fn delete_book(
    AuthenticatedUser(user): AuthenticatedUser,
    State(st): State<St>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let book = st
        .library()
        .get_book(&id)
        .await?
        .ok_or_else(|| ApiError::not_found("book"))?;
    if !can_manage_metadata(&user, &book) {
        return Err(ApiError::Forbidden);
    }
    st.library().delete_book(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}
