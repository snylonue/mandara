use super::*;

/// A failed rebuild must leave the previous readable chapter available.
#[tokio::test]
async fn failed_rebuild_keeps_the_last_readable_chapter() {
    let f = Fixture::new().await;
    f.sql(
        "INSERT INTO sources (id, kind, wasm_file) VALUES ('missing', 'plugin', 'missing.wasm');
         INSERT INTO books (id, title) VALUES ('book', '示例');
         INSERT INTO book_files (id, book_id, source, external_id, format, content_mode, chapter_count)
         VALUES ('file', 'book', 'missing', 'volume', 'plugin', 'chapters', 1);
         INSERT INTO chapters (file_id, idx, title, content) VALUES ('file', 0, '序章', '<p>旧正文</p>');",
    ).await;
    let token = f.token("user", Role::User);
    let uri = "/api/files/file/chapters/0";
    let before = request(f.app(), "GET", uri, Some(&token), "").await;
    assert_eq!(before.status(), StatusCode::OK);
    let chapter = response_json(before).await;
    let rebuild = request(f.app(), "POST", "/api/files/file/rebuild", Some(&token), "").await;
    assert_eq!(rebuild.status(), StatusCode::BAD_REQUEST);
    let after = request(f.app(), "GET", uri, Some(&token), "").await;
    assert_eq!(after.status(), StatusCode::OK);
    assert_eq!(response_json(after).await, chapter);
}

/// If a reparse fails partway through, none of its replacement chapters become visible.
#[tokio::test]
async fn failed_reparse_rolls_back_all_chapter_replacements() {
    use crate::schema::chapters;
    use diesel::QueryDsl as _;
    use diesel_async::RunQueryDsl as _;

    let f = Fixture::new().await;
    let text = "第一章 出发\n新正文甲\n第二章 归来\n新正文乙";
    let digest = f.state.blobs.put(text.as_bytes()).await.unwrap();
    f.sql(&format!(
        "INSERT INTO books (id, title) VALUES ('book', '示例');
         INSERT INTO book_files (id, book_id, source, external_id, format, content_mode, chapter_count, orig_ext, orig_size, orig_sha256)
         VALUES ('file', 'book', 'local', 'upload', 'txt', 'file', 2, 'txt', {}, '{digest}');
         INSERT INTO chapters (file_id, idx, title, content) VALUES
             ('file', 0, '原第一章', '旧正文甲'), ('file', 1, '原第二章', '旧正文乙');
         CREATE TRIGGER fail_second_insert BEFORE INSERT ON chapters WHEN NEW.idx = 1
         BEGIN SELECT RAISE(ABORT, 'second chapter write failed'); END;",
        text.len(),
    )).await;
    let db = &f.state.diesel_db;
    let snapshot = async || {
        chapters::table
            .order(chapters::idx)
            .select((chapters::title, chapters::content))
            .load::<(String, Option<String>)>(&mut db.get().await.unwrap())
            .await
            .unwrap()
    };
    let before = snapshot().await;
    let result =
        crate::service::library::reparse_originals(db, &f.state.blobs, &f.state.images).await;
    match result {
        Err(error) => assert!(
            error.to_string().contains("second chapter write failed"),
            "{error:#}"
        ),
        Ok(counts) => assert_eq!(counts, (0, 1)),
    }
    assert_eq!(snapshot().await, before);
}

/// A late failure preserves saved progress and cannot undo an earlier file's successful reparse.
#[tokio::test]
async fn late_reparse_failure_preserves_progress_and_previous_file_commit() {
    use crate::schema::{book_files, sessions};
    use diesel::QueryDsl as _;
    use diesel_async::RunQueryDsl as _;

    let f = Fixture::new().await;
    let text = "第一章 出发\n新正文";
    let digest = f.state.blobs.put(text.as_bytes()).await.unwrap();
    f.sql(&format!(
        "INSERT INTO books (id, title) VALUES ('book', '示例');
         INSERT INTO book_files (id, book_id, source, external_id, format, content_mode, chapter_count, toc, orig_ext, orig_size, orig_sha256, created_at) VALUES
           ('first', 'book', 'local', 'a', 'txt', 'file', 0, '', 'txt', {size}, '{digest}', '2025-01-01T00:00:00Z'),
           ('last', 'book', 'local', 'b', 'txt', 'file', 2, 'old', 'txt', {size}, '{digest}', '2025-01-02T00:00:00Z');
         INSERT INTO chapters (file_id, idx, title, content) VALUES
           ('last', 0, '原第一章', '旧正文甲'), ('last', 1, '原第二章', '旧正文乙');
         INSERT INTO sessions (id, user_id, file_id, label, chapter_idx, fraction, reading_session_id)
           SELECT 'progress', user_id, 'last', label, 1, 0.5, id FROM reading_sessions WHERE user_id = 'user';
         CREATE TRIGGER fail_reset AFTER UPDATE OF chapter_idx ON sessions WHEN NEW.chapter_idx = 0
           BEGIN SELECT RAISE(ABORT, 'session reset failed'); END;",
        size = text.len(),
    )).await;
    let db = &f.state.diesel_db;
    let err = crate::service::library::reparse_originals(db, &f.state.blobs, &f.state.images)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("session reset failed"), "{err:#}");
    let library = f.state.library();
    let first = library.get_file("first").await.unwrap().unwrap();
    assert_eq!(first.chapter_count, 1);
    assert!(
        library
            .get_chapter(&first, 0)
            .await
            .unwrap()
            .content
            .contains("新正文")
    );
    let last = library.get_file("last").await.unwrap().unwrap();
    assert_eq!(last.chapter_count, 2);
    assert_eq!(
        library.get_chapter(&last, 1).await.unwrap().content,
        "旧正文乙"
    );
    let mut conn = db.get().await.unwrap();
    let toc = book_files::table
        .find("last")
        .select(book_files::toc)
        .first::<String>(&mut conn)
        .await
        .unwrap();
    assert_eq!(toc, "old");
    let progress = sessions::table
        .find("progress")
        .select((sessions::chapter_idx, sessions::fraction))
        .first::<(i64, f64)>(&mut conn)
        .await
        .unwrap();
    assert_eq!(progress, (1, 0.5));
}

/// A deletion racing with an attachment cannot silently cascade over the newly attached edition.
#[tokio::test]
async fn deleting_a_book_cannot_cascade_over_a_concurrent_attachment() {
    use diesel::connection::{InstrumentationEvent, SimpleConnection as _};
    use diesel::{Connection as _, SqliteConnection};
    use diesel_async::AsyncConnection as _;

    let f = Fixture::new().await;
    f.sql("INSERT INTO books (id, title) VALUES ('book', '示例');")
        .await;
    // WAL lets the deletion read the old snapshot while the attachment is uncommitted.
    let mut writer =
        SqliteConnection::establish(f.dir.path().join("test.db").to_str().unwrap()).unwrap();
    writer
        .batch_execute(
            "PRAGMA foreign_keys = ON;
         BEGIN IMMEDIATE;
         INSERT INTO book_files (id, book_id, source, external_id)
         VALUES ('attached', 'book', 'local', 'upload');",
        )
        .unwrap();

    // Commit just before deletion takes the write lock. A transactional implementation
    // takes that lock before checking for files, rather than after an empty check.
    let db = &f.state.diesel_db;
    db.resize(1);
    let mut pending = Some(writer);
    db.get()
        .await
        .unwrap()
        .set_instrumentation(move |event: InstrumentationEvent<'_>| {
            let writing = match event {
                InstrumentationEvent::BeginTransaction { .. } => true,
                InstrumentationEvent::StartQuery { query, .. } => {
                    let sql = query.to_string();
                    sql.starts_with("DELETE ") || sql.starts_with("BEGIN")
                }
                _ => false,
            };
            if writing && let Some(mut writer) = pending.take() {
                writer.batch_execute("COMMIT").unwrap();
            }
        });
    let token = f.token("user", Role::User);
    let response = request(f.app(), "DELETE", "/api/books/book", Some(&token), "").await;
    let file = f.state.library().get_file("attached").await.unwrap();
    assert_eq!(
        (response.status(), file.is_some()),
        (StatusCode::CONFLICT, true)
    );
    assert_eq!(response_json(response).await["files"], json!(["attached"]));
}

/// An attachment that loses the race with deletion must fail instead of creating an orphaned file.
#[tokio::test]
async fn attachment_cannot_commit_after_book_deletion() {
    use diesel::connection::SimpleConnection as _;
    use diesel::result::{DatabaseErrorKind, Error};
    use diesel::{Connection as _, SqliteConnection};

    let f = Fixture::new().await;
    f.sql("INSERT INTO books (id, title) VALUES ('book', '示例');")
        .await;
    let mut writer =
        SqliteConnection::establish(f.dir.path().join("test.db").to_str().unwrap()).unwrap();
    writer.batch_execute("PRAGMA foreign_keys = ON").unwrap();
    let token = f.token("user", Role::User);
    let response = request(f.app(), "DELETE", "/api/books/book", Some(&token), "").await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let result = writer.batch_execute(
        "INSERT INTO book_files (id, book_id, source, external_id)
         VALUES ('attached', 'book', 'local', 'upload');",
    );
    assert!(
        matches!(
            result,
            Err(Error::DatabaseError(
                DatabaseErrorKind::ForeignKeyViolation,
                _
            ))
        ),
        "{result:?}"
    );
    assert!(
        f.state
            .library()
            .get_file("attached")
            .await
            .unwrap()
            .is_none()
    );
}

async fn book_in_series() -> Fixture {
    let f = Fixture::new().await;
    f.sql(
        "INSERT INTO series (id, title) VALUES ('series', '系列');
         INSERT INTO books (id, title, series_id, volume_no)
         VALUES ('book', '第二卷', 'series', 2);",
    )
    .await;
    f
}

async fn patch_error(response: Response, status: StatusCode) -> String {
    assert_eq!(response.status(), status);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
    let body = response_json(response).await;
    let message = body["error"].as_str().unwrap();
    assert!(!message.is_empty());
    message.to_owned()
}

/// An explicit null removes series membership, but zero cannot identify a volume in a series.
#[tokio::test]
async fn explicit_null_unassigns_a_book_and_zero_is_not_a_valid_volume() {
    let f = book_in_series().await;
    let token = f.token("user", Role::User);
    let patch =
        async |body: &str| request(f.app(), "PATCH", "/api/books/book", Some(&token), body).await;
    let response = patch(r#"{"series_id":null}"#).await;
    assert_eq!(response.status(), StatusCode::OK);
    let unassigned = f.state.library().get_book("book").await.unwrap().unwrap();
    let zero = patch(r#"{"series_id":"series","volume_no":0}"#).await;
    assert_eq!((unassigned.series_id, unassigned.volume_no), (None, 0));
    patch_error(zero, StatusCode::BAD_REQUEST).await;
    let persisted = f.state.library().get_book("book").await.unwrap().unwrap();
    assert!(persisted.series_id.is_none());
    assert_eq!(persisted.volume_no, 0);
}

/// A title edit preserves the volume number; explicit null requests automatic numbering.
#[tokio::test]
async fn omitted_and_null_volume_numbers_have_distinct_patch_semantics() {
    let f = book_in_series().await;
    f.sql("INSERT INTO books (id, title, series_id, volume_no) VALUES ('other', '第四卷', 'series', 4);")
        .await;
    let token = f.token("user", Role::User);
    for (body, volume) in [
        (r#"{"title":"新版"}"#, 2),
        (r#"{"volume_no":7}"#, 7),
        (r#"{"volume_no":null}"#, 5),
        (r#"{"volume_no":3}"#, 3),
        (r#"{"series_id":"series"}"#, 5),
    ] {
        let response = request(f.app(), "PATCH", "/api/books/book", Some(&token), body).await;
        assert_eq!(response.status(), StatusCode::OK, "{body}");
        let persisted = f.state.library().get_book("book").await.unwrap().unwrap();
        assert_eq!(persisted.series_id.as_deref(), Some("series"));
        assert_eq!(persisted.volume_no, volume, "{body}");
    }
}

/// Invalid JSON, media type and request size return distinct
/// errors without committing book changes.
#[tokio::test]
async fn book_patch_json_rejections_preserve_status_and_leave_the_book_unchanged() {
    let f = book_in_series().await;
    let token = f.token("user", Role::User);
    for (body, status) in [
        (
            r#"{"volume_no":7,"ext":[]}"#,
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (r#"{"volume_no":7"#, StatusCode::BAD_REQUEST),
    ] {
        let response = request(f.app(), "PATCH", "/api/books/book", Some(&token), body).await;
        patch_error(response, status).await;
    }
    let missing_content_type = Request::patch("/api/books/book")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::from(r#"{"volume_no":7}"#))
        .unwrap();
    let response = f.app().oneshot(missing_content_type).await.unwrap();
    patch_error(response, StatusCode::UNSUPPORTED_MEDIA_TYPE).await;

    let limited =
        crate::routes::router(f.state.clone(), 0, &f.dir.path().join("frontend")).unwrap();
    let response = request(limited, "PATCH", "/api/books/book", Some(&token), "{}").await;
    patch_error(response, StatusCode::PAYLOAD_TOO_LARGE).await;
    let book = f.state.library().get_book("book").await.unwrap().unwrap();
    assert_eq!(book.volume_no, 2);
}

/// An invalid ISBN rejects the entire edit, including otherwise valid title and volume changes.
#[tokio::test]
async fn invalid_metadata_patch_does_not_commit_a_volume_change() {
    let f = book_in_series().await;
    let before = f.state.library().get_book("book").await.unwrap().unwrap();
    let token = f.token("user", Role::User);
    let response = request(
        f.app(),
        "PATCH",
        "/api/books/book",
        Some(&token),
        r#"{"title":"新版","description":"修订","volume_no":7,"ext":{"isbn":"invalid"}}"#,
    )
    .await;
    let error = patch_error(response, StatusCode::BAD_REQUEST).await;
    assert!(error.contains("ISBN"));
    let book = f.state.library().get_book("book").await.unwrap().unwrap();
    assert_eq!(book.volume_no, 2);
    assert_eq!(json!(book), json!(before));
}

/// A volume conflict or late database error rolls back the
/// same fields that a valid mixed patch commits.
#[tokio::test]
async fn mixed_book_patch_commits_only_after_all_fields_succeed() {
    let f = book_in_series().await;
    f.sql(r#"UPDATE books SET ext = '{"subtitle":"旧副标题","language":"zh"}' WHERE id = 'book';
             INSERT INTO books (id, title, series_id, volume_no) VALUES ('other', '第三卷', 'series', 3);
             CREATE TRIGGER reject_title AFTER UPDATE OF title ON books WHEN NEW.title = '拒绝'
               BEGIN SELECT RAISE(ABORT, 'title update failed'); END;"#).await;
    let token = f.token("user", Role::User);
    let snapshot = async || json!(f.state.library().get_book("book").await.unwrap().unwrap());
    let before = snapshot().await;
    for (title, volume, expected) in [
        ("冲突", 3, StatusCode::CONFLICT),
        ("拒绝", 7, StatusCode::INTERNAL_SERVER_ERROR),
        ("新版", 7, StatusCode::OK),
    ] {
        let body = json!({
            "title": title, "description": "修订", "series_id": "series", "volume_no": volume,
            "ext": {"subtitle": null, "publisher": "新出版社"}
        });
        let response = request(
            f.app(),
            "PATCH",
            "/api/books/book",
            Some(&token),
            &body.to_string(),
        )
        .await;
        let after = snapshot().await;
        if expected == StatusCode::OK {
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response_json(response).await, after);
            assert_eq!(after["title"], title);
            assert_eq!(after["description"], "修订");
            assert_eq!(after["volume_no"], volume);
            assert_eq!(
                after["ext"],
                json!({"language":"zh", "publisher":"新出版社"})
            );
        } else {
            patch_error(response, expected).await;
            assert_eq!(after, before);
        }
    }
}
