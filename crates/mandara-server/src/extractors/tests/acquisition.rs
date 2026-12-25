use diesel::QueryDsl as _;
use diesel_async::RunQueryDsl as _;

use super::*;

async fn get_json(f: &Fixture, token: &str, uri: &str) -> Value {
    let response = request(f.app(), "GET", uri, Some(token), "").await;
    assert_eq!(response.status(), StatusCode::OK, "GET {uri}");
    response_json(response).await
}

async fn created(response: Response) -> Value {
    let status = response.status();
    let body = response_json(response).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    body
}

async fn create(f: &Fixture, token: &str, uri: &str, body: Value) -> Value {
    created(request(f.app(), "POST", uri, Some(token), &body.to_string()).await).await
}

fn catalog(book_id: &str) -> Value {
    json!({"kind":"plugin", "source":"fixture", "book_id":book_id})
}

fn attachment(content_id: &str) -> Value {
    json!({"content":{"source":"fixture", "content_id":content_id}})
}

#[derive(Clone, Copy, Debug)]
enum Part<'a> {
    Descriptor(&'a str),
    File(&'a str, &'a [u8]),
    LegacyField,
}

const TEXT: &[u8] = "第一章 正文\n本地上传正文。".as_bytes();
const TXT: Part<'static> = Part::File("示例.txt", TEXT);

async fn post_multipart(fixture: &Fixture, uri: &str, token: &str, parts: &[Part<'_>]) -> Response {
    use std::io::Write as _;

    let boundary = "mandara-acquisition-test";
    let mut body = Vec::new();
    for part in parts {
        write!(body, "--{boundary}\r\nContent-Disposition: form-data; ").unwrap();
        match part {
            // FormData encodes a JSON Blob with its own filename and media type.
            Part::Descriptor(json) => write!(body,
                "name=\"descriptor\"; filename=\"blob\"\r\nContent-Type: application/json\r\n\r\n{json}"
            ).unwrap(),
            Part::File(filename, bytes) => {
                write!(body, "name=\"file\"; filename=\"{filename}\"\r\nContent-Type: application/octet-stream\r\n\r\n").unwrap();
                body.extend_from_slice(bytes);
            }
            Part::LegacyField => write!(body, "name=\"metadata_only\"\r\n\r\nfalse").unwrap(),
        }
        body.extend_from_slice(b"\r\n");
    }
    write!(body, "--{boundary}--\r\n").unwrap();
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
    let base = format!("/api/plugins/{id}");
    let results = get_json(&f, &user, &format!("{base}/search?q=hello")).await;
    assert_eq!(results["total"], 2);
    assert_eq!(results["items"][0]["id"], "hello-1");
    let options = get_json(&f, &user, &format!("{base}/content-options?q=hello-1")).await;
    assert_eq!(options[0]["id"], "hello-content-1");
    assert_eq!(options[0]["available"], true);
    let preview = get_json(&f, &user, &format!("{base}/content?q=hello-content-1")).await;
    assert_eq!(
        preview,
        json!({"id":"hello-content-1", "mode":"chapters", "chapter_count":2})
    );
    assert_eq!(get_json(&f, &user, "/api/books").await, json!([]));

    let entry = create(
        &f,
        &user,
        "/api/books",
        json!({
            "metadata":{"kind":"plugin", "source":format!(" {id} "), "book_id":"　hello-1 "},
            "selected_contents":[{"content_id":format!(" {}　", preview["id"].as_str().unwrap())}]
        }),
    )
    .await;
    assert!(entry.get("books").is_none());
    assert_eq!(entry.get("series"), Some(&Value::Null));
    assert_eq!(entry["book"]["has_metadata_source"], true);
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
async fn attaching_content_never_selects_catalog_metadata() {
    let f = Fixture::with_plugin(true).await;
    let user = f.token("user", Role::User);
    let imported = create(
        &f,
        &user,
        "/api/books",
        json!({
            "metadata":catalog("hello-1"),
            "selected_contents":[{"content_id":"hello-content-1"}]
        }),
    )
    .await;
    let catalog_id = imported["book"]["id"].as_str().unwrap();
    let manual = create(
        &f,
        &user,
        "/api/books",
        json!({"metadata":{
            "kind":"manual", "title":"手填书目", "authors":["某作者"],
            "description":"手填简介", "cover_url":"https://example.org/cover.png",
            "ext":{"isbn":"0-306-40615-2", "custom":42}
        }}),
    )
    .await;
    assert_eq!(manual["files"], json!([]));
    assert_eq!(manual["book"]["title"], "手填书目");
    assert_eq!(manual["book"]["authors"], json!(["某作者"]));
    assert_eq!(manual["book"]["cover_url"], "https://example.org/cover.png");
    assert_eq!(manual["book"]["ext"]["isbn"], "9780306406157");
    assert_eq!(manual["book"]["ext"]["custom"], 42);
    assert_eq!(manual["book"]["has_metadata_source"], false);
    let id = manual["book"]["id"].as_str().unwrap();
    assert_ne!(id, catalog_id);
    let uri = format!("/api/books/{id}");
    let files = format!("{uri}/files");
    let file = create(&f, &user, &files, attachment("hello-content-1")).await;
    assert_eq!(file["external_id"], "hello-content-1");
    assert_eq!(file["book_id"], id);
    assert_ne!(file["id"], imported["files"][0]["id"]);
    let repeated = create(&f, &user, &files, attachment(" hello-content-1　")).await;
    assert_eq!(repeated, file);
    let rejected = request(
        f.app(),
        "POST",
        &files,
        Some(&user),
        &attachment("hello-1").to_string(),
    )
    .await;
    assert_eq!(rejected.status(), StatusCode::NOT_FOUND);
    let detail = get_json(&f, &user, &uri).await;
    assert_eq!(detail["book"], manual["book"]);
    assert_eq!(detail["files"], json!([file]));
    assert_eq!(
        get_json(&f, &user, &format!("/api/books/{catalog_id}")).await,
        imported
    );
    assert_eq!(
        get_json(&f, &user, "/api/books")
            .await
            .as_array()
            .unwrap()
            .len(),
        2
    );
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
    let entry = create(
        &f,
        &user,
        "/api/books",
        json!({
            "metadata":{"kind":"plugin", "source":meta.id, "book_id":"hello-1"},
            "selected_contents":[]
        }),
    )
    .await;
    assert_eq!(entry["files"], json!([]));
    let book = entry["book"]["id"].as_str().unwrap();
    let uri = format!("/api/books/{book}");
    // A local attachment target remains usable when its catalog is offline.
    f.state
        .plugins()
        .set_enabled(&meta.id, false)
        .await
        .unwrap();
    let attached = create(
        &f,
        &user,
        &format!("{uri}/files"),
        attachment("hello-content-2"),
    )
    .await;
    assert_eq!(attached["source"], "fixture");
    assert_eq!(attached["external_id"], "hello-content-2");
    let detail = get_json(&f, &user, &uri).await;
    assert_eq!(detail["book"], entry["book"]);
    assert_eq!(detail["files"], json!([attached]));
    f.state.plugins().set_enabled(&meta.id, true).await.unwrap();
    let file = attached["id"].as_str().unwrap();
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
async fn reimport_preserves_edits_membership_and_all_editions_until_explicit_refresh() {
    let f = Fixture::with_plugin(true).await;
    let user = f.token("user", Role::User);
    let other = f.token("other", Role::User);
    let metadata = catalog("hello-2");
    let first = create(
        &f,
        &user,
        "/api/books",
        json!({
            "metadata":metadata,
            "overrides":{"title":"导入标题", "ext":{"publisher":"新出版社", "language":"zh-CN"}},
            "selected_contents":[{"content_id":"hello-content-2", "label":"原版"}]
        }),
    )
    .await;
    let book = &first["book"];
    assert_eq!(book["title"], "导入标题");
    assert_eq!(book["ext"]["publisher"], "新出版社");
    assert_eq!(book["ext"]["pages"], 42);
    assert_eq!(book["ext"]["future_key"]["nested"], true);
    let uri = format!("/api/books/{}", book["id"].as_str().unwrap());
    let series = create(&f, &user, "/api/series", json!({"title":"本地系列"})).await;
    let patch = json!({"title":"人工校订", "series_id":series["id"], "volume_no":3});
    let response = request(f.app(), "PATCH", &uri, Some(&user), &patch.to_string()).await;
    assert_eq!(response.status(), StatusCode::OK);
    let edited = response_json(response).await;
    assert_eq!(edited["title"], "人工校订");

    let reused = create(
        &f,
        &other,
        "/api/books",
        json!({
            "metadata":metadata,
            "overrides":{"title":"忽略我", "ext":{"pages":99}},
            "selected_contents":[{"content_id":"hello-content-1", "label":"译本"}]
        }),
    )
    .await;
    assert_eq!(reused["book"], edited);
    assert_eq!(reused["series"]["id"], series["id"]);
    assert!(reused["series"].get("volume_count").is_none());
    let files = reused["files"].as_array().unwrap();
    assert_eq!(files.len(), 2);
    assert!(files.contains(&first["files"][0]));
    assert!(
        files
            .iter()
            .any(|file| file["external_id"] == "hello-content-1" && file["label"] == "译本")
    );
    assert_eq!(get_json(&f, &user, &uri).await, reused);
    let no_selections = create(&f, &other, "/api/books", json!({"metadata":metadata})).await;
    assert_eq!(no_selections, reused);

    let response = request(f.app(), "POST", &format!("{uri}/refresh"), Some(&user), "").await;
    assert_eq!(response.status(), StatusCode::OK);
    let refreshed = response_json(response).await;
    assert_eq!(refreshed["title"], "Hello Mandara·幕后");
    assert_eq!(refreshed["ext"]["publisher"], "Mandara Press");
    assert_eq!(get_json(&f, &user, &uri).await["files"], reused["files"]);
}

#[tokio::test]
async fn selection_order_and_duplicates_do_not_determine_book_identity() {
    let f = Fixture::with_plugin(true).await;
    let user = f.token("user", Role::User);
    let a = json!({"content_id":"hello-content-1", "label":"甲版"});
    let b = json!({"content_id":"hello-content-2", "label":"乙版"});
    let duplicate = json!({"content_id":" hello-content-1 ", "label":"重复版本"});
    // Hello enumerates just one suggestion. Selected IDs are validated via
    // get-content, not by restricting them to the current discovery result.
    let import = async |selections: Value| {
        create(
            &f,
            &user,
            "/api/books",
            json!({
                "metadata":catalog("hello-1"), "selected_contents":selections
            }),
        )
        .await
    };
    let entry = import(json!([b, a, duplicate])).await;
    assert_eq!(entry["book"]["title"], "Hello Mandara（Mandara 示例库）");
    assert_eq!(entry["book"]["has_metadata_source"], true);
    let files = entry["files"].as_array().unwrap();
    assert_eq!(files.len(), 2);
    for (id, label) in [("hello-content-1", "甲版"), ("hello-content-2", "乙版")] {
        let file = files.iter().find(|file| file["external_id"] == id).unwrap();
        assert_eq!(file["source"], "fixture");
        assert_eq!(file["label"], label);
        assert_eq!(file["book_id"], entry["book"]["id"]);
    }
    assert_eq!(import(json!([duplicate, a, b])).await, entry);
}

#[tokio::test]
async fn second_selection_failure_rolls_back_new_and_reused_imports() {
    let f = Fixture::with_plugin(true).await;
    let user = f.token("user", Role::User);
    // Only Hello's second edition declares chapter 2. Require a written
    // first edition so a failure during preparation cannot mask this case.
    f.sql(
        "CREATE TRIGGER reject_second BEFORE INSERT ON chapters
           WHEN NEW.idx = 2 AND EXISTS (
             SELECT 1 FROM chapters JOIN book_files ON chapters.file_id = book_files.id
             WHERE book_files.external_id = 'hello-content-1')
           BEGIN SELECT RAISE(ABORT, 'test chapter failure'); END;",
    )
    .await;
    let fail_import = async |second: &str, status: StatusCode| {
        let body = json!({
            "metadata":catalog("hello-1"),
            "selected_contents":[{"content_id":"hello-content-1"}, {"content_id":second}]
        });
        let response = request(
            f.app(),
            "POST",
            "/api/books",
            Some(&user),
            &body.to_string(),
        )
        .await;
        assert_eq!(response.status(), status);
    };
    fail_import("missing", StatusCode::NOT_FOUND).await;
    assert_eq!(get_json(&f, &user, "/api/books").await, json!([]));
    fail_import("hello-content-2", StatusCode::INTERNAL_SERVER_ERROR).await;
    assert_eq!(get_json(&f, &user, "/api/books").await, json!([]));
    assert_eq!(get_json(&f, &user, "/api/series").await, json!([]));
    assert_eq!(
        crate::schema::chapters::table
            .count()
            .get_result::<i64>(&mut f.state.diesel_db.get().await.unwrap())
            .await
            .unwrap(),
        0
    );

    let saved = create(
        &f,
        &user,
        "/api/books",
        json!({
            "metadata":catalog("hello-1"), "overrides":{"title":"已保存"}
        }),
    )
    .await;
    let uri = format!("/api/books/{}", saved["book"]["id"].as_str().unwrap());
    let files = format!("{uri}/files");
    let descriptor = Part::Descriptor("{}");
    let local = created(post_multipart(&f, &files, &user, &[descriptor, TXT]).await).await;
    let before = get_json(&f, &user, &uri).await;
    assert_eq!(before["files"], json!([local]));
    fail_import("hello-content-2", StatusCode::INTERNAL_SERVER_ERROR).await;
    assert_eq!(get_json(&f, &user, &uri).await, before);
    f.sql("DROP TRIGGER reject_second").await;
    let retried = create(
        &f,
        &user,
        "/api/books",
        json!({
            "metadata":catalog("hello-1"),
            "selected_contents":[{"content_id":"hello-content-1"}, {"content_id":"hello-content-2"}]
        }),
    )
    .await;
    assert_eq!(retried["book"], saved["book"]);
    assert_eq!(retried["files"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn independent_attachment_failure_does_not_undo_a_committed_import() {
    let f = Fixture::with_plugin(true).await;
    let user = f.token("user", Role::User);
    let saved = create(
        &f,
        &user,
        "/api/books",
        json!({
            "metadata":catalog("hello-1"), "selected_contents":[{"content_id":"hello-content-1"}]
        }),
    )
    .await;
    let uri = format!("/api/books/{}", saved["book"]["id"].as_str().unwrap());
    let files = format!("{uri}/files");
    let mut extra = attachment("hello-content-2");
    extra["label"] = json!("  另一版本  ");
    f.sql(
        "CREATE TRIGGER reject_extra BEFORE INSERT ON chapters WHEN NEW.idx=2
           BEGIN SELECT RAISE(ABORT, 'test chapter failure'); END;",
    )
    .await;
    let response = request(f.app(), "POST", &files, Some(&user), &extra.to_string()).await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(get_json(&f, &user, &uri).await, saved);
    f.sql("DROP TRIGGER reject_extra").await;
    let file = create(&f, &user, &files, extra).await;
    assert_eq!(file["label"], "另一版本");
    let detail = get_json(&f, &user, &uri).await;
    assert_eq!(detail["book"], saved["book"]);
    let files = detail["files"].as_array().unwrap();
    assert_eq!(files.len(), 2);
    assert!(files.contains(&saved["files"][0]));
    assert!(files.contains(&file));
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

#[tokio::test]
async fn imports_and_attachments_reject_mixed_or_incomplete_json_without_writes() {
    let f = Fixture::with_plugin(true).await;
    let user = f.token("user", Role::User);
    let manual = json!({"kind":"manual", "title":"书名"});
    let plugin = catalog("hello-1");
    let invalid = async |uri: &str, body: Value| {
        let response = request(f.app(), "POST", uri, Some(&user), &body.to_string()).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{uri}: {body}");
        assert!(response_json(response).await["error"].is_string());
    };
    for body in [
        json!({}),
        json!({"metadata":{"kind":"manual"}}),
        json!({"metadata":{"kind":"manual", "title":" \t"}}),
        json!({"metadata":{"kind":"manual", "title":"书名", "source":"fixture"}}),
        json!({"metadata":{"kind":"manual", "title":"书名", "authors":null}}),
        json!({"metadata":{"kind":"manual", "title":"书名", "description":null}}),
        json!({"metadata":{"kind":"manual", "title":"书名", "cover_url":null}}),
        json!({"metadata":{"kind":"manual", "title":"书名", "ext":null}}),
        json!({"metadata":{"kind":"manual", "title":"书名", "ext":{"isbn":"123"}}}),
        json!({"metadata":manual, "metadata_only":true}),
        json!({"metadata":manual, "selected_contents":[]}),
        json!({"metadata":manual, "overrides":{}}),
        json!({"metadata":manual, "edition":{}}),
        json!({"metadata":{"kind":"file"}}),
        json!({"metadata":{"kind":"plugin", "source":"fixture", "content_id":"hello-1"}}),
        json!({"metadata":{"kind":"plugin", "source":" ", "book_id":"hello-1"}}),
        json!({"metadata":catalog(" ")}),
        json!({"metadata":plugin, "overrides":{"title":" "}}),
        json!({"metadata":plugin, "overrides":{"title":null}}),
        json!({"metadata":plugin, "overrides":{"series_id":"other"}}),
        json!({"metadata":plugin, "book_id":"local"}),
        json!({"metadata":plugin, "selected_contents":null}),
        json!({"metadata":plugin, "selected_contents":[{"content_id":" "}]}),
        json!({"metadata":plugin, "selected_contents":[{"book_id":"hello-1"}]}),
        json!({"metadata":plugin, "selected_contents":[{"source":"fixture", "content_id":"hello-1"}]}),
    ] {
        invalid("/api/books", body).await;
    }
    assert_eq!(get_json(&f, &user, "/api/books").await, json!([]));

    let entry = create(&f, &user, "/api/books", json!({"metadata":manual})).await;
    let uri = format!("/api/books/{}", entry["book"]["id"].as_str().unwrap());
    let content = &attachment("hello-content-1")["content"];
    for body in [
        json!({}),
        json!({"content":{"kind":"file"}}),
        json!({"content":{"source":" ", "content_id":"hello-1"}}),
        json!({"content":{"kind":"plugin", "source":"fixture", "content_id":"hello-content-1"}}),
        attachment(" "),
        json!({"content":plugin}),
        json!({"content":content, "metadata":manual}),
        json!({"content":content, "overrides":{"title":"不能修改"}}),
        json!({"content":content, "book_id":entry["book"]["id"]}),
        json!({"content":content, "label":null}),
    ] {
        invalid(&format!("{uri}/files"), body).await;
    }
    assert_eq!(get_json(&f, &user, &uri).await, entry);
}

#[tokio::test]
async fn multipart_requires_one_file_and_one_strict_operation_specific_descriptor() {
    use Part::Descriptor;

    let f = Fixture::new().await;
    let user = f.token("user", Role::User);
    f.sql("INSERT INTO books(id,title) VALUES('book','书籍');")
        .await;
    let import = Descriptor(r#"{"edition":{}}"#);
    let attach = Descriptor(r#"{"label":"本地版"}"#);
    for (uri, descriptor, wrong) in [
        ("/api/books", import, attach),
        ("/api/books/book/files", attach, import),
    ] {
        for parts in [
            vec![TXT],
            vec![descriptor],
            vec![descriptor, TXT, TXT],
            vec![descriptor, TXT, descriptor],
            vec![descriptor, TXT, Part::LegacyField],
            vec![TXT, Descriptor("{")],
            vec![TXT, wrong],
        ] {
            let response = post_multipart(&f, uri, &user, &parts).await;
            assert_eq!(
                response.status(),
                StatusCode::BAD_REQUEST,
                "{uri}: {parts:?}"
            );
            assert!(response_json(response).await["error"].is_string());
        }
    }
    for (uri, descriptor) in [
        (
            "/api/books",
            json!({"metadata":{"kind":"manual", "title":"手动"}}),
        ),
        ("/api/books", json!({"metadata":catalog("hello-1")})),
        ("/api/books", json!({"selected_contents":[]})),
        ("/api/books", json!({"edition":null})),
        ("/api/books", json!({"edition":{"source":"fixture"}})),
        ("/api/books", json!({"overrides":{"ext":[]}})),
        ("/api/books", json!({"metadata":{"kind":"file"}})),
        ("/api/books", json!({"overrides":{"title":"  "}})),
        ("/api/books/book/files", json!({"content":{"kind":"file"}})),
        ("/api/books/book/files", attachment("hello-content-1")),
        (
            "/api/books/book/files",
            json!({"content":{"kind":"file", "book_id":"book"}}),
        ),
        (
            "/api/books/book/files",
            json!({"content":{"kind":"file"}, "metadata":{}}),
        ),
    ] {
        let descriptor = descriptor.to_string();
        let parts = [TXT, Descriptor(&descriptor)];
        let response = post_multipart(&f, uri, &user, &parts).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{descriptor}");
    }
    let entries = get_json(&f, &user, "/api/books").await;
    assert_eq!(entries.as_array().unwrap().len(), 1);
    assert_eq!(entries[0]["files"], json!([]));
}

// A one-pixel GIF and a single spine document suffice to distinguish metadata
// extraction from edition-only attachment of exactly the same bytes.
const COVER: &[u8] =
    b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff,\0\0\0\0\x01\0\x01\0\0\x02\x02D\x01\0;";

fn covered_epub() -> Vec<u8> {
    use std::io::{Cursor, Write as _};
    use zip::write::SimpleFileOptions;

    let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let mut add = |path: &str, data: &[u8]| {
        archive.start_file(path, options).unwrap();
        archive.write_all(data).unwrap();
    };
    add("mimetype", b"application/epub+zip");
    add("META-INF/container.xml", br#"<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
      <rootfiles><rootfile full-path="book.opf" media-type="application/oebps-package+xml"/></rootfiles>
    </container>"#);
    add("book.opf", r#"<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="uid">
      <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
        <dc:identifier id="uid">test</dc:identifier><dc:title>原书名</dc:title><dc:creator>原作者</dc:creator>
      </metadata>
      <manifest>
        <item id="cover" href="cover.gif" media-type="image/gif" properties="cover-image"/>
        <item id="chapter" href="chapter.xhtml" media-type="application/xhtml+xml"/>
      </manifest>
      <spine><itemref idref="chapter"/></spine>
    </package>"#.as_bytes());
    add("cover.gif", COVER);
    add(
        "chapter.xhtml",
        r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><p>正文。</p><img src="cover.gif" alt="插图"/></body></html>"#
            .as_bytes(),
    );
    archive.finish().unwrap().into_inner()
}

#[tokio::test]
async fn embedded_images_become_public_only_with_a_committed_edition() {
    use crate::service::blobs::sha256_digest;
    let f = Fixture::new().await;
    let user = f.token("user", Role::User);
    let bytes = covered_epub();
    let parts = [
        Part::File("示例.epub", &bytes),
        Part::Descriptor(r#"{"edition":{}}"#),
    ];
    let image = format!("/api/images/{}", sha256_digest(COVER));
    f.sql("CREATE TRIGGER reject_chapter BEFORE INSERT ON chapters BEGIN SELECT RAISE(ABORT, 'test failure'); END;").await;
    let failed = post_multipart(&f, "/api/books", &user, &parts).await;
    assert_eq!(failed.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        request(f.app(), "GET", &image, None, "").await.status(),
        StatusCode::NOT_FOUND
    );
    f.sql("DROP TRIGGER reject_chapter").await;
    let saved = created(post_multipart(&f, "/api/books", &user, &parts).await).await;
    let id = saved["files"][0]["id"].as_str().unwrap();
    let chapter = get_json(&f, &user, &format!("/api/files/{id}/chapters/0")).await;
    assert!(chapter["content"].as_str().unwrap().contains(&image));
    assert_eq!(
        request(f.app(), "GET", &image, None, "").await.status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn epub_metadata_only_keeps_cover_but_an_epub_attachment_never_backfills_one() {
    let f = Fixture::with_plugin(true).await;
    let user = f.token("user", Role::User);
    let bytes = covered_epub();
    let epub = Part::File("示例.epub", &bytes);
    let descriptor = Part::Descriptor(r#"{"overrides":{"description":"本地简介"}}"#);
    let entry = created(post_multipart(&f, "/api/books", &user, &[epub, descriptor]).await).await;
    assert_eq!(entry["book"]["title"], "原书名");
    assert_eq!(entry["book"]["authors"], json!(["原作者"]));
    assert_eq!(entry["book"]["description"], "本地简介");
    assert_eq!(entry["files"], json!([]));
    let uri = format!("/api/books/{}", entry["book"]["id"].as_str().unwrap());
    assert_eq!(get_json(&f, &user, &uri).await, entry);
    let cover = request(f.app(), "GET", &format!("{uri}/cover"), None, "").await;
    assert_eq!(cover.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(cover.into_body(), COVER.len()).await.unwrap(),
        COVER
    );
    assert_eq!(
        crate::schema::chapters::table
            .count()
            .get_result::<i64>(&mut f.state.diesel_db.get().await.unwrap())
            .await
            .unwrap(),
        0
    );

    let attach = Part::Descriptor(r#"{"label":"  另一版本  "}"#);
    let file =
        created(post_multipart(&f, &format!("{uri}/files"), &user, &[TXT, attach]).await).await;
    assert_eq!(file["format"], "txt");
    assert_eq!(file["label"], "另一版本");
    assert_eq!(get_json(&f, &user, &uri).await["book"], entry["book"]);

    let plugin = create(
        &f,
        &user,
        "/api/books",
        json!({"metadata":catalog("hello-1")}),
    )
    .await;
    let uri = format!("/api/books/{}", plugin["book"]["id"].as_str().unwrap());
    let file =
        created(post_multipart(&f, &format!("{uri}/files"), &user, &[attach, epub]).await).await;
    assert_eq!(file["format"], "epub");
    assert_eq!(file["chapter_count"], 1);
    let detail = get_json(&f, &user, &uri).await;
    assert_eq!(detail["book"], plugin["book"]);
    assert_eq!(detail["files"], json!([file]));
    let cover = request(f.app(), "GET", &format!("{uri}/cover"), None, "").await;
    assert_eq!(cover.status(), StatusCode::NOT_FOUND);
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
    let file = create(
        &f,
        &uploader,
        "/api/books/book/files",
        attachment("hello-content-1"),
    )
    .await;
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
    let result = create(
        &f,
        &first,
        "/api/books",
        json!({
            "metadata":{"kind":"manual", "title":"第一卷"}
        }),
    )
    .await;
    let book = &result["book"];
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
    let f = Fixture::new().await;
    let uploader = f.token("user", Role::User);
    let other = f.token("other", Role::User);
    let descriptor = Part::Descriptor(r#"{"edition":{"label":"精校版"}}"#);
    let body = created(post_multipart(&f, "/api/books", &uploader, &[descriptor, TXT]).await).await;
    assert_eq!(body["book"]["title"], "示例");
    assert_eq!(body["book"]["has_metadata_source"], false);
    assert_eq!(body["files"].as_array().unwrap().len(), 1);
    let file = &body["files"][0];
    assert_eq!(file["book_id"], body["book"]["id"]);
    assert_eq!(file["label"], "精校版");
    assert_eq!(file["chapter_count"], 1);
    assert_eq!(file["original"]["size"], TEXT.len());
    assert_eq!(file["source"], "local");
    assert!(file.get("visibility").is_none() && file.get("owner_id").is_none());
    let uri = format!("/api/files/{}", file["id"].as_str().unwrap());
    let download = request(f.app(), "GET", &format!("{uri}/download"), Some(&other), "").await;
    assert_eq!(download.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(download.into_body(), TEXT.len()).await.unwrap(),
        TEXT
    );
    let detail = get_json(&f, &other, &uri).await;
    assert_eq!(detail["chapters"][0]["title"], "第一章 正文");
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
