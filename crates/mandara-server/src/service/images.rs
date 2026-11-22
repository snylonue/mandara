//! Content-addressed image bytes and metadata shared by HTTP and plugins.

use std::sync::Arc;

use anyhow::Context as _;
use diesel::{ExpressionMethods as _, OptionalExtension as _, QueryDsl as _};
use diesel_async::RunQueryDsl as _;
use mandara_core::model::ImageId;
use mandara_plugin::ImageStoreError;

use super::blobs::BlobStore;
use crate::{db::DieselDb, error::ApiError, schema, writes::ImageDimensions};

/// Content-addressed image bytes and metadata, shared by HTTP and plugin imports.
pub struct DbImageStore {
    db: DieselDb,
    blobs: BlobStore,
    rt: tokio::runtime::Handle,
}

impl DbImageStore {
    pub fn new(db: DieselDb, blobs: BlobStore) -> Arc<Self> {
        Arc::new(Self {
            db,
            blobs,
            rt: tokio::runtime::Handle::current(),
        })
    }

    pub async fn get(&self, id: &ImageId) -> Result<Option<(Vec<u8>, String)>, ApiError> {
        // The image row, not mere possession of a digest, makes an object
        // available through the public endpoint. Originals can be private.
        let Some(mime) = schema::images::table
            .find(id.as_str())
            .select(schema::images::mime)
            .first::<String>(&mut self.db.get().await?)
            .await
            .optional()?
        else {
            return Ok(None);
        };
        Ok(self
            .blobs
            .get(id.as_str())
            .await?
            .map(|bytes| (bytes, mime)))
    }

    /// Publish image bytes in the shared object store and register the digest
    /// for use as `/api/images/{id}`.
    pub async fn store(&self, bytes: &[u8], mime: &str) -> anyhow::Result<ImageId> {
        let id = self.blobs.put(bytes).await?;
        let dims = imagesize::blob_size(bytes).ok().and_then(|size| {
            let width = u32::try_from(size.width).ok()?;
            let height = u32::try_from(size.height).ok()?;
            Some(ImageDimensions { width, height })
        });
        diesel::insert_into(schema::images::table)
            .values((
                schema::images::created_at.eq(chrono::Utc::now()),
                schema::images::id.eq(&id),
                schema::images::mime.eq(mime),
                schema::images::size.eq(i64::try_from(bytes.len())
                    .context("image size exceeds SQLite integer range")?),
                dims,
            ))
            .on_conflict_do_nothing()
            .execute(&mut self.db.get().await?)
            .await?;
        Ok(ImageId::from_sha256_hex(id).expect("sha256 hex is always a valid image id"))
    }
}

impl mandara_plugin::host::ImageStore for DbImageStore {
    fn store_image(&self, bytes: &[u8], mime: &str) -> Result<String, ImageStoreError> {
        Ok(self.rt.block_on(self.store(bytes, mime))?.to_string())
    }
}
