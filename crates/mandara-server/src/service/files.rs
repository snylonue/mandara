//! Retained originals and image bytes. This resource has no database or plugin dependency.

use crate::error::ApiError;
use anyhow::Context as _;
use mandara_core::model::{FileFormat, FileMeta, ImageId, OriginalInfo};
use std::path::PathBuf;
use tracing::warn;

#[derive(Clone)]
pub struct FileStorage {
    root: PathBuf,
}

impl From<PathBuf> for FileStorage {
    fn from(root: PathBuf) -> Self {
        Self::new(root)
    }
}

impl FileStorage {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// Retain the original file bytes on disk
    /// (`data/files/{file_id}.{ext}`, storage-unification design §4.2)
    /// and return typed original-file metadata.
    pub async fn store_original(
        &self,
        file_id: &str,
        ext: &str,
        bytes: &[u8],
    ) -> Result<OriginalInfo, ApiError> {
        let size = u64::try_from(bytes.len()).context("original file is too large")?;
        tokio::fs::create_dir_all(&self.root)
            .await
            .with_context(|| format!("create files dir {}", self.root.display()))?;
        let path = self.original_path(file_id, ext);
        tokio::fs::write(&path, bytes)
            .await
            .with_context(|| format!("write original {}", path.display()))?;
        Ok(OriginalInfo {
            ext: ext.to_string(),
            sha256: sha256_hex(bytes),
            size,
        })
    }

    /// Disk path of a file's retained original bytes.
    pub fn original_path(&self, file_id: &str, ext: &str) -> PathBuf {
        self.root.join(format!("{file_id}.{ext}"))
    }

    /// Load a file's retained original bytes (for download / reparse).
    pub async fn get_original(
        &self,
        file: &FileMeta,
    ) -> Result<Option<(Vec<u8>, String)>, ApiError> {
        let Some(orig) = &file.original else {
            return Ok(None);
        };
        let path = self.original_path(&file.id, &orig.ext);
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

    pub async fn image_bytes(&self, id: &ImageId) -> Result<Option<Vec<u8>>, ApiError> {
        match tokio::fs::read(self.root.join("images").join(id.as_str())).await {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(anyhow::Error::new(e).context("read image").into()),
        }
    }

    pub async fn store_image_bytes(&self, id: &str, bytes: &[u8]) -> anyhow::Result<()> {
        let dir = self.root.join("images");
        tokio::fs::create_dir_all(&dir)
            .await
            .with_context(|| format!("create images dir {}", dir.display()))?;
        let path = dir.join(id);
        if !path.exists() {
            tokio::fs::write(&path, bytes)
                .await
                .with_context(|| format!("write image {}", path.display()))?;
        }
        Ok(())
    }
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
