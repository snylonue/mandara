use super::*;
use crate::service::library::{AcquireContent, AcquireMetadata, MetadataOverrides};
use mandara_core::model::Visibility;

#[tokio::test]
async fn shared_bytes_do_not_share_permissions_or_deletion() {
    let f = Fixture::new().await;
    let library = f.state.library();
    let user = User {
        id: "user".into(),
        username: "user".into(),
        role: Role::User,
        created_at: Utc::now(),
    };
    let bytes = "第一章 示例\n同一个原件。\n".as_bytes();
    let overrides = MetadataOverrides::default();
    let acquire = || {
        library.acquire_book(
            &user,
            AcquireContent::File {
                bytes,
                filename: "book.txt",
            },
            AcquireMetadata::New {
                overrides: &overrides,
            },
            Visibility::Private,
            "",
        )
    };
    let first = acquire().await.unwrap();
    let second = acquire().await.unwrap();
    let a = first.file.unwrap();
    let b = second.file.unwrap();
    let digest = &a.original.as_ref().unwrap().sha256;
    assert_ne!(a.id, b.id);
    assert_eq!(digest, &b.original.as_ref().unwrap().sha256);

    let image_url = format!("/api/images/{digest}");
    assert_eq!(
        request(f.app(), "GET", &image_url, None, "").await.status(),
        StatusCode::NOT_FOUND
    );
    let download = format!("/api/files/{}/download", b.id);
    let other = f.token("other", Role::User);
    assert_eq!(
        request(f.app(), "GET", &download, Some(&other), "")
            .await
            .status(),
        StatusCode::FORBIDDEN
    );

    library.delete_file(&a.id).await.unwrap();
    let token = f.token("user", Role::User);
    let response = request(f.app(), "GET", &download, Some(&token), "").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(response.into_body(), usize::MAX).await.unwrap(),
        bytes
    );

    // Cover MIME and public chapter-image MIME remain independent metadata,
    // even when their data happens to match the same retained original.
    library
        .replace_cover(&first.book.id, bytes, "image/gif")
        .await
        .unwrap();
    assert_eq!(
        request(f.app(), "GET", &image_url, None, "").await.status(),
        StatusCode::NOT_FOUND
    );
    let image = f.state.images.store(bytes, "image/png").await.unwrap();
    assert_eq!(image.as_str(), digest);
    library.delete_file(&b.id).await.unwrap();
    let response = request(f.app(), "GET", &image_url, None, "").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "image/png");
    let cover_url = format!("/api/books/{}/cover", first.book.id);
    let response = request(f.app(), "GET", &cover_url, None, "").await;
    assert_eq!(response.headers()[header::CONTENT_TYPE], "image/gif");
    assert_eq!(
        to_bytes(response.into_body(), usize::MAX).await.unwrap(),
        bytes
    );

    let root = f.dir.path().join("files");
    let files = std::fs::read_dir(root.join(&digest[..2])).unwrap();
    assert_eq!(files.count(), 1);
    assert!(!root.join("objects").exists());
    assert!(!root.join("images").exists());
}
