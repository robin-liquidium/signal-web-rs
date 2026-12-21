pub mod auth_routes;
pub mod chat_routes;
pub mod link_routes;
pub mod media_routes;
pub mod push_routes;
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
use tokio::sync::Semaphore;
use tower_http::trace::TraceLayer;

use crate::auth::AuthService;
use crate::config::Config;
use crate::crypto::MasterKeys;
use crate::db::AppStore;
use crate::push::PushService;
use crate::signal::SignalEngineHandle;

#[derive(Embed)]
#[folder = "web/dist"]
struct WebAssets;

pub struct AppState {
    pub config: Config,
    pub keys: MasterKeys,
    pub db: AppStore,
    pub auth: Arc<AuthService>,
    pub push: Arc<PushService>,
    pub engine: SignalEngineHandle,
    pub ws_sem: Arc<Semaphore>,
}

pub fn build_router(state: Arc<AppState>) -> Router {
    let login_route = Router::new()
        .route("/api/auth/login", post(auth_routes::login))
        .layer(DefaultBodyLimit::max(16 * 1024)); // 16 KiB max login body

    let public_api = Router::new()
        .route("/api/health", get(auth_routes::health))
        .route("/api/auth/status", get(auth_routes::status))
        .route("/api/auth/logout", post(auth_routes::logout))
        .merge(login_route);

    // 60 MiB upload limit scoped strictly to the multipart message send endpoint.
    let send_message_route = Router::new()
        .route(
            "/api/conversations/{id}/messages",
            get(chat_routes::list_messages).post(chat_routes::send_message),
        )
        .layer(DefaultBodyLimit::max(60 * 1024 * 1024));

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
        .route("/api/conversations/{id}/read", post(chat_routes::mark_read))
        .route(
            "/api/conversations/{id}/typing",
            post(chat_routes::send_typing),
        )
        .route("/api/messages/react", post(chat_routes::react_message))
        .route("/api/messages/edit", post(chat_routes::edit_message))
        .route("/api/messages/delete", post(chat_routes::delete_message))
        .route("/api/search", get(chat_routes::search_messages))
        .route(
            "/api/conversations/{id}/avatar",
            get(media_routes::get_conversation_avatar),
        )
        .route("/api/attachments/{id}", get(media_routes::get_attachment))
        .route("/api/push/config", get(push_routes::get_config))
        .route("/api/push/subscribe", post(push_routes::subscribe))
        .route("/api/push/unsubscribe", post(push_routes::unsubscribe))
        .route("/api/push/test", post(push_routes::send_test))
        .route("/api/ws", get(ws::ws_handler))
        .merge(send_message_route)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_auth_middleware,
        ));

    Router::new()
        .merge(public_api)
        .merge(protected_api)
        .fallback(serve_spa)
        .layer(DefaultBodyLimit::max(1024 * 1024)) // 1 MiB default everywhere else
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
    let is_ws = req.uri().path() == "/api/ws"
        || req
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
    let is_api = req.uri().path().starts_with("/api/");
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
        header::HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static("camera=(), microphone=(self), geolocation=()"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; object-src 'none'; img-src 'self' data: blob:; media-src 'self' blob:; style-src 'self' 'unsafe-inline'; script-src 'self'; worker-src 'self'; manifest-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'self'; form-action 'self'",
        ),
    );
    if is_api && !headers.contains_key(header::CACHE_CONTROL) {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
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

    let requested = if path.is_empty() { "index.html" } else { path };
    let (served_path, file) = match WebAssets::get(requested) {
        Some(f) => (requested, Some(f)),
        None => ("index.html", WebAssets::get("index.html")),
    };

    match file {
        Some(content) => {
            let mime = if served_path == "manifest.webmanifest" {
                "application/manifest+json".to_string()
            } else {
                mime_guess::from_path(served_path)
                    .first_or_octet_stream()
                    .essence_str()
                    .to_string()
            };
            let cache = if served_path.starts_with("assets/") {
                "public, max-age=31536000, immutable"
            } else {
                "no-cache"
            };
            let mut res = (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, mime),
                    (header::CACHE_CONTROL, cache.to_string()),
                ],
                content.data.into_owned(),
            )
                .into_response();
            if served_path == "sw.js" {
                res.headers_mut().insert(
                    header::HeaderName::from_static("service-worker-allowed"),
                    HeaderValue::from_static("/"),
                );
            }
            res
        }
        None => (
            StatusCode::NOT_FOUND,
            "Frontend bundle not built (run `npm run build` inside web/)",
        )
            .into_response(),
    }
}

pub fn api_error(
    status: StatusCode,
    err: impl std::fmt::Display,
) -> (StatusCode, Json<serde_json::Value>) {
    if status.is_server_error() {
        tracing::error!(status = %status, error = %err, "internal API error");
        (status, Json(json!({ "error": "internal server error" })))
    } else {
        (status, Json(json!({ "error": err.to_string() })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AuthMode, SecretString, StartupSecrets};
    use axum::body::Body;
    use axum::extract::ConnectInfo;
    use http_body_util::BodyExt;
    use presage::libsignal_service::configuration::SignalServers;
    use std::net::SocketAddr;
    use tokio::sync::broadcast;
    use tower::ServiceExt;

    async fn build_test_app() -> (Router, SignalEngineHandle, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let config = Config {
            data_dir: dir.path().to_path_buf(),
            bind_addr: "127.0.0.1:8080".parse().unwrap(),
            public_url: url::Url::parse("http://localhost:8080").unwrap(),
            public_origin: "http://localhost:8080".into(),
            device_name: "test-web".into(),
            auth_mode: AuthMode::Password,
            cf_access_team_domain: None,
            cf_access_aud: None,
            cf_access_allowed_emails: vec![],
            secure_cookies: false,
            trust_proxy_headers: false,
            signal_servers: SignalServers::Staging,
        };
        let secrets = StartupSecrets {
            db_key: SecretString::new("integration-test-master-key-123456".into()),
            admin_password: Some(SecretString::new("super-pass-123".into())),
            admin_password_hash: None,
        };
        let keys = MasterKeys::derive_in_dir(secrets.db_key.as_str(), &config.data_dir).unwrap();
        let db = AppStore::open(&config.app_db_path(), keys.app_db_passphrase())
            .await
            .unwrap();
        let auth = AuthService::new(&config, &secrets, db.clone()).await.unwrap();
        let push = PushService::new(db.clone(), config.public_url.to_string())
            .await
            .unwrap();
        let (events_tx, _) = broadcast::channel(32);
        let engine = SignalEngineHandle::spawn(
            config.clone(),
            keys.clone(),
            db.clone(),
            events_tx,
            auth.revocation_sender(),
        )
        .unwrap();
        let state = Arc::new(AppState {
            config,
            keys,
            db,
            auth,
            push,
            engine: engine.clone(),
            ws_sem: Arc::new(Semaphore::new(32)),
        });
        (build_router(state), engine, dir)
    }

    #[tokio::test]
    async fn api_auth_security_headers_and_spa_serving() {
        let (app, engine, _dir) = build_test_app().await;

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
        assert_eq!(res.headers().get(header::CACHE_CONTROL).unwrap(), "no-store");

        // Protected route rejects unauthenticated request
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

        // Missing Origin on login fails closed with 403
        let mut req = Request::builder()
            .method("POST")
            .uri("/api/auth/login")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"password":"super-pass-123"}"#))
            .unwrap();
        req.extensions_mut()
            .insert(ConnectInfo("127.0.0.1:12345".parse::<SocketAddr>().unwrap()));
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);

        // Valid login issues HttpOnly session cookie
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

        // SPA fallback on unknown client route serves index.html with text/html MIME
        let res = app
            .oneshot(Request::builder().uri("/chat/123.foo").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers().get(header::CONTENT_TYPE).unwrap(), "text/html");
        let body = res.into_body().collect().await.unwrap().to_bytes();
        assert!(String::from_utf8_lossy(&body).contains("<div id=\"app\"></div>"));

        // Shut down the background Signal engine thread before TempDir drops / process exits
        // so SQLCipher/OpenSSL teardown never races with a live worker thread.
        engine.shutdown().await;
    }
}
