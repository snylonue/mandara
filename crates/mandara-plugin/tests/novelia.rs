//! Build first, then run mock tests: cargo test -p mandara-plugin --test novelia compiled_guest -- --ignored.
//! Live validation is opt-in: cargo test -p mandara-plugin --test novelia live_guest -- --ignored.
use std::sync::{Arc, Mutex};

use mandara_plugin::host::validate_config;
use mandara_plugin::{
    Capability, CatalogEntry, FetchPolicy, ImageStore, ImageStoreError, PluginRuntime,
};
use serde_json::json;

mod common;

#[derive(Default)]
struct Images(Mutex<Vec<Vec<u8>>>);
#[async_trait::async_trait]
impl ImageStore for Images {
    async fn store_image(&self, bytes: Vec<u8>, mime: String) -> Result<String, ImageStoreError> {
        assert_eq!(mime, "image/png");
        self.0.lock().unwrap().push(bytes);
        Ok("a".repeat(64))
    }
}

/// Run the compiled guest against mock responses for web chapters and downloadable Wenku editions.
#[tokio::test]
#[ignore = "requires scripts/build-plugins.sh novelia"]
async fn compiled_guest_adapts_web_chapters_and_wenku_downloads() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = requests.clone();
    let anonymous_requests = requests.clone();
    let server = common::MockServer::start(move |target, method, headers, body| {
        recorded
            .lock()
            .unwrap()
            .push((target.to_string(), headers.to_vec()));
        if target == "/api/v1/auth/login" {
            assert_eq!(method, "POST");
            assert!(!headers.iter().any(|(k, _)| k == "authorization"));
            let login: serde_json::Value = serde_json::from_slice(body).unwrap();
            assert_eq!(login["app"], "n");
            if login["username"] == "bad" {
                return (401, vec![], b"wrong password".to_vec());
            }
            if login["username"] == "server-error" {
                return (503, vec![], b"unavailable".to_vec());
            }
            if login["username"] == "" || login["password"] == "" {
                return (400, vec![], b"missing credentials".to_vec());
            }
            assert_eq!(login["username"], " test-account ");
            assert_eq!(login["password"], " test-password ");
            return (200, vec![], b"test-token".to_vec());
        }
        assert_eq!(method, "GET");
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let payload = match path {
            "/api/novel" => {
                if !headers.iter().any(|(k, _)| k == "authorization") {
                    return (401, vec![], vec![]);
                }
                assert!(query.contains("pageSize=100"));
                assert!(
                    query.contains("provider=syosetu")
                        || query.split('&').any(|p| p == "provider=")
                );
                assert!(query.contains("query=%E6%B5%8B%E8%AF%95"));
                json!({"pageNumber": 1, "items": [{"providerId": "syosetu", "novelId": "n1", "titleJp": "原书名", "titleZh": "译书名"}]})
            }
            "/api/novel/syosetu/n1" => json!({
                "titleJp": "原书名", "titleZh": "译书名", "authors": [{"name": "作者"}],
                "introductionJp": "简介", "toc": [
                    {"titleJp": "第一部", "chapterId": null},
                    {"titleJp": "序章", "titleZh": "序幕", "chapterId": "1"},
                    {"titleJp": "空章节", "chapterId": "2"}
                ]
            }),
            "/api/novel/syosetu/n1/chapter/1" => {
                // Discover this connection's host from its HTTP Host header.
                let host = headers.iter().find(|(k, _)| k == "host").unwrap().1.clone();
                json!({"titleJp": "序章", "titleZh": "序幕", "paragraphs": ["原文", format!("<图片>http://{host}/image.png")],
                    "gptParagraphs": ["译文 <>&", ""]})
            }
            "/api/novel/syosetu/n1/chapter/2" => json!({"titleJp": "空章节", "paragraphs": []}),
            "/image.png" => {
                return (
                    200,
                    vec![("Content-Type".into(), "image/png".into())],
                    b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01".to_vec(),
                );
            }
            "/api/wenku" => {
                assert!(query.contains("pageSize=100"));
                assert!(query.contains("query=%E6%B5%8B%E8%AF%95"));
                assert!(query.contains("level=0"));
                assert!(!query.contains("provider="));
                json!({"pageNumber": 1, "items": [{"id": "series", "title": "原系列", "titleZh": "文库系列"}]})
            }
            "/api/wenku/series" => json!({
                "title": "原系列", "titleZh": "文库系列", "authors": ["作者"], "artists": ["画师"],
                "introduction": "系列简介", "keywords": ["科幻"], "publisher": "出版社",
                "volumes": [
                    {"asin": "B000000001", "title": "第一卷", "titleZh": "第一卷 译名", "publishAt": 1419264000},
                    {"asin": "B000000002", "title": "第二卷"}
                ],
                "volumeJp": [{"volumeId": "第二卷.epub", "sakura": 1}, {"volumeId": "第一卷.txt", "gpt": 1}, {"volumeId": "未译.txt", "gpt": 0}]
            }),
            p if p.starts_with("/api/wenku/series/file/") => {
                assert!(query.split('&').any(|p| p == "mode=zh-jp"));
                assert!(query.contains("translationsMode=priority"));
                let location = if p.ends_with(".epub") {
                    "/download.epub"
                } else {
                    "/download.txt"
                };
                return (302, vec![("Location".into(), location.into())], vec![]);
            }
            "/download.txt" => return (200, vec![], "第一章 开端\n正文".as_bytes().to_vec()),
            "/download.epub" => return (200, vec![], b"PK\x03\x04mock".to_vec()),
            "/api/novel/syosetu/bad-json" => {
                return (200, vec![], b"<html>blocked</html>".to_vec());
            }
            _ => return (404, vec![], vec![]),
        };
        (
            200,
            vec![("Content-Type".into(), "application/json".into())],
            payload.to_string().into_bytes(),
        )
    });
    let bytes = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../plugins-built/novelia.wasm"
    ))
    .expect("build the Novelia component first");
    let images = Arc::new(Images::default());
    let runtime = Arc::new(PluginRuntime::new(FetchPolicy::default(), images.clone()).unwrap());
    let compiled = runtime.compile("novelia.wasm", &bytes).unwrap();
    let plugin = runtime
        .instance("novelia", compiled, json!({}), common::state())
        .unwrap();
    assert_eq!(
        runtime.capabilities(plugin.compiled()).await.unwrap(),
        [
            Capability::Search,
            Capability::Lookup,
            Capability::Content,
            Capability::BookFile,
            Capability::ContentList,
        ]
    );
    assert_eq!(
        runtime.source_info(plugin.compiled()).await.unwrap().kind,
        "search"
    );
    let schema = runtime.config_schema(plugin.compiled()).await.unwrap();
    assert!(
        !schema
            .iter()
            .any(|f| ["access-token", "catalog", "volume-files"].contains(&f.key.as_str()))
    );
    let normalized = validate_config(&schema, &json!({"base-url": server.url(""), "auth-url": server.url(""), "providers": ["syosetu"], "username": " test-account ", "password": " test-password "})).unwrap();
    let config = normalized;
    let plugin = plugin.with_config(config.clone());
    for reference in ["series", "wenku:series", &server.url("/wenku/series")] {
        let options = runtime
            .list_content(&plugin, reference)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(options.len(), 3);
        assert_eq!(options[0].title, "第二卷.epub");
        assert!(options[0].available);
        assert!(options[1].available);
        assert!(!options[2].available);
        assert!(
            runtime
                .get_content(&plugin, &options[0].id)
                .await
                .unwrap()
                .is_some()
        );
    }
    assert!(
        !requests
            .lock()
            .unwrap()
            .iter()
            .any(|(target, _)| target.starts_with("/download") || target.contains("/file/"))
    );
    let result = runtime.search_books(&plugin, "测试", 0, 10).await.unwrap();
    assert_eq!(result.total, 2);
    assert!(matches!(&result.items[0], CatalogEntry::Single(b) if b.id == "web:syosetu:n1"));
    assert!(
        matches!(&result.items[1], CatalogEntry::Series(s) if s.id == "wenku:series" && s.title == "文库系列")
    );
    assert_eq!(
        runtime
            .get_book(&plugin, "web:syosetu:n1")
            .await
            .unwrap()
            .unwrap()
            .authors,
        ["作者"]
    );
    let content = runtime
        .get_content(&plugin, "web:syosetu:n1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(content.chapters.len(), 2);
    assert!(content.chapters.iter().all(|c| c.content.is_none()));
    let before = requests
        .lock()
        .unwrap()
        .iter()
        .filter(|(t, _)| t == "/api/v1/auth/login")
        .count();
    let chapter = runtime
        .get_chapter(&plugin, "web:syosetu:n1", 0)
        .await
        .unwrap()
        .unwrap();
    let after = requests
        .lock()
        .unwrap()
        .iter()
        .filter(|(t, _)| t == "/api/v1/auth/login")
        .count();
    assert_eq!(before, 1);
    assert_eq!(after, before); // Earlier exports already cached the login.
    assert_eq!(chapter.title, "序幕");
    assert!(
        chapter
            .content
            .starts_with("<p>译文 &lt;&gt;&amp;</p>\n<p>原文</p>")
    );
    assert!(
        chapter
            .content
            .contains(&format!("/api/images/{}", "a".repeat(64)))
    );
    assert_eq!(images.0.lock().unwrap().len(), 1);
    assert_eq!(
        runtime
            .get_chapter(&plugin, "web:syosetu:n1", 1)
            .await
            .unwrap()
            .unwrap()
            .content,
        ""
    );
    assert!(
        runtime
            .get_chapter(&plugin, "web:syosetu:n1", 9)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        runtime
            .get_book(&plugin, "web:syosetu:missing")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        runtime
            .get_book(&plugin, "web:syosetu:bad-json")
            .await
            .unwrap()
            .is_none()
    );

    let first = "wenku-volume:series:%E7%AC%AC%E4%B8%80%E5%8D%B7.txt";
    let series = runtime
        .get_series(&plugin, "wenku:series")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(series.series.title, "文库系列");
    assert_eq!(series.series.authors, ["作者"]);
    assert_eq!(series.books.len(), 2);
    assert_eq!(series.books[0].id, "wenku-asin:series:B000000001");
    assert_eq!(series.books[1].volume_no, 2);
    let book = runtime
        .get_book(&plugin, &series.books[0].id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(book.title, "第一卷 译名");
    assert_eq!(book.description.as_deref(), Some("系列简介"));
    assert_eq!(book.series.unwrap().id, series.series.id);
    let choices = runtime
        .list_content(&plugin, &book.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(choices.len(), 1);
    assert_eq!(choices[0].id, first);
    assert!(runtime.get_book(&plugin, first).await.unwrap().is_none());
    assert!(
        runtime
            .get_content(&plugin, &book.id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        !requests
            .lock()
            .unwrap()
            .iter()
            .any(|(url, _)| url.contains("/file/"))
    );
    let content = runtime.get_content(&plugin, first).await.unwrap().unwrap();
    assert_eq!(content.id, first);
    assert!(matches!(
        content.mode,
        mandara_core::model::ContentMode::File
    ));
    let file = runtime
        .get_book_file(&plugin, first)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(file.filename, "第一卷.txt");
    assert!(file.mime.starts_with("text/plain"));
    assert_eq!(file.bytes, "第一章 开端\n正文".as_bytes());
    assert_eq!(
        runtime
            .get_book_file(&plugin, "wenku-volume:series:第二卷.epub")
            .await
            .unwrap()
            .unwrap()
            .mime,
        "application/epub+zip"
    );
    assert!(
        runtime
            .get_content(&plugin, "wenku-volume:series:未译.txt")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        runtime
            .get_content(&plugin, "wenku-volume:series:missing.txt")
            .await
            .unwrap()
            .is_none()
    );
    let mut fixed = config.clone();
    fixed["translation"] = json!(4);
    assert!(
        runtime
            .get_content(&plugin.with_config(fixed.clone()), first)
            .await
            .unwrap()
            .is_some()
    );
    fixed["translation"] = json!(2);
    assert!(
        runtime
            .get_chapter(&plugin.with_config(fixed.clone()), "web:syosetu:n1", 0)
            .await
            .unwrap()
            .is_none()
    );

    let mut empty_providers = config.clone();
    empty_providers["providers"] = json!([]);
    assert_eq!(
        runtime
            .search_books(&plugin.with_config(empty_providers.clone()), "测试", 0, 10)
            .await
            .unwrap()
            .items
            .len(),
        2
    );
    assert!(
        anonymous_requests
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|(url, _)| url.starts_with("/api/novel?"))
            .unwrap()
            .0
            .split('&')
            .any(|p| p == "provider=")
    );

    for account in ["bad", "server-error"] {
        let mut invalid = config.clone();
        invalid["username"] = json!(account);
        let before = requests.lock().unwrap().len();
        assert!(
            runtime
                .search_books(&plugin.with_config(invalid.clone()), "测试", 95, 10)
                .await
                .unwrap()
                .items
                .is_empty()
        );
        assert!(
            runtime
                .get_book_file(&plugin.with_config(invalid.clone()), first)
                .await
                .unwrap()
                .is_none()
        );
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len() - before, 2);
        assert!(
            requests[before..]
                .iter()
                .all(|(target, _)| target == "/api/v1/auth/login")
        );
    }
    for field in ["username", "password"] {
        let mut incomplete = config.clone();
        incomplete[field] = json!("");
        let before = requests.lock().unwrap().len();
        assert!(
            runtime
                .get_content(&plugin.with_config(incomplete.clone()), first)
                .await
                .unwrap()
                .is_none()
        );
        let recorded = requests.lock().unwrap();
        assert_eq!(recorded.len(), before + 1);
        assert_eq!(recorded[before].0, "/api/v1/auth/login"); // Let upstream reject it.
    }

    for (target, headers) in requests.lock().unwrap().iter() {
        let auth = headers
            .iter()
            .find(|(k, _)| k == "authorization")
            .map(|(_, v)| v.as_str());
        if target == "/image.png" || target == "/api/v1/auth/login" {
            assert_eq!(auth, None);
        } else if target.starts_with("/api/") {
            assert_eq!(auth, Some("Bearer test-token"));
        }
    }
    let mut anonymous = config.clone();
    anonymous["username"] = json!("");
    anonymous["password"] = json!("");
    let hits = runtime
        .search_books(&plugin.with_config(anonymous.clone()), "测试", 0, 10)
        .await
        .unwrap();
    assert_eq!(hits.total, 1);
    assert!(matches!(&hits.items[0], CatalogEntry::Series(s) if s.id == "wenku:series"));
    let before = anonymous_requests.lock().unwrap().len();
    assert!(
        runtime
            .get_content(&plugin.with_config(anonymous.clone()), first)
            .await
            .unwrap()
            .is_some()
    );
    let recorded = anonymous_requests.lock().unwrap();
    assert_eq!(recorded.len(), before + 1);
    assert_eq!(recorded[before].0, "/api/wenku/series");
    assert!(!recorded[before].1.iter().any(|(k, _)| k == "authorization"));
}

/// Exercise live chapter retrieval and check that a specific
/// Wenku volume ID resolves to a download.
#[tokio::test]
#[ignore = "calls live Novelia endpoints and downloads an EPUB"]
async fn live_guest_reads_chapters_and_volume_id_content() {
    struct NoImages;
    #[async_trait::async_trait]
    impl ImageStore for NoImages {
        async fn store_image(
            &self,
            _bytes: Vec<u8>,
            _mime: String,
        ) -> Result<String, ImageStoreError> {
            Ok("a".repeat(64))
        }
    }
    let bytes = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../plugins-built/novelia.wasm"
    ))
    .unwrap();
    let runtime = Arc::new(PluginRuntime::new(FetchPolicy::default(), Arc::new(NoImages)).unwrap());
    let compiled = runtime.compile("novelia.wasm", &bytes).unwrap();
    let plugin = runtime
        .instance("novelia", compiled, json!({}), common::state())
        .unwrap();
    let schema = runtime.config_schema(plugin.compiled()).await.unwrap();
    let username = std::env::var("NOVELIA_TEST_USERNAME").unwrap_or_default();
    let password = std::env::var("NOVELIA_TEST_PASSWORD").unwrap_or_default();
    let config = validate_config(
        &schema,
        &json!({"username":username.as_str(), "password":password.as_str()}),
    )
    .unwrap();
    let plugin = plugin.with_config(config.clone());
    let id = "wenku-volume:6806f70f2d549f092c9ae862:筺底のエルピス5　－迷い子たちの一歩－.epub";
    let series = runtime
        .get_series(&plugin, "wenku:6806f70f2d549f092c9ae862")
        .await
        .unwrap()
        .unwrap();
    assert!(series.books.iter().any(|b| b.id.ends_with(":B074W7THKZ")));
    let search = runtime
        .search_books(&plugin, "箱底的希望", 0, 10)
        .await
        .unwrap();
    assert!(
        search
            .items
            .iter()
            .any(|hit| matches!(hit, CatalogEntry::Series(s) if s.id == series.series.id))
    );
    assert!(runtime.get_book(&plugin, id).await.unwrap().is_none());
    assert!(runtime.get_content(&plugin, id).await.unwrap().is_some());
    let file = runtime
        .get_book_file(&plugin, id)
        .await
        .unwrap()
        .expect("volumeId resolves to a real EPUB download");
    assert_eq!(file.mime, "application/epub+zip");
    assert!(file.bytes.len() > 1000);
    if !username.is_empty() || !password.is_empty() {
        assert!(
            runtime
                .search_books(&plugin, "无职转生", 0, 2)
                .await
                .unwrap()
                .items
                .iter()
                .any(|hit| matches!(hit, CatalogEntry::Single(_)))
        );
    }
    let web_id = "web:syosetu:n9669bk";
    assert!(runtime.get_book(&plugin, web_id).await.unwrap().is_some());
    assert!(
        !runtime
            .get_content(&plugin, web_id)
            .await
            .unwrap()
            .unwrap()
            .chapters
            .is_empty()
    );
    assert!(
        !runtime
            .get_chapter(&plugin, web_id, 0)
            .await
            .unwrap()
            .unwrap()
            .content
            .is_empty()
    );
}
