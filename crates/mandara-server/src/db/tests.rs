use super::*;
use crate::test_support::tempdir;
use sqlx::{Connection as _, Executor as _, SqliteConnection};

mod original_metadata;
mod source_foreign_keys;

pub(super) async fn open(path: &Path) -> SqliteConnection {
    SqliteConnection::connect_with(
        &SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .foreign_keys(true),
    )
    .await
    .unwrap()
}

/// Reopening the database validates the baseline without recreating the library or its seed data.
#[tokio::test]
async fn baseline_preserves_the_library_across_restarts() {
    let dir = tempdir("mandara-baseline-");
    let path = dir.path().join("library.db");
    run_migrations(&path).await.unwrap();
    let mut conn = open(&path).await;
    conn.execute("INSERT INTO users(id,username,password_hash) VALUES ('u','读者','hash');
        INSERT INTO books(id,title) VALUES ('b','书籍');
        INSERT INTO book_files(id,book_id,source,external_id) VALUES ('f','b','local','f');
        INSERT INTO chapters(file_id,idx,title,content) VALUES ('f',0,'正文',''), ('f',1,'附录',NULL);
        INSERT INTO sessions(id,user_id,file_id,reading_session_id,chapter_idx)
            SELECT 'p',user_id,'f',id,1 FROM reading_sessions WHERE user_id='u';
        INSERT INTO shares(token,kind,file_id,session_id,created_by) VALUES ('t','session','f','p','u');")
        .await.unwrap();
    run_migrations(&path).await.unwrap();
    let intact: bool = sqlx::query_scalar(
        "SELECT
        (SELECT description FROM _sqlx_migrations ORDER BY version LIMIT 1)='create library schema'
        AND (SELECT count(*) FROM sources WHERE kind='local')=1
        AND (SELECT count(*) FROM reading_sessions WHERE user_id='u')=1
        AND EXISTS (SELECT 1 FROM chapters WHERE file_id='f' AND idx=0 AND content='' AND linear=1)
        AND EXISTS (SELECT 1 FROM chapters WHERE file_id='f' AND idx=1 AND content IS NULL)
        AND EXISTS (SELECT 1 FROM shares h JOIN sessions p ON p.id=h.session_id
            JOIN share_files sf ON sf.token=h.token AND sf.file_id=p.file_id
            WHERE h.token='t' AND p.chapter_idx=1)
        AND NOT EXISTS (SELECT 1 FROM pragma_foreign_key_check)",
    )
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert!(intact);
    for invalid in [
        "UPDATE chapters SET linear=2 WHERE idx=1",
        "UPDATE sessions SET label='other'",
        "UPDATE books SET meta_source='local'",
        "DELETE FROM sources WHERE id='local'",
        "INSERT INTO plugin_state VALUES ('local','key',X'01')",
    ] {
        assert!(conn.execute(invalid).await.is_err(), "{invalid}");
    }
    conn.execute("DELETE FROM book_files WHERE id='f'")
        .await
        .unwrap();
    let empty: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS (SELECT 1 FROM chapters)
        AND NOT EXISTS (SELECT 1 FROM sessions) AND NOT EXISTS (SELECT 1 FROM shares)
        AND NOT EXISTS (SELECT 1 FROM share_files)",
    )
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert!(empty);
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
