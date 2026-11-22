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
mod tests {
    use super::*;
    use diesel_async::SimpleAsyncConnection as _;

    #[tokio::test]
    async fn legacy_layout_migrates_and_resumes_without_discarding_mismatched_bytes() {
        let dir = crate::test_support::tempdir("mandara-legacy-blobs-");
        let db = crate::db::connect_diesel(&dir.path().join("test.db")).unwrap();
        let bytes = b"same object in all three legacy locations";
        let digest = sha256_digest(bytes);
        let mut conn = db.get().await.unwrap();
        conn.batch_execute(&format!(
            "CREATE TABLE books (id TEXT PRIMARY KEY NOT NULL, cover BLOB, cover_mime TEXT);
             CREATE TABLE book_files (id TEXT PRIMARY KEY NOT NULL, orig_ext TEXT, orig_sha256 TEXT);
             CREATE TABLE images (id TEXT PRIMARY KEY NOT NULL);
             INSERT INTO books VALUES ('book', CAST('{}' AS BLOB), 'image/gif');
             INSERT INTO book_files VALUES ('edition', 'txt', '{digest}');
             INSERT INTO images VALUES ('{digest}');",
            std::str::from_utf8(bytes).unwrap(),
        ))
        .await
        .unwrap();
        conn.batch_execute(include_str!("../../migrations/0028_cover_objects.sql"))
            .await
            .unwrap();

        let files = dir.path().join("files");
        let images = files.join("images");
        tokio::fs::create_dir_all(&images).await.unwrap();
        let original = files.join("edition.txt");
        let image = images.join(digest.as_str());
        let orphan = files.join("unreferenced.txt");
        tokio::fs::write(&original, bytes).await.unwrap();
        tokio::fs::write(&image, b"wrong contents").await.unwrap();
        tokio::fs::write(&orphan, bytes).await.unwrap();

        let blobs = BlobStore::new(files);
        let error = migrate(&db, &blobs).await.unwrap_err();
        assert!(error.to_string().contains("does not match digest"));
        assert!(!original.exists());
        assert_eq!(tokio::fs::read(&image).await.unwrap(), b"wrong contents");
        assert_eq!(blobs.get(&digest).await.unwrap().unwrap(), bytes);

        tokio::fs::write(&image, bytes).await.unwrap();
        migrate(&db, &blobs).await.unwrap();
        migrate(&db, &blobs).await.unwrap();
        assert!(!image.exists());
        assert!(orphan.exists());
        let cover = schema::books::table
            .find("book")
            .select((schema::books::cover_sha256, schema::books::cover_mime))
            .first::<(Option<String>, Option<String>)>(&mut conn)
            .await
            .unwrap();
        assert_eq!(cover, (Some(digest.to_string()), Some("image/gif".into())));
        assert_eq!(blobs.get(&digest).await.unwrap().unwrap(), bytes);
        assert_eq!(
            schema::legacy_book_covers::table
                .count()
                .get_result::<i64>(&mut conn)
                .await
                .unwrap(),
            0
        );
    }
}
