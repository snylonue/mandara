//! Only the file variant of each library operation accepts multipart data.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{FromRequest, Multipart, Request};
use axum::http::header;
use serde::de::DeserializeOwned;

use crate::{error::ApiError, state::St};

pub enum BookUpload<J, F> {
    Json(J),
    File {
        descriptor: F,
        filename: String,
        bytes: Bytes,
    },
}

impl<J, F> FromRequest<St> for BookUpload<J, F>
where
    J: DeserializeOwned + Send,
    F: DeserializeOwned + Send,
{
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &St) -> Result<Self, Self::Rejection> {
        let multipart = req
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("multipart/form-data"));
        if !multipart {
            let Json(value) = Json::<J>::from_request(req, state)
                .await
                .map_err(|err| ApiError::bad_request(err.body_text()))?;
            return Ok(Self::Json(value));
        }

        let mut form = Multipart::from_request(req, state)
            .await
            .map_err(ApiError::invalid_input)?;
        let mut descriptor = None;
        let mut file = None;
        while let Some(field) = form.next_field().await.map_err(ApiError::invalid_input)? {
            match field.name() {
                Some("descriptor") if descriptor.is_none() => {
                    let json = field.bytes().await.map_err(ApiError::invalid_input)?;
                    descriptor =
                        Some(serde_json::from_slice(&json).map_err(ApiError::invalid_input)?);
                }
                Some("file") if file.is_none() => {
                    let filename = field.file_name().unwrap_or_default().to_owned();
                    let bytes = field.bytes().await.map_err(ApiError::invalid_input)?;
                    file = Some((filename, bytes));
                }
                _ => return Err(ApiError::bad_request("unknown or repeated multipart field")),
            }
        }
        let (filename, bytes) = file.ok_or_else(|| ApiError::bad_request("missing file"))?;
        Ok(Self::File {
            descriptor: descriptor.ok_or_else(|| ApiError::bad_request("missing descriptor"))?,
            filename,
            bytes,
        })
    }
}
