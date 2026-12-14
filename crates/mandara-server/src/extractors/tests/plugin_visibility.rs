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
    let boundary = "mandara-visibility-test";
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
        ("PUT", "/api/plugins/local/config", "{}"),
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

#[tokio::test]
async fn refresh_requires_a_metadata_source_not_a_plugin_file() {
    let f = Fixture::with_plugin(true).await;
    let token = f.token("user", Role::User);
    f.sql(
        "INSERT INTO books (id, title, created_by, meta_source, meta_external_id) VALUES
            ('metadata', '旧书名', 'user', 'fixture', 'hello-1'),
            ('manual', '手动书名', 'user', NULL, NULL);
         INSERT INTO book_files (id, book_id, source, external_id, owner_id, content_mode, visibility)
            VALUES ('file', 'manual', 'fixture', 'hello-content-1', 'user', 'chapters', 'public');",
    ).await;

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

#[tokio::test]
async fn file_attachment_uses_the_shared_multipart_extractor() {
    let f = Fixture::new().await;
    f.sql("INSERT INTO books(id,title,created_by) VALUES('book','书籍','user');")
        .await;
    let token = f.token("user", Role::User);
    let uri = "/api/books/book/files";
    for (field, value, error) in [
        (
            "visibility",
            "invalid",
            "visibility must be 'public' or 'private'",
        ),
        ("ext", "[]", "invalid JSON"),
        ("ext", "{", "invalid JSON"),
        ("authors", "{}", "invalid JSON"),
    ] {
        let response = post_multipart(&f, uri, &token, &[(field, value)], true).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(response_json(response).await["error"], error);
    }

    let response = post_multipart(&f, uri, &token, &[("label", "  另一版本  ")], true).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let file = response_json(response).await;
    assert_eq!(file["book_id"], "book");
    assert_eq!(file["visibility"], "private");
    assert_eq!(file["label"], "另一版本");
}

#[tokio::test]
async fn plugin_content_defaults_public_and_rejects_private_before_writing() {
    let f = Fixture::with_plugin(true).await;
    f.state
        .plugins()
        .set_config("fixture", json!({"site-name":"示例"}))
        .await
        .unwrap();
    f.sql("INSERT INTO books(id,title,created_by) VALUES('book','书籍','user');")
        .await;
    let owner = f.token("user", Role::User);
    let other = f.token("other", Role::User);
    let fields = [
        ("book_id", "book"),
        ("plugin_source", "fixture"),
        ("plugin_book_id", "hello-content-1"),
    ];
    let mut private = fields.to_vec();
    private.push(("visibility", "private"));
    let response = acquire(&f, &owner, &private, false).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        response_json(response).await["error"],
        "plugin content must be public"
    );
    assert!(
        f.state
            .library()
            .files_of_book(
                "book",
                &User {
                    id: "user".into(),
                    username: "user".into(),
                    role: Role::Admin,
                    created_at: Utc::now(),
                }
            )
            .await
            .unwrap()
            .is_empty()
    );

    let response = acquire(&f, &owner, &fields, false).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let body = response_json(response).await;
    let file = &body["books"][0]["files"][0];
    assert_eq!(file["visibility"], "public");
    let id = file["id"].as_str().unwrap();
    let uri = format!("/api/files/{id}");
    assert_eq!(
        request(f.app(), "GET", &uri, Some(&other), "")
            .await
            .status(),
        StatusCode::OK
    );
    // Owners and administrators cannot hide plugin content or partly apply a patch.
    for token in [&owner, &f.token("admin", Role::Admin)] {
        let response = request(
            f.app(),
            "PATCH",
            &uri,
            Some(token),
            r#"{"visibility":"private","label":"不应保存"}"#,
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let unchanged = f.state.library().get_file(id).await.unwrap().unwrap();
        assert_eq!(unchanged.visibility, mandara_core::Visibility::Public);
        assert_ne!(unchanged.label, "不应保存");
    }
    assert_eq!(
        request(f.app(), "PATCH", &uri, Some(&other), r#"{"label":"他人"}"#)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let response = request(
        f.app(),
        "PATCH",
        &uri,
        Some(&owner),
        r#"{"visibility":"public","label":"公开版本"}"#,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response_json(response).await["label"], "公开版本");

    // A parsed plugin EPUB is still plugin content, not a local upload.
    f.sql("UPDATE book_files SET format='epub',content_mode='file';")
        .await;
    assert_eq!(
        request(
            f.app(),
            "PATCH",
            &uri,
            Some(&owner),
            r#"{"visibility":"private"}"#
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn uploads_use_local_metadata_and_keep_private_default() {
    let f = Fixture::with_plugin(true).await;
    let owner = f.token("user", Role::User);
    let other = f.token("other", Role::User);
    let response = acquire(&f, &owner, &[], true).await;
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
    assert_eq!(file["visibility"], "private");
    let uri = format!("/api/files/{}", file["id"].as_str().unwrap());
    assert_eq!(
        request(f.app(), "GET", &uri, Some(&other), "")
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    for visibility in ["public", "private"] {
        let response = request(
            f.app(),
            "PATCH",
            &uri,
            Some(&owner),
            &json!({"visibility":visibility}).to_string(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response_json(response).await["visibility"], visibility);
    }
    let response = acquire(&f, &owner, &[("visibility", "public")], true).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    assert_eq!(
        response_json(response).await["books"][0]["files"][0]["visibility"],
        "public"
    );
}
