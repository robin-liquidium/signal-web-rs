use std::sync::Arc;

use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::json;

use crate::api::{AppState, api_error};

pub async fn get_config(State(state): State<Arc<AppState>>) -> Response {
    let count = state.push.subscription_count().await.unwrap_or(0);
    Json(json!({
        "vapid_public_key": state.push.vapid_public_key(),
        "subscription_count": count,
    }))
    .into_response()
}

#[derive(Deserialize)]
pub struct SubscribePayload {
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
    #[serde(default = "default_preview_mode")]
    pub preview_mode: String,
}

fn default_preview_mode() -> String {
    "full".to_string()
}

pub async fn subscribe(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(payload): Json<SubscribePayload>,
) -> Response {
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok());
    match state
        .push
        .subscribe(
            &payload.endpoint,
            &payload.p256dh,
            &payload.auth,
            &payload.preview_mode,
            ua,
        )
        .await
    {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(err) => api_error(StatusCode::BAD_REQUEST, err).into_response(),
    }
}

#[derive(Deserialize)]
pub struct UnsubscribePayload {
    pub endpoint: String,
}

pub async fn unsubscribe(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<UnsubscribePayload>,
) -> Response {
    match state.push.unsubscribe(&payload.endpoint).await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(err) => api_error(StatusCode::INTERNAL_SERVER_ERROR, err).into_response(),
    }
}

#[derive(Deserialize, Default)]
pub struct TestPushPayload {
    #[serde(default)]
    pub endpoint: Option<String>,
}

pub async fn send_test(
    State(state): State<Arc<AppState>>,
    payload: Option<Json<TestPushPayload>>,
) -> Response {
    let target = payload.and_then(|Json(p)| p.endpoint);
    match state.push.send_test(target.as_deref()).await {
        Ok(results) => {
            let any_ok = results.iter().any(|r| r.ok);
            Json(json!({ "ok": any_ok, "results": results })).into_response()
        }
        Err(err) => api_error(StatusCode::BAD_REQUEST, err).into_response(),
    }
}
