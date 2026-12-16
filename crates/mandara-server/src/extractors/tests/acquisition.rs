use diesel::QueryDsl as _;
use diesel_async::RunQueryDsl as _;

use super::*;

async fn acquire(
    fixture: &Fixture,
    token: &str,
    fields: &[(&str, &str)],
    upload: bool,
) -> Response {
    post_multipart(fixture, "/api/books", token, fields, upload).await
}

async fn post_multipart(
    fixture: &Fixture,
    uri: &str,
    token: &str,
    fields: &[(&str, &str)],
    upload: bool,
) -> Response {
    let boundary = "mandara-acquisition-test";
    let mut body = String::new();
    for (name, value) in fields {
        body.push_str(&format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        ));
    }
    if upload {
        body.push_str(&format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"示例.txt\"\r\nContent-Type: text/plain\r\n\r\n第一章 正文\n本地上传正文。\r\n"));
    }
    body.push_str(&format!("--{boundary}--\r\n"));
    fixture
        .app()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap()
}

/// Browsing the example source does not populate the shared library until a reader acquires a book.
#[tokio::test]
async fn hello_is_imported_only_when_acquired() {
    let f = Fixture::with_plugin_file(Some("hello.wasm")).await;
    let admin = f.token("admin", Role::Admin);
    let user = f.token("user", Role::User);
    let response = request(
        f.app(),
        "POST",
        "/api/plugins/instances",
        Some(&admin),
        r#"{"name":"示例源","wasm_file":"hello.wasm"}"#,
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let info = response_json(response).await;
    let id = info["id"].as_str().unwrap();
    let response = request(
        f.app(),
        "GET",
        &format!("/api/plugins/{id}/search?q=hello"),
        Some(&user),
        "",
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let results = response_json(response).await;
    assert_eq!(results["total"], 2);
    assert_eq!(results["items"][0]["id"], "hello-1");
    assert_eq!(
        crate::schema::books::table
            .count()
            .get_result::<i64>(&mut f.state.diesel_db.get().await.unwrap())
            .await
            .unwrap(),
        0
    );

    let response = acquire(
        &f,
        &user,
        &[
            ("meta_plugin_source", id),
            ("meta_plugin_book_id", "hello-1"),
            ("plugin_source", id),
            ("plugin_book_id", "hello-1"),
        ],
        false,
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let body = response_json(response).await;
    let entry = &body["books"][0];
    assert_eq!(entry["book"]["title"], "Hello Mandara（Mandara 示例库）");
    assert_eq!(entry["files"][0]["external_id"], "hello-content-1");
    assert_eq!(entry["files"][0]["chapter_count"], 2);
    let file = &entry["files"][0];
    assert_eq!(file["source"], id);
    assert_eq!(file["label"], "示例源");
    f.state.plugins().rename(id, "新名称").await.unwrap();
    let stored = f
        .state
        .library()
        .get_file(file["id"].as_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.source, id);
    assert_eq!(stored.label, "新名称");
}

/// Content source fields cannot double as metadata selectors for uploads or bare entries.
#[tokio::test]
async fn plugin_metadata_requires_explicit_metadata_fields() {
    let f = Fixture::with_plugin(true).await;
    let user = f.token("user", Role::User);
    for upload in [true, false] {
        let metadata_only = if upload { "false" } else { "true" };
        let fields = [
            ("metadata_only", metadata_only),
            ("plugin_source", "fixture"),
            ("plugin_book_id", "hello-1"),
        ];
        assert_eq!(
            acquire(&f, &user, &fields, upload).await.status(),
            StatusCode::BAD_REQUEST
        );
        let fields = [
            ("metadata_only", metadata_only),
            ("meta_plugin_source", "fixture"),
            (
                "meta_plugin_book_id",
                if upload { "hello-1" } else { "hello-2" },
            ),
        ];
        let response = acquire(&f, &user, &fields, upload).await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let body = response_json(response).await;
        let books = body["books"].as_array().unwrap();
        assert_eq!(books.len(), 1);
        assert_eq!(books[0]["book"]["has_metadata_source"], true);
        assert_eq!(
            books[0]["files"].as_array().unwrap().len(),
            usize::from(upload)
        );
    }
}

/// Omitting the configuration must not silently reset a plugin to its defaults.
#[tokio::test]
async fn plugin_updates_require_an_explicit_config() {
    let f = Fixture::with_plugin(true).await;
    let admin = f.token("admin", Role::Admin);
    let response = request(
        f.app(),
        "PUT",
        "/api/plugins/fixture/config",
        Some(&admin),
        "{}",
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        response_json(response).await["error"]
            .as_str()
            .unwrap()
            .contains("config")
    );
}

/// An empty library still has a permanent local source that cannot be managed as a plugin.
#[tokio::test]
async fn local_is_permanent_and_not_a_plugin_even_in_an_empty_library() {
    let f = Fixture::new().await;
    let admin = f.token("admin", Role::Admin);
    let listed = request(f.app(), "GET", "/api/plugins", Some(&admin), "").await;
    assert_eq!(response_json(listed).await, json!([]));
    for (method, path, body) in [
        (
            "PATCH",
            "/api/plugins/instances/local",
            r#"{"name":"上传"}"#,
        ),
        (
            "PUT",
            "/api/plugins/instances/local/enabled",
            r#"{"enabled":false}"#,
        ),
        ("GET", "/api/plugins/local/config-schema", ""),
        ("PUT", "/api/plugins/local/config", r#"{"config":{}}"#),
        ("DELETE", "/api/plugins/instances/local", ""),
    ] {
        assert_eq!(
            request(f.app(), method, path, Some(&admin), body)
                .await
                .status(),
            StatusCode::NOT_FOUND,
            "{method} {path}"
        );
    }
    let mut conn = f.state.diesel_db.get().await.unwrap();
    for invalid in [
        "DELETE FROM sources WHERE id='local'",
        "UPDATE sources SET created_at='changed' WHERE id='local'",
        "INSERT OR REPLACE INTO sources(id, kind) VALUES ('local', 'local')",
        "INSERT INTO sources(id, kind) VALUES ('other', 'local')",
        "INSERT INTO sources(id, kind) VALUES ('bad', 'plugin')",
    ] {
        assert!(conn.batch_execute(invalid).await.is_err(), "{invalid}");
    }
    assert_eq!(
        crate::schema::sources::table
            .select(crate::schema::sources::id)
            .load::<String>(&mut conn)
            .await
            .unwrap(),
        ["local"]
    );
}

/// Attaching plugin content alone does not give a manually
/// described book a metadata refresh source.
#[tokio::test]
async fn refresh_requires_a_metadata_source_not_a_plugin_file() {
    let f = Fixture::with_plugin(true).await;
    let token = f.token("user", Role::User);
    f.sql(
        "INSERT INTO books (id, title, meta_source, meta_external_id) VALUES
            ('metadata', '旧书名', 'fixture', 'hello-1'),
            ('manual', '手动书名', NULL, NULL);
         INSERT INTO book_files (id, book_id, source, external_id, content_mode)
            VALUES ('file', 'manual', 'fixture', 'hello-content-1', 'chapters');",
    )
    .await;

    for (id, has_source, status) in [
        ("metadata", true, StatusCode::OK),
        ("manual", false, StatusCode::BAD_REQUEST),
    ] {
        let uri = format!("/api/books/{id}");
        let detail = request(f.app(), "GET", &uri, Some(&token), "").await;
        assert_eq!(detail.status(), StatusCode::OK);
        let entry = response_json(detail).await;
        assert_eq!(entry["book"]["has_metadata_source"], has_source);
        let refreshed = request(f.app(), "POST", &format!("{uri}/refresh"), Some(&token), "").await;
        assert_eq!(refreshed.status(), status);
    }
}

/// References to either metadata or file content independently
/// prevent deletion of the source instance.
#[tokio::test]
async fn deletion_protects_independent_plugin_metadata_and_content_sources() {
    let f = Fixture::with_plugin(true).await;
    let admin = f.token("admin", Role::Admin);
    let user = f.token("user", Role::User);
    let meta = f
        .state
        .plugins()
        .register("fixture.wasm", Some("fixture"))
        .await
        .unwrap();
    let response = acquire(
        &f,
        &user,
        &[
            ("meta_plugin_source", &meta.id),
            ("meta_plugin_book_id", "hello-1"),
            ("plugin_source", "fixture"),
            ("plugin_book_id", "hello-1"),
        ],
        false,
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let body = response_json(response).await;
    let entry = &body["books"][0];
    let book = entry["book"]["id"].as_str().unwrap();
    let file = entry["files"][0]["id"].as_str().unwrap();
    f.sql(
        "INSERT INTO plugin_state(instance_id, key, value)
           SELECT id, 'retained', X'FF' FROM sources WHERE kind='plugin';",
    )
    .await;
    for (source, books, files) in [
        (meta.id.as_str(), json!([book]), json!([])),
        ("fixture", json!([]), json!([file])),
    ] {
        let uri = format!("/api/plugins/instances/{source}");
        let response = request(f.app(), "DELETE", &uri, Some(&admin), "").await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let conflict = response_json(response).await;
        assert_eq!(conflict["books"], books);
        assert_eq!(conflict["files"], files);
        assert_eq!(conflict["series"], json!([]));
    }
    use diesel::ExpressionMethods as _;
    assert_eq!(
        crate::schema::plugin_state::table
            .filter(crate::schema::plugin_state::key.eq("retained"))
            .count()
            .get_result::<i64>(&mut f.state.diesel_db.get().await.unwrap())
            .await
            .unwrap(),
        2
    );
    let uri = format!("/api/books/{book}/refresh");
    assert_eq!(
        request(f.app(), "POST", &uri, Some(&user), "")
            .await
            .status(),
        StatusCode::OK
    );
}

/// A failed chapter write rolls back the file and both provider associations in the acquisition.
#[tokio::test]
async fn a_late_chapter_failure_rolls_back_both_sources_and_the_file() {
    let f = Fixture::with_plugin(true).await;
    let meta = f
        .state
        .plugins()
        .register("fixture.wasm", None)
        .await
        .unwrap();
    f.sql(
        "CREATE TRIGGER reject_chapter BEFORE INSERT ON chapters WHEN NEW.idx=1
           BEGIN SELECT RAISE(ABORT, 'test chapter failure'); END;",
    )
    .await;
    let response = acquire(
        &f,
        &f.token("user", Role::User),
        &[
            ("meta_plugin_source", &meta.id),
            ("meta_plugin_book_id", "hello-1"),
            ("plugin_source", "fixture"),
            ("plugin_book_id", "hello-1"),
        ],
        false,
    )
    .await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let mut conn = f.state.diesel_db.get().await.unwrap();
    assert_eq!(
        crate::schema::books::table
            .count()
            .get_result::<i64>(&mut conn)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        crate::schema::chapters::table
            .count()
            .get_result::<i64>(&mut conn)
            .await
            .unwrap(),
        0
    );
    f.state.plugins().unregister(&meta.id).await.unwrap();
    f.state.plugins().unregister("fixture").await.unwrap();
}

/// Even without books, a series reference protects an
/// unavailable plugin until the series is removed.
#[tokio::test]
async fn series_alone_protects_an_unloaded_plugin_until_removed() {
    let f = Fixture::new().await;
    let admin = f.token("admin", Role::Admin);
    f.sql("INSERT INTO sources (id, kind, wasm_file, enabled) VALUES ('missing', 'plugin', 'missing.wasm', 0);
           INSERT INTO series (id, title, meta_source, meta_external_id) VALUES ('s', '系列', 'missing', 'external');").await;
    let uri = "/api/plugins/instances/missing";
    let response = request(f.app(), "DELETE", uri, Some(&admin), "").await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(response_json(response).await["series"], json!(["s"]));
    for path in ["/api/series/s", uri] {
        assert_eq!(
            request(f.app(), "DELETE", path, Some(&admin), "")
                .await
                .status(),
            StatusCode::NO_CONTENT
        );
    }
    assert_eq!(
        request(f.app(), "DELETE", uri, Some(&admin), "")
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
}

/// Attaching an edition rejects malformed multipart metadata and trims the supplied label.
#[tokio::test]
async fn file_attachment_uses_the_shared_multipart_extractor() {
    let f = Fixture::new().await;
    f.sql("INSERT INTO books(id,title) VALUES('book','书籍');")
        .await;
    let token = f.token("user", Role::User);
    let uri = "/api/books/book/files";
    for (field, value) in [("ext", "[]"), ("ext", "{"), ("authors", "{}")] {
        let response = post_multipart(&f, uri, &token, &[(field, value)], true).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(response_json(response).await["error"], "invalid JSON");
    }

    let fields = [("visibility", "private"), ("label", "  另一版本  ")];
    let response = post_multipart(&f, uri, &token, &fields, true).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let file = response_json(response).await;
    assert_eq!(file["book_id"], "book");
    assert_eq!(file["label"], "另一版本");
}

/// A reader other than the importer can change the label of a shared plugin edition.
#[tokio::test]
async fn readers_can_rename_plugin_content_added_by_another_user() {
    let f = Fixture::with_plugin(true).await;
    f.state
        .plugins()
        .set_config("fixture", json!({"site-name":"示例"}))
        .await
        .unwrap();
    f.sql("INSERT INTO books(id,title) VALUES('book','书籍');")
        .await;
    let uploader = f.token("user", Role::User);
    let other = f.token("other", Role::User);
    let fields = [
        ("book_id", "book"),
        ("plugin_source", "fixture"),
        ("plugin_book_id", "hello-content-1"),
    ];
    let response = acquire(&f, &uploader, &fields, false).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let body = response_json(response).await;
    let file = &body["books"][0]["files"][0];
    let id = file["id"].as_str().unwrap();
    let uri = format!("/api/files/{id}");
    assert_eq!(
        request(f.app(), "GET", &uri, Some(&other), "")
            .await
            .status(),
        StatusCode::OK
    );
    let response = request(
        f.app(),
        "PATCH",
        &uri,
        Some(&other),
        r#"{"label":"校对版"}"#,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response_json(response).await["label"], "校对版");
}

/// Empty book and series entries can be organized and removed by a different signed-in reader.
#[tokio::test]
async fn another_reader_can_organize_and_delete_empty_library_entries() {
    let f = Fixture::new().await;
    let first = f.token("user", Role::User);
    let other = f.token("other", Role::User);
    let response = acquire(
        &f,
        &first,
        &[("metadata_only", "true"), ("title", "第一卷")],
        false,
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let result = response_json(response).await;
    let book = &result["books"][0]["book"];
    assert!(book.get("created_by").is_none());
    let id = book["id"].as_str().unwrap();
    let response = request(
        f.app(),
        "POST",
        "/api/series",
        Some(&first),
        r#"{"title":"示例系列"}"#,
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let series = response_json(response).await;
    assert!(series.get("created_by").is_none());
    let series_uri = format!("/api/series/{}", series["id"].as_str().unwrap());
    let book_uri = format!("/api/books/{id}");
    for uri in [&book_uri, &series_uri] {
        assert_eq!(
            request(f.app(), "GET", uri, None, "").await.status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            request(f.app(), "GET", uri, Some(&other), "")
                .await
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            request(f.app(), "PATCH", uri, Some(&other), r#"{"title":"新标题"}"#)
                .await
                .status(),
            StatusCode::OK
        );
    }
    let response = request(
        f.app(),
        "PUT",
        &format!("{series_uri}/members"),
        Some(&other),
        &json!({"book_ids":[id]}).to_string(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response_json(response).await["books"][0]["book"]["id"], id);
    for uri in [&series_uri, &book_uri] {
        assert_eq!(
            request(f.app(), "DELETE", uri, Some(&other), "")
                .await
                .status(),
            StatusCode::NO_CONTENT
        );
    }
}

/// An upload creates local metadata and makes the resulting book available to other accounts.
#[tokio::test]
async fn uploads_use_local_metadata_and_are_shared_with_other_readers() {
    let f = Fixture::with_plugin(true).await;
    let uploader = f.token("user", Role::User);
    let other = f.token("other", Role::User);
    let response = acquire(&f, &uploader, &[], true).await;
    let status = response.status();
    let body = response_json(response).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let metadata_source = crate::schema::books::table
        .find(body["books"][0]["book"]["id"].as_str().unwrap())
        .select(crate::schema::books::meta_source)
        .first::<Option<String>>(&mut f.state.diesel_db.get().await.unwrap())
        .await
        .unwrap();
    assert_eq!(body["books"][0]["book"]["title"], "示例");
    assert_eq!(metadata_source, None);
    let file = &body["books"][0]["files"][0];
    assert_eq!(file["source"], "local");
    assert!(file.get("visibility").is_none() && file.get("owner_id").is_none());
    let uri = format!("/api/files/{}", file["id"].as_str().unwrap());
    assert_eq!(
        request(f.app(), "GET", &uri, Some(&other), "")
            .await
            .status(),
        StatusCode::OK
    );
    let share = request(
        f.app(),
        "POST",
        &format!("{uri}/shares"),
        Some(&other),
        &serde_json::json!({"file_ids":[file["id"]]}).to_string(),
    )
    .await;
    assert_eq!(share.status(), StatusCode::CREATED);
    assert_eq!(
        request(f.app(), "DELETE", &uri, Some(&other), "")
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
}
