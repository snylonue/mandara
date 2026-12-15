use super::*;
use diesel_async::SimpleAsyncConnection as _;

/// Retrying an interrupted import moves verified legacy
/// objects without losing mismatches or orphans.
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
    conn.batch_execute(include_str!("../../../migrations/0028_cover_objects.sql"))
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
