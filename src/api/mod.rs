pub mod auth_routes;
pub mod chat_routes;
pub mod link_routes;
pub mod media_routes;
pub mod ws;

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderValue, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, patch, post},
};
use rust_embed::Embed;
use serde_json::json;
use tower_http::trace::TraceLayer;

use crate::auth::AuthService;
use crate::config::Config;
use crate::crypto::MasterKeys;
use crate::db::AppStore;
use crate::signal::SignalEngineHandle;

#[derive(Embed)]
#[folder = "web/dist"]
struct WebAssets;

pub struct AppState {
    pub config: Config,
    pub keys: MasterKeys,
    pub db: AppStore,
    pub auth: Arc<AuthService>,
    pub engine: SignalEngineHandle,
}

pub fn build_router(state: Arc<AppState>) -> Router {
    let public_api = Router::new()
        .route("/api/health", get(auth_routes::health))
        .route("/api/auth/status", get(auth_routes::status))
        .route("/api/auth/login", post(auth_routes::login))
        .route("/api/auth/logout", post(auth_routes::logout));

    let protected_api = Router::new()
        .route("/api/auth/logout-all", post(auth_routes::logout_all))
        .route("/api/link/status", get(link_routes::status))
        .route("/api/link/start", post(link_routes::start))
        .route("/api/link/cancel", post(link_routes::cancel))
        .route("/api/link/skip-history", post(link_routes::skip_history))
        .route("/api/link/unlink", post(link_routes::unlink))
        .route("/api/sync", post(link_routes::sync))
        .route(
            "/api/conversations",
            get(chat_routes::list_conversations).post(chat_routes::start_chat),
        )
        .route("/api/contacts", get(chat_routes::list_contacts))
        .route(
            "/api/conversations/{id}",
            patch(chat_routes::update_conversation),
        )
        .route(
            "/api/conversations/{id}/messages",
            get(chat_routes::list_messages).post(chat_routes::send_message),
        )
        .route("/api/conversations/{id}/read", post(chat_routes::mark_read))
        .route(
            "/api/conversations/{id}/typing",
            post(chat_routes::send_typing),
        )
        .route("/api/messages/react", post(chat_routes::react_message))
        .route("/api/messages/edit", post(chat_routes::edit_message))
        .route("/api/messages/delete", post(chat_routes::delete_message))
        .route("/api/search", get(chat_routes::search_messages))
        .route("/api/attachments/{id}", get(media_routes::get_attachment))
        .route("/api/ws", get(ws::ws_handler))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_auth_middleware,
        ));

    Router::new()
        .merge(public_api)
        .merge(protected_api)
        .fallback(serve_spa)
        .layer(DefaultBodyLimit::max(60 * 1024 * 1024)) // 60 MB max multipart upload
        .layer(middleware::from_fn_with_state(
            state.clone(),
            security_headers_middleware,
        ))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

async fn require_auth_middleware(
    State(state): State<Arc<AppState>>,
    mut req: Request,
    next: Next,
) -> Response {
    let is_ws = req
        .headers()
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"));

    if !state.auth.verify_origin(req.method(), req.headers(), is_ws) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "origin check failed (verify PUBLIC_URL matches browser origin)" })),
        )
            .into_response();
    }

    let Some(identity) = state.auth.authenticate(req.headers()).await else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "authentication required" })),
        )
            .into_response();
    };

    req.extensions_mut().insert(identity);
    next.run(req).await
}

async fn security_headers_middleware(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    let mut res = next.run(req).await;
    let headers = res.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; img-src 'self' data: blob:; media-src 'self' blob:; style-src 'self' 'unsafe-inline'; script-src 'self'; connect-src 'self' ws: wss:; frame-ancestors 'none'; base-uri 'self'; form-action 'self'",
        ),
    );
    if state.config.public_url.scheme() == "https" {
        headers.insert(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=31536000; includeSubDomains"),
        );
    }
    res
}

async fn serve_spa(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    if path.starts_with("api/") {
        return (StatusCode::NOT_FOUND, Json(json!({ "error": "not found" }))).into_response();
    }

    let asset_path = if path.is_empty() { "index.html" } else { path };
    let file = WebAssets::get(asset_path).or_else(|| WebAssets::get("index.html"));

    match file {
        Some(content) => {
            let mime = mime_guess::from_path(asset_path)
                .first_or_octet_stream()
                .essence_str()
                .to_string();
            let cache = if asset_path.starts_with("assets/") {
                "public, max-age=31536000, immutable"
            } else {
                "no-cache"
            };
            (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, mime),
                    (header::CACHE_CONTROL, cache.to_string()),
                ],
                content.data.into_owned(),
            )
                .into_response()
        }
        None => (
            StatusCode::NOT_FOUND,
            "Frontend bundle not built (run `npm run build` inside web/)",
        )
            .into_response(),
    }
}

pub fn api_error(status: StatusCode, err: impl std::fmt::Display) -> (StatusCode, Json<serde_json::Value>) {
    (status, Json(json!({ "error": err.to_string() })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AuthMode, SecretString};
    use axum::body::Body;
    use axum::extract::ConnectInfo;
    use http_body_util::BodyExt;
    use presage::libsignal_service::configuration::SignalServers;
    use std::net::SocketAddr;
    use tokio::sync::broadcast;
    use tower::ServiceExt;

    async fn build_test_app() -> (Router, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let config = Config {
            db_key: SecretString::new("integration-test-master-key-123456".into()),
            data_dir: dir.path().to_path_buf(),
            bind_addr: "127.0.0.1:8080".parse().unwrap(),
            public_url: url::Url::parse("http://localhost:8080").unwrap(),
            public_origin: "http://localhost:8080".into(),
            device_name: "test-web".into(),
            auth_mode: AuthMode::Password,
            admin_password: Some(SecretString::new("super-pass-123".into())),
            admin_password_hash: None,
            cf_access_team_domain: None,
            cf_access_aud: None,
            cf_access_allowed_emails: vec![],
            secure_cookies: true,
            signal_servers: SignalServers::Staging,
        };
        let keys = MasterKeys::derive(config.db_key.as_str());
        let db = AppStore::open(&config.app_db_path(), keys.app_db_passphrase())
            .await
            .unwrap();
        let auth = AuthService::new(&config, db.clone()).await.unwrap();
        let (events_tx, _) = broadcast::channel(32);
        let engine =
            SignalEngineHandle::spawn(config.clone(), keys.clone(), db.clone(), events_tx).unwrap();
        let state = Arc::new(AppState {
            config,
            keys,
            db,
            auth,
            engine,
        });
        (build_router(state), dir)
    }

    #[tokio::test]
    async fn api_auth_security_headers_and_spa_serving() {
        let (app, _dir) = build_test_app().await;

        // 1. Health endpoint + security headers
        let res = app
            .clone()
            .oneshot(Request::builder().uri("/api/health").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(
            res.headers().get(header::X_CONTENT_TYPE_OPTIONS).unwrap(),
            "nosniff"
        );
        assert_eq!(res.headers().get(header::X_FRAME_OPTIONS).unwrap(), "DENY");
        assert!(res.headers().get(header::CONTENT_SECURITY_POLICY).is_some());

        // 2. Protected route rejects unauthenticated request
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/conversations")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

        // 3. Cross-origin login rejected with 403
        let mut req = Request::builder()
            .method("POST")
            .uri("/api/auth/login")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ORIGIN, "https://evil.example")
            .body(Body::from(r#"{"password":"super-pass-123"}"#))
            .unwrap();
        req.extensions_mut()
            .insert(ConnectInfo("127.0.0.1:12345".parse::<SocketAddr>().unwrap()));
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);

        // 4. Valid login issues HttpOnly session cookie and unlocks protected endpoints
        let mut req = Request::builder()
            .method("POST")
            .uri("/api/auth/login")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ORIGIN, "http://localhost:8080")
            .body(Body::from(r#"{"password":"super-pass-123"}"#))
            .unwrap();
        req.extensions_mut()
            .insert(ConnectInfo("127.0.0.1:12345".parse::<SocketAddr>().unwrap()));
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let set_cookie = res
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let cookie_pair = set_cookie.split(';').next().unwrap().to_string();

        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/conversations")
                    .header(header::COOKIE, &cookie_pair)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);

        // 5. Embedded Svelte 5 SPA serves index.html
        let res = app
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let body = res.into_body().collect().await.unwrap().to_bytes();
        let html = String::from_utf8_lossy(&body);
        assert!(html.contains("<div id=\"app\"></div>"));
    }
}
