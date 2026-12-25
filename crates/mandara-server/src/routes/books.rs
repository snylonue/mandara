//! Book metadata, explicit imports and independent edition attachments.

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use serde::Deserialize;

use crate::error::ApiError;
use crate::extractors::{AuthenticatedUser, BookUpload, CoverUpload};
use crate::routes::{ListParams, St};
use crate::service::library::{
    AttachContent, ImportBook, MetadataOverrides, PatchBook, SelectedContent, present,
};

// GET /api/books -----------------------------------------------------------

pub async fn list_books(
    _: AuthenticatedUser,
    State(st): State<St>,
    Query(params): Query<ListParams>,
) -> Result<impl IntoResponse, ApiError> {
    let entries = st
        .library()
        .list_books(params.q.as_deref(), params.source.as_deref())
        .await?;
    Ok(Json(entries))
}

// POST /api/books -----------------------------------------------------------

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
enum Metadata {
    Manual(Box<MetadataOverrides>),
    Plugin { source: String, book_id: String },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JsonImport {
    metadata: Metadata,
    #[serde(default, deserialize_with = "present")]
    overrides: Option<MetadataOverrides>,
    // Even an empty array is not a valid field for a manual import.
    #[serde(default, deserialize_with = "present")]
    selected_contents: Option<Vec<SelectedContent>>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum FileSource {
    File {},
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edition {
    #[serde(default)]
    label: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileImport {
    metadata: FileSource,
    #[serde(default)]
    overrides: MetadataOverrides,
    #[serde(default, deserialize_with = "present")]
    edition: Option<Edition>,
}

fn nonblank(value: &str) -> Result<&str, ApiError> {
    if value.trim().is_empty() {
        return Err(ApiError::bad_request(
            "title and source IDs must not be blank",
        ));
    }
    Ok(value)
}

fn validate(fields: MetadataOverrides) -> Result<MetadataOverrides, ApiError> {
    if let Some(title) = &fields.title {
        nonblank(title)?;
    }
    Ok(fields)
}

pub async fn import_book(
    _: AuthenticatedUser,
    State(st): State<St>,
    body: BookUpload<JsonImport, FileImport>,
) -> Result<impl IntoResponse, ApiError> {
    let request = match body {
        BookUpload::Json(JsonImport {
            metadata: Metadata::Manual(fields),
            overrides: None,
            selected_contents: None,
        }) => {
            if fields.title.is_none() {
                return Err(ApiError::bad_request("manual metadata requires a title"));
            }
            ImportBook::Manual {
                fields: validate(*fields)?,
            }
        }
        BookUpload::Json(JsonImport {
            metadata: Metadata::Manual(_),
            ..
        }) => {
            return Err(ApiError::bad_request(
                "manual metadata cannot have overrides or selected contents",
            ));
        }
        BookUpload::Json(JsonImport {
            metadata:
                Metadata::Plugin {
                    ref source,
                    ref book_id,
                },
            overrides,
            selected_contents,
        }) => {
            let selected_contents = selected_contents.unwrap_or_default();
            for item in &selected_contents {
                nonblank(&item.content_id)?;
            }
            ImportBook::Plugin {
                source: nonblank(source)?,
                book_id: nonblank(book_id)?,
                overrides: validate(overrides.unwrap_or_default())?,
                selected_contents,
            }
        }
        BookUpload::File {
            descriptor:
                FileImport {
                    metadata: FileSource::File {},
                    overrides,
                    edition,
                },
            ref filename,
            ref bytes,
        } => ImportBook::File {
            bytes,
            filename,
            overrides: validate(overrides)?,
            edition: edition.map(|e| e.label),
        },
    };
    Ok((
        StatusCode::CREATED,
        Json(st.library().import_book(request).await?),
    ))
}

// POST /api/books/{id}/files -------------------------------------------------

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum PluginContent {
    Plugin { source: String, content_id: String },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attachment<T> {
    content: T,
    #[serde(default)]
    label: String,
}

pub async fn attach_file(
    _: AuthenticatedUser,
    State(st): State<St>,
    Path(book_id): Path<String>,
    body: BookUpload<Attachment<PluginContent>, Attachment<FileSource>>,
) -> Result<impl IntoResponse, ApiError> {
    let (content, label) = match &body {
        BookUpload::Json(Attachment {
            content: PluginContent::Plugin { source, content_id },
            label,
        }) => (
            AttachContent::Plugin {
                source: nonblank(source)?,
                content_id: nonblank(content_id)?,
            },
            label,
        ),
        BookUpload::File {
            descriptor,
            filename,
            bytes,
        } => (AttachContent::File { bytes, filename }, &descriptor.label),
    };
    let file = st
        .library()
        .attach_content(&book_id, content, label)
        .await?;
    Ok((StatusCode::CREATED, Json(file)))
}

// GET /api/books/{id} -------------------------------------------------------

pub async fn get_book(
    _: AuthenticatedUser,
    State(st): State<St>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(st.library().get_book_entry(&id).await?))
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
    _: AuthenticatedUser,
    Path(id): Path<String>,
    State(st): State<St>,
    CoverUpload { bytes, mime }: CoverUpload,
) -> Result<StatusCode, ApiError> {
    st.library().replace_cover(&id, &bytes, mime).await?;
    Ok(StatusCode::NO_CONTENT)
}

// PATCH /api/books/{id} ------------------------------------------------------

pub async fn patch_book(
    _: AuthenticatedUser,
    Path(id): Path<String>,
    State(st): State<St>,
    body: Result<Json<PatchBook>, JsonRejection>,
) -> Result<impl IntoResponse, ApiError> {
    let Json(req) = body.map_err(ApiError::JsonRejection)?;
    let updated = st.library().patch_book(&id, req).await?;
    Ok(Json(updated))
}

// POST /api/books/{id}/refresh -------------------------------------------------
//
// Refresh only the book's metadata from its recorded plugin source.

pub async fn refresh_book(
    _: AuthenticatedUser,
    State(st): State<St>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let book = st.library().refresh_book(&id).await?;
    Ok(Json(book))
}

// DELETE /api/books/{id} -----------------------------------------------------
//
// Metadata deletion is distinct from file deletion: it only succeeds once
// every file of the book has been deleted explicitly (409 otherwise).

pub async fn delete_book(
    _: AuthenticatedUser,
    Path(id): Path<String>,
    State(st): State<St>,
) -> Result<impl IntoResponse, ApiError> {
    st.library().delete_book(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}
