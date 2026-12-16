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
    let migrator = sqlx::migrate!("./migrations");
    match migrator.run(&mut conn).await {
        // Only the retired migration chain starts with 0001. Leave all other
        // errors, including changed baseline checksums, to SQLx.
        Err(sqlx::migrate::MigrateError::VersionMissing(1)) => {
            rebaseline::adopt(&mut conn, &migrator)
                .await
                .context("adopt SQLite baseline 0034")?;
            migrator.run(&mut conn).await
        }
        result => result,
    }
    .context("run migrations")
}

mod rebaseline;

#[cfg(test)]
mod tests;
