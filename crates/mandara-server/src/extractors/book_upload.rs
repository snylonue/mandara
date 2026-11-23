//! Parse the multipart form shared by book acquisition and file attachment.

use axum::extract::multipart::{Field, MultipartError, MultipartRejection};
use axum::extract::{FromRequest, Multipart, Request};
use axum::response::{IntoResponse, Response};
use mandara_core::model::{Visibility, VisibilityParseError};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::{error::ApiError, state::St};

#[derive(Default)]
pub struct BookUpload {
    pub fields: UploadFields,
    pub file: Option<(Vec<u8>, String)>,
    pub visibility: Option<Visibility>,
    pub label: String,
}

/// Metadata and source fields distinct from the uploaded file itself.
#[derive(Default)]
pub struct UploadFields {
    pub book_id: Option<String>,
    pub plugin_source: Option<String>,
    pub plugin_book_id: Option<String>,
    pub meta_plugin_source: Option<String>,
    pub meta_plugin_book_id: Option<String>,
    pub title: Option<String>,
    pub authors: Option<Vec<String>>,
    pub description: Option<String>,
    pub cover_url: Option<String>,
    pub ext: Option<serde_json::Value>,
    pub metadata_only: bool,
}

impl FromRequest<St> for BookUpload {
    type Rejection = BookUploadError;

    async fn from_request(req: Request, state: &St) -> Result<Self, Self::Rejection> {
        let mut form = Multipart::from_request(req, state).await?;
        let mut upload = Self::default();
        let fields = &mut upload.fields;
        while let Some(mut field) = form.next_field().await? {
            match field.name() {
                Some("file") => {
                    let filename = field.file_name().unwrap_or("book.unknown").to_owned();
                    let mut bytes = Vec::new();
                    while let Some(chunk) = field.chunk().await? {
                        bytes.extend_from_slice(&chunk);
                    }
                    upload.file = Some((bytes, filename));
                }
                Some("visibility") => upload.visibility = Some(field_text(field).await?.parse()?),
                Some("label") => upload.label = field_text(field).await?,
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
                    if let Some(authors) = parse_optional_json(&field_text(field).await?)? {
                        fields.authors = Some(authors);
                    }
                }
                Some("description") => {
                    let value = field_text(field).await?;
                    if !value.is_empty() {
                        fields.description = Some(value);
                    }
                }
                Some("cover_url") => {
                    let value = field_text(field).await?;
                    if !value.is_empty() {
                        fields.cover_url = Some(value);
                    }
                }
                Some("ext") => {
                    if let Some(object) =
                        parse_optional_json::<Map<String, Value>>(&field_text(field).await?)?
                    {
                        fields.ext = Some(Value::Object(object));
                    }
                }
                Some(other) => {
                    // Unknown fields are ignored per the HTTP contract. Log
                    // them so typos are not silently dropped without trace.
                    tracing::debug!(field = other, "ignoring unknown upload field");
                }
                None => {}
            }
        }
        Ok(upload)
    }
}

async fn field_text(field: Field<'_>) -> Result<String, MultipartError> {
    Ok(field.text().await?.trim().to_string())
}

fn parse_optional_json<T: DeserializeOwned>(text: &str) -> serde_json::Result<Option<T>> {
    if text.is_empty() {
        Ok(None)
    } else {
        serde_json::from_str(text).map(Some)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum BookUploadError {
    #[error(transparent)]
    Request(#[from] MultipartRejection),
    #[error("multipart: {0}")]
    Multipart(#[from] MultipartError),
    #[error("invalid JSON")]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Visibility(#[from] VisibilityParseError),
}

impl IntoResponse for BookUploadError {
    fn into_response(self) -> Response {
        match self {
            Self::Request(error) => error.into_response(),
            error => ApiError::invalid_input(error).into_response(),
        }
    }
}
