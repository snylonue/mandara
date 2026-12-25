use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::body::{Body, to_bytes};
use axum::extract::Multipart;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use axum::routing::post;
use axum::{Json, Router};
use chrono::Utc;
use diesel_async::SimpleAsyncConnection as _;
use mandara_core::model::{Role, User};
use serde_json::{Value, json};
use tower::ServiceExt as _;

use super::{AdminUser, AuthenticatedUser};
use crate::auth::AuthService;
use crate::service::{blobs::BlobStore, images::DbImageStore, plugins::PluginRegistry};
use crate::state::{AppState, St};
use crate::test_support::tempdir;

mod acquisition;
mod book_cover;
mod chapter_retry;
mod content_store;
mod library_mutations;
mod numbers;
mod sessions;
mod share_chapter_retry;
mod shares;

const SECRET: &str = "extractor-tests-only";

struct Fixture {
    state: St,
    dir: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> Self {
        Self::with_plugin(false).await
    }

    async fn with_plugin(load_plugin: bool) -> Self {
        Self::with_plugin_file(load_plugin.then_some("fixture.wasm")).await
    }

    async fn with_plugin_file(wasm_file: Option<&str>) -> Self {
        let dir = tempdir("mandara-auth-");
        let db = dir.path().join("test.db");
        crate::db::run_migrations(&db).await.unwrap();
        let diesel_db = crate::db::connect_diesel(&db).unwrap();
        diesel_db
            .get()
            .await
            .unwrap()
            .batch_execute(
                "INSERT INTO users (id, username, password_hash, role) VALUES
             ('admin', 'admin', '', 'admin'), ('user', 'user', '', 'user'),
             ('other', 'other', '', 'user');",
            )
            .await
            .unwrap();
        let blobs = BlobStore::new(dir.path().join("files"));
        let images = DbImageStore::new(diesel_db.clone(), blobs.clone());
        let runtime = Arc::new(
            mandara_plugin::PluginRuntime::new(
                mandara_plugin::FetchPolicy::default(),
                images.clone(),
            )
            .unwrap(),
        );
        let wasm = if let Some(wasm_file) = wasm_file {
            vec![
                runtime
                    .compile(
                        wasm_file,
                        include_bytes!("../../../mandara-plugin/tests/fixtures/hello.wasm"),
                    )
                    .unwrap(),
            ]
        } else {
            vec![]
        };
        let plugins = Arc::new(
            PluginRegistry::load(&diesel_db, runtime, wasm)
                .await
                .unwrap(),
        );
        if let Some(wasm_file) = wasm_file {
            plugins
                .service(&diesel_db)
                .register_fixture("fixture", wasm_file)
                .await
                .unwrap();
        }
        let state = Arc::new(AppState {
            diesel_db,
            auth: AuthService::new(true, SECRET, false),
            plugins,
            blobs,
            images,
            downloads: Arc::default(),
        });
        Self { state, dir }
    }

    fn app(&self) -> Router {
        crate::routes::router(self.state.clone(), 64, &self.dir.path().join("frontend")).unwrap()
    }

    fn token(&self, id: &str, role: Role) -> String {
        self.state
            .auth
            .issue_token(&User {
                id: id.into(),
                username: id.into(),
                role,
                created_at: Utc::now(),
            })
            .unwrap()
    }

    async fn sql(&self, sql: &str) {
        self.state
            .diesel_db
            .get()
            .await
            .unwrap()
            .batch_execute(sql)
            .await
            .unwrap();
    }
}

async fn request(
    app: Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: &str,
) -> Response {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = token {
        req = req.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    app.oneshot(req.body(Body::from(body.to_owned())).unwrap())
        .await
        .unwrap()
}

async fn response_json(response: Response) -> Value {
    serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap()).unwrap()
}

/// Registration rejects an empty password but a single character works only when matched at login.
#[tokio::test]
async fn short_passwords_work_for_registration_and_login() {
    let f = Fixture::new().await;
    for (path, password, expected) in [
        ("/api/auth/register", "", StatusCode::BAD_REQUEST),
        ("/api/auth/register", "a", StatusCode::OK),
        ("/api/auth/login", "a", StatusCode::OK),
        ("/api/auth/login", "b", StatusCode::UNAUTHORIZED),
    ] {
        let body = json!({"username": "new-reader", "password": password}).to_string();
        let response = request(f.app(), "POST", path, None, &body).await;
        assert_eq!(response.status(), expected, "{path}");
    }
}

/// Plugin display names can change without changing the identifier used to address an instance.
#[tokio::test]
async fn plugin_names_are_editable_and_never_used_as_ids() {
    let f = Fixture::with_plugin_file(Some("demo#1.wasm")).await;
    let admin = f.token("admin", Role::Admin);
    let user = f.token("user", Role::User);
    let mut ids = std::collections::HashSet::new();
    for (body, name) in [
        (json!({"wasm_file":"demo#1.wasm"}), "hello"),
        (json!({"wasm_file":"demo#1.wasm", "name":"   "}), "hello"),
        (
            json!({"wasm_file":"demo#1.wasm", "name":" 书源 / #1 "}),
            "书源 / #1",
        ),
        (
            json!({"wasm_file":"demo#1.wasm", "name":"书源 / #1"}),
            "书源 / #1",
        ),
    ] {
        let response = request(
            f.app(),
            "POST",
            "/api/plugins/instances",
            Some(&admin),
            &body.to_string(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let info = response_json(response).await;
        assert_eq!(info["name"], name);
        assert_eq!(info["metadata"]["name"], "hello");
        let id = info["id"].as_str().unwrap();
        let uuid = uuid::Uuid::parse_str(id).unwrap();
        assert_eq!(uuid.get_version_num(), 4);
        assert_eq!(id, uuid.simple().to_string());
        assert!(ids.insert(uuid));
    }
    let rejected = request(
        f.app(),
        "POST",
        "/api/plugins/instances",
        Some(&admin),
        r##"{"id":"local","wasm_file":"demo#1.wasm"}"##,
    )
    .await;
    assert_eq!(rejected.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let id = ids.iter().next().unwrap().simple().to_string();
    let path = format!("/api/plugins/instances/{id}");
    let rename = r#"{"name":" 新名称 "}"#;
    for (token, body, status) in [
        (&user, rename, StatusCode::FORBIDDEN),
        (&admin, r#"{"name":"   "}"#, StatusCode::BAD_REQUEST),
        (&admin, rename, StatusCode::NO_CONTENT),
    ] {
        assert_eq!(
            request(f.app(), "PATCH", &path, Some(token), body)
                .await
                .status(),
            status
        );
    }
    let list = response_json(request(f.app(), "GET", "/api/plugins", Some(&user), "").await).await;
    let renamed = list
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == id)
        .unwrap();
    assert_eq!(renamed["name"], "新名称");
    assert_eq!(renamed["metadata"]["name"], "hello");
    assert_eq!(
        request(f.app(), "DELETE", &path, Some(&admin), "")
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        request(f.app(), "PATCH", &path, Some(&admin), rename)
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
}

/// The plugin list distinguishes an unreadable component from a successful metadata lookup.
#[tokio::test]
async fn plugin_list_distinguishes_missing_wasm_from_loaded_metadata() {
    let fixture = Fixture::with_plugin(true).await;
    fixture
        .sql("INSERT INTO sources (id, kind, wasm_file, enabled) VALUES ('missing', 'plugin', 'missing.wasm', 1);")
        .await;
    let token = fixture.token("user", Role::User);
    let response = request(fixture.app(), "GET", "/api/plugins", Some(&token), "").await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response_json(response).await;
    let instances = body.as_array().unwrap();
    assert_eq!(instances.len(), 2);
    let by_id = |id: &str| instances.iter().find(|item| item["id"] == id).unwrap();
    let loaded = by_id("fixture")["metadata"].as_object().unwrap();
    assert_eq!(loaded["status"], "loaded");
    assert!(loaded["name"].is_string());
    assert_eq!(
        loaded["capabilities"],
        json!(["search", "lookup", "content", "content-list"])
    );
    assert!(loaded["source_info"].is_object());
    assert_eq!(
        by_id("missing"),
        &json!({
            "id": "missing",
            "name": "missing.wasm",
            "wasm_file": "missing.wasm",
            "enabled": true,
            "metadata": {"status": "failed"},
        })
    );
}

/// A search with no hits still returns a catalog object with a zero total and an empty item list.
#[tokio::test]
async fn plugin_search_returns_the_catalog_envelope_for_an_empty_result() {
    let fixture = Fixture::with_plugin(true).await;
    fixture
        .state
        .plugins()
        .set_config("fixture", json!({"site-name": "示例"}))
        .await
        .unwrap();
    let token = fixture.token("user", Role::User);
    let response = request(
        fixture.app(),
        "GET",
        "/api/plugins/fixture/search?q=no-match",
        Some(&token),
        "",
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response_json(response).await,
        json!({"total": 0, "items": []})
    );
}

/// Each volume receives its own parent series, and standalone
/// books survive the same listing request.
#[tokio::test]
async fn book_list_attaches_series_without_dropping_standalone_books() {
    let fixture = Fixture::new().await;
    fixture
        .sql(
            "INSERT INTO series (id, title) VALUES ('a', '甲系列'), ('b', '乙系列');
         INSERT INTO books (id, title, series_id, volume_no) VALUES
         ('a-first', '甲系列第一卷', 'a', 1),
         ('a-second', '甲系列第二卷', 'a', 2),
         ('b-only', '乙系列第一卷', 'b', 1),
         ('standalone', '独立书籍', NULL, 0);",
        )
        .await;
    let token = fixture.token("user", Role::User);
    let response = request(fixture.app(), "GET", "/api/books", Some(&token), "").await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response_json(response).await;
    let entries = body.as_array().unwrap();
    let expected = [
        ("a-first", Some("a")),
        ("a-second", Some("a")),
        ("b-only", Some("b")),
        ("standalone", None),
    ];
    assert_eq!(entries.len(), expected.len());
    for (entry, (book_id, series_id)) in entries.iter().zip(expected) {
        assert_eq!(entry["book"]["id"], book_id);
        assert_eq!(entry["series"]["id"].as_str(), series_id);
        if series_id.is_none() {
            assert!(entry["series"].is_null());
        }
    }
    fixture.sql("DELETE FROM series;").await;
    let response = request(fixture.app(), "GET", "/api/books", Some(&token), "").await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response_json(response).await;
    let entries = body.as_array().unwrap();
    assert_eq!(entries.len(), expected.len());
    assert!(entries.iter().all(|entry| entry["series"].is_null()));
}

/// Paginated file and series groups stay attached to the right books in both HTTP response shapes.
#[tokio::test]
async fn book_and_series_responses_keep_streamed_groups_aligned_across_batches() {
    let fixture = Fixture::new().await;
    fixture
        .sql(
            "INSERT INTO series (id, title) VALUES ('a', '甲系列');
         WITH RECURSIVE n(i) AS (VALUES(0) UNION ALL SELECT i + 1 FROM n WHERE i < 500)
         INSERT INTO books (id, title, series_id, volume_no)
         SELECT printf('book-%04d', i), '系列分卷', 'a', i FROM n;
         INSERT INTO books (id, title) VALUES ('standalone', '独立书籍');
         INSERT INTO book_files (id, book_id, source, external_id, created_at)
         SELECT 'file-' || id, id, 'local', 'file-' || id, '2024-01-01T00:00:00Z'
         FROM books WHERE id LIKE 'book-%' AND id != 'book-0250';
         INSERT INTO book_files (id, book_id, source, external_id, created_at)
         VALUES ('newer', 'book-0500', 'local', 'newer', '2025-01-01T00:00:00Z');",
        )
        .await;
    let token = fixture.token("user", Role::User);
    let response = request(fixture.app(), "GET", "/api/books", Some(&token), "").await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response_json(response).await;
    let entries = body.as_array().unwrap();
    assert_eq!(entries.len(), 502);
    for (index, entry) in entries[..501].iter().enumerate() {
        let id = format!("book-{index:04}");
        assert_eq!(entry["book"]["id"], id);
        assert_eq!(entry["series"]["id"], "a");
        let files = entry["files"].as_array().unwrap();
        assert_eq!(
            files.len(),
            match index {
                250 => 0,
                500 => 2,
                _ => 1,
            }
        );
        assert!(files.iter().all(|file| file["book_id"] == id));
        assert!(files.iter().all(|file| file["id"] != "hidden"));
    }
    assert_eq!(entries[500]["files"][0]["id"], "newer");
    assert_eq!(entries[501]["book"]["id"], "standalone");
    assert!(entries[501]["series"].is_null());
    assert!(entries[501]["files"].as_array().unwrap().is_empty());

    let response = request(fixture.app(), "GET", "/api/series/a", Some(&token), "").await;
    assert_eq!(response.status(), StatusCode::OK);
    let detail = response_json(response).await;
    let members = detail["books"].as_array().unwrap();
    assert_eq!(members.len(), 501);
    for (member, entry) in members.iter().zip(entries) {
        assert_eq!(member["book"], entry["book"]);
        assert_eq!(member["files"], entry["files"]);
        assert_eq!(member["series"]["id"], "a");
    }
}

/// Bearer and cookie authentication must resolve the same persisted account.
#[tokio::test]
async fn bearer_and_cookie_resolve_the_database_user() {
    let fixture = Fixture::new().await;
    let token = fixture.token("user", Role::User);
    let response = request(fixture.app(), "GET", "/api/auth/me", Some(&token), "").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response_json(response).await["id"], "user");
    let response = fixture
        .app()
        .oneshot(
            Request::builder()
                .uri("/api/auth/me")
                .header(header::COOKIE, format!("mandara_token={token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response_json(response).await["role"], "user");
    // An invalid bearer token must not be rescued by a valid cookie.
    let response = fixture
        .app()
        .oneshot(
            Request::builder()
                .uri("/api/auth/me")
                .header(header::COOKIE, format!("mandara_token={token}"))
                .header(header::AUTHORIZATION, "Bearer invalid")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

/// Invalid signatures, expired tokens and tokens for removed accounts must all fail authentication.
#[tokio::test]
async fn invalid_expired_and_deleted_credentials_are_unauthorized() {
    let fixture = Fixture::new().await;
    let expired = jsonwebtoken::encode(
        &jsonwebtoken::Header::default(),
        &json!({"sub": "user", "username": "user", "role": "user", "iat": 0, "exp": 0}),
        &jsonwebtoken::EncodingKey::from_secret(SECRET.as_bytes()),
    )
    .unwrap();
    let wrong_signature = AuthService::new(true, "wrong-secret", false)
        .issue_token(&User {
            id: "user".into(),
            username: "user".into(),
            role: Role::User,
            created_at: Utc::now(),
        })
        .unwrap();
    let deleted = fixture.token("other", Role::User);
    fixture.sql("DELETE FROM users WHERE id='other'").await;
    for token in [
        None,
        Some("invalid"),
        Some(expired.as_str()),
        Some(wrong_signature.as_str()),
        Some(deleted.as_str()),
    ] {
        for (method, uri) in [("GET", "/api/auth/me"), ("GET", "/api/plugins/wasm-files")] {
            let response = request(fixture.app(), method, uri, token, "").await;
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            assert_eq!(
                response_json(response).await,
                json!({"error": "unauthorized"})
            );
        }
    }
}

/// Preview resolves the provider's content identity without creating a library entry.
#[tokio::test]
async fn content_preview_confirms_independent_ids_without_importing() {
    use diesel::QueryDsl as _;
    use diesel_async::RunQueryDsl as _;

    let fixture = Fixture::with_plugin(true).await;
    let token = fixture.token("user", Role::User);
    let response = request(
        fixture.app(),
        "GET",
        "/api/plugins/fixture/content?q=hello-content-1",
        Some(&token),
        "",
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response_json(response).await,
        json!({
            "id": "hello-content-1", "mode": "chapters", "chapter_count": 2
        })
    );
    let response = request(
        fixture.app(),
        "GET",
        "/api/plugins/fixture/content?q=hello-1",
        Some(&token),
        "",
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response_json(response).await["id"], "hello-content-1");
    let mut conn = fixture.state.diesel_db.get().await.unwrap();
    assert_eq!(
        crate::schema::books::table
            .count()
            .get_result::<i64>(&mut conn)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        crate::schema::book_files::table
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
    drop(conn);
    fixture
        .state
        .plugins()
        .set_enabled("fixture", false)
        .await
        .unwrap();
    let response = request(
        fixture.app(),
        "GET",
        "/api/plugins/fixture/content?q=hello-content-1",
        Some(&token),
        "",
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

/// Blank content identifiers and unknown provider instances fail before a preview can be returned.
#[tokio::test]
async fn content_preview_rejects_blank_ids_and_missing_sources() {
    let fixture = Fixture::new().await;
    let token = fixture.token("user", Role::User);
    for (uri, expected) in [
        (
            "/api/plugins/missing/content?q=%20",
            StatusCode::BAD_REQUEST,
        ),
        (
            "/api/plugins/missing/content?q=independent",
            StatusCode::NOT_FOUND,
        ),
    ] {
        let response = request(fixture.app(), "GET", uri, Some(&token), "").await;
        assert_eq!(response.status(), expected);
    }
}

/// Role changes in the database take effect even while a previously issued token remains valid.
#[tokio::test]
async fn admin_guard_uses_current_database_role_not_jwt_role() {
    let fixture = Fixture::new().await;
    let admin = fixture.token("admin", Role::Admin);
    let user = fixture.token("user", Role::User);
    let response = request(
        fixture.app(),
        "GET",
        "/api/plugins/wasm-files",
        Some(&user),
        "",
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(response_json(response).await, json!({"error": "forbidden"}));
    let response = request(
        fixture.app(),
        "GET",
        "/api/plugins/wasm-files",
        Some(&admin),
        "",
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response_json(response).await, json!([]));
    fixture.sql("UPDATE users SET role='user' WHERE id='admin'; UPDATE users SET role='admin' WHERE id='user';").await;
    assert_eq!(
        request(
            fixture.app(),
            "GET",
            "/api/plugins/wasm-files",
            Some(&admin),
            ""
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(
            fixture.app(),
            "GET",
            "/api/plugins/wasm-files",
            Some(&user),
            ""
        )
        .await
        .status(),
        StatusCode::OK
    );
}

/// Missing authentication takes precedence over malformed request data on protected endpoints.
#[tokio::test]
async fn protected_routes_authenticate_before_parsing_request_data() {
    let fixture = Fixture::new().await;
    let admin_routes = [
        ("GET", "/api/plugins/wasm-files"),
        ("POST", "/api/plugins/instances"),
        ("DELETE", "/api/plugins/instances/id"),
        ("PATCH", "/api/plugins/instances/id"),
        ("PUT", "/api/plugins/instances/id/enabled"),
        ("GET", "/api/plugins/id/config-schema"),
        ("PUT", "/api/plugins/id/config"),
    ];
    let user_routes = [
        ("GET", "/api/auth/me"),
        ("GET", "/api/plugins"),
        ("GET", "/api/plugins/id/search?limit=invalid"),
        ("GET", "/api/plugins/id/series"),
        ("POST", "/api/plugins/id/series"),
        ("GET", "/api/plugins/id/lookup"),
        ("GET", "/api/plugins/id/content"),
        ("GET", "/api/books"),
        ("POST", "/api/books"),
        ("POST", "/api/books/id/files"),
        ("GET", "/api/books/id"),
        ("PATCH", "/api/books/id"),
        ("POST", "/api/books/id/refresh"),
        ("DELETE", "/api/books/id"),
        ("GET", "/api/files/id"),
        ("GET", "/api/files/id/chapters/invalid"),
        ("GET", "/api/files/id/download"),
        ("PATCH", "/api/files/id"),
        ("POST", "/api/files/id/rebuild"),
        ("DELETE", "/api/files/id"),
        ("GET", "/api/sessions"),
        ("GET", "/api/files/id/sessions"),
        ("POST", "/api/sessions"),
        ("GET", "/api/sessions/id/progress"),
        ("PUT", "/api/sessions/id/files/file/progress"),
        ("POST", "/api/sessions/id/files/file/sync"),
        ("DELETE", "/api/sessions/id"),
        ("GET", "/api/series"),
        ("POST", "/api/series"),
        ("GET", "/api/series/id"),
        ("PATCH", "/api/series/id"),
        ("PUT", "/api/series/id/members"),
        ("DELETE", "/api/series/id"),
        ("POST", "/api/files/id/shares"),
        ("DELETE", "/api/shares/token"),
    ];
    for (method, uri) in admin_routes.into_iter().chain(user_routes) {
        assert_eq!(
            request(fixture.app(), method, uri, None, "{")
                .await
                .status(),
            StatusCode::UNAUTHORIZED,
            "{method} {uri}"
        );
    }
    let user = fixture.token("user", Role::User);
    for (method, uri) in admin_routes {
        assert_eq!(
            request(fixture.app(), method, uri, Some(&user), "{")
                .await
                .status(),
            StatusCode::FORBIDDEN,
            "{method} {uri}"
        );
    }
    let admin = fixture.token("admin", Role::Admin);
    assert_eq!(
        request(
            fixture.app(),
            "POST",
            "/api/plugins/instances",
            Some(&admin),
            "{"
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        request(
            fixture.app(),
            "GET",
            "/api/plugins/id/search?limit=invalid",
            Some(&user),
            ""
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        request(
            fixture.app(),
            "GET",
            "/api/files/id/chapters/invalid",
            Some(&user),
            ""
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );
}

/// Chapter listings come from storage and do not require a
/// live provider to reconstruct the directory.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chapter_detail_endpoints_return_only_stored_directories() {
    let fixture = Fixture::with_plugin(true).await;
    fixture.sql("INSERT INTO books (id, title) VALUES ('book', '示例');
        INSERT INTO book_files (id, book_id, source, external_id, format, content_mode, chapter_count)
        VALUES ('stored', 'book', 'fixture', 'hello-content-1', 'plugin',  'chapters', 2);
        INSERT INTO chapters (file_id, idx, title, content) VALUES ('stored', 0, '保存的目录标题', NULL);
        INSERT INTO shares (token, kind, file_id, created_by) VALUES ('share', 'book', 'stored', 'user');").await;
    let token = fixture.token("user", Role::User);
    for expected in [
        json!([{"idx":0,"title":"保存的目录标题","linear":true}]),
        json!([]),
    ] {
        for (uri, auth) in [
            ("/api/files/stored", Some(token.as_str())),
            ("/api/shares/share/book", None),
        ] {
            let response = request(fixture.app(), "GET", uri, auth, "").await;
            assert_eq!(response.status(), StatusCode::OK);
            let body = response_json(response).await;
            assert_eq!(body["chapters"], expected);
            assert_eq!(body["file"]["chapter_count"], 2);
            assert_eq!(
                body["toc"].as_array().unwrap().len(),
                expected.as_array().unwrap().len()
            );
        }
        fixture
            .sql("DELETE FROM chapters WHERE file_id='stored';")
            .await;
    }
    // An unavailable source must not block either read endpoint.
    fixture
        .sql("INSERT INTO sources(id, kind, wasm_file) VALUES ('unavailable', 'plugin', 'missing.wasm');
              UPDATE book_files SET source='unavailable' WHERE id='stored';")
        .await;
    for (uri, auth) in [
        ("/api/files/stored", Some(token.as_str())),
        ("/api/shares/share/book", None),
    ] {
        let response = request(fixture.app(), "GET", uri, auth, "").await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response_json(response).await["chapters"], json!([]));
    }
}

/// File-mode content uses its stored navigation tree, not a reconstruction from titles.
#[tokio::test]
async fn file_directory_keeps_authored_navigation_separate_from_chapters() {
    let fixture = Fixture::new().await;
    fixture.sql(r#"INSERT INTO books (id, title) VALUES ('book', '示例');
        INSERT INTO book_files (id, book_id, source, external_id, format, content_mode, chapter_count, toc)
        VALUES ('f', 'book', 'local', 'f', 'epub', 'file', 1,
                '[{"idx":0,"title":"目录标题","frag":"section","children":[]}]');
        INSERT INTO chapters (file_id, idx, title, content) VALUES ('f', 0, '章节标题', '正文');"#).await;
    let library = fixture.state.library();
    let file = library.load_file("f").await.unwrap();
    let (chapters, toc) = library.chapter_directory(&file).await.unwrap();
    assert_eq!(chapters[0].title, "章节标题");
    assert_eq!(toc[0].title, "目录标题");
    assert_eq!(toc[0].frag.as_deref(), Some("section"));
    fixture
        .sql("UPDATE book_files SET toc = 'invalid' WHERE id = 'f';")
        .await;
    let (chapters, toc) = library.chapter_directory(&file).await.unwrap();
    assert_eq!(chapters.len(), 1);
    assert!(toc.is_empty());
}

/// A normal chapter GET reports a missing body instead of starting a provider download.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chapter_read_endpoints_do_not_download_missing_bodies() {
    let fixture = Fixture::with_plugin(true).await;
    fixture.sql("INSERT INTO books (id, title) VALUES ('book', '示例');
        INSERT INTO book_files (id, book_id, source, external_id, format, content_mode, chapter_count)
        VALUES ('stored', 'book', 'fixture', 'hello-content-1', 'plugin',  'chapters', 3);
        INSERT INTO chapters (file_id, idx, title, content) VALUES
            ('stored', 0, '保存的正文标题', '<p>保存的正文</p>'),
            ('stored', 1, '等待下载', NULL), ('stored', 2, '空章', '');
        INSERT INTO shares (token, kind, file_id, created_by) VALUES ('share', 'book', 'stored', 'user');").await;
    let token = fixture.token("user", Role::User);
    for (prefix, auth) in [
        ("/api/files/stored/chapters", Some(token.as_str())),
        ("/api/shares/share/chapters", None),
    ] {
        for (idx, content) in [(0, "<p>保存的正文</p>"), (2, "")] {
            let response =
                request(fixture.app(), "GET", &format!("{prefix}/{idx}"), auth, "").await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response_json(response).await["content"], content);
        }
        // The available plugin can supply chapter 1, but a GET must not ask it.
        for idx in [1, 99] {
            let response =
                request(fixture.app(), "GET", &format!("{prefix}/{idx}"), auth, "").await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
            assert_eq!(
                response_json(response).await,
                json!({"error":"stored chapter"})
            );
        }
    }
    let file = fixture
        .state
        .library()
        .get_file("stored")
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        fixture.state.library().get_chapter(&file, 1).await,
        Err(crate::error::ApiError::NotFound(_))
    ));
}

/// A successful guard leaves the request body readable, while
/// a failed guard prevents handler execution.
#[tokio::test]
async fn guards_preserve_bodies_and_do_not_run_denied_handlers() {
    let fixture = Fixture::new().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let json_calls = calls.clone();
    let multipart_calls = calls.clone();
    let app = Router::new()
        .route(
            "/json",
            post(
                move |AdminUser(_admin): AdminUser, Json(body): Json<Value>| {
                    let calls = json_calls.clone();
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        Json(body)
                    }
                },
            ),
        )
        .route(
            "/multipart",
            post(
                move |AuthenticatedUser(_user): AuthenticatedUser, mut multipart: Multipart| {
                    let calls = multipart_calls.clone();
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        multipart
                            .next_field()
                            .await
                            .unwrap()
                            .unwrap()
                            .text()
                            .await
                            .unwrap()
                    }
                },
            ),
        )
        .with_state(fixture.state.clone());
    let user = fixture.token("user", Role::User);
    let admin = fixture.token("admin", Role::Admin);
    assert_eq!(
        request(app.clone(), "POST", "/json", None, "{")
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        request(app.clone(), "POST", "/json", Some(&user), "{")
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(app.clone(), "POST", "/multipart", None, "")
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let response = request(
        app.clone(),
        "POST",
        "/json",
        Some(&admin),
        r#"{"value":42}"#,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response_json(response).await, json!({"value": 42}));
    let response = app.oneshot(Request::builder().method("POST").uri("/multipart")
        .header(header::AUTHORIZATION, format!("Bearer {user}"))
        .header(header::CONTENT_TYPE, "multipart/form-data; boundary=test-boundary")
        .body(Body::from("--test-boundary\r\nContent-Disposition: form-data; name=\"value\"\r\n\r\n正文\r\n--test-boundary--\r\n")).unwrap()).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(response.into_body(), 1024).await.unwrap().as_ref(),
        "正文".as_bytes()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

/// Library access is shared across accounts, but that does not grant unrestricted share revocation.
#[tokio::test]
async fn library_is_shared_but_link_revocation_is_restricted() {
    let fixture = Fixture::new().await;
    fixture.sql("INSERT INTO books (id, title) VALUES ('book', '示例');
        INSERT INTO book_files (id, book_id, source, external_id, format, content_mode)
        VALUES ('edition', 'book', 'local', 'edition', 'txt', 'file');
        INSERT INTO shares (token, kind, file_id, created_by) VALUES ('share', 'book', 'edition', 'user');").await;
    let creator = fixture.token("user", Role::User);
    let other = fixture.token("other", Role::User);
    let admin = fixture.token("admin", Role::Admin);
    for token in [&creator, &other, &admin] {
        assert_eq!(
            request(fixture.app(), "GET", "/api/files/edition", Some(token), "")
                .await
                .status(),
            StatusCode::OK
        );
    }
    assert_eq!(
        request(
            fixture.app(),
            "PATCH",
            "/api/files/edition",
            Some(&other),
            r#"{"label":"修订版"}"#
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        request(
            fixture.app(),
            "DELETE",
            "/api/shares/share",
            Some(&other),
            ""
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    for (method, uri, expected) in [
        ("GET", "/api/health", StatusCode::OK),
        ("POST", "/api/auth/logout", StatusCode::NO_CONTENT),
        ("GET", "/api/books/book/cover", StatusCode::NOT_FOUND),
        ("GET", "/api/images/invalid", StatusCode::NOT_FOUND),
        ("GET", "/api/shares/share", StatusCode::OK),
        ("GET", "/api/shares/share/book", StatusCode::OK),
        ("GET", "/api/shares/share/chapters/0", StatusCode::NOT_FOUND),
    ] {
        assert_eq!(
            request(fixture.app(), method, uri, None, "").await.status(),
            expected,
            "{method} {uri}"
        );
    }
}
