use std::sync::Arc;

use axum::{
    Json,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::json;

use crate::api::{AppState, api_error};

pub async fn status(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let status = state.engine.status().await;
    Json(status)
}

#[derive(Debug, Deserialize, Default)]
pub struct StartLinkPayload {
    pub device_name: Option<String>,
}

pub async fn start(
    State(state): State<Arc<AppState>>,
    payload: Option<Json<StartLinkPayload>>,
) -> Response {
    let device_name = payload.and_then(|p| p.0.device_name);
    match state.engine.start_link(device_name).await {
        Ok(()) => (StatusCode::ACCEPTED, Json(json!({ "ok": true }))).into_response(),
        Err(err) => api_error(StatusCode::CONFLICT, err).into_response(),
    }
}

pub async fn cancel(State(state): State<Arc<AppState>>) -> Response {
    match state.engine.cancel_link().await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(err) => api_error(StatusCode::BAD_REQUEST, err).into_response(),
    }
}

pub async fn skip_history(State(state): State<Arc<AppState>>) -> Response {
    match state.engine.skip_history_transfer().await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(err) => api_error(StatusCode::BAD_REQUEST, err).into_response(),
    }
}

#[derive(Debug, Deserialize, Default)]
pub struct UnlinkPayload {
    #[serde(default)]
    pub force: bool,
}

pub async fn unlink(
    State(state): State<Arc<AppState>>,
    payload: Option<Json<UnlinkPayload>>,
) -> Response {
    let force = payload.map(|p| p.0.force).unwrap_or(false);
    match state.engine.unlink(force).await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(err) => api_error(StatusCode::BAD_GATEWAY, err).into_response(),
    }
}

pub async fn sync(State(state): State<Arc<AppState>>) -> Response {
    match state.engine.sync_storage().await {
        Ok((contacts, groups)) => Json(json!({
            "ok": true,
            "contacts": contacts,
            "groups": groups,
        }))
        .into_response(),
        Err(err) => api_error(StatusCode::BAD_GATEWAY, err).into_response(),
    }
}
