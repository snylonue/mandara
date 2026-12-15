//! Request extractors for book metadata mutations.

use crate::{error::ApiError, state::St};
use axum::body::Bytes;
use axum::extract::multipart::{MultipartError, MultipartRejection};
use axum::extract::{FromRequest, Multipart, Request};
use axum::response::{IntoResponse, Response};

/// One uploaded cover image with a supported MIME type inferred from its bytes.
pub struct CoverUpload {
    pub bytes: Bytes,
    pub mime: &'static str,
}

impl FromRequest<St> for CoverUpload {
    type Rejection = CoverUploadError;

    async fn from_request(req: Request, state: &St) -> Result<Self, Self::Rejection> {
        let mut form = Multipart::from_request(req, state).await?;
        let field = form
            .next_field()
            .await?
            .ok_or(CoverUploadError::InvalidForm)?;
        if field.name() != Some("file") || field.file_name().is_none() {
            return Err(CoverUploadError::InvalidForm);
        }
        let bytes = field.bytes().await?;
        if form.next_field().await?.is_some() {
            return Err(CoverUploadError::InvalidForm);
        }
        let mime = infer::get(&bytes)
            .map(|kind| kind.mime_type())
            .filter(|mime| {
                matches!(
                    *mime,
                    "image/jpeg" | "image/png" | "image/webp" | "image/gif"
                )
            })
            .ok_or(CoverUploadError::UnsupportedImage)?;
        Ok(Self { bytes, mime })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CoverUploadError {
    #[error(transparent)]
    Request(#[from] MultipartRejection),
    #[error("multipart: {0}")]
    Multipart(#[from] MultipartError),
    #[error("expected one file field named `file`")]
    InvalidForm,
    #[error("cover must be a JPEG, PNG, WebP, or GIF image")]
    UnsupportedImage,
}

impl IntoResponse for CoverUploadError {
    fn into_response(self) -> Response {
        match self {
            Self::Request(error) => error.into_response(),
            error => ApiError::invalid_input(error).into_response(),
        }
    }
}
