//! Mandara server entry point.

mod auth;
mod config;
mod db;
mod error;
mod extractors;
mod routes;
mod rows;
/// Diesel schema (generated from the migrations; see `just schema`).
mod schema;
mod service;
mod state;
#[cfg(test)]
mod test_support;
mod writes;

use std::sync::Arc;

use anyhow::Context;
use clap::Parser;
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

use mandara_plugin::{FetchPolicy, PluginRuntime};
use service::plugins::PluginRegistry;
use state::AppState;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info,mandara=debug")),
        )
        .init();

    let cfg = config::Config::parse();
    let jwt_secret = cfg.jwt_secret()?;
    if jwt_secret == "dev-only-change-me" {
        tracing::warn!(
            "no JWT secret configured (MANDARA_JWT_SECRET / --jwt-secret-file); anyone who knows \
             the built-in dev default can forge login tokens. Set a long random value before \
             exposing the server"
        );
    }
    tracing::info!(version = env!("CARGO_PKG_VERSION"), addr = %cfg.addr, "starting mandara-server");

    let data_dir = cfg.data_dir();
    tokio::fs::create_dir_all(&data_dir).await?;
    if !cfg.plugins_dir.exists() {
        tokio::fs::create_dir_all(&cfg.plugins_dir)
            .await
            .with_context(|| format!("create plugins dir {}", cfg.plugins_dir.display()))?;
    }

    db::run_migrations(&cfg.db).await?;
    let diesel_db = db::connect_diesel(&cfg.db)?;

    // One-shot upgrade migration (`--reparse-originals`): re-parse every
    // retained original with the current parser, then exit. Runs before
    // plugin loading — it needs neither wasm nor the HTTP stack.
    if cfg.reparse_originals {
        let files_dir = data_dir.join("files");
        let (ok, failed) = service::library::reparse_originals(
            &diesel_db,
            &service::files::FileStorage::new(files_dir),
        )
        .await?;
        tracing::info!(reparsed = ok, failed, "reparse-originals finished");
        return Ok(());
    }

    // Operational caps of every plugin's `fetch` import
    // (MANDARA_PLUGIN_FETCH_* env vars). Plugins get plain network
    // access; calls run on blocking threads, so a slow source never
    // stalls a worker.
    let fetch_policy = FetchPolicy::from_env();
    tracing::info!(
        timeout_ms = fetch_policy.timeout_ms,
        max_bytes = fetch_policy.max_bytes,
        "plugin fetch caps"
    );

    // Load wasm plugins (the wasmtime engine needs no async runtime).
    // The files dir backs the content-addressed image store that serves
    // the plugins' `store-image` import.
    let files_dir = data_dir.join("files");
    tokio::fs::create_dir_all(&files_dir).await?;
    let files = service::files::FileStorage::new(files_dir);
    let image_store = service::images::DbImageStore::new(diesel_db.clone(), files.clone());
    let runtime = Arc::new(PluginRuntime::new(fetch_policy, image_store)?);
    let wasms = runtime.load_dir(&cfg.plugins_dir)?;
    tracing::info!(files = wasms.len(), "loaded wasm plugin files");

    let plugins = Arc::new(PluginRegistry::load(&diesel_db, runtime, wasms).await?);
    let (downloads, download_runtime) =
        service::downloads::start(diesel_db.clone(), plugins.clone(), files.clone());
    let auth = auth::AuthService::new(cfg.allow_register, &jwt_secret, cfg.cookie_secure);
    let state = Arc::new(AppState {
        cfg: cfg.clone(),
        diesel_db,
        auth,
        plugins,
        files,
        downloads,
    });

    // Startup sync materializes the catalog of every enabled
    // `declare`-capable instance; search/lookup-only instances stay lazy.
    match state.library().sync_plugins().await {
        Ok(synced) => tracing::info!(synced, "plugin catalog synced"),
        Err(e) => tracing::warn!(error = %e, "startup plugin sync failed"),
    }

    let server_result = async {
        let app = routes::router(state.clone()).context("load frontend files")?;
        let listener = TcpListener::bind(&cfg.addr)
            .await
            .with_context(|| format!("bind {}", cfg.addr))?;
        tracing::info!("listening on http://{}", cfg.addr);
        axum::serve(listener, app)
            .with_graceful_shutdown(shutdown_signal())
            .await?;
        Ok::<(), anyhow::Error>(())
    }
    .await;
    // Even startup/bind failures must release and join the worker.
    let worker_result = download_runtime.shutdown().await;
    server_result?;
    worker_result.context("join download worker")?;
    Ok(())
}

async fn shutdown_signal() {
    let interrupt = async {
        tokio::signal::ctrl_c()
            .await
            .expect("install Ctrl+C handler");
    };
    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("install termination handler")
            .recv()
            .await;
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! { _ = interrupt => {}, _ = terminate => {} }
}
