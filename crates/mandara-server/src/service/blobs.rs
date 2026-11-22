//! Immutable filesystem objects shared by originals, covers, and chapter images.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt as _;

#[derive(Clone)]
pub struct BlobStore {
    root: PathBuf,
}

impl BlobStore {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    fn path(&self, digest: &str) -> anyhow::Result<PathBuf> {
        anyhow::ensure!(valid_digest(digest), "invalid object digest");
        Ok(self.root.join(&digest[..2]).join(digest))
    }

    pub async fn get(&self, digest: &str) -> anyhow::Result<Option<Vec<u8>>> {
        let path = self.path(digest)?;
        match tokio::fs::read(&path).await {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("read object {}", path.display())),
        }
    }

    pub async fn put(&self, bytes: &[u8]) -> anyhow::Result<String> {
        let digest = sha256_hex(bytes);
        self.publish(&digest, bytes).await?;
        Ok(digest)
    }

    /// Copy a legacy file only if it matches the digest already in SQLite.
    pub(super) async fn import(&self, legacy: &Path, digest: &str) -> anyhow::Result<()> {
        let bytes = tokio::fs::read(legacy)
            .await
            .with_context(|| format!("read legacy file {}", legacy.display()))?;
        anyhow::ensure!(
            sha256_hex(&bytes) == digest,
            "legacy file {} does not match digest {digest}",
            legacy.display()
        );
        self.import_bytes(digest, &bytes).await
    }

    /// Persist verified bytes before removing their legacy copy. Check an
    /// existing object too, so it cannot mask damage during an upgrade.
    pub(super) async fn import_bytes(&self, digest: &str, bytes: &[u8]) -> anyhow::Result<()> {
        if let Some(existing) = self.get(digest).await? {
            anyhow::ensure!(existing == bytes, "object {digest} is corrupt");
            sync_object_path(&self.path(digest)?).await
        } else {
            self.publish(digest, bytes).await
        }
    }

    async fn publish(&self, digest: &str, bytes: &[u8]) -> anyhow::Result<()> {
        let path = self.path(digest)?;
        let parent = path.parent().expect("object has a parent directory");
        match tokio::fs::metadata(&path).await {
            Ok(meta) => {
                anyhow::ensure!(meta.is_file(), "{} is not an object file", path.display());
                return sync_object_path(&path).await;
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("stat object {}", path.display())),
        }
        tokio::fs::create_dir_all(parent).await?;
        // A temporary file in the same directory lets us publish atomically.
        // A competing writer may win, but readers never see a partial object.
        let (file, temp) = tempfile::NamedTempFile::new_in(parent)?.into_parts();
        let mut file = tokio::fs::File::from_std(file);
        file.write_all(bytes).await?;
        file.sync_all().await?;
        drop(file);
        match temp.persist_noclobber(&path) {
            Ok(()) => sync_object_path(&path).await,
            Err(e) if e.error.kind() == ErrorKind::AlreadyExists => sync_object_path(&path).await,
            Err(e) => Err(e).with_context(|| format!("publish object {}", path.display())),
        }
    }
}

/// Flush the shard, store root, and its parent directory in order.
async fn sync_object_path(_path: &Path) -> anyhow::Result<()> {
    #[cfg(unix)]
    for dir in _path.ancestors().skip(1).take(3) {
        let dir = if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        };
        tokio::fs::File::open(dir)
            .await?
            .sync_all()
            .await
            .with_context(|| format!("sync directory {}", dir.display()))?;
    }
    Ok(())
}

pub(super) fn valid_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn concurrent_puts_publish_a_single_complete_object() {
        let dir = crate::test_support::tempdir("mandara-objects-");
        let store = BlobStore::new(dir.path().join("files"));
        let bytes = vec![42; 1024 * 1024];
        let (a, b) = tokio::join!(store.put(&bytes), store.put(&bytes));
        let digest = a.unwrap();
        assert_eq!(b.unwrap(), digest);
        assert_eq!(store.get(&digest).await.unwrap().unwrap(), bytes);
        let path = store.path(&digest).unwrap();
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            1
        );
        assert!(store.get("../original.txt").await.is_err());
    }
}
