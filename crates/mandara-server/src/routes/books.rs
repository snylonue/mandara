//! Book metadata endpoints: catalog, upload (attach / auto / manual
//! metadata), metadata edit, refresh-from-plugin, deletion, and attaching
//! files to an existing metadata entry.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use serde::{Deserialize, Serialize};

use mandara_core::BookExt;
use mandara_core::model::Visibility;

use crate::error::ApiError;
use crate::extractors::{AuthenticatedUser, BookUpload, CoverUpload, ManageableBook, UploadFields};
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
    BookUpload {
        fields,
        file,
        visibility,
        label,
    }: BookUpload,
) -> Result<impl IntoResponse, ApiError> {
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
    BookUpload {
        fields,
        file,
        visibility,
        label,
    }: BookUpload,
) -> Result<impl IntoResponse, ApiError> {
    // Visibility of the new file follows the global upload rule: private unless the caller explicitly picks
    // public (the old "most visible existing file" default could silently
    // publish a private library when attaching to a public book).
    st.library().files_of_book(&book_id, &user).await?;

    // Only file content here — the target metadata is the URL's book. The
    // parsed request is still resolved (so a malformed combination fails
    // loudly), but its metadata mode is ignored in favour of `Attach`.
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
    ManageableBook { id, .. }: ManageableBook,
    State(st): State<St>,
    CoverUpload { bytes, mime }: CoverUpload,
) -> Result<StatusCode, ApiError> {
    st.library().replace_cover(&id, &bytes, mime).await?;
    Ok(StatusCode::NO_CONTENT)
}

// PATCH /api/books/{id} ------------------------------------------------------

// Serde calls this only for present keys. An explicit null becomes
// Some(None), while a missing key uses the field default of None.
fn present<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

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
    #[serde(default, deserialize_with = "present")]
    pub series_id: Option<Option<String>>,
    /// 1-based volume number (absent/`null` = next free volume).
    #[serde(default, deserialize_with = "present")]
    pub volume_no: Option<Option<u32>>,
}

pub async fn patch_book(
    ManageableBook { id, user }: ManageableBook,
    State(st): State<St>,
    Json(req): Json<PatchBook>,
) -> Result<impl IntoResponse, ApiError> {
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
    ManageableBook { id, .. }: ManageableBook,
    State(st): State<St>,
) -> Result<impl IntoResponse, ApiError> {
    st.library().delete_book(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}
