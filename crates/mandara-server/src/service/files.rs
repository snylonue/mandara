//! Filesystem helpers and retained originals, independent of database and plugins.

use crate::error::ApiError;
use anyhow::Context as _;
use mandara_core::model::{FileFormat, FileMeta, OriginalInfo};
use std::path::{Path, PathBuf};
use tracing::warn;

/// Retain the original file bytes on disk
/// (`data/files/{file_id}.{ext}`, storage-unification design §4.2)
/// and return typed original-file metadata.
pub async fn store_original(
    root: &Path,
    file_id: &str,
    ext: &str,
    bytes: &[u8],
) -> Result<OriginalInfo, ApiError> {
    let size = u64::try_from(bytes.len()).context("original file is too large")?;
    write_file(&original_path(root, file_id, ext), bytes).await?;
    Ok(OriginalInfo {
        ext: ext.to_string(),
        sha256: sha256_hex(bytes),
        size,
    })
}

/// Disk path of a file's retained original bytes.
pub fn original_path(root: &Path, file_id: &str, ext: &str) -> PathBuf {
    root.join(format!("{file_id}.{ext}"))
}

/// Load a file's retained original bytes (for download / reparse).
pub async fn get_original(
    root: &Path,
    file: &FileMeta,
) -> Result<Option<(Vec<u8>, String)>, ApiError> {
    let Some(orig) = &file.original else {
        return Ok(None);
    };
    let path = original_path(root, &file.id, &orig.ext);
    match tokio::fs::read(&path).await {
        Ok(bytes) => Ok(Some((bytes, orig.ext.clone()))),
        // A DB row without its bytes (deleted by hand, restore from
        // backup mismatch) is a recoverable 409, not a 500.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            warn!(file = %file.id, path = %path.display(), "original missing on disk");
            Err(ApiError::Conflict(
                "original file missing on disk (restore data/files/ from backup)".into(),
            ))
        }
        Err(e) => Err(anyhow::Error::new(e).context("read original").into()),
    }
}

pub(super) async fn write_file(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .with_context(|| format!("create directory {}", parent.display()))?;
    }
    tokio::fs::write(path, bytes)
        .await
        .with_context(|| format!("write file {}", path.display()))
}

/// Lowercase hex sha-256 digest, passed to plugins for upload
/// identification.
pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub(super) fn detect_format(filename: &str) -> FileFormat {
    let lower = filename.to_ascii_lowercase();
    if lower.ends_with(".epub") {
        FileFormat::Epub
    } else {
        FileFormat::Txt
    }
}
