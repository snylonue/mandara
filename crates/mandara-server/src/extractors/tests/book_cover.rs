use super::*;

const COVER: &str = "/api/books/book/cover";
const GIF: &[u8] = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff\x21\xf9\x04\x01\x00\x00\x00\x00\x2c\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02\x44\x01\x00\x3b";

async fn put(app: Router, uri: &str, token: Option<&str>, files: &[&[u8]]) -> Response {
    const BOUNDARY: &str = "mandara-cover-test";
    let mut body = Vec::new();
    for file in files {
        // Deliberately incorrect MIME and extension: only the bytes decide.
        body.extend_from_slice(format!("--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"cover.svg\"\r\nContent-Type: image/svg+xml\r\n\r\n").as_bytes());
        body.extend_from_slice(file);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
    let mut req = Request::builder().method("PUT").uri(uri).header(
        header::CONTENT_TYPE,
        format!("multipart/form-data; boundary={BOUNDARY}"),
    );
    if let Some(token) = token {
        req = req.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    app.oneshot(req.body(Body::from(body)).unwrap())
        .await
        .unwrap()
}

async fn assert_cover(fixture: &Fixture, expected: &[u8]) {
    let response = request(fixture.app(), "GET", COVER, None, "").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(response.headers()[header::CONTENT_TYPE], "image/gif");
    assert_eq!(
        response.headers()[header::X_CONTENT_TYPE_OPTIONS],
        "nosniff"
    );
    assert_eq!(
        to_bytes(response.into_body(), 4096).await.unwrap(),
        expected
    );
}

#[tokio::test]
async fn only_metadata_owner_or_admin_can_upload_or_replace_a_cover() {
    let fixture = Fixture::new().await;
    fixture
        .sql("INSERT INTO books (id, title, created_by, cover_url) VALUES ('book', 'Title', 'user', 'https://example.com/cover.png');")
        .await;
    let owner = fixture.token("user", Role::User);
    let other = fixture.token("other", Role::User);
    let admin = fixture.token("admin", Role::Admin);

    let missing = request(fixture.app(), "GET", COVER, None, "").await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    assert_eq!(missing.headers()[header::CACHE_CONTROL], "no-store");
    for (uri, token, expected) in [
        (COVER, None, StatusCode::UNAUTHORIZED),
        (COVER, Some(other.as_str()), StatusCode::FORBIDDEN),
        (
            "/api/books/missing/cover",
            Some(owner.as_str()),
            StatusCode::NOT_FOUND,
        ),
        (COVER, Some(owner.as_str()), StatusCode::NO_CONTENT),
    ] {
        let response = put(fixture.app(), uri, token, &[GIF]).await;
        if response.status() != expected {
            let actual = response.status();
            let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
            panic!(
                "expected {expected}, got {actual}: {}",
                String::from_utf8_lossy(&bytes)
            );
        }
    }
    assert_cover(&fixture, GIF).await;

    let mut replacement = GIF.to_vec();
    replacement[13] = 0x40; // Different palette, still the same format.
    assert_eq!(
        put(fixture.app(), COVER, Some(&admin), &[&replacement])
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_cover(&fixture, &replacement).await;
    let book = fixture
        .state
        .library()
        .get_book("book")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        book.cover_url.as_deref(),
        Some("https://example.com/cover.png")
    );
}

#[tokio::test]
async fn book_mutations_reject_before_reading_the_body() {
    async fn unexpected_body() -> Result<axum::body::Bytes, std::io::Error> {
        panic!("book mutation polled the body before authorization");
    }

    let fixture = Fixture::new().await;
    fixture
        .sql("INSERT INTO books (id, title, created_by) VALUES ('book', 'Title', 'user');")
        .await;
    let owner = fixture.token("user", Role::User);
    let other = fixture.token("other", Role::User);
    for (method, suffix, content_type) in [
        ("PUT", "/cover", "multipart/form-data; boundary=unused"),
        ("PATCH", "", "application/json"),
    ] {
        for (id, token, expected) in [
            ("book", None, StatusCode::UNAUTHORIZED),
            ("book", Some(&other), StatusCode::FORBIDDEN),
            ("missing", Some(&owner), StatusCode::NOT_FOUND),
        ] {
            let mut req = Request::builder()
                .method(method)
                .uri(format!("/api/books/{id}{suffix}"))
                .header(header::CONTENT_TYPE, content_type);
            if let Some(token) = token {
                req = req.header(header::AUTHORIZATION, format!("Bearer {token}"));
            }
            let body = Body::from_stream(futures_util::stream::once(unexpected_body()));
            let response = fixture
                .app()
                .oneshot(req.body(body).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), expected, "{method} {id}{suffix}");
        }
    }
}

#[tokio::test]
async fn recognizes_all_supported_cover_formats_without_decoding() {
    let fixture = Fixture::new().await;
    fixture
        .sql("INSERT INTO books (id, title, created_by) VALUES ('book', 'Title', 'user');")
        .await;
    let token = fixture.token("user", Role::User);
    let formats: [(&[u8], &str); 4] = [
        (b"\xff\xd8\xff\xe0", "image/jpeg"),
        (b"\x89PNG\r\n\x1a\n", "image/png"),
        (b"RIFF\x16\x00\x00\x00WEBPVP8X", "image/webp"),
        (GIF, "image/gif"),
    ];
    for (bytes, mime) in formats {
        assert_eq!(
            put(fixture.app(), COVER, Some(&token), &[bytes])
                .await
                .status(),
            StatusCode::NO_CONTENT,
            "{mime}",
        );
        let response = request(fixture.app(), "GET", COVER, None, "").await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], mime);
        assert_eq!(to_bytes(response.into_body(), 4096).await.unwrap(), bytes);
    }
}

#[tokio::test]
async fn invalid_upload_leaves_existing_cover_unchanged() {
    let fixture = Fixture::new().await;
    fixture
        .sql("INSERT INTO books (id, title, created_by) VALUES ('book', 'Title', 'user');")
        .await;
    let token = fixture.token("user", Role::User);
    assert_eq!(
        put(fixture.app(), COVER, Some(&token), &[GIF])
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    let invalid_form = "expected one file field named `file`";
    let unsupported = "cover must be a JPEG, PNG, WebP, or GIF image";
    for (files, error) in [
        (&[][..], invalid_form),
        (&[b"".as_slice()][..], unsupported),
        (&[b"<svg/>".as_slice()][..], unsupported),
        (&[GIF, GIF][..], invalid_form),
    ] {
        let response = put(fixture.app(), COVER, Some(&token), files).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(response_json(response).await["error"], error);
    }
    assert_cover(&fixture, GIF).await;
}

#[tokio::test]
async fn only_the_server_request_limit_applies_to_cover_size() {
    let fixture = Fixture::new().await;
    fixture
        .sql("INSERT INTO books (id, title, created_by) VALUES ('book', 'Title', 'user');")
        .await;
    let token = fixture.token("user", Role::User);
    let mut cover = GIF.to_vec();
    cover[6..8].copy_from_slice(&4097u16.to_le_bytes());
    cover.resize(5 * 1024 * 1024 + 1, 0);
    assert_eq!(
        put(fixture.app(), COVER, Some(&token), &[&cover])
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    let configured = crate::routes::router(
        fixture.state.clone(),
        1,
        &fixture.dir.path().join("frontend"),
    )
    .unwrap();
    assert_eq!(
        put(configured, COVER, Some(&token), &[&cover])
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
}
