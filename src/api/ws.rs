use std::sync::Arc;
use std::time::Duration;

use axum::{
    extract::{
        Extension, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::StatusCode,
    response::{IntoResponse, Response},
};
use tokio::sync::{OwnedSemaphorePermit, broadcast};
use tracing::debug;

use crate::api::{AppState, api_error};
use crate::auth::{AuthIdentity, RevocationEvent};
use crate::events::ServerEvent;

pub async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<AppState>>,
    Extension(identity): Extension<AuthIdentity>,
) -> Response {
    let Ok(permit) = state.ws_sem.clone().try_acquire_owned() else {
        return api_error(
            StatusCode::TOO_MANY_REQUESTS,
            "too many concurrent WebSocket connections",
        )
        .into_response();
    };
    ws.on_upgrade(move |socket| handle_socket(socket, state, identity, permit))
}

async fn handle_socket(
    mut socket: WebSocket,
    state: Arc<AppState>,
    identity: AuthIdentity,
    _permit: OwnedSemaphorePermit,
) {
    let mut rx = state.engine.subscribe();
    let mut rev_rx = state.auth.subscribe_revocations();

    let status = state.engine.status().await;
    if let Ok(json) = serde_json::to_string(&ServerEvent::Status { status })
        && socket.send(Message::Text(json.into())).await.is_err()
    {
        return;
    }

    let mut ping_interval = tokio::time::interval(Duration::from_secs(25));
    ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = ping_interval.tick() => {
                // Re-verify session / CF Access JWT expiry on every keepalive tick.
                if !state.auth.is_identity_still_valid(&identity).await {
                    let _ = socket.send(Message::Close(None)).await;
                    break;
                }
                if socket.send(Message::Ping(Vec::new().into())).await.is_err() {
                    break;
                }
            }
            rev = rev_rx.recv() => {
                match rev {
                    Ok(RevocationEvent::All) => {
                        let _ = socket.send(Message::Close(None)).await;
                        break;
                    }
                    Ok(RevocationEvent::Session(hash))
                        if identity.session_hash.as_deref() == Some(hash.as_str()) =>
                    {
                        let _ = socket.send(Message::Close(None)).await;
                        break;
                    }
                    _ => {}
                }
            }
            evt = rx.recv() => {
                // Enforce exact JWT/session expiry before delivering any live event.
                if !state.auth.is_identity_still_valid(&identity).await {
                    let _ = socket.send(Message::Close(None)).await;
                    break;
                }
                match evt {
                    Ok(event) => {
                        if let Ok(json) = serde_json::to_string(&event)
                            && socket.send(Message::Text(json.into())).await.is_err()
                        {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        debug!(skipped, "WebSocket subscriber lagged; prompting client refresh");
                        let status = state.engine.status().await;
                        if let Ok(json) = serde_json::to_string(&ServerEvent::Status { status })
                            && socket.send(Message::Text(json.into())).await.is_err()
                        {
                            break;
                        }
                        if let Ok(json) = serde_json::to_string(&ServerEvent::SyncCompleted { contacts: 0, groups: 0 })
                            && socket.send(Message::Text(json.into())).await.is_err()
                        {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(Message::Ping(data))) => {
                        if socket.send(Message::Pong(data)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                }
            }
        }
    }
}
