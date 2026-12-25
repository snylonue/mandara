use super::super::tests::{await_download, download_fixture, plugin_fixture};
use super::*;
use diesel_async::SimpleAsyncConnection as _;

#[test]
fn manual_fields_require_a_title_and_overrides_can_supply_one() {
    use serde_json::{from_value, json};

    assert!(from_value::<BookFields>(json!({})).is_err());
    assert!(from_value::<BookFields>(json!({"title":"　 "})).is_err());
    assert!(from_value::<MetadataOverrides>(json!({"title":"　 "})).is_err());

    let resolve = |overrides| {
        BookFields::from_source(
            String::new(),
            vec!["原作者".into()],
            None,
            None,
            BookExt::default(),
            overrides,
        )
    };
    assert!(resolve(MetadataOverrides::default()).is_err());
    let overrides = from_value(json!({"title":"  补充书名  "})).unwrap();
    let fields = resolve(overrides).unwrap();
    assert_eq!(fields.title.as_str(), "补充书名");
    assert_eq!(fields.authors.0, ["原作者"]);
}

/// A guest result arriving after instance removal cannot create a dangling source reference.
#[tokio::test]
async fn completed_guest_calls_cannot_create_references_after_unregistration() {
    let (resources, file, _dir) = download_fixture().await;
    let library = resources.library();
    let plugins = library.plugins();
    let source = plugins.register("fixture.wasm", None).await.unwrap().id;
    let entry = plugins.get_book(&source, "hello-1").await.unwrap().unwrap();
    let book = PreparedMetadata::plugin(
        &source,
        SourceBook::try_from(entry).unwrap(),
        MetadataOverrides::default(),
    )
    .unwrap();
    let content = plugins
        .get_content(&source, "hello-content-1", true)
        .await
        .unwrap()
        .unwrap();
    let mut importer = library.diesel_db.get().await.unwrap();
    // Delete through another connection, leaving the in-process registry stale.
    diesel::delete(schema::sources::table.find(&source))
        .execute(&mut library.diesel_db.get().await.unwrap())
        .await
        .unwrap();
    assert!(book.create_or_reuse(&mut importer, None).await.is_err());
    assert!(
        Library::attach_plugin_file(&mut importer, &source, &content, None, &file.book_id, "")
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

fn parent() -> SourceSeries {
    SourceSeries {
        id: "opaque-series".into(),
        title: "系列".into(),
        authors: vec![],
        description: None,
        cover_url: None,
        ext: Default::default(),
    }
}

fn volume<'a>(source: &'a str, id: &str, volume_no: u32) -> PreparedMetadata<'a> {
    let book = SourceBook {
        id: id.into(),
        title: format!("第{volume_no}卷"),
        authors: vec![],
        description: None,
        cover_url: None,
        ext: Default::default(),
        series: Some(parent()),
        volume_no,
    };
    PreparedMetadata::plugin(source, book, MetadataOverrides::default()).unwrap()
}

/// The Hello fixture has no series. Exercise the writer with fully resolved
/// members, including an existing book a reader moved out of the parent.
#[tokio::test]
async fn series_maps_only_selected_members_and_preserves_saved_metadata() {
    let (resources, _dir) = plugin_fixture().await;
    let library = resources.library();
    for source in ["source-a", "source-b"] {
        library
            .plugins()
            .register_fixture(source, "fixture.wasm")
            .await
            .unwrap();
    }
    let explicit = SourceSeries {
        title: "系列原名".into(),
        ..parent()
    };
    let (series, empty) = library
        .commit_series("source-a", &explicit, &[])
        .await
        .unwrap();
    assert!(empty.is_empty());
    assert_eq!(series.title, "系列原名");
    let first = library
        .commit_import(PreparedImport {
            metadata: volume("source-a", "alpha", 1),
            editions: vec![],
        })
        .await
        .unwrap();
    assert_eq!(first.series.unwrap().title, "系列原名");
    assert_eq!(first.book.series_id.as_deref(), Some(series.id.as_str()));
    assert_ne!(first.book.id, "alpha");
    library
        .update_series(&series.id, Some("自定义系列"), None, None, None)
        .await
        .unwrap();
    let patch =
        serde_json::from_value(serde_json::json!({"title":"校订标题", "series_id": null})).unwrap();
    library.patch_book(&first.book.id, patch).await.unwrap();
    let selected = [
        ("beta", volume("source-a", "beta", 2)),
        ("alpha", volume("source-a", "alpha", 1)),
    ];
    let (saved, members) = library
        .commit_series("source-a", &explicit, &selected)
        .await
        .unwrap();
    assert_eq!(saved.id, series.id);
    assert_eq!(saved.title, "自定义系列");
    assert_eq!(members.len(), 2);
    let mapping: HashMap<_, _> = members
        .iter()
        .map(|m| (m.external_id.as_str(), &m.book_id))
        .collect();
    assert_eq!(mapping["alpha"], &first.book.id);
    let alpha = library.get_book_entry(mapping["alpha"]).await.unwrap();
    assert_eq!(alpha.book.title, "校订标题");
    assert!(alpha.series.is_none());
    let beta = library.get_book_entry(mapping["beta"]).await.unwrap();
    assert_eq!(beta.book.series_id, Some(series.id.clone()));
    assert_eq!(beta.book.volume_no, 2);
    assert!(beta.files.is_empty());
    assert_eq!(library.series_volume_count(&series.id).await.unwrap(), 1);
    let (other, other_members) = library
        .commit_series(
            "source-b",
            &explicit,
            &[("beta", volume("source-b", "beta", 2))],
        )
        .await
        .unwrap();
    assert_ne!(other.id, series.id);
    assert_ne!(other_members[0].book_id, beta.book.id);
    let (_, subset) = library
        .commit_series("source-a", &explicit, &selected[..1])
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(subset).unwrap(),
        serde_json::json!([{"external_id":"beta", "book_id":beta.book.id}])
    );
}

#[tokio::test]
async fn conflicting_volumes_roll_back_the_parent_and_earlier_members() {
    let (resources, _dir) = plugin_fixture().await;
    let library = resources.library();
    library
        .plugins()
        .register_fixture("fixture", "fixture.wasm")
        .await
        .unwrap();
    let selected = [
        ("alpha", volume("fixture", "alpha", 1)),
        ("beta", volume("fixture", "beta", 1)),
    ];
    assert!(matches!(
        library.commit_series("fixture", &parent(), &selected).await,
        Err(ApiError::Conflict(_))
    ));
    assert!(library.list_books(None, None).await.unwrap().is_empty());
    assert!(library.list_series().await.unwrap().is_empty());
}

#[tokio::test]
async fn failed_edition_rolls_back_its_parent_then_retry_downloads_every_selected_edition() {
    let source = "fixture".parse().unwrap();
    let book_id = "hello-2".parse().unwrap();
    let selected_editions = || ImportBook::Plugin {
        source: &source,
        book_id: &book_id,
        overrides: MetadataOverrides::default(),
        selected_contents: ["hello-content-1", "hello-content-2", "hello-content-1"]
            .into_iter()
            .map(|content_id| SelectedContent {
                content_id: content_id.parse().unwrap(),
                label: format!("  {content_id}  "),
            })
            .collect(),
    };
    let (resources, untouched, _dir) = download_fixture().await;
    let library = resources.library();
    let mut import = library.prepare_import(selected_editions()).await.unwrap();
    assert_eq!(import.editions.len(), 2);
    import.metadata = volume("fixture", "hello-2", 1);
    library
        .diesel_db
        .get()
        .await
        .unwrap()
        .batch_execute(
            "CREATE TRIGGER reject_second BEFORE INSERT ON book_files
         WHEN NEW.external_id = 'hello-content-2'
         BEGIN SELECT RAISE(ABORT, 'test failure'); END;",
        )
        .await
        .unwrap();
    assert!(matches!(
        library.commit_import(import).await,
        Err(ApiError::Internal(_))
    ));
    assert!(library.list_series().await.unwrap().is_empty());
    let books = library.list_books(None, None).await.unwrap();
    assert_eq!(books.len(), 1);
    assert_eq!(books[0].files[0].id, untouched.id);
    library
        .diesel_db
        .get()
        .await
        .unwrap()
        .batch_execute("DROP TRIGGER reject_second")
        .await
        .unwrap();
    let permits = library.downloads.permits.acquire_many(2).await.unwrap();
    let entry = library.import_book(selected_editions()).await.unwrap();
    assert_eq!(entry.files.len(), 2);
    for file in &entry.files {
        assert!(library.cached_chapter(&file.id, 1).await.unwrap().is_none());
        assert_ne!(file.id, untouched.id);
    }
    drop(permits);
    for file in &entry.files {
        await_download(&library, &file.id).await;
    }
    assert!(
        library
            .cached_chapter(&untouched.id, 0)
            .await
            .unwrap()
            .is_none()
    );
    let first = entry
        .files
        .iter()
        .find(|f| f.external_id == "hello-content-1")
        .unwrap();
    assert_eq!(first.label, "hello-content-1");
    // A new declaration includes an inline body. Reattachment must
    // preserve the stored content instead of re-ingesting the declaration.
    let second = entry
        .files
        .iter()
        .find(|f| f.external_id == "hello-content-2")
        .unwrap();
    diesel::update(schema::chapters::table.find((&second.id, 0_i64)))
        .set(schema::chapters::content.eq("已保存的正文"))
        .execute(&mut library.diesel_db.get().await.unwrap())
        .await
        .unwrap();
    let reused = library
        .attach_content(
            &entry.book.id,
            AttachContent::Plugin {
                source: &source,
                content_id: &"hello-content-2".parse().unwrap(),
            },
            "修改标签",
        )
        .await
        .unwrap();
    assert_eq!(reused.id, second.id);
    assert_eq!(reused.label, second.label);
    assert_eq!(
        library.get_chapter(&reused, 0).await.unwrap().content,
        "已保存的正文"
    );
}

/// Hello cannot serve files. A seeded edition must remain reusable without a
/// download, but deleting it before commit must not create a placeholder.
#[tokio::test]
async fn file_reuse_skips_provider_bytes_and_rechecks_under_the_writer_lock() {
    let (resources, fixture, _dir) = download_fixture().await;
    let library = resources.library();
    let declaration = || SourceDeclaredContent {
        id: "saved-file".into(),
        mode: ContentMode::File,
        chapters: vec![],
    };
    let bytes = library
        .prepare_file("第一章 开始\n正文".as_bytes(), "示例.txt")
        .await
        .unwrap();
    let saved = Library::attach_plugin_file(
        &mut library.diesel_db.get().await.unwrap(),
        "fixture",
        &declaration(),
        Some(&bytes),
        &fixture.book_id,
        "原版",
    )
    .await
    .unwrap();
    let content = library
        .prepare_plugin_content(Some(&fixture.book_id), "fixture", declaration())
        .await
        .unwrap();
    let attach = async || {
        library
            .diesel_db
            .get()
            .await?
            .immediate_transaction(async |conn| {
                Library::attach_prepared(conn, &fixture.book_id, &content, "另一个标签").await
            })
            .await
    };
    let reused = attach().await.unwrap();
    assert_eq!(reused.id, saved.id);
    assert_eq!(reused.label, "原版");

    library.delete_file(&saved.id).await.unwrap();
    assert!(matches!(attach().await, Err(ApiError::Conflict(_))));
    let entry = library.get_book_entry(&fixture.book_id).await.unwrap();
    assert_eq!(entry.files.len(), 1);
    assert_eq!(entry.files[0].id, fixture.id);
}

#[tokio::test]
async fn file_metadata_alone_does_not_retain_the_original_or_chapters() {
    use crate::service::blobs::sha256_digest;
    let (resources, _dir) = plugin_fixture().await;
    let library = resources.library();
    let bytes = "第一章 开始\n正文".as_bytes();
    let request = |edition| ImportBook::File {
        bytes,
        filename: "示例.txt",
        edition,
        overrides: MetadataOverrides {
            authors: Some(vec!["作者".into()]),
            ..Default::default()
        },
    };
    let metadata = library.import_book(request(None)).await.unwrap();
    assert!(metadata.files.is_empty());
    assert!(!metadata.book.has_metadata_source);
    assert!(
        library
            .blobs
            .get(&sha256_digest(bytes))
            .await
            .unwrap()
            .is_none()
    );
    let complete = library
        .import_book(request(Some("校对版".into())))
        .await
        .unwrap();
    assert_eq!(metadata.book.title, complete.book.title);
    assert_eq!(metadata.book.authors, complete.book.authors);
    assert_ne!(metadata.book.id, complete.book.id);
    let file = &complete.files[0];
    assert_eq!(file.label, "校对版");
    assert_eq!(library.get_original(file).await.unwrap().unwrap().0, bytes);
    assert!(
        library
            .get_chapter(file, 0)
            .await
            .unwrap()
            .content
            .contains("正文")
    );
}
