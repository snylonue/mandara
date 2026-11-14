//! SQL for atomic file content changes. The caller owns the connection and transaction.

use crate::{
    error::ApiError,
    rows::file_columns,
    schema,
    writes::{ChapterIndex, FileChapterCount},
};
use anyhow::Context as _;
use diesel::{
    ExpressionMethods as _, OptionalExtension as _, QueryDsl as _, RunQueryDsl as _,
    sqlite::SqliteConnection,
};
use mandara_core::model::{ContentMode, FileFormat, FileMeta, OriginalInfo, TocNode, Visibility};
use mandara_formats::ParsedChapter;

type QueryResult<T> = diesel::QueryResult<T>;

pub(super) struct StoredFile {
    pub format: FileFormat,
    pub original: OriginalInfo,
    pub chapter_count: u32,
    pub chapters: Vec<ParsedChapter>,
    toc: String,
    original_size: i64,
}

impl StoredFile {
    pub fn new(
        format: FileFormat,
        original: OriginalInfo,
        chapters: Vec<ParsedChapter>,
        toc: &[TocNode],
    ) -> Result<Self, ApiError> {
        Ok(Self {
            format,
            chapter_count: u32::try_from(chapters.len()).context("too many parsed chapters")?,
            toc: serde_json::to_string(toc).context("serialize stored table of contents")?,
            original_size: i64::try_from(original.size)
                .context("original size exceeds SQLite integer range")?,
            original,
            chapters,
        })
    }
}

pub(super) fn file(conn: &mut SqliteConnection, id: &str) -> QueryResult<Option<FileMeta>> {
    schema::book_files::table
        .find(id)
        .select(file_columns())
        .first(conn)
        .optional()
}

fn insert_chapters(conn: &mut SqliteConnection, id: &str, stored: &StoredFile) -> QueryResult<()> {
    for (idx, chapter) in (0..stored.chapter_count).zip(&stored.chapters) {
        diesel::insert_into(schema::chapters::table)
            .values((
                schema::chapters::file_id.eq(id),
                ChapterIndex { idx },
                schema::chapters::title.eq(&chapter.title),
                schema::chapters::content.eq(&chapter.content),
                schema::chapters::linear.eq(chapter.linear),
            ))
            .execute(conn)?;
    }
    Ok(())
}

pub(super) fn replace_file(
    conn: &mut SqliteConnection,
    expected: &FileMeta,
    label: &str,
    stored: &StoredFile,
) -> QueryResult<FileMeta> {
    let changed = diesel::update(
        schema::book_files::table
            .find(&expected.id)
            .filter(schema::book_files::source.eq(&expected.source))
            .filter(schema::book_files::external_id.eq(&expected.external_id))
            .filter(schema::book_files::content_mode.eq(expected.content_mode)),
    )
    .set((
        schema::book_files::format.eq(stored.format),
        schema::book_files::label.eq(label),
        schema::book_files::toc.eq(&stored.toc),
        FileChapterCount {
            chapter_count: stored.chapter_count,
        },
        schema::book_files::orig_ext.eq(&stored.original.ext),
        schema::book_files::orig_sha256.eq(&stored.original.sha256),
        schema::book_files::orig_size.eq(stored.original_size),
    ))
    .execute(conn)?;
    if changed != 1 {
        return Err(diesel::result::Error::NotFound);
    }
    diesel::delete(schema::chapters::table.filter(schema::chapters::file_id.eq(&expected.id)))
        .execute(conn)?;
    insert_chapters(conn, &expected.id, stored)?;
    file(conn, &expected.id)?.ok_or(diesel::result::Error::NotFound)
}

pub(super) struct LocalFile<'a> {
    pub id: &'a str,
    pub book_id: &'a str,
    pub owner_id: &'a str,
    pub label: &'a str,
    pub visibility: Visibility,
}

pub(super) fn insert_local_file(
    conn: &mut SqliteConnection,
    local: LocalFile<'_>,
    stored: &StoredFile,
) -> QueryResult<FileMeta> {
    diesel::insert_into(schema::book_files::table)
        .values((
            schema::book_files::created_at.eq(chrono::Utc::now()),
            schema::book_files::id.eq(local.id),
            schema::book_files::book_id.eq(local.book_id),
            schema::book_files::source.eq("local"),
            schema::book_files::external_id.eq(local.id),
            schema::book_files::content_mode.eq(ContentMode::File),
            schema::book_files::format.eq(stored.format),
            schema::book_files::label.eq(local.label),
            schema::book_files::visibility.eq(local.visibility),
            schema::book_files::owner_id.eq(local.owner_id),
            FileChapterCount {
                chapter_count: stored.chapter_count,
            },
            schema::book_files::toc.eq(&stored.toc),
            schema::book_files::orig_ext.eq(&stored.original.ext),
            schema::book_files::orig_sha256.eq(&stored.original.sha256),
            schema::book_files::orig_size.eq(stored.original_size),
        ))
        .execute(conn)?;
    insert_chapters(conn, local.id, stored)?;
    file(conn, local.id)?.ok_or(diesel::result::Error::NotFound)
}

pub(super) fn upsert_titles(
    conn: &mut SqliteConnection,
    id: &str,
    titles: &[String],
    count: u32,
) -> QueryResult<()> {
    let cached: std::collections::HashSet<i64> = schema::chapters::table
        .filter(schema::chapters::file_id.eq(id))
        .filter(schema::chapters::content.is_not_null())
        .select(schema::chapters::idx)
        .load::<i64>(conn)?
        .into_iter()
        .collect();
    for (idx, title) in (0..count).zip(titles) {
        if cached.contains(&i64::from(idx)) {
            continue;
        }
        diesel::insert_into(schema::chapters::table)
            .values((
                schema::chapters::file_id.eq(id),
                ChapterIndex { idx },
                schema::chapters::title.eq(title.trim()),
                schema::chapters::content.eq(None::<String>),
            ))
            .on_conflict((schema::chapters::file_id, schema::chapters::idx))
            .do_update()
            .set(schema::chapters::title.eq(diesel::upsert::excluded(schema::chapters::title)))
            .execute(conn)?;
    }
    Ok(())
}

pub(super) fn refresh_directory(
    conn: &mut SqliteConnection,
    expected: &FileMeta,
    titles: &[String],
    count: Option<u32>,
    reset: bool,
) -> QueryResult<u32> {
    let current = file(conn, &expected.id)?
        .filter(|current| {
            current.source == expected.source
                && current.external_id == expected.external_id
                && current.content_mode == expected.content_mode
        })
        .ok_or(diesel::result::Error::NotFound)?;
    if reset {
        diesel::update(schema::chapters::table.filter(schema::chapters::file_id.eq(&expected.id)))
            .set(schema::chapters::content.eq(None::<String>))
            .execute(conn)?;
    }
    if let Some(count) = count {
        upsert_titles(conn, &expected.id, titles, count)?;
        diesel::delete(
            schema::chapters::table
                .filter(schema::chapters::file_id.eq(&expected.id))
                .filter(schema::chapters::content.is_null())
                .filter(schema::chapters::idx.ge(i64::from(count))),
        )
        .execute(conn)?;
        diesel::update(schema::book_files::table.find(&expected.id))
            .set(FileChapterCount {
                chapter_count: count,
            })
            .execute(conn)?;
        Ok(count)
    } else {
        Ok(current.chapter_count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelling_the_waiter_does_not_split_a_started_sqlite_transaction() {
        for rollback in [false, true] {
            let dir = crate::test_support::tempdir("mandara-transaction-");
            let path = dir.path().join("test.db");
            crate::db::run_migrations(&path).await.unwrap();
            let db = crate::db::connect_diesel(&path).unwrap();
            db.resize(1);
            let mut conn = db.get().await.unwrap();
            let (started, waiting) = tokio::sync::oneshot::channel();
            let (release, gate) = std::sync::mpsc::channel();
            let caller = tokio::spawn(async move {
                conn.spawn_blocking(move |conn| {
                    conn.immediate_transaction(|conn| {
                        diesel::insert_into(schema::books::table)
                            .values((
                                schema::books::id.eq("cancelled-caller"),
                                schema::books::title.eq("事务测试"),
                            ))
                            .execute(conn)?;
                        started.send(()).expect("notify test");
                        gate.recv().expect("release transaction");
                        if rollback {
                            Err(diesel::result::Error::RollbackTransaction)
                        } else {
                            Ok(())
                        }
                    })
                })
                .await
            });
            waiting.await.unwrap();
            caller.abort();
            // diesel-async waits for the started blocking closure while dropping its
            // future; release it before awaiting cancellation. This requires the same
            // multi-thread runtime used by the server. Cancellation is not rollback.
            release.send(()).unwrap();
            assert!(caller.await.unwrap_err().is_cancelled());
            // Reuse the same pooled connection after the complete transaction.
            let stored = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                let mut conn = db.get().await.unwrap();
                diesel_async::RunQueryDsl::get_result::<i64>(
                    schema::books::table.count(),
                    &mut conn,
                )
                .await
                .unwrap()
            })
            .await
            .expect("transaction finishes before the connection is reused");
            assert_eq!(stored, if rollback { 0 } else { 1 });
        }
    }
}
