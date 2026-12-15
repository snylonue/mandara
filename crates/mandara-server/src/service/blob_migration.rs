//! Import the split storage layout before serving requests.

use std::io::ErrorKind;

use anyhow::Context as _;
use diesel::{ExpressionMethods as _, OptionalExtension as _, QueryDsl as _};
use diesel_async::{AsyncConnection as _, RunQueryDsl as _};

use mandara_core::model::Sha256Digest;

use super::blobs::{BlobStore, sha256_digest};
use crate::{db::DieselDb, schema};

/// Only migrate files referenced by this database. Unrecognized or orphaned
/// files remain untouched. Each import can be retried after interruption.
pub async fn migrate(db: &DieselDb, blobs: &BlobStore) -> anyhow::Result<()> {
    let mut conn = db.get().await?;
    let images_dir = blobs.root().join("images");
    for (dir, images) in [(blobs.root(), false), (images_dir.as_path(), true)] {
        let mut entries = match tokio::fs::read_dir(dir).await {
            Ok(entries) => entries,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        while let Some(entry) = entries.next_entry().await? {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if !entry.file_type().await?.is_file() {
                continue;
            }
            let digest = if images {
                let Ok(digest) = name.parse::<Sha256Digest>() else {
                    continue;
                };
                diesel::select(diesel::dsl::exists(
                    schema::images::table.find(name).select(schema::images::id),
                ))
                .get_result::<bool>(&mut conn)
                .await?
                .then_some(digest)
            } else {
                let Some((id, ext @ ("epub" | "txt"))) = name.rsplit_once('.') else {
                    continue;
                };
                schema::book_files::table
                    .find(id)
                    .filter(schema::book_files::orig_ext.eq(ext))
                    .select(schema::book_files::orig_sha256)
                    .first::<Option<String>>(&mut conn)
                    .await
                    .optional()?
                    .flatten()
                    .map(Sha256Digest::try_from)
                    .transpose()
                    .with_context(|| format!("invalid original digest for {id}"))?
            };
            if let Some(digest) = digest {
                let legacy = entry.path();
                blobs.import(&legacy, &digest).await?;
                tokio::fs::remove_file(&legacy)
                    .await
                    .with_context(|| format!("remove legacy file {}", legacy.display()))?;
            }
        }
    }

    // The SQL migration stages old covers, keeping their MIME on the book.
    // Process one BLOB at a time and forget it only after publishing the bytes.
    while let Some((id, bytes)) = schema::legacy_book_covers::table
        .first::<(String, Vec<u8>)>(&mut conn)
        .await
        .optional()?
    {
        let digest = sha256_digest(&bytes);
        blobs.import_bytes(&digest, &bytes).await?;
        conn.transaction::<_, diesel::result::Error, _>(async |conn| {
            diesel::update(schema::books::table.find(&id))
                .set(schema::books::cover_sha256.eq(digest.as_str()))
                .execute(conn)
                .await?;
            diesel::delete(schema::legacy_book_covers::table.find(&id))
                .execute(conn)
                .await?;
            Ok(())
        })
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
