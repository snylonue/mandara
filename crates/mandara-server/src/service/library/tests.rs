use super::*;
use crate::service::blobs::sha256_digest;
use crate::service::plugins::PluginRegistry;
use mandara_formats::ParsedBook;
use std::sync::Arc;

struct TestLibrary {
    db: DieselDb,
    plugins: Arc<PluginRegistry>,
    blobs: BlobStore,
    images: Arc<DbImageStore>,
    downloads: Arc<super::super::downloads::Downloads>,
}

impl TestLibrary {
    fn new(
        db: DieselDb,
        plugins: Arc<PluginRegistry>,
        blobs: BlobStore,
        images: Arc<DbImageStore>,
    ) -> Self {
        Self {
            db,
            plugins,
            blobs,
            images,
            downloads: Arc::default(),
        }
    }
    fn library(&self) -> Library<'_> {
        Library::new(
            &self.db,
            self.plugins.clone(),
            &self.blobs,
            self.images.clone(),
            self.downloads.clone(),
        )
    }
}
use crate::test_support::tempdir;
use mandara_formats::ParsedImage;

mod collections;

async fn plugin_fixture() -> (Arc<TestLibrary>, tempfile::TempDir) {
    let dir = tempdir("mandara-plugin-");
    let path = dir.path().join("library.db");
    crate::db::run_migrations(&path).await.unwrap();
    let db = crate::db::connect_diesel(&path).unwrap();
    let blobs = BlobStore::new(dir.path().join("files"));
    let images = DbImageStore::new(db.clone(), blobs.clone());
    let runtime = Arc::new(
        mandara_plugin::PluginRuntime::new(mandara_plugin::FetchPolicy::default(), images.clone())
            .unwrap(),
    );
    let wasm = runtime
        .compile(
            "fixture.wasm",
            include_bytes!("../../../../mandara-plugin/tests/fixtures/hello.wasm"),
        )
        .unwrap();
    let plugins = Arc::new(
        PluginRegistry::load(&db, runtime, vec![wasm])
            .await
            .unwrap(),
    );
    (Arc::new(TestLibrary::new(db, plugins, blobs, images)), dir)
}

async fn download_fixture() -> (Arc<TestLibrary>, FileMeta, tempfile::TempDir) {
    let (resources, dir) = plugin_fixture().await;
    let library = resources.library();
    library
        .plugins()
        .register_fixture("fixture", "fixture.wasm")
        .await
        .unwrap();
    library
        .plugins()
        .set_config("fixture", serde_json::json!({"site-name": "示例"}))
        .await
        .unwrap();
    let book = SourceBook {
        id: "hello-1".into(),
        title: "示例".into(),
        authors: vec![],
        description: None,
        cover_url: None,
        ext: Default::default(),
        series: None,
        volume_no: 0,
    };
    let book_id = Library::resolve_plugin_metadata(
        &mut library.diesel_db.get().await.unwrap(),
        "fixture",
        &book,
    )
    .await
    .unwrap();
    let file = Library::attach_plugin_file(
        &mut library.diesel_db.get().await.unwrap(),
        "fixture",
        "hello-content-1",
        ContentMode::Chapters,
        &book_id,
        "",
    )
    .await
    .unwrap();
    let content = library
        .plugins()
        .get_content("fixture", "hello-content-1", true)
        .await
        .unwrap()
        .unwrap();
    let file = Library::import_plugin_content(
        &mut library.diesel_db.get().await.unwrap(),
        &file,
        &content,
        None,
    )
    .await
    .unwrap();
    (resources, file, dir)
}

async fn await_download(library: &Library<'_>, id: &str) {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let file = library.get_file(id).await.unwrap().unwrap();
            if cached_count(library, &file).await >= i64::from(file.chapter_count) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("background downloads populate the persistent cache");
}

async fn cached_count(library: &Library<'_>, file: &FileMeta) -> i64 {
    schema::chapters::table
        .filter(
            schema::chapters::file_id
                .eq(&file.id)
                .and(schema::chapters::content.is_not_null()),
        )
        .count()
        .get_result(&mut library.diesel_db.get().await.unwrap())
        .await
        .unwrap()
}

/// A content-only provider can attach an edition without supplying or replacing book metadata.
#[tokio::test]
async fn content_attachment_does_not_require_book_metadata_from_its_provider() {
    use diesel_async::SimpleAsyncConnection as _;

    let (resources, fixture, _dir) = download_fixture().await;
    let library = resources.library();
    library
        .diesel_db
        .get()
        .await
        .unwrap()
        .batch_execute(
            "INSERT INTO series (id, title) VALUES ('parent', '父系列');
             UPDATE books SET series_id = 'parent', volume_no = 1;",
        )
        .await
        .unwrap();
    let original = library.get_book(&fixture.book_id).await.unwrap().unwrap();
    let result = library
        .acquire_book(
            AcquireContent::Plugin {
                source: "fixture",
                book_id_in_source: "hello-content-2",
            },
            AcquireMetadata::Attach {
                book_id: &fixture.book_id,
            },
            "正文",
        )
        .await
        .unwrap();
    assert_eq!(
        result.series.as_ref().map(|series| series.id.as_str()),
        Some("parent")
    );
    let book = result.book;
    let content = result.file.unwrap();
    assert_eq!(book.series_id, original.series_id);
    assert_eq!(book.id, original.id);
    assert_eq!(book.title, original.title);
    assert_eq!(content.external_id, "hello-content-2");
    assert_eq!(content.content_mode, ContentMode::Chapters);
    // Acquisition persists the directory before returning, independently of body downloads.
    assert_eq!(library.chapter_titles(&content.id).await.unwrap().len(), 3);
    await_download(&library, &content.id).await;
    assert_eq!(library.get_chapter(&content, 2).await.unwrap().content, "");
    library.delete_file(&content.id).await.unwrap();
    library.delete_file(&fixture.id).await.unwrap();
}

/// Honor the supplied file's download mode rather than reloading metadata or guessing a fallback.
#[tokio::test]
async fn downloads_use_the_supplied_content_form_without_reloading_metadata() {
    let (resources, mut file, _dir) = download_fixture().await;
    let library = resources.library();
    assert_eq!(file.content_mode, ContentMode::Chapters);
    file.content_mode = ContentMode::File;
    // The fixture offers chapters but no book file: no host fallback or requery.
    assert!(matches!(
        library.download_chapter(&file, 0).await,
        Err(ApiError::NotFound(_))
    ));
    file.content_mode = ContentMode::Chapters;
    file.chapter_count = 0;
    assert!(
        library
            .download_chapter(&file, 1)
            .await
            .unwrap()
            .content
            .contains("插件")
    );
    library.delete_file(&file.id).await.unwrap();
}

/// A missing upload chapter joins pending file work and
/// can be recovered from the retained original.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uploaded_files_use_the_same_content_loading_path() {
    let (resources, fixture, _dir) = download_fixture().await;
    let library = resources.library();
    let bytes = "第一章 空章节\n\n第二章 正文\n来自保留的原文件。".as_bytes();
    let parsed = library.prepare_file(bytes, "示例.txt").await.unwrap();
    let file = Library::store_local_file(
        &mut library.diesel_db.get().await.unwrap(),
        &parsed,
        &fixture.book_id,
        "原文件",
    )
    .await
    .unwrap();
    assert_eq!(file.content_mode, ContentMode::File);
    assert_eq!(library.chapter_titles(&file.id).await.unwrap().len(), 2);
    assert_eq!(library.get_chapter(&file, 0).await.unwrap().content, "");
    diesel::update(schema::chapters::table.filter(schema::chapters::file_id.eq(&file.id)))
        .set(schema::chapters::content.eq(None::<String>))
        .execute(&mut library.diesel_db.get().await.unwrap())
        .await
        .unwrap();
    assert!(matches!(
        library.get_chapter(&file, 0).await,
        Err(ApiError::NotFound(_))
    ));
    // A retry must subscribe to the queued file, not start its own provider call.
    let permits = library.downloads.permits.acquire_many(2).await.unwrap();
    library.rebuild_file_content(&file).await.unwrap();
    let (first, duplicate) = library.downloads.subscribe(CacheKey::File(file.id.clone()));
    assert!(duplicate.is_none());
    let mut unavailable = file.clone();
    unavailable.source = "missing".into();
    let mut second = std::pin::pin!(library.download_missing(&unavailable, 1));
    assert!(futures_util::poll!(&mut second).is_pending());
    drop(permits);
    assert_eq!(
        first.await.unwrap().unwrap().chapter(0).unwrap().content,
        ""
    );
    assert!(second.await.unwrap().content.contains("原文件"));
    assert_eq!(library.get_chapter(&file, 0).await.unwrap().content, "");
    assert!(
        library
            .get_chapter(&file, 1)
            .await
            .unwrap()
            .content
            .contains("原文件")
    );
    assert_eq!(
        library
            .get_file(&file.id)
            .await
            .unwrap()
            .unwrap()
            .content_mode,
        ContentMode::File
    );
    // With a complete cache, readers still see the previous version until commit.
    diesel::update(schema::chapters::table.find((&file.id, 1_i64)))
        .set(schema::chapters::content.eq("旧正文"))
        .execute(&mut library.diesel_db.get().await.unwrap())
        .await
        .unwrap();
    let permits = library.downloads.permits.acquire_many(2).await.unwrap();
    library.rebuild_file_content(&file).await.unwrap();
    let (done, duplicate) = library.downloads.subscribe(CacheKey::File(file.id.clone()));
    assert!(duplicate.is_none());
    assert_eq!(
        library.retry_chapter(&file, 1).await.unwrap().content,
        "旧正文"
    );
    drop(permits);
    done.await.unwrap().unwrap();
    assert!(
        library
            .get_chapter(&file, 1)
            .await
            .unwrap()
            .content
            .contains("原文件")
    );
    library.delete_file(&file.id).await.unwrap();
    library.delete_file(&fixture.id).await.unwrap();
}

/// Import must distinguish missing chapter bodies from explicitly supplied empty or populated ones.
#[tokio::test]
async fn declared_bodies_preserve_presence_through_ingestion() {
    let (resources, file, _dir) = download_fixture().await;
    let library = resources.library();
    let content = library
        .plugins()
        .get_content("fixture", "hello-content-2", true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(content.chapters[1].content, None);
    assert_eq!(content.chapters[2].content.as_deref(), Some(""));
    Library::upsert_chapters(
        &mut library.diesel_db.get().await.unwrap(),
        &file.id,
        &content.chapters,
    )
    .await
    .unwrap();
    let original = library
        .cached_chapter(&file.id, 0)
        .await
        .unwrap()
        .unwrap()
        .content;
    assert!(original.contains("配置驱动"));
    assert!(library.cached_chapter(&file.id, 1).await.unwrap().is_none());
    assert_eq!(
        library
            .cached_chapter(&file.id, 2)
            .await
            .unwrap()
            .unwrap()
            .content,
        ""
    );
    assert_eq!(cached_count(&library, &file).await, 2);

    // A missing declaration keeps an existing body, even an empty one.
    let missing = content
        .chapters
        .iter()
        .map(|chapter| SourceDeclaredChapter {
            title: chapter.title.clone(),
            format: chapter.format.clone(),
            content: None,
        })
        .collect::<Vec<_>>();
    Library::upsert_chapters(
        &mut library.diesel_db.get().await.unwrap(),
        &file.id,
        &missing,
    )
    .await
    .unwrap();
    assert_eq!(
        library
            .cached_chapter(&file.id, 0)
            .await
            .unwrap()
            .unwrap()
            .content,
        original
    );
    assert_eq!(
        library
            .cached_chapter(&file.id, 2)
            .await
            .unwrap()
            .unwrap()
            .content,
        ""
    );

    // Supplied empty, blank and sanitized-away bodies are all stored.
    let supplied = vec![
        SourceDeclaredChapter {
            title: "空章".into(),
            format: "text".into(),
            content: Some("".into()),
        },
        SourceDeclaredChapter {
            title: "空白章".into(),
            format: "text".into(),
            content: Some(" \n\t".into()),
        },
        SourceDeclaredChapter {
            title: "过滤后空章".into(),
            format: "html".into(),
            content: Some("<script>removed</script>".into()),
        },
    ];
    Library::upsert_chapters(
        &mut library.diesel_db.get().await.unwrap(),
        &file.id,
        &supplied,
    )
    .await
    .unwrap();
    assert_eq!(cached_count(&library, &file).await, 3);
    for idx in 0..3 {
        assert_eq!(
            library
                .cached_chapter(&file.id, idx)
                .await
                .unwrap()
                .unwrap()
                .content,
            ""
        );
    }
    assert_eq!(library.get_chapter(&file, 0).await.unwrap().content, "");
    library.delete_file(&file.id).await.unwrap();
}

/// Cached blank chapters remain readable; only SQL NULL
/// represents a body that still needs fetching.
#[tokio::test]
async fn empty_cached_bodies_are_distinct_from_null_placeholders() {
    let (resources, file, _dir) = download_fixture().await;
    let library = resources.library();
    assert!(library.cached_chapter(&file.id, 0).await.unwrap().is_none());
    assert_eq!(cached_count(&library, &file).await, 0);
    for (idx, body) in [(0_i64, ""), (1_i64, " \n\t")] {
        diesel::update(schema::chapters::table.find((&file.id, idx)))
            .set(schema::chapters::content.eq(body))
            .execute(&mut library.diesel_db.get().await.unwrap())
            .await
            .unwrap();
    }
    assert_eq!(cached_count(&library, &file).await, 2);
    // Cache hits return empty content without contacting the source.
    assert_eq!(library.get_chapter(&file, 0).await.unwrap().content, "");
    assert_eq!(
        library.get_chapter(&file, 1).await.unwrap().content,
        " \n\t"
    );
    // The caller handles cache hits. Once registered, a writer always tries
    // the provider, even if a previous download has already filled the cache.
    let mut whole = file.clone();
    whole.content_mode = ContentMode::File;
    assert_eq!(
        library.download_chapter(&whole, 0).await.unwrap().content,
        ""
    );
    assert_eq!(
        library.retry_chapter(&whole, 1).await.unwrap().content,
        " \n\t"
    );
    assert!(matches!(
        library.download_missing(&whole, 0).await,
        Err(ApiError::NotFound(_))
    ));
    // Lazy declarations cannot replace an already cached empty body with NULL.
    Library::upsert_chapters(
        &mut library.diesel_db.get().await.unwrap(),
        &file.id,
        &[SourceDeclaredChapter {
            title: "空章".into(),
            content: None,
            format: "text".into(),
        }],
    )
    .await
    .unwrap();
    assert_eq!(library.get_chapter(&file, 0).await.unwrap().content, "");
    assert_eq!(cached_count(&library, &file).await, 2);
}

/// Refreshing metadata and rebuilding content update different parts of the same library entry.
#[tokio::test]
async fn metadata_refresh_and_content_rebuild_are_independent() {
    use diesel_async::SimpleAsyncConnection as _;

    let (resources, file, _dir) = download_fixture().await;
    let library = resources.library();
    library
        .diesel_db
        .get()
        .await
        .unwrap()
        .batch_execute(
            "UPDATE books SET title = '旧书名';
             UPDATE book_files SET chapter_count = 3;
             UPDATE chapters SET title = '旧标题', content = '旧正文';
             INSERT INTO chapters (file_id, idx, title, content)
                SELECT id, 2, '空附录', '' FROM book_files;",
        )
        .await
        .unwrap();

    // A metadata refresh must not queue file work.
    let permits = library.downloads.permits.acquire_many(2).await.unwrap();
    let book = library.refresh_book(&file.book_id).await.unwrap();
    assert!(book.has_metadata_source);
    assert_ne!(book.title, "旧书名");
    let key = CacheKey::File(file.id.clone());
    assert!(!library.downloads.is_in_flight(&key));

    // An explicit rebuild must preserve manual metadata edits.
    diesel::update(schema::books::table.find(&file.book_id))
        .set(schema::books::title.eq("自定义书名"))
        .execute(&mut library.diesel_db.get().await.unwrap())
        .await
        .unwrap();
    library.rebuild_file_content(&file).await.unwrap();
    let (done, writer) = library.downloads.subscribe(key);
    assert!(writer.is_none());
    assert_eq!(library.chapter_titles(&file.id).await.unwrap().len(), 3);
    assert_eq!(
        library.get_chapter(&file, 0).await.unwrap().content,
        "旧正文"
    );
    assert_eq!(library.get_chapter(&file, 2).await.unwrap().content, "");
    drop(permits);
    done.await.unwrap().unwrap();

    let book = library.get_book(&file.book_id).await.unwrap().unwrap();
    assert_eq!(book.title, "自定义书名");
    let updated = library.get_file(&file.id).await.unwrap().unwrap();
    assert_eq!(updated.chapter_count, 2);
    assert_eq!(cached_count(&library, &file).await, 2);
    let first = library.get_chapter(&file, 0).await.unwrap();
    assert_eq!(first.title, "第一章 你好，书架");
    assert_ne!(first.content, "旧正文");
    assert!(
        library
            .get_chapter(&file, 1)
            .await
            .unwrap()
            .content
            .contains("插件")
    );
    assert!(library.cached_chapter(&file.id, 2).await.unwrap().is_none());
}

/// After a directory shrinks, restart only sessions whose saved chapter is now out of bounds.
#[tokio::test]
async fn shrinking_a_directory_resets_only_progress_past_its_last_chapter() {
    use diesel_async::SimpleAsyncConnection as _;
    use mandara_core::model::PositionKind;
    use schema::sessions;

    let (resources, file, _dir) = download_fixture().await;
    let library = resources.library();
    let mut conn = resources.db.get().await.unwrap();
    conn.batch_execute(&format!(
        "INSERT INTO users (id, username, password_hash, role) VALUES ('u', '读者', '', 'user');
             INSERT INTO reading_sessions (id, user_id, label) VALUES
                 ('a', 'u', '手机'), ('b', 'u', '电脑'), ('c', 'u', '平板');
             UPDATE book_files SET chapter_count = 3;
             INSERT INTO chapters (file_id, idx, title, content)
                 SELECT id, 2, '附录', '旧正文' FROM book_files;
             INSERT INTO book_files (id, book_id, source, external_id, chapter_count)
                 SELECT 'other', id, 'local', 'upload', 3 FROM books;
             INSERT INTO sessions (id, reading_session_id, user_id, label, file_id, chapter_idx, fraction, offset, position_kind) VALUES
                 ('a', 'a', 'u', '手机', '{id}', 1, 0.5, 0, 'fraction'),
                 ('b', 'b', 'u', '电脑', '{id}', 2, 0.8, 0, 'fraction'),
                 ('c', 'c', 'u', '平板', '{id}', 2, 0, 120, 'offset'),
                 ('d', 'c', 'u', '平板', 'other', 2, 0, 42, 'offset');",
        id = file.id,
    )).await.unwrap();
    drop(conn);

    let permits = library.downloads.permits.acquire_many(2).await.unwrap();
    library.rebuild_file_content(&file).await.unwrap();
    let (done, writer) = library.downloads.subscribe(CacheKey::File(file.id.clone()));
    assert!(writer.is_none());
    drop(permits);
    done.await.unwrap().unwrap();

    let positions = sessions::table
        .order(sessions::id)
        .select((
            sessions::chapter_idx,
            sessions::fraction,
            sessions::offset,
            sessions::position_kind,
        ))
        .load::<(i64, f64, i64, PositionKind)>(&mut resources.db.get().await.unwrap())
        .await
        .unwrap();
    assert_eq!(
        positions,
        vec![
            (1, 0.5, 0, PositionKind::Fraction),
            (0, 0.0, 0, PositionKind::Fraction),
            (0, 0.0, 0, PositionKind::Offset),
            (2, 0.0, 42, PositionKind::Offset),
        ]
    );
}

/// A rebuild encountering a pending file retry reuses that work without blocking on completion.
#[tokio::test]
async fn rebuild_joins_a_pending_file_retry_without_waiting_for_its_result() {
    let (resources, mut file, _dir) = download_fixture().await;
    let library = resources.library();
    // The provider has no file. All subscribed readers must see the same failure.
    file.content_mode = ContentMode::File;
    let permits = library.downloads.permits.acquire_many(2).await.unwrap();
    let mut retry = std::pin::pin!(library.download_missing(&file, 0));
    assert!(futures_util::poll!(&mut retry).is_pending());
    let (reader, duplicate) = library.downloads.subscribe(CacheKey::File(file.id.clone()));
    assert!(duplicate.is_none());
    let rebuild = async {
        library.rebuild_file_content(&file).await.unwrap();
        drop(permits);
    };
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(retry, rebuild)
    })
    .await
    .expect("rebuild must not wait for the blocked file download");
    assert!(matches!(result, Err(ApiError::NotFound(_))));
    assert_eq!(reader.await.unwrap().unwrap_err(), DownloadError::NotFound);
}

/// Concurrent rebuilds share both the queued chapter directory and the corresponding download.
#[tokio::test]
async fn overlapping_rebuilds_reuse_the_queued_directory_and_download() {
    let (resources, file, _dir) = download_fixture().await;
    let library = resources.library();
    let mut unavailable = file.clone();
    unavailable.source = "missing".into();
    assert!(matches!(
        library.rebuild_file_content(&unavailable).await,
        Err(ApiError::NotFound(_))
    ));

    let permits = library.downloads.permits.acquire_many(2).await.unwrap();
    library.rebuild_file_content(&file).await.unwrap();
    // A fresh lookup would fail. A duplicate must return without touching
    // the provider or waiting for the blocked chapter downloads.
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        resources.library().rebuild_file_content(&unavailable),
    )
    .await
    .expect("duplicate rebuild waited for the writer")
    .unwrap();
    assert_eq!(cached_count(&library, &file).await, 0);
    drop(permits);
    await_download(&library, &file.id).await;
    assert_eq!(cached_count(&library, &file).await, 2);
}

/// A missing body late in a rebuild must not expose a mixture of old and replacement chapters.
#[tokio::test]
async fn missing_late_body_does_not_publish_a_partial_rebuild() {
    let (resources, file, _dir) = download_fixture().await;
    let library = resources.library();
    diesel::update(schema::chapters::table.filter(schema::chapters::file_id.eq(&file.id)))
        .set((
            schema::chapters::title.eq("旧标题"),
            schema::chapters::content.eq("旧正文"),
        ))
        .execute(&mut library.diesel_db.get().await.unwrap())
        .await
        .unwrap();
    // The fixture serves indices 0 and 1 but not 2.
    let directory = (0..3)
        .map(|_| SourceDeclaredChapter {
            title: "新标题".into(),
            content: None,
            format: "text".into(),
        })
        .collect();
    assert!(matches!(
        library.rebuild_chapters(&file, directory).await,
        Err(ApiError::NotFound(_))
    ));
    assert_eq!(
        library
            .get_file(&file.id)
            .await
            .unwrap()
            .unwrap()
            .chapter_count,
        2
    );
    assert_eq!(library.chapter_titles(&file.id).await.unwrap().len(), 2);
    for idx in 0..2 {
        let old = library.get_chapter(&file, idx).await.unwrap();
        assert_eq!(old.title, "旧标题");
        assert_eq!(old.content, "旧正文");
    }
}

/// Pending work must not block cache hits or stop unrelated chapter requests from progressing.
#[tokio::test]
async fn cached_reads_bypass_inflight_fetches_and_other_chapters_can_load() {
    let (resources, file, _dir) = download_fixture().await;
    let library = resources.library();
    let key = CacheKey::Chapter(file.id.clone(), 0);
    let (pending, writer) = library.downloads.subscribe(key.clone());
    let (waiting, duplicate) = library.downloads.subscribe(key);
    assert!(duplicate.is_none());
    assert!(matches!(
        library.get_chapter(&file, 0).await,
        Err(ApiError::NotFound(_))
    ));
    let mut reader = {
        let resources = resources.clone();
        let file = file.clone();
        tokio::spawn(async move { resources.library().download_chapter(&file, 0).await })
    };
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut reader)
            .await
            .is_err()
    );
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        // A different missing chapter must not wait for chapter zero.
        assert_eq!(library.download_chapter(&file, 1).await.unwrap().idx, 1);
        diesel::update(schema::chapters::table.find((&file.id, 0_i64)))
            .set(schema::chapters::content.eq("<p>已缓存</p>"))
            .execute(&mut library.diesel_db.get().await.unwrap())
            .await
            .unwrap();
        assert_eq!(
            library.get_chapter(&file, 0).await.unwrap().content,
            "<p>已缓存</p>"
        );
    })
    .await
    .expect("cached reads and different chapters bypass the slow fetch");
    // The waiter must return the delivered content, even if the cache changes.
    let delivered = library.cached_chapter(&file.id, 0).await.unwrap().unwrap();
    diesel::update(schema::chapters::table.find((&file.id, 0_i64)))
        .set(schema::chapters::content.eq(None::<String>))
        .execute(&mut library.diesel_db.get().await.unwrap())
        .await
        .unwrap();
    writer
        .unwrap()
        .publish(Ok(DownloadedContent::Chapter(delivered)));
    pending.await.unwrap().unwrap();
    waiting.await.unwrap().unwrap();
    assert_eq!(reader.await.unwrap().unwrap().content, "<p>已缓存</p>");
    library.delete_file(&file.id).await.unwrap();
    assert!(library.get_file(&file.id).await.unwrap().is_none());
}

/// Background fetching reuses existing bodies without confusing independently addressed content.
#[tokio::test]
async fn background_downloads_reuse_cache_and_keep_content_items_independent() {
    let (resources, first, _dir) = download_fixture().await;
    let library = resources.library();
    assert_eq!(first.content_mode, ContentMode::Chapters);
    diesel::update(schema::chapters::table.find((&first.id, 0_i64)))
        .set(schema::chapters::content.eq("<p>保留缓存</p>"))
        .execute(&mut library.diesel_db.get().await.unwrap())
        .await
        .unwrap();
    library
        .plugins()
        .register_fixture("second", "fixture.wasm")
        .await
        .unwrap();
    library
        .plugins()
        .set_config("second", serde_json::json!({"site-name":"示例", "mode":1}))
        .await
        .unwrap();
    let second = Library::attach_plugin_file(
        &mut library.diesel_db.get().await.unwrap(),
        "second",
        "hello-content-1",
        ContentMode::Chapters,
        &first.book_id,
        "校对版",
    )
    .await
    .unwrap();
    let content = library
        .plugins()
        .get_content("second", "hello-content-1", true)
        .await
        .unwrap()
        .unwrap();
    let second = Library::import_plugin_content(
        &mut library.diesel_db.get().await.unwrap(),
        &second,
        &content,
        None,
    )
    .await
    .unwrap();
    assert_ne!(first.id, second.id);
    assert_eq!(first.book_id, second.book_id);
    library.plugins().rename("second", "新来源").await.unwrap();
    assert_eq!(
        library.get_file(&second.id).await.unwrap().unwrap().label,
        "校对版"
    );
    library.queue_download(&first, DownloadJob::Missing);
    library.queue_download(&first, DownloadJob::Missing);
    library.queue_download(&second, DownloadJob::Missing);
    await_download(&library, &first.id).await;
    await_download(&library, &second.id).await;
    assert_eq!(cached_count(&library, &first).await, 2);
    assert_eq!(cached_count(&library, &second).await, 2);
    assert_eq!(
        library.get_chapter(&first, 0).await.unwrap().content,
        "<p>保留缓存</p>"
    );
    let alternate = library.get_chapter(&second, 0).await.unwrap().content;
    assert!(alternate.contains("alt"));
    library.rebuild_file_content(&second).await.unwrap();
    await_download(&library, &second.id).await;
    assert_eq!(cached_count(&library, &second).await, 2);
    library.delete_file(&first.id).await.unwrap();
    assert!(library.get_file(&first.id).await.unwrap().is_none());
    assert_eq!(
        library.get_chapter(&second, 0).await.unwrap().content,
        alternate
    );
}

/// A guest result arriving after instance removal cannot create a dangling source reference.
#[tokio::test]
async fn completed_guest_calls_cannot_create_references_after_unregistration() {
    let (resources, file, _dir) = download_fixture().await;
    let library = resources.library();
    let plugins = library.plugins();
    let source = plugins.register("fixture.wasm", None).await.unwrap().id;
    let entry = plugins.get_book(&source, "hello-1").await.unwrap().unwrap();
    let book = SourceBook::try_from(entry).unwrap();
    let content = plugins
        .get_content(&source, "hello-1", true)
        .await
        .unwrap()
        .unwrap();
    let mut importer = library.diesel_db.get().await.unwrap();
    // Delete through another connection, leaving the in-process registry stale.
    diesel::delete(schema::sources::table.find(&source))
        .execute(&mut library.diesel_db.get().await.unwrap())
        .await
        .unwrap();
    assert!(
        Library::resolve_plugin_metadata(&mut importer, &source, &book)
            .await
            .is_err()
    );
    assert!(
        Library::attach_plugin_file(
            &mut importer,
            &source,
            &content.id,
            content.mode,
            &file.book_id,
            ""
        )
        .await
        .is_err()
    );

    use diesel::dsl::exists;
    let references = diesel::select((
        exists(schema::books::table.filter(schema::books::meta_source.eq(&source))),
        exists(schema::book_files::table.filter(schema::book_files::source.eq(&source))),
    ))
    .get_result::<(bool, bool)>(&mut importer)
    .await
    .unwrap();
    assert_eq!(references, (false, false));
}

/// Group books by both instance and opaque series ID so similarly named series stay distinct.
#[tokio::test]
async fn explicit_series_groups_books_by_instance_and_opaque_series_id() {
    let (resources, _dir) = plugin_fixture().await;
    let db = &resources.db;
    let library = resources.library();
    for id in ["source-a", "source-b"] {
        library
            .plugins()
            .register_fixture(id, "fixture.wasm")
            .await
            .unwrap();
    }
    let mut book = SourceBook {
        id: "opaque-volume-alpha".into(),
        title: "第一卷".into(),
        authors: vec![],
        description: None,
        cover_url: None,
        ext: Default::default(),
        series: Some(SourceSeries {
            id: "opaque-series".into(),
            title: "系列".into(),
            authors: vec![],
            description: None,
            cover_url: None,
            ext: Default::default(),
        }),
        volume_no: 1,
    };
    let first = Library::resolve_plugin_metadata(
        &mut library.diesel_db.get().await.unwrap(),
        "source-a",
        &book,
    )
    .await
    .unwrap();
    book.id = "opaque-volume-beta".into();
    book.title = "第二卷".into();
    book.volume_no = 2;
    let second = Library::resolve_plugin_metadata(
        &mut library.diesel_db.get().await.unwrap(),
        "source-a",
        &book,
    )
    .await
    .unwrap();
    let other = Library::resolve_plugin_metadata(
        &mut library.diesel_db.get().await.unwrap(),
        "source-b",
        &book,
    )
    .await
    .unwrap();
    let first = library.get_book(&first).await.unwrap().unwrap();
    let second = library.get_book(&second).await.unwrap().unwrap();
    let other = library.get_book(&other).await.unwrap().unwrap();
    assert_ne!(first.id, second.id);
    assert_eq!(first.series_id, second.series_id);
    assert_ne!(first.series_id, other.series_id);
    assert_ne!(first.id, "opaque-volume-alpha");
    assert_eq!(second.volume_no, 2);
    let count: i64 = schema::book_files::table
        .filter(schema::book_files::book_id.eq(&second.id))
        .count()
        .get_result(&mut db.get().await.unwrap())
        .await
        .unwrap();
    assert_eq!(count, 0);
}

/// Legacy chapters stay linear after migration, and new
/// auxiliary chapters retain their exclusion flag.
#[tokio::test]
async fn chapter_linear_migration_preserves_legacy_rows_and_auxiliary_flags() {
    use diesel_async::SimpleAsyncConnection as _;
    let dir = tempdir("mandara-linear-test-");
    let db = crate::db::connect_diesel(&dir.path().join("test.db")).unwrap();
    let mut conn = db.get().await.unwrap();
    conn.batch_execute("CREATE TABLE chapters (file_id TEXT NOT NULL, idx INTEGER NOT NULL, title TEXT NOT NULL, content TEXT NOT NULL, PRIMARY KEY(file_id,idx)); INSERT INTO chapters VALUES ('f',0,'正文','<p>正文</p>');").await.unwrap();
    conn.batch_execute(include_str!("../../../migrations/0015_chapter_linear.sql"))
        .await
        .unwrap();
    diesel::insert_into(schema::chapters::table)
        .values((
            schema::chapters::file_id.eq("f"),
            schema::chapters::idx.eq(1_i64),
            schema::chapters::title.eq("注释"),
            schema::chapters::content.eq("<p>注释</p>"),
            schema::chapters::linear.eq(false),
        ))
        .execute(&mut conn)
        .await
        .unwrap();
    let metas: Vec<ChapterMeta> = schema::chapters::table
        .order(schema::chapters::idx.asc())
        .select(CHAPTER_META_COLUMNS)
        .load(&mut conn)
        .await
        .unwrap();
    assert!(metas[0].linear);
    assert!(!metas[1].linear);
    assert_eq!(metas[0].title, "正文");
    assert!(
        conn.batch_execute("UPDATE chapters SET linear=2 WHERE idx=1")
            .await
            .is_err()
    );
    drop(conn);
    drop(db);
}

/// Ingestion stores extracted illustration bytes and replaces
/// chapter placeholders with stored image URLs.
#[tokio::test]
async fn ingest_stores_images_and_rewrites_placeholders() {
    let dir = tempdir("mandara-ingest-test-");
    let path = dir.path().join("t.db");
    crate::db::run_migrations(&path).await.unwrap();
    let db = crate::db::connect_diesel(&path).unwrap();

    // The first image has a readable PNG header with width 0 and height 1.
    // It is referenced twice and deduplicated by id.
    let img_a = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\0\0\0\0\x01".to_vec();
    let img_b = vec![9u8, 8, 7];
    let mut parsed = ParsedBook {
        title: "t".into(),
        authors: vec![],
        description: None,
        cover_url: None,
        cover: None,
        images: vec![
            ParsedImage {
                bytes: img_a.clone(),
                mime: "image/png".into(),
            },
            ParsedImage {
                bytes: img_b,
                mime: "image/jpeg".into(),
            },
        ],
        ext: Default::default(),
        chapters: vec![mandara_formats::ParsedChapter {
            linear: true,
            title: "c0".into(),
            content: "<p><img src=\"image:1\"/></p><figure><img src=\"image:0\"/></figure>\
                     <p><img src=\"image:0\"/></p>"
                .into(),
        }],
        toc: vec![],
    };
    let images = DbImageStore::new(db.clone(), BlobStore::new(dir.path().join("files")));
    store_parsed_images(&images, &mut parsed).await.unwrap();

    // Both placeholders rewritten to the canonical reference form.
    let content = &parsed.chapters[0].content;
    assert!(!content.contains("src=\"image:"));
    assert_eq!(content.matches("/api/images/").count(), 3);

    // Rows + bytes stored, deduped by content (two ids total).
    use diesel_async::RunQueryDsl as _;
    let rows: Vec<(String, String, i64)> = schema::images::table
        .order(schema::images::id.asc())
        .select((
            schema::images::id,
            schema::images::mime,
            schema::images::size,
        ))
        .load(&mut db.get().await.unwrap())
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|(_, _, size)| *size > 0));
    for row in &rows {
        let id = row.0.parse().unwrap();
        let (bytes, mime) = images.get(&id).await.unwrap().unwrap();
        assert_eq!(mime, row.1);
        assert_eq!(i64::try_from(bytes.len()).unwrap(), row.2);
    }
    let id_a = sha256_digest(&img_a);
    assert!(content.contains(&format!("/api/images/{id_a}\" width=\"0\" height=\"1\"")));
    let dimensions: (Option<i64>, Option<i64>) = schema::images::table
        .find(id_a.as_str())
        .select((schema::images::width, schema::images::height))
        .first(&mut db.get().await.unwrap())
        .await
        .unwrap();
    assert_eq!(dimensions, (Some(0), Some(1)));

    // Orphaned bytes are not an image without their stored metadata.
    diesel::delete(schema::images::table.find(id_a.as_str()))
        .execute(&mut db.get().await.unwrap())
        .await
        .unwrap();
    assert!(images.get(&id_a).await.unwrap().is_none());
}
