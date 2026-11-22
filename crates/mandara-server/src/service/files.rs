//! Retained book originals and their typed metadata.

use crate::error::ApiError;
use anyhow::Context as _;
use mandara_core::model::{FileFormat, FileMeta, OriginalInfo};
use tracing::warn;

use super::blobs::BlobStore;

pub async fn store_original(
    blobs: &BlobStore,
    ext: &str,
    bytes: &[u8],
) -> Result<OriginalInfo, ApiError> {
    Ok(OriginalInfo {
        ext: ext.to_string(),
        sha256: blobs.put(bytes).await?.into_string(),
        size: u64::try_from(bytes.len()).context("original file is too large")?,
    })
}

/// Load a file's retained original bytes (for download / reparse).
pub async fn get_original(
    blobs: &BlobStore,
    file: &FileMeta,
) -> Result<Option<(Vec<u8>, String)>, ApiError> {
    let Some(orig) = &file.original else {
        return Ok(None);
    };
    let digest = orig
        .sha256
        .parse()
        .context("invalid stored original digest")?;
    let Some(bytes) = blobs.get(&digest).await? else {
        warn!(file = %file.id, digest = %orig.sha256, "original missing on disk");
        return Err(ApiError::Conflict(
            "original file missing on disk (restore the files directory from backup)".into(),
        ));
    };
    Ok(Some((bytes, orig.ext.clone())))
}

pub(super) fn detect_format(filename: &str) -> FileFormat {
    let lower = filename.to_ascii_lowercase();
    if lower.ends_with(".epub") {
        FileFormat::Epub
    } else {
        FileFormat::Txt
    }
}
