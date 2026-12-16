use super::*;
use crate::{db::run_migrations, test_support::tempdir};
use std::path::Path;

// All three versions have the same business tables. Only 0032 has cover staging.
async fn library(path: &Path, version: usize) -> SqliteConnection {
    let mut conn = crate::db::tests::open(path).await;
    sqlx::migrate!("./migrations")
        .run_to(BASELINE, &mut conn)
        .await
        .unwrap();
    conn.execute(
        "DELETE FROM _sqlx_migrations;
        INSERT INTO books(id,title) VALUES ('b','示例');
        INSERT INTO book_files(id,book_id,source,external_id) VALUES ('f','b','local','f');
        INSERT INTO chapters(file_id,idx,title,content) VALUES ('f',0,'章节','正文');",
    )
    .await
    .unwrap();
    if version == 32 {
        conn.execute(
            "CREATE TABLE legacy_book_covers(book_id TEXT PRIMARY KEY, bytes BLOB NOT NULL)",
        )
        .await
        .unwrap();
    }
    let first = if version == 34 { 34 } else { 1 };
    for id in first..=version {
        sqlx::query(
            "INSERT INTO _sqlx_migrations(version,description,success,checksum,execution_time)
                     VALUES (?, 'fixture', 1, unhex(?), 0)",
        )
        .bind(id as i64)
        .bind(CHECKSUMS[id - 1])
        .execute(&mut conn)
        .await
        .unwrap();
    }
    conn
}

#[tokio::test]
async fn startup_adopts_known_histories_once_and_validates_the_baseline() {
    for version in [32, 33, 34] {
        let dir = tempdir("mandara-adopt-");
        let path = dir.path().join("library.db");
        let mut conn = library(&path, version).await;
        run_migrations(&path).await.unwrap();
        run_migrations(&path).await.unwrap();
        let intact: bool = sqlx::query_scalar(
            "SELECT
            (SELECT min(version) FROM _sqlx_migrations)=?
            AND NOT EXISTS (SELECT 1 FROM sqlite_schema WHERE name='legacy_book_covers')
            AND EXISTS (SELECT 1 FROM chapters WHERE file_id='f' AND content='正文')",
        )
        .bind(BASELINE)
        .fetch_one(&mut conn)
        .await
        .unwrap();
        assert!(intact);
        sqlx::query("UPDATE _sqlx_migrations SET checksum=zeroblob(48) WHERE version=?")
            .bind(BASELINE)
            .execute(&mut conn)
            .await
            .unwrap();
        assert!(run_migrations(&path).await.is_err());
    }
}

async fn history(conn: &mut SqliteConnection) -> Vec<(i64, i64, Vec<u8>)> {
    sqlx::query_as("SELECT version, success, checksum FROM _sqlx_migrations ORDER BY version")
        .fetch_all(conn)
        .await
        .unwrap()
}

#[tokio::test]
async fn startup_rejects_unverified_libraries_without_changing_them() {
    for change in [
        "DELETE FROM _sqlx_migrations WHERE version=5",
        "UPDATE _sqlx_migrations SET success=0 WHERE version=5",
        "UPDATE _sqlx_migrations SET checksum=zeroblob(48) WHERE version=5",
        "DROP TRIGGER users_initial_session",
        "PRAGMA foreign_keys=OFF; UPDATE book_files SET source='missing'",
        "ALTER TABLE _sqlx_migrations RENAME COLUMN execution_time TO broken",
    ] {
        let dir = tempdir("mandara-reject-");
        let path = dir.path().join("library.db");
        let mut conn = library(&path, 32).await;
        conn.execute(change).await.unwrap();
        let before = history(&mut conn).await;
        assert!(run_migrations(&path).await.is_err(), "{change}");
        assert_eq!(history(&mut conn).await, before, "{change}");
        conn.execute("SELECT 1 FROM legacy_book_covers")
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn staged_covers_survive_a_failed_startup() {
    let dir = tempdir("mandara-staged-");
    let path = dir.path().join("library.db");
    let mut conn = library(&path, 32).await;
    conn.execute("INSERT INTO legacy_book_covers VALUES ('b',X'FF01')")
        .await
        .unwrap();
    let error = run_migrations(&path).await.unwrap_err();
    assert!(format!("{error:#}").contains("finish importing staged covers"));
    let bytes: Vec<u8> =
        sqlx::query_scalar("SELECT bytes FROM legacy_book_covers WHERE book_id='b'")
            .fetch_one(&mut conn)
            .await
            .unwrap();
    assert_eq!(bytes, [0xff, 1]);
    conn.execute("DELETE FROM legacy_book_covers")
        .await
        .unwrap();
    run_migrations(&path).await.unwrap();
}
