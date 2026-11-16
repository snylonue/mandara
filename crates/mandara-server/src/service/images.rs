//! Image persistence and normalization shared by uploads and plugin imports.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context as _;
use diesel::{ExpressionMethods as _, OptionalExtension as _, QueryDsl as _};
use diesel_async::RunQueryDsl as _;
use futures_util::{Stream, StreamExt as _, TryStreamExt as _, stream};
use mandara_core::model::{Chapter, ImageId};
use mandara_formats::ParsedBook;
use mandara_plugin::ImageStoreError;

use super::files::sha256_hex;
use crate::{db::DieselDb, error::ApiError, schema, writes::ImageDimensions};

const QUERY_BATCH_SIZE: usize = 500;

/// Content-addressed image bytes and metadata, shared by HTTP and plugin imports.
pub struct DbImageStore {
    db: DieselDb,
    files_dir: PathBuf,
    rt: tokio::runtime::Handle,
}

impl DbImageStore {
    pub fn new(db: DieselDb, files_dir: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            db,
            files_dir,
            rt: tokio::runtime::Handle::current(),
        })
    }

    pub async fn get(&self, id: &ImageId) -> Result<Option<(Vec<u8>, String)>, ApiError> {
        let bytes = match tokio::fs::read(self.files_dir.join("images").join(id.as_str())).await {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(anyhow::Error::new(e).context("read image").into()),
        };
        let mime = schema::images::table
            .find(id.as_str())
            .select(schema::images::mime)
            .first::<String>(&mut self.db.get().await?)
            .await
            .optional()?
            .unwrap_or_else(|| "image/jpeg".into());
        Ok(Some((bytes, mime)))
    }

    /// Store image bytes in the content-addressed image store: id = sha256 hex,
    /// bytes at `{files_dir}/images/{id}`, row in the `images` table. Duplicate
    /// bytes are a no-op (same id). Returns the id for referencing the image as
    /// `/api/images/{id}`.
    pub async fn store(&self, bytes: &[u8], mime: &str) -> anyhow::Result<ImageId> {
        let id = sha256_hex(bytes);
        let dims = mandara_formats::imgdim::image_dimensions(bytes);
        let dir = self.files_dir.join("images");
        tokio::fs::create_dir_all(&dir)
            .await
            .with_context(|| format!("create images dir {}", dir.display()))?;
        let path = dir.join(&id);
        if !path.exists() {
            tokio::fs::write(&path, bytes)
                .await
                .with_context(|| format!("write image {}", path.display()))?;
        }
        use diesel_async::RunQueryDsl as _;
        diesel::insert_into(schema::images::table)
            .values((
                schema::images::created_at.eq(chrono::Utc::now()),
                schema::images::id.eq(&id),
                schema::images::mime.eq(mime),
                schema::images::size.eq(i64::try_from(bytes.len())
                    .context("image size exceeds SQLite integer range")?),
                dims.map(|(width, height)| ImageDimensions { width, height }),
            ))
            .on_conflict_do_nothing()
            .execute(&mut self.db.get().await?)
            .await?;
        Ok(ImageId::from_sha256_hex(id).expect("sha256 hex is always a valid image id"))
    }

    /// Ingest boundary for parsed book files: stores every extracted image in
    /// the image store and rewrites the parser's ingest placeholders
    /// (`src="image:{n}"`) to canonical `/api/images/{id}` references, so all
    /// stored chapter HTML — uploads and plugin materializations alike — uses
    /// one image reference format.
    pub async fn ingest_parsed_book(&self, parsed: &mut ParsedBook) -> anyhow::Result<()> {
        if parsed.images.is_empty() {
            return Ok(());
        }
        let mut ids = Vec::with_capacity(parsed.images.len());
        for image in &parsed.images {
            ids.push(self.store(&image.bytes, &image.mime).await?);
        }
        for chapter in &mut parsed.chapters {
            for (n, id) in ids.iter().enumerate() {
                let placeholder = format!("src=\"image:{n}\"");
                // width/height attributes reserve layout space before the
                // bytes load (otherwise every image load grows the page and
                // the reader view keeps re-anchoring while scrolling).
                let reference =
                    match mandara_formats::imgdim::image_dimensions(&parsed.images[n].bytes) {
                        Some((w, h)) => {
                            format!("src=\"/api/images/{id}\" width=\"{w}\" height=\"{h}\"")
                        }
                        None => format!("src=\"/api/images/{id}\""),
                    };
                if chapter.content.contains(&placeholder) {
                    chapter.content = chapter.content.replace(&placeholder, &reference);
                }
            }
        }
        Ok(())
    }

    /// Look up stored dimensions for the `/api/images/{id}` references in
    /// `html` and add width/height attributes to the img tags (best-effort:
    /// any lookup failure returns the HTML unchanged). This is the DB-backed
    /// wrapper around the pure [`annotate_image_dimensions`] (covered by the
    /// tests directly).
    pub(super) async fn with_stored_dims(&self, html: &str) -> String {
        let ids: HashSet<_> = image_ids_in_html(html).collect();
        let dims = self
            .stored_dimensions(ids)
            .try_collect::<HashMap<_, _>>()
            .await
            .unwrap_or_default();
        annotate_image_dimensions(html, &dims)
    }

    /// Resolve shared image references once and annotate chapters in place.
    pub(super) async fn with_stored_dims_many(&self, chapters: &mut [Chapter]) {
        let ids: HashSet<_> = chapters
            .iter()
            .flat_map(|chapter| image_ids_in_html(&chapter.content))
            .collect();
        let dims = self
            .stored_dimensions(ids)
            .try_collect::<HashMap<_, _>>()
            .await
            .unwrap_or_default();
        for chapter in chapters {
            chapter.content = annotate_image_dimensions(&chapter.content, &dims);
        }
    }

    /// Stream stored image dimensions in batches; callers decide whether to deduplicate IDs.
    pub(super) fn stored_dimensions<'a>(
        &'a self,
        ids: impl IntoIterator<Item = &'a str, IntoIter: Send> + 'a,
    ) -> impl Stream<Item = Result<(String, (i64, i64)), ApiError>> + Send + 'a {
        stream::iter(ids)
            .chunks(QUERY_BATCH_SIZE)
            .then(move |batch| async move {
                let rows: Vec<(String, Option<i64>, Option<i64>)> = schema::images::table
                    .filter(schema::images::id.eq_any(batch))
                    .select((
                        schema::images::id,
                        schema::images::width,
                        schema::images::height,
                    ))
                    .load(&mut self.db.get().await?)
                    .await?;
                Ok::<_, ApiError>(stream::iter(
                    rows.into_iter()
                        .filter_map(|(id, w, h)| w.zip(h).map(|dims| (id, dims)))
                        .map(Ok),
                ))
            })
            .try_flatten()
    }
}

impl mandara_plugin::host::ImageStore for DbImageStore {
    fn store_image(&self, bytes: &[u8], mime: &str) -> Result<String, ImageStoreError> {
        Ok(self.rt.block_on(self.store(bytes, mime))?.to_string())
    }
}

/// Iterate over borrowed image reference IDs in HTML order, preserving duplicates.
pub(super) fn image_ids_in_html(html: &str) -> impl Iterator<Item = &str> {
    const NEEDLE: &str = "src=\"/api/images/";
    let mut rest = html;
    std::iter::from_fn(move || {
        let pos = rest.find(NEEDLE)?;
        let (id, after) = rest[pos + NEEDLE.len()..].split_once('"')?;
        rest = after;
        Some(id)
    })
}

/// Add `width`/`height` attributes to `/api/images/{id}` `<img>` tags that
/// lack them (plugin-generated chapter HTML; the dimensions live in the
/// image store from when the plugin stored the bytes). Best-effort: on a
/// lookup error the HTML is returned unchanged.
pub fn annotate_image_dimensions(html: &str, dims_by_id: &HashMap<String, (i64, i64)>) -> String {
    const NEEDLE: &str = "src=\"/api/images/";
    if dims_by_id.is_empty() || !html.contains(NEEDLE) {
        return html.to_string();
    }
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(pos) = rest.find(NEEDLE) {
        let after_id = &rest[pos + NEEDLE.len()..];
        let Some(id_len) = after_id.find('"') else {
            break;
        };
        let id = &after_id[..id_len];
        let Some(tag_end_rel) = after_id[id_len..].find('>') else {
            break;
        };
        let tag_end = pos + NEEDLE.len() + id_len + tag_end_rel;
        // Insert before a self-closing tag's `/` (`<img … />`), otherwise
        // directly before the `>`.
        let insert_at = if tag_end > 0 && rest.as_bytes()[tag_end - 1] == b'/' {
            tag_end - 1
        } else {
            tag_end
        };
        out.push_str(&rest[..insert_at]);
        let already = rest[pos..insert_at].contains("width=");
        if let (false, Some((w, h))) = (already, dims_by_id.get(id)) {
            out.push_str(&format!(" width=\"{w}\" height=\"{h}\""));
        }
        out.push_str(&rest[insert_at..tag_end]);
        rest = &rest[tag_end..];
    }
    out.push_str(rest);
    out
}
