use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use argon2::{
    Argon2,
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString, rand_core::OsRng},
};
use axum::http::{HeaderMap, Method, header};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, RwLock, Semaphore, broadcast};
use tracing::{info, warn};
use zeroize::Zeroize;

use crate::config::{AuthMode, Config, StartupSecrets};
use crate::crypto::{random_token_b64, sha256_hex};
use crate::db::{AppStore, now_ms};

pub const SESSION_COOKIE_NAME: &str = "signal_web_session";
const SESSION_TTL_MS: i64 = 30 * 24 * 60 * 60 * 1000; // 30 days rolling (capped at 90d absolute in db.rs)
const JWKS_CACHE_TTL: Duration = Duration::from_secs(3600);
const JWKS_REFRESH_COOLDOWN: Duration = Duration::from_secs(60);
const LOGIN_WINDOW: Duration = Duration::from_secs(15 * 60);
const MAX_LOGIN_ATTEMPTS: usize = 10;
const MAX_RATE_LIMIT_BUCKETS: usize = 10_000;
const KV_ADMIN_PASSWORD_HASH: &str = "admin_password_hash";

#[derive(Debug, Clone)]
pub enum RevocationEvent {
    Session(String),
    All,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuthIdentity {
    pub method: String, // "cloudflare_access" | "password"
    pub subject: String,
    pub email: Option<String>,
    #[serde(skip_serializing)]
    pub session_hash: Option<String>,
    #[serde(skip_serializing)]
    pub jwt_exp_secs: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct JwksDocument {
    keys: Vec<JwkKey>,
}

#[derive(Debug, Deserialize, Clone)]
struct JwkKey {
    kid: String,
    kty: String,
    n: Option<String>,
    e: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CfAccessClaims {
    aud: serde_json::Value,
    iss: String,
    sub: Option<String>,
    email: Option<String>,
    exp: usize,
}

impl CfAccessClaims {
    fn aud_matches(&self, expected: &str) -> bool {
        match &self.aud {
            serde_json::Value::String(s) => s == expected,
            serde_json::Value::Array(arr) => arr
                .iter()
                .any(|v| v.as_str().is_some_and(|s| s == expected)),
            _ => false,
        }
    }
}

struct CachedJwks {
    keys: HashMap<String, JwkKey>,
    fetched_at: Instant,
}

pub struct AuthService {
    mode: AuthMode,
    public_origin: String,
    secure_cookies: bool,
    trust_proxy_headers: bool,
    cf_team_domain: Option<String>,
    cf_aud: Option<String>,
    cf_allowed_emails: Vec<String>,
    db: AppStore,
    password_hash: RwLock<Option<String>>,
    jwks_cache: RwLock<Option<CachedJwks>>,
    jwks_refresh_lock: Mutex<Option<Instant>>,
    argon2_sem: Arc<Semaphore>,
    http: reqwest::Client,
    login_attempts: Mutex<HashMap<IpAddr, Vec<Instant>>>,
    revocation_tx: broadcast::Sender<RevocationEvent>,
}

impl AuthService {
    pub async fn new(config: &Config, secrets: &StartupSecrets, db: AppStore) -> Result<Arc<Self>> {
        let previous_hash = db.kv_get(KV_ADMIN_PASSWORD_HASH).await?;
        let mut resolved_hash = secrets.admin_password_hash.clone();

        if resolved_hash.is_none()
            && let Some(plain) = &secrets.admin_password
        {
            // Keep existing hash if it still verifies (avoids invalidating sessions on routine restart).
            let matches_existing = previous_hash.as_deref().is_some_and(|h| {
                PasswordHash::new(h)
                    .ok()
                    .is_some_and(|parsed| Argon2::default().verify_password(plain.as_str().as_bytes(), &parsed).is_ok())
            });
            if matches_existing {
                resolved_hash = previous_hash.clone();
            } else {
                let salt = SaltString::generate(&mut OsRng);
                let hash = Argon2::default()
                    .hash_password(plain.as_str().as_bytes(), &salt)
                    .map_err(|e| anyhow::anyhow!("failed to hash ADMIN_PASSWORD: {e}"))?
                    .to_string();
                let revoke = previous_hash.is_some();
                if revoke {
                    info!("ADMIN_PASSWORD changed; atomically revoking existing browser sessions");
                }
                db.rotate_password_hash_and_revoke_sessions(KV_ADMIN_PASSWORD_HASH, &hash, revoke)
                    .await?;
                resolved_hash = Some(hash);
            }
        } else if let Some(explicit_hash) = &resolved_hash
            && previous_hash.as_deref() != Some(explicit_hash.as_str())
        {
            let revoke = previous_hash.is_some();
            if revoke {
                info!("ADMIN_PASSWORD_HASH changed; atomically revoking existing browser sessions");
            }
            db.rotate_password_hash_and_revoke_sessions(
                KV_ADMIN_PASSWORD_HASH,
                explicit_hash,
                revoke,
            )
            .await?;
        }

        if resolved_hash.is_none() {
            resolved_hash = previous_hash;
        }

        if config.auth_mode.allows_password() && resolved_hash.is_none() {
            bail!(
                "AUTH_MODE allows password login, but neither ADMIN_PASSWORD, ADMIN_PASSWORD_HASH, nor a stored password hash is configured"
            );
        }

        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .context("build auth HTTP client")?;
        let (revocation_tx, _) = broadcast::channel(64);

        Ok(Arc::new(Self {
            mode: config.auth_mode,
            public_origin: config.public_origin.clone(),
            secure_cookies: config.secure_cookies,
            trust_proxy_headers: config.trust_proxy_headers,
            cf_team_domain: config.cf_access_team_domain.clone(),
            cf_aud: config.cf_access_aud.clone(),
            cf_allowed_emails: config.cf_access_allowed_emails.clone(),
            db,
            password_hash: RwLock::new(resolved_hash),
            jwks_cache: RwLock::new(None),
            jwks_refresh_lock: Mutex::new(None),
            argon2_sem: Arc::new(Semaphore::new(4)),
            http,
            login_attempts: Mutex::new(HashMap::new()),
            revocation_tx,
        }))
    }

    pub fn mode(&self) -> AuthMode {
        self.mode
    }

    pub fn subscribe_revocations(&self) -> broadcast::Receiver<RevocationEvent> {
        self.revocation_tx.subscribe()
    }

    pub fn revocation_sender(&self) -> broadcast::Sender<RevocationEvent> {
        self.revocation_tx.clone()
    }

    pub fn extract_client_ip(&self, peer: IpAddr, headers: &HeaderMap) -> IpAddr {
        let raw = if self.trust_proxy_headers {
            headers
                .get("cf-connecting-ip")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.trim().parse::<IpAddr>().ok())
                .or_else(|| {
                    headers
                        .get("x-forwarded-for")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|s| s.split(',').next())
                        .and_then(|s| s.trim().parse::<IpAddr>().ok())
                })
                .unwrap_or(peer)
        } else {
            peer
        };
        normalize_rate_limit_ip(raw)
    }

    /// Strict fail-closed Origin/CSRF check for mutating HTTP requests and WebSocket upgrades.
    pub fn verify_origin(&self, method: &Method, headers: &HeaderMap, is_ws: bool) -> bool {
        if !is_ws && matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
            return true;
        }
        if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
            return origin.eq_ignore_ascii_case(&self.public_origin);
        }
        if !is_ws
            && let Some(referer) = headers.get(header::REFERER).and_then(|v| v.to_str().ok())
            && let Ok(url) = url::Url::parse(referer)
        {
            return url
                .origin()
                .ascii_serialization()
                .eq_ignore_ascii_case(&self.public_origin);
        }
        // Fail closed when Origin/Referer are both absent (prevents form/fetch CSRF without Origin).
        false
    }

    pub async fn authenticate(&self, headers: &HeaderMap) -> Option<AuthIdentity> {
        if self.mode.allows_cloudflare()
            && let Some(token) = extract_cf_jwt(headers)
        {
            match self.verify_cf_jwt(&token).await {
                Ok(id) => return Some(id),
                Err(err) => {
                    warn!(error = %err, "Cloudflare Access JWT verification failed");
                }
            }
        }

        if self.mode.allows_password()
            && let Some(cookie_token) = extract_cookie(headers, SESSION_COOKIE_NAME)
        {
            let hash = sha256_hex(cookie_token.as_bytes());
            if let Ok(true) = self
                .db
                .validate_session(&hash, now_ms() + SESSION_TTL_MS)
                .await
            {
                return Some(AuthIdentity {
                    method: "password".to_string(),
                    subject: "owner".to_string(),
                    email: None,
                    session_hash: Some(hash),
                    jwt_exp_secs: None,
                });
            }
        }

        None
    }

    pub async fn is_identity_still_valid(&self, id: &AuthIdentity) -> bool {
        if let Some(exp) = id.jwt_exp_secs {
            let now_secs = now_ms() / 1000;
            if now_secs >= exp {
                return false;
            }
        }
        if let Some(hash) = &id.session_hash {
            return matches!(
                self.db
                    .validate_session(hash, now_ms() + SESSION_TTL_MS)
                    .await,
                Ok(true)
            );
        }
        true
    }

    pub async fn login_password(
        &self,
        ip: IpAddr,
        mut password: String,
        user_agent: Option<&str>,
    ) -> Result<Option<String>> {
        if !self.mode.allows_password() {
            password.zeroize();
            bail!("password login is disabled (AUTH_MODE=cloudflare)");
        }

        // Atomically reserve a rate-limit slot BEFORE running Argon2id (prevents TOCTOU burst bypass).
        if !self.reserve_login_slot(ip).await {
            password.zeroize();
            bail!("too many login attempts; try again in 15 minutes");
        }

        let stored_hash = {
            let guard = self.password_hash.read().await;
            match guard.as_deref() {
                Some(h) => h.to_string(),
                None => {
                    password.zeroize();
                    bail!("no admin password configured");
                }
            }
        };

        let _permit = self
            .argon2_sem
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| anyhow::anyhow!("auth semaphore closed"))?;

        // Offload CPU/RAM-heavy Argon2id verification to blocking thread pool.
        let verified = tokio::task::spawn_blocking(move || {
            let parsed = PasswordHash::new(&stored_hash)
                .map_err(|e| anyhow::anyhow!("corrupted password hash: {e}"))?;
            let ok = Argon2::default()
                .verify_password(password.as_bytes(), &parsed)
                .is_ok();
            password.zeroize();
            Ok::<bool, anyhow::Error>(ok)
        })
        .await
        .context("argon2 blocking task panicked")??;

        if !verified {
            return Ok(None);
        }

        let token = random_token_b64(32);
        let token_hash = sha256_hex(token.as_bytes());
        let ip_str = ip.to_string();
        self.db
            .create_session(&token_hash, now_ms() + SESSION_TTL_MS, user_agent, Some(&ip_str))
            .await?;
        self.clear_rate_limit(ip).await;
        Ok(Some(token))
    }

    pub async fn logout(&self, headers: &HeaderMap) -> Result<()> {
        if let Some(token) = extract_cookie(headers, SESSION_COOKIE_NAME) {
            let hash = sha256_hex(token.as_bytes());
            self.db.delete_session(&hash).await?;
            let _ = self.revocation_tx.send(RevocationEvent::Session(hash));
        }
        Ok(())
    }

    pub async fn logout_all(&self) -> Result<()> {
        self.db.delete_all_sessions().await?;
        self.db.delete_all_push_subscriptions().await?;
        let _ = self.revocation_tx.send(RevocationEvent::All);
        Ok(())
    }

    pub fn build_session_cookie(&self, token: &str) -> String {
        let secure = if self.secure_cookies { "; Secure" } else { "" };
        format!(
            "{SESSION_COOKIE_NAME}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}{secure}",
            SESSION_TTL_MS / 1000
        )
    }

    pub fn build_clear_cookie(&self) -> String {
        let secure = if self.secure_cookies { "; Secure" } else { "" };
        format!("{SESSION_COOKIE_NAME}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0{secure}")
    }

    async fn reserve_login_slot(&self, ip: IpAddr) -> bool {
        let mut map = self.login_attempts.lock().await;
        let now = Instant::now();
        if map.len() >= MAX_RATE_LIMIT_BUCKETS {
            map.retain(|_, v| {
                v.retain(|t| now.duration_since(*t) < LOGIN_WINDOW);
                !v.is_empty()
            });
            if map.len() >= MAX_RATE_LIMIT_BUCKETS && !map.contains_key(&ip) {
                return false;
            }
        }
        let entry = map.entry(ip).or_default();
        entry.retain(|t| now.duration_since(*t) < LOGIN_WINDOW);
        if entry.len() >= MAX_LOGIN_ATTEMPTS {
            return false;
        }
        entry.push(now);
        true
    }

    async fn clear_rate_limit(&self, ip: IpAddr) {
        let mut map = self.login_attempts.lock().await;
        map.remove(&ip);
    }

    async fn verify_cf_jwt(&self, token: &str) -> Result<AuthIdentity> {
        let team_domain = self
            .cf_team_domain
            .as_deref()
            .context("CF_ACCESS_TEAM_DOMAIN not configured")?;
        let expected_aud = self
            .cf_aud
            .as_deref()
            .context("CF_ACCESS_AUD not configured")?;

        let header = decode_header(token).context("decode CF Access JWT header")?;
        if header.alg != Algorithm::RS256 {
            bail!("unsupported CF Access JWT algorithm");
        }
        let kid = header.kid.context("CF Access JWT missing kid")?;

        let jwk = self
            .get_jwk(&kid, team_domain)
            .await?
            .context("CF Access signing key not found in JWKS")?;

        if jwk.kty != "RSA" {
            bail!("unsupported CF Access JWK key type: {}", jwk.kty);
        }
        let n = jwk.n.as_deref().context("RSA JWK missing n")?;
        let e = jwk.e.as_deref().context("RSA JWK missing e")?;
        let decoding_key =
            DecodingKey::from_rsa_components(n, e).context("parse RSA decoding key")?;

        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_audience(&[expected_aud]);
        validation.set_issuer(&[team_domain]);
        validation.validate_exp = true;
        validation.validate_nbf = true;
        validation.leeway = 0;

        let data = decode::<CfAccessClaims>(token, &decoding_key, &validation)
            .context("verify CF Access JWT signature/claims")?;

        if !data.claims.aud_matches(expected_aud) {
            bail!("CF Access JWT audience mismatch");
        }
        if data.claims.iss.trim_end_matches('/') != team_domain {
            bail!("CF Access JWT issuer mismatch");
        }

        if !self.cf_allowed_emails.is_empty() {
            let email = data
                .claims
                .email
                .as_deref()
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            if !self.cf_allowed_emails.iter().any(|allowed| allowed == &email) {
                bail!("Cloudflare Access email not in allowlist");
            }
        }

        Ok(AuthIdentity {
            method: "cloudflare_access".to_string(),
            subject: data
                .claims
                .sub
                .or_else(|| data.claims.email.clone())
                .unwrap_or_else(|| "cf-user".to_string()),
            email: data.claims.email,
            session_hash: None,
            jwt_exp_secs: Some(data.claims.exp as i64),
        })
    }

    /// Single-flight, cooldown-protected JWKS lookup (eliminates unauthenticated double-fetch DoS).
    async fn get_jwk(&self, kid: &str, team_domain: &str) -> Result<Option<JwkKey>> {
        // Fast path: check fresh cache.
        {
            let guard = self.jwks_cache.read().await;
            if let Some(cache) = guard.as_ref()
                && cache.fetched_at.elapsed() < JWKS_CACHE_TTL
                && let Some(key) = cache.keys.get(kid)
            {
                return Ok(Some(key.clone()));
            }
        }

        // Single-flight refresh with cooldown so random unknown `kid`s cannot flood Cloudflare.
        let mut last_refresh = self.jwks_refresh_lock.lock().await;
        // Re-check cache after acquiring refresh lock (coalesces concurrent misses).
        {
            let guard = self.jwks_cache.read().await;
            if let Some(cache) = guard.as_ref()
                && cache.fetched_at.elapsed() < JWKS_CACHE_TTL
                && let Some(key) = cache.keys.get(kid)
            {
                return Ok(Some(key.clone()));
            }
        }

        if let Some(prev) = *last_refresh
            && prev.elapsed() < JWKS_REFRESH_COOLDOWN
        {
            return Ok(None);
        }

        let certs_url = format!("{team_domain}/cdn-cgi/access/certs");
        info!(url = %certs_url, "fetching Cloudflare Access JWKS");
        *last_refresh = Some(Instant::now());

        let doc: JwksDocument = self
            .http
            .get(&certs_url)
            .send()
            .await
            .context("fetch CF Access JWKS")?
            .error_for_status()
            .context("CF Access JWKS HTTP status")?
            .json()
            .await
            .context("parse CF Access JWKS JSON")?;

        let mut map = HashMap::new();
        for k in doc.keys {
            map.insert(k.kid.clone(), k);
        }
        let found = map.get(kid).cloned();
        let mut guard = self.jwks_cache.write().await;
        *guard = Some(CachedJwks {
            keys: map,
            fetched_at: Instant::now(),
        });
        Ok(found)
    }
}

fn normalize_rate_limit_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(v6) => {
            // Bucket IPv6 addresses by /64 prefix to prevent trivial rotation bypass.
            let segs = v6.segments();
            IpAddr::V6(Ipv6Addr::new(segs[0], segs[1], segs[2], segs[3], 0, 0, 0, 0))
        }
    }
}

fn extract_cf_jwt(headers: &HeaderMap) -> Option<String> {
    if let Some(val) = headers
        .get("cf-access-jwt-assertion")
        .and_then(|v| v.to_str().ok())
    {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    extract_cookie(headers, "CF_Authorization")
}

pub fn extract_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    for value in headers.get_all(header::COOKIE) {
        let Ok(raw) = value.to_str() else { continue };
        for part in raw.split(';') {
            let trimmed = part.trim();
            if let Some((k, v)) = trimmed.split_once('=')
                && k.trim() == name
            {
                let v = v.trim();
                if !v.is_empty() {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SecretString;
    use presage::libsignal_service::configuration::SignalServers;
    use std::net::Ipv4Addr;

    fn test_config_and_secrets(data_dir: std::path::PathBuf) -> (Config, StartupSecrets) {
        (
            Config {
                data_dir,
                bind_addr: "127.0.0.1:8080".parse().unwrap(),
                public_url: url::Url::parse("https://signal.example.com").unwrap(),
                public_origin: "https://signal.example.com".into(),
                device_name: "test-device".into(),
                auth_mode: AuthMode::Password,
                cf_access_team_domain: None,
                cf_access_aud: None,
                cf_access_allowed_emails: vec![],
                secure_cookies: true,
                trust_proxy_headers: false,
                signal_servers: SignalServers::Staging,
            },
            StartupSecrets {
                db_key: SecretString::new("test-db-key-with-sufficient-length".into()),
                admin_password: Some(SecretString::new("s3cr3t-passphrase!".into())),
                admin_password_hash: None,
            },
        )
    }

    #[tokio::test]
    async fn password_login_cookie_revocation_and_fail_closed_origin() {
        let dir = tempfile::tempdir().unwrap();
        let db = AppStore::open(&dir.path().join("app.db"), "test-pass").await.unwrap();
        let (cfg, secrets) = test_config_and_secrets(dir.path().to_path_buf());
        let auth = AuthService::new(&cfg, &secrets, db).await.unwrap();

        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        assert!(
            auth.login_password(ip, "wrong-password".into(), None)
                .await
                .unwrap()
                .is_none()
        );

        let token = auth
            .login_password(ip, "s3cr3t-passphrase!".into(), Some("test-agent"))
            .await
            .unwrap()
            .expect("login succeeds");

        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            format!("{SESSION_COOKIE_NAME}={token}").parse().unwrap(),
        );
        let id = auth.authenticate(&headers).await.expect("cookie valid");
        assert_eq!(id.method, "password");
        assert!(auth.is_identity_still_valid(&id).await);

        // Fail-closed when Origin & Referer are missing
        assert!(!auth.verify_origin(&Method::POST, &HeaderMap::new(), false));
        assert!(!auth.verify_origin(&Method::GET, &HeaderMap::new(), true));

        let mut good_origin = HeaderMap::new();
        good_origin.insert(header::ORIGIN, "https://signal.example.com".parse().unwrap());
        assert!(auth.verify_origin(&Method::POST, &good_origin, false));
        assert!(auth.verify_origin(&Method::GET, &good_origin, true));

        auth.logout(&headers).await.unwrap();
        assert!(!auth.is_identity_still_valid(&id).await);
        assert!(auth.authenticate(&headers).await.is_none());
    }
}
