use std::collections::HashMap;
use std::net::IpAddr;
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
use tokio::sync::RwLock;
use tracing::{info, warn};

use crate::config::{AuthMode, Config};
use crate::crypto::{random_token_b64, sha256_hex};
use crate::db::{AppStore, now_ms};

pub const SESSION_COOKIE_NAME: &str = "signal_web_session";
const SESSION_TTL_MS: i64 = 30 * 24 * 60 * 60 * 1000; // 30 days
const JWKS_CACHE_TTL: Duration = Duration::from_secs(3600);
const LOGIN_WINDOW: Duration = Duration::from_secs(15 * 60);
const MAX_LOGIN_ATTEMPTS: usize = 10;
const KV_ADMIN_PASSWORD_HASH: &str = "admin_password_hash";

#[derive(Debug, Clone, Serialize)]
pub struct AuthIdentity {
    pub method: String, // "cloudflare_access" | "password"
    pub subject: String,
    pub email: Option<String>,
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
    #[allow(dead_code)]
    aud: serde_json::Value,
    iss: String,
    sub: Option<String>,
    email: Option<String>,
    #[allow(dead_code)]
    exp: usize,
}

struct CachedJwks {
    keys: HashMap<String, JwkKey>,
    fetched_at: Instant,
}

pub struct AuthService {
    mode: AuthMode,
    public_origin: String,
    secure_cookies: bool,
    cf_team_domain: Option<String>,
    cf_aud: Option<String>,
    cf_allowed_emails: Vec<String>,
    db: AppStore,
    password_hash: RwLock<Option<String>>,
    jwks_cache: RwLock<Option<CachedJwks>>,
    http: reqwest::Client,
    login_attempts: RwLock<HashMap<IpAddr, Vec<Instant>>>,
}

impl AuthService {
    pub async fn new(config: &Config, db: AppStore) -> Result<Arc<Self>> {
        let mut resolved_hash = config.admin_password_hash.clone();

        if resolved_hash.is_none()
            && let Some(plain) = &config.admin_password
        {
            // Persist hashed password in app.db so restarts work seamlessly even if env changes.
            let salt = SaltString::generate(&mut OsRng);
            let hash = Argon2::default()
                .hash_password(plain.as_str().as_bytes(), &salt)
                .map_err(|e| anyhow::anyhow!("failed to hash ADMIN_PASSWORD: {e}"))?
                .to_string();
            db.kv_set(KV_ADMIN_PASSWORD_HASH, &hash).await?;
            resolved_hash = Some(hash);
        }

        if resolved_hash.is_none() {
            resolved_hash = db.kv_get(KV_ADMIN_PASSWORD_HASH).await?;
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

        Ok(Arc::new(Self {
            mode: config.auth_mode,
            public_origin: config.public_origin.clone(),
            secure_cookies: config.secure_cookies,
            cf_team_domain: config.cf_access_team_domain.clone(),
            cf_aud: config.cf_access_aud.clone(),
            cf_allowed_emails: config.cf_access_allowed_emails.clone(),
            db,
            password_hash: RwLock::new(resolved_hash),
            jwks_cache: RwLock::new(None),
            http,
            login_attempts: RwLock::new(HashMap::new()),
        }))
    }

    pub fn mode(&self) -> AuthMode {
        self.mode
    }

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
        // Reject cross-site WebSocket upgrades with no Origin header.
        !is_ws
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
                });
            }
        }

        None
    }

    pub async fn login_password(
        &self,
        ip: IpAddr,
        password: &str,
        user_agent: Option<&str>,
    ) -> Result<Option<String>> {
        if !self.mode.allows_password() {
            bail!("password login is disabled (AUTH_MODE=cloudflare)");
        }
        if !self.check_rate_limit(ip).await {
            bail!("too many login attempts; try again in 15 minutes");
        }

        let hash_guard = self.password_hash.read().await;
        let Some(stored_hash) = hash_guard.as_deref() else {
            bail!("no admin password configured");
        };
        let parsed = PasswordHash::new(stored_hash)
            .map_err(|e| anyhow::anyhow!("corrupted password hash: {e}"))?;
        let ok = Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok();
        drop(hash_guard);

        if !ok {
            self.record_failed_attempt(ip).await;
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
        }
        Ok(())
    }

    pub async fn logout_all(&self) -> Result<()> {
        self.db.delete_all_sessions().await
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

    async fn check_rate_limit(&self, ip: IpAddr) -> bool {
        let mut map = self.login_attempts.write().await;
        let now = Instant::now();
        let entry = map.entry(ip).or_default();
        entry.retain(|t| now.duration_since(*t) < LOGIN_WINDOW);
        entry.len() < MAX_LOGIN_ATTEMPTS
    }

    async fn record_failed_attempt(&self, ip: IpAddr) {
        let mut map = self.login_attempts.write().await;
        let now = Instant::now();
        let entry = map.entry(ip).or_default();
        entry.retain(|t| now.duration_since(*t) < LOGIN_WINDOW);
        entry.push(now);
    }

    async fn clear_rate_limit(&self, ip: IpAddr) {
        let mut map = self.login_attempts.write().await;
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
        let kid = header.kid.context("CF Access JWT missing kid")?;

        let jwk = match self.get_jwk(&kid, team_domain, false).await? {
            Some(k) => k,
            None => self
                .get_jwk(&kid, team_domain, true)
                .await?
                .context("CF Access signing key not found in JWKS")?,
        };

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

        let data = decode::<CfAccessClaims>(token, &decoding_key, &validation)
            .context("verify CF Access JWT signature/claims")?;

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
                bail!("email '{email}' not in CF_ACCESS_ALLOWED_EMAILS");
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
        })
    }

    async fn get_jwk(&self, kid: &str, team_domain: &str, force_refresh: bool) -> Result<Option<JwkKey>> {
        if !force_refresh {
            let guard = self.jwks_cache.read().await;
            if let Some(cache) = guard.as_ref()
                && cache.fetched_at.elapsed() < JWKS_CACHE_TTL
                && let Some(key) = cache.keys.get(kid)
            {
                return Ok(Some(key.clone()));
            }
        }

        let certs_url = format!("{team_domain}/cdn-cgi/access/certs");
        info!(url = %certs_url, "fetching Cloudflare Access JWKS");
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

    fn test_config(data_dir: std::path::PathBuf) -> Config {
        Config {
            db_key: SecretString::new("test-db-key-with-sufficient-length".into()),
            data_dir,
            bind_addr: "127.0.0.1:8080".parse().unwrap(),
            public_url: url::Url::parse("https://signal.example.com").unwrap(),
            public_origin: "https://signal.example.com".into(),
            device_name: "test-device".into(),
            auth_mode: AuthMode::Password,
            admin_password: Some(SecretString::new("s3cr3t-passphrase!".into())),
            admin_password_hash: None,
            cf_access_team_domain: None,
            cf_access_aud: None,
            cf_access_allowed_emails: vec![],
            secure_cookies: true,
            signal_servers: SignalServers::Staging,
        }
    }

    #[tokio::test]
    async fn password_login_cookie_and_origin_checks() {
        let dir = tempfile::tempdir().unwrap();
        let db = AppStore::open(&dir.path().join("app.db"), "test-pass").await.unwrap();
        let cfg = test_config(dir.path().to_path_buf());
        let auth = AuthService::new(&cfg, db).await.unwrap();

        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        assert!(auth.login_password(ip, "wrong-password", None).await.unwrap().is_none());

        let token = auth
            .login_password(ip, "s3cr3t-passphrase!", Some("test-agent"))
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

        // Origin validation
        let mut bad_origin = HeaderMap::new();
        bad_origin.insert(header::ORIGIN, "https://evil.example".parse().unwrap());
        assert!(!auth.verify_origin(&Method::POST, &bad_origin, false));
        assert!(!auth.verify_origin(&Method::GET, &bad_origin, true));

        let mut good_origin = HeaderMap::new();
        good_origin.insert(header::ORIGIN, "https://signal.example.com".parse().unwrap());
        assert!(auth.verify_origin(&Method::POST, &good_origin, false));
        assert!(auth.verify_origin(&Method::GET, &good_origin, true));

        auth.logout(&headers).await.unwrap();
        assert!(auth.authenticate(&headers).await.is_none());
    }
}
