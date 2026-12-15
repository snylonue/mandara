//! SQLite connection and migrations.

use std::path::Path;

use anyhow::Context;
use diesel::sqlite::SqliteConnection;
use diesel_async::pooled_connection::{AsyncDieselConnectionManager, ManagerConfig, deadpool};
use diesel_async::sync_connection_wrapper::SyncConnectionWrapper;
use sqlx::sqlite::SqliteConnectOptions;

/// The underlying connection is passed explicitly to transactional helpers.
pub type DbConnection = SyncConnectionWrapper<SqliteConnection>;
pub type DieselDb = deadpool::Pool<DbConnection>;

/// Build the Diesel pool for `db`. Every pooled connection gets the same
/// PRAGMA tuning as the sqlx pool (WAL, FKs on, busy timeout) plus
/// `synchronous = NORMAL` (the plan's P6 item, applied here from day one
/// because it costs nothing and this pool is new).
pub fn connect_diesel(db: &Path) -> anyhow::Result<DieselDb> {
    let url = format!("sqlite://{}", db.display());
    use diesel_async::AsyncConnection as _;
    use diesel_async::SimpleAsyncConnection as _;
    let mut manager_config = ManagerConfig::default();
    manager_config.custom_setup = Box::new(|url| {
        Box::pin(async move {
            let mut conn = SyncConnectionWrapper::<SqliteConnection>::establish(url).await?;
            // Each PRAGMA in its own statement (per the diesel docs);
            // order matters (busy_timeout before WAL).
            for pragma in [
                "PRAGMA busy_timeout = 5000;",
                "PRAGMA journal_mode = WAL;",
                "PRAGMA foreign_keys = ON;",
                "PRAGMA synchronous = NORMAL;",
            ] {
                conn.batch_execute(pragma).await.map_err(|e| {
                    diesel::ConnectionError::CouldntSetupConfiguration(
                        diesel::result::Error::QueryBuilderError(Box::new(e)),
                    )
                })?;
            }
            Ok::<_, diesel::ConnectionError>(conn)
        })
    });
    let manager = AsyncDieselConnectionManager::new_with_config(url, manager_config);
    let pool = deadpool::Pool::builder(manager)
        .max_size(10)
        .build()
        .context("build diesel pool")?;
    Ok(pool)
}

/// Run the SQL migrations. The only remaining sqlx usage: the migration
/// runner needs a connection; the app itself runs on Diesel exclusively.
pub async fn run_migrations(db: &Path) -> anyhow::Result<()> {
    if let Some(parent) = db.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let opts = SqliteConnectOptions::new()
        .filename(db)
        .foreign_keys(true)
        .create_if_missing(true);
    use sqlx::Connection as _;
    let mut conn = sqlx::SqliteConnection::connect_with(&opts)
        .await
        .context("connect to sqlite")?;
    // Snapshot existing libraries before rebuilding the source graph. VACUUM
    // INTO includes committed WAL data; copying the main file alone may not.
    let legacy: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='plugin_instances')",
    )
    .fetch_one(&mut conn)
    .await?;
    if legacy {
        backup_before_source_migration(db, &mut conn).await?;
    }
    sqlx::migrate!("./migrations")
        .run(&mut conn)
        .await
        .context("run migrations")?;
    Ok(())
}

/// Publish only complete snapshots. Content addressing avoids accumulating
/// full copies on a restart loop, without overwriting a pre-repair backup.
async fn backup_before_source_migration(
    db: &Path,
    conn: &mut sqlx::SqliteConnection,
) -> anyhow::Result<()> {
    use sha2::{Digest, Sha256};
    use tokio::io::AsyncReadExt as _;

    let parent = db
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let temp = tempfile::NamedTempFile::new_in(parent)?.into_temp_path();
    sqlx::query("VACUUM INTO ?")
        .bind(temp.to_str().context("invalid backup path")?)
        .execute(conn)
        .await
        .context("snapshot library before source migration")?;
    let mut file = tokio::fs::File::open(&temp).await?;
    file.sync_all().await?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 128 * 1024];
    loop {
        let n = file.read(&mut buffer).await?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    drop(file);
    let digest = mandara_core::model::Sha256Digest::from(<[u8; 32]>::from(hash.finalize()));
    let backup = db.with_added_extension(format!("pre-0030-{digest}.bak"));
    temp.persist(&backup)
        .with_context(|| format!("publish backup {}", backup.display()))?;
    #[cfg(unix)]
    tokio::fs::File::open(parent).await?.sync_all().await?;
    tracing::info!(path = %backup.display(), "backed up library before source migration");
    Ok(())
}

#[cfg(test)]
mod tests;
