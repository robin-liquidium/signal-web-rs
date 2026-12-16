mod api;
mod auth;
mod config;
mod crypto;
mod db;
mod events;
mod push;
mod signal;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use tokio::sync::{Semaphore, broadcast};
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

use crate::api::AppState;
use crate::auth::AuthService;
use crate::config::Config;
use crate::crypto::{MasterKeys, ensure_private_dir};
use crate::db::AppStore;
use crate::events::ServerEvent;
use crate::push::PushService;
use crate::signal::SignalEngineHandle;

#[tokio::main]
async fn main() -> Result<()> {
    if std::env::args().any(|a| a == "--healthcheck") {
        return run_healthcheck().await;
    }

    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    let env_filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("signal_web_rs=info,tower_http=warn"));
    tracing_subscriber::fmt().with_env_filter(env_filter).init();

    let (config, secrets) = Config::from_env().context("load configuration from environment")?;
    ensure_private_dir(&config.data_dir)?;
    ensure_private_dir(&config.avatars_dir())?;

    let keys = MasterKeys::derive_in_dir(secrets.db_key.as_str(), &config.data_dir)?;
    let app_db = AppStore::open(&config.app_db_path(), keys.app_db_passphrase()).await?;
    let _ = app_db.purge_expired_sessions().await;

    let auth = AuthService::new(&config, &secrets, app_db.clone()).await?;
    // Drop plaintext DB_KEY and ADMIN_PASSWORD immediately after startup derivation.
    drop(secrets);

    let push = PushService::new(app_db.clone(), config.public_url.to_string()).await?;
    let (events_tx, _) = broadcast::channel(512);

    let engine = SignalEngineHandle::spawn(
        config.clone(),
        keys.clone(),
        app_db.clone(),
        events_tx.clone(),
        auth.revocation_sender(),
    )?;

    // Background Web Push notification dispatcher for incoming Signal messages.
    let push_dispatcher = push.clone();
    let push_db = app_db.clone();
    let mut push_rx = events_tx.subscribe();
    let push_handle = tokio::spawn(async move {
        loop {
            match push_rx.recv().await {
                Ok(ServerEvent::MessageNew { message }) => {
                    if message.is_outgoing || message.deleted {
                        continue;
                    }
                    let push = push_dispatcher.clone();
                    let db = push_db.clone();
                    tokio::spawn(async move {
                        let conv = db.get_conversation(&message.conversation_id).await.ok().flatten();
                        if let Some(c) = &conv
                            && let Some(muted_until) = c.muted_until_ms
                            && (muted_until < 0 || muted_until > crate::db::now_ms())
                        {
                            return;
                        }
                        let (title, is_group) = match &conv {
                            Some(c) => (c.title.clone(), c.kind == "group"),
                            None => (
                                message
                                    .sender_name
                                    .clone()
                                    .unwrap_or_else(|| "Signal".to_string()),
                                false,
                            ),
                        };
                        push.notify_incoming_message(
                            &message.conversation_id,
                            &title,
                            message.sender_name.as_deref(),
                            is_group,
                            message.body.as_deref(),
                            !message.attachments.is_empty(),
                            message.timestamp_ms,
                        )
                        .await;
                    });
                }
                Ok(_) => {}
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    // Background disappearing-messages expiration reaper (every 30s).
    let reaper_db = app_db.clone();
    let reaper_att_dir = config.attachments_dir();
    let reaper_events = events_tx.clone();
    let reaper_handle = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            match reaper_db.reap_expired_messages().await {
                Ok((blobs, touched)) => {
                    for rel in blobs {
                        let _ = tokio::fs::remove_file(reaper_att_dir.join(rel)).await;
                    }
                    for conv_id in touched {
                        if let Ok(Some(conv)) = reaper_db.get_conversation(&conv_id).await {
                            let _ = reaper_events
                                .send(ServerEvent::ConversationUpdated { conversation: conv });
                        }
                    }
                }
                Err(err) => {
                    warn!(error = %err, "disappearing message reaper failed");
                }
            }
        }
    });

    let state = Arc::new(AppState {
        config: config.clone(),
        keys,
        db: app_db.clone(),
        auth,
        push,
        engine: engine.clone(),
        ws_sem: Arc::new(Semaphore::new(32)),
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
    push_handle.abort();
    reaper_handle.abort();
    engine.shutdown().await;
    app_db.close().await;
    Ok(())
}

async fn run_healthcheck() -> Result<()> {
    let port = std::env::var("BIND_ADDR")
        .ok()
        .and_then(|s| s.parse::<SocketAddr>().ok())
        .map(|a| a.port())
        .unwrap_or(8080);
    let url = format!("http://127.0.0.1:{port}/api/health");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(4))
        .build()?;
    let resp = client.get(&url).send().await?;
    if !resp.status().is_success() {
        anyhow::bail!("healthcheck returned HTTP {}", resp.status());
    }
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
