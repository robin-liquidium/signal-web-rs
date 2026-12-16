use std::net::SocketAddr;
use std::sync::Arc;

use axum::{
    Json,
    extract::{ConnectInfo, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::json;

use crate::api::{AppState, api_error};

pub async fn health() -> impl IntoResponse {
    Json(json!({ "ok": true, "service": "signal-web-rs" }))
}

pub async fn status(State(state): State<Arc<AppState>>, headers: HeaderMap) -> impl IntoResponse {
    let identity = state.auth.authenticate(&headers).await;
    let mode = match state.auth.mode() {
        crate::config::AuthMode::Password => "password",
        crate::config::AuthMode::Cloudflare => "cloudflare",
        crate::config::AuthMode::Both => "both",
    };
    Json(json!({
        "authenticated": identity.is_some(),
        "identity": identity,
        "auth_mode": mode,
        "password_enabled": state.auth.mode().allows_password(),
        "cloudflare_enabled": state.auth.mode().allows_cloudflare(),
    }))
}

#[derive(Debug, Deserialize)]
pub struct LoginPayload {
    pub password: String,
}

pub async fn login(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(payload): Json<LoginPayload>,
) -> Response {
    if !state
        .auth
        .verify_origin(&axum::http::Method::POST, &headers, false)
    {
        return api_error(StatusCode::FORBIDDEN, "origin check failed").into_response();
    }

    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok());

    match state
        .auth
        .login_password(addr.ip(), &payload.password, ua)
        .await
    {
        Ok(Some(token)) => {
            let cookie = state.auth.build_session_cookie(&token);
            let mut res = (StatusCode::OK, Json(json!({ "ok": true }))).into_response();
            if let Ok(val) = HeaderValue::from_str(&cookie) {
                res.headers_mut().insert(header::SET_COOKIE, val);
            }
            res
        }
        Ok(None) => api_error(StatusCode::UNAUTHORIZED, "invalid password").into_response(),
        Err(err) => {
            let status = if err.to_string().contains("too many") {
                StatusCode::TOO_MANY_REQUESTS
            } else {
                StatusCode::BAD_REQUEST
            };
            api_error(status, err).into_response()
        }
    }
}

pub async fn logout(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let _ = state.auth.logout(&headers).await;
    let cookie = state.auth.build_clear_cookie();
    let mut res = (StatusCode::OK, Json(json!({ "ok": true }))).into_response();
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        res.headers_mut().insert(header::SET_COOKIE, val);
    }
    res
}

pub async fn logout_all(State(state): State<Arc<AppState>>) -> Response {
    if let Err(err) = state.auth.logout_all().await {
        return api_error(StatusCode::INTERNAL_SERVER_ERROR, err).into_response();
    }
    let cookie = state.auth.build_clear_cookie();
    let mut res = (StatusCode::OK, Json(json!({ "ok": true }))).into_response();
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        res.headers_mut().insert(header::SET_COOKIE, val);
    }
    res
}
