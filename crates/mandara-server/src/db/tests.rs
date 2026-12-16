use super::*;
use crate::test_support::tempdir;
use sqlx::{Connection as _, Executor as _, SqliteConnection};

mod original_metadata;
mod plugin_instance_names;
mod plugin_visibility;
mod source_foreign_keys;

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

/// A pending cover must survive an aborted cleanup; an empty staging table can be dropped.
#[tokio::test]
async fn cover_cleanup_requires_a_completed_import() {
    let dir = tempdir("mandara-cover-staging-");
    let path = dir.path().join("library.db");
    let mut conn = open(&path).await;
    sqlx::migrate!("./migrations")
        .run_to(32, &mut conn)
        .await
        .unwrap();
    conn.execute(
        "INSERT INTO books(id,title) VALUES ('v','卷');
                  INSERT INTO legacy_book_covers VALUES ('v',X'FF01');",
    )
    .await
    .unwrap();
    let error = run_migrations(&path).await.unwrap_err();
    assert!(format!("{error:#}").contains("finish_cover_import_before_upgrade"));
    let bytes: Vec<u8> =
        sqlx::query_scalar("SELECT bytes FROM legacy_book_covers WHERE book_id='v'")
            .fetch_one(&mut conn)
            .await
            .unwrap();
    assert_eq!(bytes, [0xff, 0x01]);
    conn.execute("DELETE FROM legacy_book_covers")
        .await
        .unwrap();
    run_migrations(&path).await.unwrap();
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='legacy_book_covers')",
    )
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert!(!exists);
}

/// Migrating chapter bodies preserves dependent rows and
/// distinguishes remote gaps from stored blanks.
#[tokio::test]
async fn nullable_content_migration_preserves_rows_and_cache_presence() {
    use diesel::{ExpressionMethods as _, QueryDsl as _};
    use diesel_async::{RunQueryDsl as _, SimpleAsyncConnection as _};
    let dir = tempdir("mandara-null-content-");
    let pool = connect_diesel(&dir.path().join("test.db")).unwrap();
    let mut conn = pool.get().await.unwrap();
    conn.batch_execute("CREATE TABLE book_files(id TEXT PRIMARY KEY NOT NULL,source TEXT NOT NULL);
            CREATE TABLE chapters(file_id TEXT NOT NULL REFERENCES book_files(id) ON DELETE CASCADE,idx INTEGER NOT NULL,title TEXT NOT NULL,content TEXT NOT NULL,linear INTEGER NOT NULL DEFAULT 1 CHECK(linear IN(0,1)),PRIMARY KEY(file_id,idx));
            CREATE TABLE sessions(id TEXT PRIMARY KEY,file_id TEXT REFERENCES book_files(id));
            CREATE TABLE shares(token TEXT PRIMARY KEY,file_id TEXT REFERENCES book_files(id));
            INSERT INTO book_files VALUES('remote','fixture'),('local','local');
            INSERT INTO chapters VALUES('remote',0,'正文','<p>正文</p>',1),('remote',1,'占位','',1),('remote',2,'空白','   ',0),('local',0,'空章','',0);
            INSERT INTO sessions VALUES('session','remote'); INSERT INTO shares VALUES('share','remote');").await.unwrap();
    conn.batch_execute(include_str!(
        "../../migrations/0018_nullable_chapter_content.sql"
    ))
    .await
    .unwrap();
    let rows = crate::schema::chapters::table
        .order((
            crate::schema::chapters::file_id.asc(),
            crate::schema::chapters::idx.asc(),
        ))
        .select((
            crate::schema::chapters::file_id,
            crate::schema::chapters::idx,
            crate::schema::chapters::title,
            crate::schema::chapters::content,
            crate::schema::chapters::linear,
        ))
        .load::<(String, i64, String, Option<String>, bool)>(&mut conn)
        .await
        .unwrap();
    assert_eq!(
        rows,
        vec![
            ("local".into(), 0, "空章".into(), Some("".into()), false),
            (
                "remote".into(),
                0,
                "正文".into(),
                Some("<p>正文</p>".into()),
                true
            ),
            ("remote".into(), 1, "占位".into(), None, true),
            ("remote".into(), 2, "空白".into(), Some("   ".into()), false),
        ]
    );
    assert_eq!(
        crate::schema::sessions::table
            .select(crate::schema::sessions::file_id)
            .first::<String>(&mut conn)
            .await
            .unwrap(),
        "remote"
    );
    assert_eq!(
        crate::schema::shares::table
            .select(crate::schema::shares::file_id)
            .first::<String>(&mut conn)
            .await
            .unwrap(),
        "remote"
    );
    // New empty cached bodies are preserved; only explicit NULL means missing.
    diesel::update(crate::schema::chapters::table.find(("remote", 1_i64)))
        .set(crate::schema::chapters::content.eq(""))
        .execute(&mut conn)
        .await
        .unwrap();
    assert_eq!(
        crate::schema::chapters::table
            .filter(crate::schema::chapters::content.is_not_null())
            .count()
            .get_result::<i64>(&mut conn)
            .await
            .unwrap(),
        4
    );
    assert!(
        conn.batch_execute("INSERT INTO chapters VALUES('missing',0,'未知',NULL,1)")
            .await
            .is_err()
    );
    assert!(
        conn.batch_execute("UPDATE chapters SET linear=2 WHERE file_id='local'")
            .await
            .is_err()
    );
    conn.batch_execute("DELETE FROM book_files WHERE id='local'")
        .await
        .unwrap();
    assert_eq!(
        crate::schema::chapters::table
            .count()
            .get_result::<i64>(&mut conn)
            .await
            .unwrap(),
        3
    );
    drop(conn);
    drop(pool);
}

/// Splitting content identity from metadata keeps legacy records and their associations readable.
#[tokio::test]
async fn independent_content_migration_preserves_legacy_records() {
    use diesel::ExpressionMethods as _;
    use diesel::QueryDsl as _;
    use diesel_async::{RunQueryDsl as _, SimpleAsyncConnection as _};
    let dir = tempdir("mandara-content-migration-");
    let pool = connect_diesel(&dir.path().join("test.db")).unwrap();
    let mut conn = pool.get().await.unwrap();
    conn.batch_execute("CREATE TABLE books(id TEXT PRIMARY KEY, meta_source TEXT, meta_external_id TEXT);
            CREATE TABLE book_files(id TEXT PRIMARY KEY, book_id TEXT REFERENCES books(id), source TEXT, external_id TEXT,
                content_source TEXT, content_external_id TEXT, volume_no INTEGER, volume_offset INTEGER, orig_ext TEXT);
            CREATE UNIQUE INDEX idx_book_files_source_ext_vol ON book_files(source, external_id, volume_no);
            CREATE TABLE chapters(file_id TEXT REFERENCES book_files(id), idx INTEGER, content TEXT);
            CREATE TABLE sessions(id TEXT PRIMARY KEY, file_id TEXT REFERENCES book_files(id));
            CREATE TABLE shares(token TEXT PRIMARY KEY, file_id TEXT REFERENCES book_files(id));
            INSERT INTO books VALUES('book', 'metadata', 'meta-id');
            INSERT INTO book_files VALUES('first','book','old','old-id','reader','opaque-id',1,8,'epub');
            INSERT INTO book_files VALUES('second','book','reader','opaque-id',NULL,NULL,0,0,NULL);
            INSERT INTO chapters VALUES('first',0,'缓存正文'),('second',0,'另一正文');
            INSERT INTO sessions VALUES('session','first');
            INSERT INTO shares VALUES('share','first');").await.unwrap();
    conn.batch_execute(include_str!(
        "../../migrations/0017_independent_content.sql"
    ))
    .await
    .unwrap();
    let sources: Vec<(String, String, String)> = crate::schema::book_files::table
        .order(crate::schema::book_files::id)
        .select((
            crate::schema::book_files::id,
            crate::schema::book_files::source,
            crate::schema::book_files::external_id,
        ))
        .load(&mut conn)
        .await
        .unwrap();
    assert_eq!(
        sources,
        vec![
            ("first".into(), "reader".into(), "opaque-id".into()),
            ("second".into(), "reader".into(), "opaque-id".into())
        ]
    );
    let content: Option<String> = crate::schema::chapters::table
        .filter(crate::schema::chapters::file_id.eq("first"))
        .select(crate::schema::chapters::content)
        .first(&mut conn)
        .await
        .unwrap();
    assert_eq!(content.as_deref(), Some("缓存正文"));
    let meta: String = crate::schema::books::table
        .select(crate::schema::books::meta_source)
        .first::<Option<String>>(&mut conn)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(meta, "metadata");
    let session: String = crate::schema::sessions::table
        .select(crate::schema::sessions::file_id)
        .first(&mut conn)
        .await
        .unwrap();
    let share: String = crate::schema::shares::table
        .select(crate::schema::shares::file_id)
        .first(&mut conn)
        .await
        .unwrap();
    assert_eq!((session, share), ("first".into(), "first".into()));
    let original: Option<String> = crate::schema::book_files::table
        .find("first")
        .select(crate::schema::book_files::orig_ext)
        .first(&mut conn)
        .await
        .unwrap();
    assert_eq!(original.as_deref(), Some("epub"));
    drop(conn);
    drop(pool);
}

/// Two simultaneous pool checkouts must both see WAL mode and enforce foreign keys.
#[tokio::test]
async fn diesel_pool_enables_wal_and_foreign_keys_on_each_connection() {
    use diesel_async::RunQueryDsl as _;
    let dir = tempdir("mandara-diesel-test-");
    let pool = connect_diesel(&dir.path().join("t.db")).unwrap();
    let first = pool.get().await.unwrap();
    let second = pool.get().await.unwrap();
    for mut conn in [first, second] {
        let mode: String = diesel::dsl::sql::<diesel::sql_types::Text>(
            "SELECT journal_mode FROM pragma_journal_mode()",
        )
        .get_result(&mut conn)
        .await
        .unwrap();
        assert_eq!(mode, "wal");
        let fks: i64 = diesel::dsl::sql::<diesel::sql_types::BigInt>(
            "SELECT foreign_keys FROM pragma_foreign_keys()",
        )
        .get_result(&mut conn)
        .await
        .unwrap();
        assert_eq!(fks, 1);
    }
}
