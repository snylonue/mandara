use super::*;

#[tokio::test]
async fn failed_rebuild_keeps_the_last_readable_chapter() {
    let f = Fixture::new().await;
    f.sql(
        "INSERT INTO sources (id, kind, wasm_file) VALUES ('missing', 'plugin', 'missing.wasm');
         INSERT INTO books (id, title) VALUES ('book', '示例');
         INSERT INTO book_files (id, book_id, source, external_id, format, visibility, owner_id, content_mode, chapter_count)
         VALUES ('file', 'book', 'missing', 'volume', 'plugin', 'public', 'user', 'chapters', 1);
         INSERT INTO chapters (file_id, idx, title, content) VALUES ('file', 0, '序章', '<p>旧正文</p>');",
    ).await;
    let token = f.token("user", Role::User);
    let uri = "/api/files/file/chapters/0";
    let before = request(f.app(), "GET", uri, Some(&token), "").await;
    assert_eq!(before.status(), StatusCode::OK);
    let chapter = response_json(before).await;
    let rebuild = request(
        f.app(),
        "POST",
        "/api/files/file/rematerialize",
        Some(&token),
        "",
    )
    .await;
    assert_eq!(rebuild.status(), StatusCode::BAD_REQUEST);
    let after = request(f.app(), "GET", uri, Some(&token), "").await;
    assert_eq!(after.status(), StatusCode::OK);
    assert_eq!(response_json(after).await, chapter);
}
