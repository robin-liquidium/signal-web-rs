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

/// Startup-only secrets dropped right after key derivation and password hash persistence.
pub struct StartupSecrets {
    pub db_key: SecretString,
    pub admin_password: Option<SecretString>,
    pub admin_password_hash: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub data_dir: PathBuf,
    pub bind_addr: SocketAddr,
    pub public_url: Url,
    pub public_origin: String,
    pub device_name: String,
    pub auth_mode: AuthMode,
    pub cf_access_team_domain: Option<String>,
    pub cf_access_aud: Option<String>,
    pub cf_access_allowed_emails: Vec<String>,
    pub secure_cookies: bool,
    pub trust_proxy_headers: bool,
    pub signal_servers: SignalServers,
}

impl Config {
    pub fn from_env() -> Result<(Self, StartupSecrets)> {
        let mut db_key_raw = std::env::var("DB_KEY")
            .context("DB_KEY environment variable is required (generate with: openssl rand -base64 32)")?;
        let db_key_trimmed = db_key_raw.trim().to_string();
        db_key_raw.zeroize();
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
            .map(|mut s| {
                let t = s.trim().to_string();
                s.zeroize();
                t
            })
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
        if let Some(domain) = &cf_access_team_domain {
            let parsed = Url::parse(domain)
                .with_context(|| format!("invalid CF_ACCESS_TEAM_DOMAIN '{domain}'"))?;
            if parsed.scheme() != "https" || parsed.host_str().is_none() {
                bail!("CF_ACCESS_TEAM_DOMAIN must use https:// (got '{domain}')");
            }
        }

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

        // Only default Secure cookies on true HTTPS (Safari rejects Secure cookies over http://127.0.0.1).
        let default_secure = public_url.scheme() == "https";
        let secure_cookies = parse_bool_env("SECURE_COOKIES", default_secure)?;
        let trust_proxy_headers = parse_bool_env("TRUST_PROXY_HEADERS", false)?;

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

        let config = Self {
            data_dir,
            bind_addr,
            public_url,
            public_origin,
            device_name,
            auth_mode,
            cf_access_team_domain,
            cf_access_aud,
            cf_access_allowed_emails,
            secure_cookies,
            trust_proxy_headers,
            signal_servers,
        };
        let secrets = StartupSecrets {
            db_key: SecretString::new(db_key_trimmed),
            admin_password,
            admin_password_hash,
        };
        Ok((config, secrets))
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

    pub fn avatars_dir(&self) -> PathBuf {
        self.data_dir.join("avatars")
    }
}

fn parse_bool_env(name: &str, default: bool) -> Result<bool> {
    match std::env::var(name) {
        Ok(v) => match v.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" => Ok(true),
            "0" | "false" | "no" => Ok(false),
            other => bail!("invalid {name} '{other}'"),
        },
        Err(_) => Ok(default),
    }
}
