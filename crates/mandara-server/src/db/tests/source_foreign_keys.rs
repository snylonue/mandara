use super::*;
use sqlx::{Connection as _, Executor as _, SqliteConnection};

async fn open(path: &Path) -> SqliteConnection {
    SqliteConnection::connect_with(
        &SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .foreign_keys(true),
    )
    .await
    .unwrap()
}

async fn populated_0029(path: &Path) -> SqliteConnection {
    let mut conn = open(path).await;
    sqlx::migrate!("./migrations")
        .run_to(29, &mut conn)
        .await
        .unwrap();
    conn.execute(r#"
        INSERT INTO users(id, username, password_hash) VALUES ('u', '读者', 'hash');
        INSERT INTO plugin_instances(id, name, wasm_file, config, enabled, created_at) VALUES
            ('a', '同名', 'missing.wasm', '{"k":1}', 0, '2024-01-01T00:00:00Z'),
            ('b', '同名', 'reader.wasm', '{}', 1, '2024-01-02T00:00:00Z');
        INSERT INTO plugin_state VALUES ('a', 'key', X'00FF'), ('b', 'key', X'01');
        INSERT INTO series(id, title, meta_source, meta_external_id) VALUES ('s', '系列', 'a', 'external-s');
        INSERT INTO books(id, title, meta_source, meta_external_id, series_id, cover_mime, cover_sha256)
            VALUES ('v', '第一卷', 'a', 'external-v', 's', 'image/png', 'cover');
        INSERT INTO legacy_book_covers VALUES ('v', X'FF01');
        INSERT INTO book_files(id, book_id, source, external_id, label, visibility, chapter_count) VALUES
            ('f', 'v', 'b', 'external-f', '正文', 'public', 2),
            ('l', 'v', 'local', 'l', '校对版', 'private', 0);
        UPDATE book_files SET orig_ext='txt', orig_size=13, orig_sha256='digest', content_mode='file' WHERE id='l';
        INSERT INTO chapters VALUES ('f',0,'正文','已缓存',1), ('f',1,'附录',NULL,0);
        INSERT INTO sessions(id, user_id, file_id, reading_session_id, chapter_idx, offset, position_kind)
            SELECT 'p', 'u', 'f', id, 1, 42, 'offset' FROM reading_sessions WHERE user_id='u';
        INSERT INTO shares(token, kind, file_id, session_id, created_by) VALUES ('t', 'session', 'f', 'p', 'u');
        INSERT INTO share_files VALUES ('t', 'l');
    "#).await.unwrap();
    conn
}

async fn assert_graph(conn: &mut SqliteConnection) {
    let intact: bool = sqlx::query_scalar("SELECT EXISTS (
        SELECT 1 FROM shares h JOIN sessions p ON p.id=h.session_id
        JOIN reading_sessions r ON r.id=p.reading_session_id
        JOIN book_files f ON f.id=p.file_id JOIN books v ON v.id=f.book_id
        JOIN series s ON s.id=v.series_id JOIN legacy_book_covers c ON c.book_id=v.id
        WHERE h.token='t' AND p.id='p' AND p.offset=42 AND p.chapter_idx=1 AND p.position_kind='offset'
          AND r.user_id='u' AND f.source='b' AND f.external_id='external-f'
          AND v.meta_source='a' AND v.meta_external_id='external-v' AND v.cover_sha256='cover'
          AND s.meta_source='a' AND s.meta_external_id='external-s' AND c.bytes=X'FF01'
    ) AND (SELECT count(*) FROM share_files WHERE token='t' AND file_id IN ('f','l'))=2
      AND EXISTS (SELECT 1 FROM chapters WHERE file_id='f' AND idx=0 AND content='已缓存')
      AND EXISTS (SELECT 1 FROM chapters WHERE file_id='f' AND idx=1 AND content IS NULL AND linear=0)
      AND EXISTS (SELECT 1 FROM book_files WHERE id='l' AND source='local'
                  AND label='校对版' AND orig_ext='txt' AND orig_sha256='digest' AND orig_size=13)
      AND EXISTS (SELECT 1 FROM plugin_state WHERE instance_id='a' AND value=X'00FF')
      AND NOT EXISTS (SELECT 1 FROM pragma_foreign_key_check)")
        .fetch_one(conn).await.unwrap();
    assert!(intact);
}

fn only_backup(dir: &Path) -> std::path::PathBuf {
    let backups: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "bak"))
        .collect();
    assert_eq!(backups.len(), 1);
    backups.into_iter().next().unwrap()
}

/// The source migration preserves linked library records and avoids duplicate backups on restart.
#[tokio::test]
async fn upgrade_preserves_the_library_graph_and_backs_up_only_once() {
    let dir = tempdir("mandara-sources-");
    let path = dir.path().join("library.db");
    populated_0029(&path).await.close().await.unwrap();
    run_migrations(&path).await.unwrap();
    run_migrations(&path).await.unwrap();
    let mut conn = open(&path).await;
    assert_graph(&mut conn).await;
    let obsolete: i64 = sqlx::query_scalar("SELECT count(*) FROM sqlite_schema t, pragma_table_info(t.name) c WHERE t.name IN ('series','books','book_files') AND c.name IN ('visibility','owner_id','created_by')").fetch_one(&mut conn).await.unwrap();
    assert_eq!(obsolete, 0);
    let count: i64 = sqlx::query_scalar(r#"SELECT count(*) FROM sources WHERE kind='plugin' AND name='同名'
        AND id='a' AND wasm_file='missing.wasm' AND config='{"k":1}' AND enabled=0 AND created_at='2024-01-01T00:00:00Z'"#)
        .fetch_one(&mut conn).await.unwrap();
    assert_eq!(count, 1);
    for invalid in [
        "UPDATE book_files SET orig_size=NULL WHERE id='l'",
        "UPDATE books SET meta_source='local'",
        "UPDATE series SET meta_source='local'",
        "INSERT INTO plugin_state VALUES ('local', 'k', X'00')",
        "DELETE FROM sources WHERE id='a'",
        "DELETE FROM sources WHERE id='b'",
    ] {
        assert!(conn.execute(invalid).await.is_err(), "{invalid}");
    }
    assert_graph(&mut conn).await;
    let mut backup = open(&only_backup(dir.path())).await;
    assert_graph(&mut backup).await;
    backup
        .execute("SELECT id FROM plugin_instances")
        .await
        .unwrap();
}

/// Report all orphaned source IDs before changing the legacy schema or its contents.
#[tokio::test]
async fn orphans_report_all_affected_ids_and_leave_0029_untouched() {
    let dir = tempdir("mandara-source-orphans-");
    let path = dir.path().join("library.db");
    let mut conn = populated_0029(&path).await;
    conn.execute("UPDATE book_files SET source='lost-file' WHERE id='f';
                  UPDATE books SET meta_source='lost-book'; UPDATE series SET meta_source='lost-series';").await.unwrap();
    let error = run_migrations(&path).await.unwrap_err();
    let backup = only_backup(dir.path());
    run_migrations(&path).await.unwrap_err();
    assert_eq!(only_backup(dir.path()), backup);
    let message = format!("{error:#}");
    for reference in [
        "book_files:f -> lost-file",
        "books:v -> lost-book",
        "series:s -> lost-series",
    ] {
        assert!(message.contains(reference), "{message}");
    }
    let intact: bool = sqlx::query_scalar(
        "SELECT (SELECT max(version) FROM _sqlx_migrations)=29
        AND NOT EXISTS (SELECT 1 FROM sqlite_schema WHERE name='sources')
        AND (SELECT count(*) FROM plugin_instances)=2 AND (SELECT count(*) FROM plugin_state)=2
        AND (SELECT count(*) FROM chapters)=2 AND (SELECT count(*) FROM share_files)=2
        AND (SELECT source FROM book_files WHERE id='f')='lost-file'
        AND (SELECT meta_source FROM books WHERE id='v')='lost-book'
        AND (SELECT meta_source FROM series WHERE id='s')='lost-series'",
    )
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert!(intact);
    conn.execute(
        "UPDATE book_files SET source='b' WHERE id='f';
                  UPDATE books SET meta_source='a'; UPDATE series SET meta_source='a';",
    )
    .await
    .unwrap();
    run_migrations(&path).await.unwrap();
    assert_graph(&mut conn).await;
    assert!(backup.exists());
}

/// A trigger that silently drops copied chapters must cause
/// the entire table replacement to roll back.
#[tokio::test]
async fn silent_loss_during_copy_rolls_back_table_replacement() {
    let dir = tempdir("mandara-source-rollback-");
    let path = dir.path().join("library.db");
    let mut conn = populated_0029(&path).await;
    conn.execute(
        "CREATE TRIGGER lose_chapter AFTER INSERT ON chapters BEGIN
        DELETE FROM chapters WHERE file_id=NEW.file_id AND idx=NEW.idx; END;",
    )
    .await
    .unwrap();
    assert!(run_migrations(&path).await.is_err());
    conn.execute("SELECT id FROM plugin_instances")
        .await
        .unwrap();
    assert_graph(&mut conn).await;
}

/// Racing source deletion and reference creation cannot leave
/// dangling links regardless of commit order.
#[tokio::test]
async fn independent_writers_cannot_orphan_references_in_either_commit_order() {
    use diesel_async::SimpleAsyncConnection as _;
    let dir = tempdir("mandara-source-writers-");
    let path = dir.path().join("library.db");
    run_migrations(&path).await.unwrap();
    let pool = connect_diesel(&path).unwrap();
    let mut importer = pool.get().await.unwrap();
    let mut remover = pool.get().await.unwrap();
    importer.batch_execute("INSERT INTO sources(id,kind,wasm_file) VALUES ('a','plugin','a.wasm'), ('b','plugin','b.wasm');
        INSERT INTO plugin_state VALUES ('a','key',X'00'),('b','key',X'01');
        INSERT INTO books(id,title,meta_source) VALUES ('v','书','a');").await.unwrap();
    assert!(
        remover
            .batch_execute("DELETE FROM sources WHERE id='a'")
            .await
            .is_err()
    );
    assert!(
        remover
            .batch_execute("UPDATE sources SET id='changed' WHERE id='b'")
            .await
            .is_err()
    );
    remover
        .batch_execute("DELETE FROM sources WHERE id='b'")
        .await
        .unwrap();
    for stale in [
        "INSERT INTO book_files(id, book_id, source, external_id, visibility) VALUES ('f','v','b','ext','public')",
        "INSERT INTO series(id,title,meta_source) VALUES ('s','系列','b')",
        "UPDATE books SET meta_source='b'",
        "INSERT INTO plugin_state VALUES ('b','key',X'02')",
    ] {
        assert!(importer.batch_execute(stale).await.is_err(), "{stale}");
    }
    let mut conn = open(&path).await;
    let valid: bool = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM plugin_state)=1
        AND EXISTS (SELECT 1 FROM plugin_state WHERE instance_id='a' AND value=X'00')
        AND NOT EXISTS (SELECT 1 FROM pragma_foreign_key_check)",
    )
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert!(valid);
}
