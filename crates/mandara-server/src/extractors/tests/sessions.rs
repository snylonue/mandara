use super::*;

async fn json_request(f: &Fixture, method: &str, uri: &str, token: &str, body: Value) -> Value {
    let response = request(f.app(), method, uri, Some(token), &body.to_string()).await;
    assert!(
        response.status().is_success(),
        "{method} {uri}: {}",
        response.status()
    );
    response_json(response).await
}

/// A global reading context holds separate file positions,
/// and synchronization copies only one of them.
#[tokio::test]
async fn global_sessions_keep_file_progress_independent_and_sync_exactly_one_file() {
    let f = Fixture::new().await;
    f.sql(
        "INSERT INTO books (id, title) VALUES ('book', '示例');
        INSERT INTO book_files (id, book_id, source, external_id, format, chapter_count)
        VALUES ('first', 'book', 'local', 'first', 'txt', 10),
               ('second', 'book', 'local', 'second', 'txt', 10);",
    )
    .await;
    let token = f.token("user", Role::User);
    let contexts = json_request(&f, "GET", "/api/sessions", &token, json!(null)).await;
    assert_eq!(contexts.as_array().unwrap().len(), 1);
    assert!(contexts[0].get("is_default").is_none());
    let default = contexts[0]["id"].as_str().unwrap();
    let created = json_request(
        &f,
        "POST",
        "/api/sessions",
        &token,
        json!({"label":" 手机 "}),
    )
    .await;
    let phone = created["id"].as_str().unwrap();
    assert_eq!(created["label"], "手机");
    let reused = json_request(&f, "POST", "/api/sessions", &token, json!({"label":"手机"})).await;
    assert_eq!(reused["id"], phone);
    assert_eq!(
        json_request(
            &f,
            "GET",
            &format!("/api/sessions/{phone}/progress"),
            &token,
            json!(null)
        )
        .await,
        json!([])
    );
    let first = format!("/api/sessions/{default}/files/first/progress");
    let second = format!("/api/sessions/{default}/files/second/progress");
    json_request(
        &f,
        "PUT",
        &first,
        &token,
        json!({"chapter_idx":8,"in_chapter":{"fraction":0.9}}),
    )
    .await;
    let other_book = json_request(
        &f,
        "PUT",
        &second,
        &token,
        json!({"chapter_idx":4,"in_chapter":{"fraction":0.3}}),
    )
    .await;
    let source = json_request(
        &f,
        "PUT",
        &format!("/api/sessions/{phone}/files/first/progress"),
        &token,
        json!({"chapter_idx":2,"in_chapter":{"offset":120}}),
    )
    .await;
    // Partial writes and synchronization preserve the character-offset channel.
    let partial = json_request(
        &f,
        "PUT",
        &format!("/api/sessions/{phone}/files/first/progress"),
        &token,
        json!({"chapter_idx":3}),
    )
    .await;
    assert_eq!(partial["position"]["in_chapter"], json!({"offset":120}));
    let synced = json_request(
        &f,
        "POST",
        &format!("/api/sessions/{default}/files/first/sync"),
        &token,
        json!({"source_session_id":phone}),
    )
    .await;
    assert_eq!(synced["position"], partial["position"]);
    assert_eq!(synced["session_id"], default);
    assert_ne!(synced["id"], source["id"]);
    let all = json_request(
        &f,
        "GET",
        &format!("/api/sessions/{default}/progress"),
        &token,
        json!(null),
    )
    .await;
    assert_eq!(all.as_array().unwrap().len(), 2);
    assert_eq!(
        all.as_array()
            .unwrap()
            .iter()
            .find(|p| p["file_id"] == "second")
            .unwrap(),
        &other_book
    );
    let source_after = json_request(
        &f,
        "GET",
        &format!("/api/sessions/{phone}/progress"),
        &token,
        json!(null),
    )
    .await;
    assert_eq!(source_after, json!([partial]));
    // Rewriting a position keeps public progress links attached to a stable id.
    let share = json_request(
        &f,
        "POST",
        "/api/files/first/shares",
        &token,
        json!({"kind":"session", "file_ids":["first"], "session_id":synced["id"]}),
    )
    .await;
    let share_uri = format!("/api/shares/{}", share["token"].as_str().unwrap());
    let offset_view = response_json(request(f.app(), "GET", &share_uri, None, "").await).await;
    assert_eq!(
        offset_view["session"]["position"]["in_chapter"],
        json!({"offset":120})
    );
    let zero_offset = json_request(
        &f,
        "PUT",
        &first,
        &token,
        json!({"in_chapter":{"offset":0}}),
    )
    .await;
    assert_eq!(zero_offset["position"]["in_chapter"], json!({"offset":0}));
    json_request(
        &f,
        "PUT",
        &first,
        &token,
        json!({"chapter_idx":99,"in_chapter":{"fraction":2}}),
    )
    .await;
    let view = response_json(request(f.app(), "GET", &share_uri, None, "").await).await;
    assert_eq!(
        view["session"]["position"],
        json!({"chapter_idx":9,"in_chapter":{"fraction":1.0}})
    );
    let response = request(
        f.app(),
        "DELETE",
        &format!("/api/sessions/{phone}"),
        Some(&token),
        "",
    )
    .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        json_request(&f, "GET", "/api/files/first/sessions", &token, json!(null)).await["sessions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

/// Shared access to a file does not authorize reading or modifying another account's sessions.
#[tokio::test]
async fn shared_files_do_not_grant_access_to_another_users_sessions() {
    let f = Fixture::new().await;
    f.sql(
        "INSERT INTO books (id, title) VALUES ('book', '示例');
        INSERT INTO book_files (id, book_id, source, external_id, format, chapter_count)
        VALUES ('shared', 'book', 'local', 'shared', 'txt', 2);",
    )
    .await;
    let token = f.token("user", Role::User);
    let other = f.token("other", Role::User);
    let contexts = json_request(&f, "GET", "/api/sessions", &token, json!(null)).await;
    let id = contexts[0]["id"].as_str().unwrap();
    for (method, uri, auth, body, status) in [
        (
            "DELETE",
            format!("/api/sessions/{id}"),
            &other,
            json!({}),
            StatusCode::FORBIDDEN,
        ),
        (
            "GET",
            format!("/api/sessions/{id}/progress"),
            &other,
            json!({}),
            StatusCode::FORBIDDEN,
        ),
        (
            "PUT",
            format!("/api/sessions/{id}/files/shared/progress"),
            &other,
            json!({}),
            StatusCode::FORBIDDEN,
        ),
        (
            "PUT",
            format!("/api/sessions/{id}/files/shared/progress"),
            &token,
            json!({}),
            StatusCode::OK,
        ),
        (
            "POST",
            "/api/sessions".into(),
            &token,
            json!({"label":" "}),
            StatusCode::BAD_REQUEST,
        ),
        (
            "POST",
            "/api/sessions".into(),
            &token,
            json!({"label":"长".repeat(65)}),
            StatusCode::CREATED,
        ),
    ] {
        assert_eq!(
            request(f.app(), method, &uri, Some(auth), &body.to_string())
                .await
                .status(),
            status
        );
    }
    let source_context = json_request(&f, "GET", "/api/sessions", &other, json!(null)).await;
    let source_id = source_context[0]["id"].as_str().unwrap();
    let empty = json_request(
        &f,
        "POST",
        "/api/sessions",
        &token,
        json!({"label":"空档案"}),
    )
    .await;
    let sync_uri = format!("/api/sessions/{id}/files/shared/sync");
    for (source, status) in [
        (id, StatusCode::BAD_REQUEST),
        (source_id, StatusCode::FORBIDDEN),
        (empty["id"].as_str().unwrap(), StatusCode::NOT_FOUND),
    ] {
        assert_eq!(
            request(
                f.app(),
                "POST",
                &sync_uri,
                Some(&token),
                &json!({"source_session_id":source}).to_string()
            )
            .await
            .status(),
            status
        );
    }
    let progress = json_request(
        &f,
        "GET",
        &format!("/api/sessions/{id}/progress"),
        &token,
        json!(null),
    )
    .await;
    assert_eq!(progress.as_array().unwrap().len(), 1);
    assert_eq!(progress[0]["file_id"], "shared");
    let payload = json!({"kind":"session", "file_ids":["shared"], "session_id":progress[0]["id"]})
        .to_string();
    for auth in [&other, &f.token("admin", Role::Admin)] {
        assert_eq!(
            request(
                f.app(),
                "POST",
                "/api/files/shared/shares",
                Some(auth),
                &payload
            )
            .await
            .status(),
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        request(
            f.app(),
            "POST",
            "/api/files/shared/shares",
            Some(&token),
            &payload
        )
        .await
        .status(),
        StatusCode::CREATED
    );
}

/// Registration creates one removable context; listing sessions or logging in cannot resurrect it.
#[tokio::test]
async fn account_creation_creates_one_ordinary_session_without_recreating_deleted_sessions() {
    let f = Fixture::new().await;
    let response = request(
        f.app(),
        "POST",
        "/api/auth/register",
        None,
        &json!({"username":"new-reader", "password":"reading-password"}).to_string(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let auth = response_json(response).await;
    let token = auth["token"].as_str().unwrap();
    let sessions = json_request(&f, "GET", "/api/sessions", token, json!(null)).await;
    assert_eq!(sessions.as_array().unwrap().len(), 1);
    assert_eq!(sessions[0]["user_id"], auth["user"]["id"]);
    assert_eq!(sessions[0]["created_at"], auth["user"]["created_at"]);
    assert!(sessions[0].get("is_default").is_none());
    let uri = format!("/api/sessions/{}", sessions[0]["id"].as_str().unwrap());
    assert_eq!(
        request(f.app(), "DELETE", &uri, Some(token), "")
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    for _ in 0..2 {
        assert_eq!(
            json_request(&f, "GET", "/api/sessions", token, json!(null)).await,
            json!([])
        );
    }
    let response = request(
        f.app(),
        "POST",
        "/api/auth/login",
        None,
        &json!({"username":"new-reader", "password":"reading-password"}).to_string(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        json_request(&f, "GET", "/api/sessions", token, json!(null)).await,
        json!([])
    );
    let created = json_request(&f, "POST", "/api/sessions", token, json!({"label":"重读"})).await;
    let remaining = json_request(&f, "GET", "/api/sessions", token, json!(null)).await;
    assert_eq!(remaining, json!([created]));
}
