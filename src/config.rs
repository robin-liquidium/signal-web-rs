use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use presage::libsignal_service::configuration::SignalServers;
use url::Url;
use zeroize::{Zeroize, ZeroizeOnDrop};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMode {
    Password,
    Cloudflare,
    Both,
}

impl AuthMode {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "password" | "local" => Ok(Self::Password),
            "cloudflare" | "cf" | "cloudflare_access" => Ok(Self::Cloudflare),
            "both" => Ok(Self::Both),
            other => bail!("invalid AUTH_MODE '{other}': expected password, cloudflare, or both"),
        }
    }

    pub fn allows_password(self) -> bool {
        matches!(self, Self::Password | Self::Both)
    }

    pub fn allows_cloudflare(self) -> bool {
        matches!(self, Self::Cloudflare | Self::Both)
    }
}

#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct SecretString(String);

impl SecretString {
    pub fn new(value: String) -> Self {
        Self(value)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for SecretString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[REDACTED]")
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub db_key: SecretString,
    pub data_dir: PathBuf,
    pub bind_addr: SocketAddr,
    pub public_url: Url,
    pub public_origin: String,
    pub device_name: String,
    pub auth_mode: AuthMode,
    pub admin_password: Option<SecretString>,
    pub admin_password_hash: Option<String>,
    pub cf_access_team_domain: Option<String>,
    pub cf_access_aud: Option<String>,
    pub cf_access_allowed_emails: Vec<String>,
    pub secure_cookies: bool,
    pub signal_servers: SignalServers,
}

impl Config {
    pub fn from_env() -> Result<Self> {
        let db_key_raw = std::env::var("DB_KEY")
            .context("DB_KEY environment variable is required (generate with: openssl rand -base64 32)")?;
        let db_key_trimmed = db_key_raw.trim().to_string();
        if db_key_trimmed.len() < 16 {
            bail!("DB_KEY must be at least 16 characters (recommended: openssl rand -base64 32)");
        }

        let data_dir = PathBuf::from(
            std::env::var("DATA_DIR").unwrap_or_else(|_| "./data".to_string()),
        );

        let bind_addr: SocketAddr = std::env::var("BIND_ADDR")
            .unwrap_or_else(|_| "127.0.0.1:8080".to_string())
            .parse()
            .context("invalid BIND_ADDR (expected host:port, e.g. 127.0.0.1:8080)")?;

        let public_url_raw = std::env::var("PUBLIC_URL")
            .unwrap_or_else(|_| format!("http://localhost:{}", bind_addr.port()));
        let public_url = Url::parse(public_url_raw.trim())
            .with_context(|| format!("invalid PUBLIC_URL: '{public_url_raw}'"))?;
        let public_origin = public_url.origin().ascii_serialization();
        if public_origin == "null" {
            bail!("PUBLIC_URL must have a valid http:// or https:// origin");
        }

        let device_name = std::env::var("DEVICE_NAME")
            .unwrap_or_else(|_| "signal-web-rs".to_string())
            .trim()
            .to_string();
        let device_name = if device_name.is_empty() {
            "signal-web-rs".to_string()
        } else {
            device_name
        };

        let auth_mode = AuthMode::parse(
            &std::env::var("AUTH_MODE").unwrap_or_else(|_| "password".to_string()),
        )?;

        let admin_password = std::env::var("ADMIN_PASSWORD")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(SecretString::new);
        let admin_password_hash = std::env::var("ADMIN_PASSWORD_HASH")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let cf_access_team_domain = std::env::var("CF_ACCESS_TEAM_DOMAIN")
            .ok()
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty());
        let cf_access_aud = std::env::var("CF_ACCESS_AUD")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let cf_access_allowed_emails: Vec<String> = std::env::var("CF_ACCESS_ALLOWED_EMAILS")
            .ok()
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();

        if auth_mode.allows_cloudflare()
            && (cf_access_team_domain.is_none() || cf_access_aud.is_none())
        {
            bail!(
                "CF_ACCESS_TEAM_DOMAIN and CF_ACCESS_AUD are required when AUTH_MODE is cloudflare or both"
            );
        }

        let default_secure = public_url.scheme() == "https"
            || matches!(
                public_url.host_str(),
                Some("localhost" | "127.0.0.1" | "::1")
            );
        let secure_cookies = match std::env::var("SECURE_COOKIES") {
            Ok(v) => match v.trim().to_ascii_lowercase().as_str() {
                "1" | "true" | "yes" => true,
                "0" | "false" | "no" => false,
                other => bail!("invalid SECURE_COOKIES '{other}'"),
            },
            Err(_) => default_secure,
        };

        let signal_servers = match std::env::var("SIGNAL_SERVERS")
            .unwrap_or_else(|_| "production".to_string())
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "production" | "prod" => SignalServers::Production,
            "staging" => SignalServers::Staging,
            other => bail!("invalid SIGNAL_SERVERS '{other}': expected production or staging"),
        };

        Ok(Self {
            db_key: SecretString::new(db_key_trimmed),
            data_dir,
            bind_addr,
            public_url,
            public_origin,
            device_name,
            auth_mode,
            admin_password,
            admin_password_hash,
            cf_access_team_domain,
            cf_access_aud,
            cf_access_allowed_emails,
            secure_cookies,
            signal_servers,
        })
    }

    pub fn presage_db_path(&self) -> PathBuf {
        self.data_dir.join("presage.db")
    }

    pub fn app_db_path(&self) -> PathBuf {
        self.data_dir.join("app.db")
    }

    pub fn attachments_dir(&self) -> PathBuf {
        self.data_dir.join("attachments")
    }
}
