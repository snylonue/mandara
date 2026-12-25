//! Content-addressed image bytes and metadata shared by HTTP and plugins.

use std::sync::Arc;

use anyhow::Context as _;
use diesel::{ExpressionMethods as _, OptionalExtension as _, QueryDsl as _};
use diesel_async::RunQueryDsl as _;
use mandara_core::model::Sha256Digest;
use mandara_plugin::ImageStoreError;

use super::blobs::BlobStore;
use crate::{
    db::{DbConnection, DieselDb},
    error::ApiError,
    schema,
    writes::ImageDimensions,
};

/// Content-addressed image bytes and metadata, shared by HTTP and plugin imports.
#[derive(Clone)]
pub struct DbImageStore {
    db: DieselDb,
    blobs: BlobStore,
}

impl DbImageStore {
    pub fn new(db: DieselDb, blobs: BlobStore) -> Arc<Self> {
        Arc::new(Self { db, blobs })
    }

    pub async fn get(&self, id: &Sha256Digest) -> Result<Option<(Vec<u8>, String)>, ApiError> {
        // The image row, not mere possession of a digest, makes an object
        // available through the public endpoint. Originals require authentication.
        let Some(mime) = schema::images::table
            .find(id.as_str())
            .select(schema::images::mime)
            .first::<String>(&mut self.db.get().await?)
            .await
            .optional()?
        else {
            return Ok(None);
        };
        Ok(self.blobs.get(id).await?.map(|bytes| (bytes, mime)))
    }

    /// Preparing a file may write blobs but must not expose them via HTTP.
    pub(super) async fn prepare(&self, bytes: &[u8], mime: &str) -> anyhow::Result<PreparedImage> {
        let id = self.blobs.put(bytes).await?;
        let dimensions = imagesize::blob_size(bytes).ok().and_then(|size| {
            let width = u32::try_from(size.width).ok()?;
            let height = u32::try_from(size.height).ok()?;
            Some(ImageDimensions { width, height })
        });
        Ok(PreparedImage {
            id,
            mime: mime.to_owned(),
            size: i64::try_from(bytes.len()).context("image size exceeds SQLite integer range")?,
            dimensions,
        })
    }

    /// Guest store-image calls publish immediately, outside library imports.
    pub async fn store(&self, bytes: &[u8], mime: &str) -> anyhow::Result<Sha256Digest> {
        let image = self.prepare(bytes, mime).await?;
        let mut conn = self.db.get().await?;
        image.register(&mut conn).await?;
        Ok(image.id)
    }
}

pub(super) struct PreparedImage {
    pub id: Sha256Digest,
    pub dimensions: Option<ImageDimensions>,
    mime: String,
    size: i64,
}

impl PreparedImage {
    pub async fn register(&self, conn: &mut DbConnection) -> anyhow::Result<()> {
        diesel::insert_into(schema::images::table)
            .values((
                schema::images::created_at.eq(chrono::Utc::now()),
                schema::images::id.eq(self.id.as_str()),
                schema::images::mime.eq(&self.mime),
                schema::images::size.eq(self.size),
                self.dimensions,
            ))
            .on_conflict_do_nothing()
            .execute(conn)
            .await?;
        Ok(())
    }
}

#[async_trait::async_trait]
impl mandara_plugin::host::ImageStore for DbImageStore {
    async fn store_image(&self, bytes: Vec<u8>, mime: String) -> Result<String, ImageStoreError> {
        let store = self.clone();
        // Finish publishing and registering the object even if the guest is dropped.
        let id = tokio::spawn(async move { store.store(&bytes, &mime).await })
            .await
            .context("image storage task failed")??;
        Ok(id.to_string())
    }
}
