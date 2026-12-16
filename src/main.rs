mod api;
mod auth;
mod config;
mod crypto;
mod db;
mod events;
mod signal;

use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::{Context, Result};
use tokio::sync::broadcast;
use tracing::info;
use tracing_subscriber::EnvFilter;

use crate::api::AppState;
use crate::auth::AuthService;
use crate::config::Config;
use crate::crypto::MasterKeys;
use crate::db::AppStore;
use crate::signal::SignalEngineHandle;

#[tokio::main]
async fn main() -> Result<()> {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    let env_filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("signal_web_rs=info,tower_http=warn"));
    tracing_subscriber::fmt().with_env_filter(env_filter).init();

    let config = Config::from_env().context("load configuration from environment")?;
    tokio::fs::create_dir_all(&config.data_dir)
        .await
        .with_context(|| format!("create DATA_DIR {}", config.data_dir.display()))?;

    let keys = MasterKeys::derive(config.db_key.as_str());
    let app_db = AppStore::open(&config.app_db_path(), keys.app_db_passphrase()).await?;
    let _ = app_db.purge_expired_sessions().await;

    let auth = AuthService::new(&config, app_db.clone()).await?;
    let (events_tx, _) = broadcast::channel(512);

    let engine = SignalEngineHandle::spawn(
        config.clone(),
        keys.clone(),
        app_db.clone(),
        events_tx.clone(),
    )?;

    let state = Arc::new(AppState {
        config: config.clone(),
        keys,
        db: app_db.clone(),
        auth,
        engine: engine.clone(),
    });

    let app = api::build_router(state);

    let listener = tokio::net::TcpListener::bind(config.bind_addr)
        .await
        .with_context(|| format!("bind HTTP listener on {}", config.bind_addr))?;

    info!(
        bind_addr = %config.bind_addr,
        public_url = %config.public_url,
        auth_mode = ?config.auth_mode,
        "signal-web-rs listening"
    );

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await
    .context("HTTP server error")?;

    info!("shutting down signal-web-rs cleanly");
    engine.shutdown().await;
    app_db.close().await;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut sig) = signal(SignalKind::terminate()) {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
