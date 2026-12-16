use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use aws_lc_rs::aead::{AES_128_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use aws_lc_rs::agreement::{ECDH_P256, EphemeralPrivateKey, UnparsedPublicKey, agree_ephemeral};
use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use hkdf::Hkdf;
use serde::Serialize;
use sha2::Sha256;
use tokio::sync::Semaphore;
use tracing::{debug, info, warn};
use url::{Host, Url};

use crate::db::{AppStore, PushSubscriptionRecord, now_ms};

const KV_VAPID_PKCS8: &str = "vapid_p256_pkcs8_b64";
const MAX_ENDPOINT_LEN: usize = 2048;
const MAX_PUSH_PAYLOAD_BYTES: usize = 3072;
const RECORD_SIZE: u32 = 4096;

#[derive(Debug, Clone, Serialize)]
pub struct PushNotificationPayload {
    pub title: String,
    pub body: String,
    pub conversation_id: Option<String>,
    pub tag: String,
    pub timestamp_ms: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct PushDeliveryReport {
    pub endpoint_host: String,
    pub status: u16,
    pub ok: bool,
    pub error: Option<String>,
}

pub struct PushService {
    db: AppStore,
    public_url: String,
    vapid_keypair: EcdsaKeyPair,
    vapid_public_b64url: String,
    rng: SystemRandom,
    send_sem: Arc<Semaphore>,
}

impl PushService {
    pub async fn new(db: AppStore, public_url: String) -> Result<Arc<Self>> {
        let rng = SystemRandom::new();
        let pkcs8_bytes = if let Some(b64) = db.kv_get(KV_VAPID_PKCS8).await? {
            STANDARD
                .decode(b64.trim())
                .context("decode stored VAPID PKCS#8 key")?
        } else {
            let doc = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
                .map_err(|_| anyhow!("generate VAPID P-256 keypair"))?;
            let bytes = doc.as_ref().to_vec();
            db.kv_set(KV_VAPID_PKCS8, &STANDARD.encode(&bytes)).await?;
            info!("generated new VAPID P-256 keypair for Web Push");
            bytes
        };

        let vapid_keypair =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &pkcs8_bytes)
                .map_err(|_| anyhow!("load VAPID P-256 keypair"))?;
        let pub_bytes = vapid_keypair.public_key().as_ref();
        if pub_bytes.len() != 65 || pub_bytes[0] != 0x04 {
            bail!("unexpected VAPID P-256 public key format");
        }
        let vapid_public_b64url = URL_SAFE_NO_PAD.encode(pub_bytes);

        Ok(Arc::new(Self {
            db,
            public_url,
            vapid_keypair,
            vapid_public_b64url,
            rng,
            send_sem: Arc::new(Semaphore::new(8)),
        }))
    }

    pub fn vapid_public_key(&self) -> &str {
        &self.vapid_public_b64url
    }

    pub async fn subscribe(
        &self,
        endpoint: &str,
        p256dh: &str,
        auth: &str,
        preview_mode: &str,
        user_agent: Option<&str>,
    ) -> Result<()> {
        validate_push_endpoint(endpoint)?;
        validate_subscription_keys(p256dh, auth)?;
        let mode = normalize_preview_mode(preview_mode);
        self.db
            .upsert_push_subscription(endpoint, p256dh.trim(), auth.trim(), mode, user_agent)
            .await
    }

    pub async fn unsubscribe(&self, endpoint: &str) -> Result<()> {
        self.db.delete_push_subscription(endpoint).await
    }

    pub async fn subscription_count(&self) -> Result<usize> {
        Ok(self.db.list_push_subscriptions().await?.len())
    }

    /// Notify all subscribed browsers of an incoming Signal message.
    #[allow(clippy::too_many_arguments)]
    pub async fn notify_incoming_message(
        &self,
        conversation_id: &str,
        conversation_title: &str,
        sender_name: Option<&str>,
        is_group: bool,
        body: Option<&str>,
        has_attachments: bool,
        timestamp_ms: i64,
    ) {
        let subs = match self.db.list_push_subscriptions().await {
            Ok(s) if !s.is_empty() => s,
            _ => return,
        };

        let raw_preview = match body.map(str::trim).filter(|s| !s.is_empty()) {
            Some(text) => truncate_chars(text, 160),
            None if has_attachments => "Attachment".to_string(),
            None => "New message".to_string(),
        };

        for sub in subs {
            let payload = match sub.preview_mode.as_str() {
                "generic" => PushNotificationPayload {
                    title: "Signal".to_string(),
                    body: "New message".to_string(),
                    conversation_id: Some(conversation_id.to_string()),
                    tag: format!("sig-{conversation_id}"),
                    timestamp_ms,
                },
                "sender_only" => PushNotificationPayload {
                    title: conversation_title.to_string(),
                    body: "New Signal message".to_string(),
                    conversation_id: Some(conversation_id.to_string()),
                    tag: format!("sig-{conversation_id}"),
                    timestamp_ms,
                },
                _ => {
                    let msg_body = if is_group
                        && let Some(sender) = sender_name.filter(|s| !s.is_empty())
                    {
                        format!("{sender}: {raw_preview}")
                    } else {
                        raw_preview.clone()
                    };
                    PushNotificationPayload {
                        title: conversation_title.to_string(),
                        body: msg_body,
                        conversation_id: Some(conversation_id.to_string()),
                        tag: format!("sig-{conversation_id}"),
                        timestamp_ms,
                    }
                }
            };

            let report = self.send_to_subscription(&sub, &payload).await;
            if !report.ok {
                debug!(
                    host = %report.endpoint_host,
                    status = report.status,
                    error = ?report.error,
                    "web push delivery failed"
                );
            }
        }
    }

    /// Send an explicit test notification to one endpoint (or all subscribed browsers).
    pub async fn send_test(&self, target_endpoint: Option<&str>) -> Result<Vec<PushDeliveryReport>> {
        let mut subs = self.db.list_push_subscriptions().await?;
        if let Some(ep) = target_endpoint {
            subs.retain(|s| s.endpoint == ep);
        }
        if subs.is_empty() {
            bail!("no push subscriptions registered");
        }
        let payload = PushNotificationPayload {
            title: "Signal Web".to_string(),
            body: "Background push notifications are working!".to_string(),
            conversation_id: None,
            tag: "sig-test".to_string(),
            timestamp_ms: now_ms(),
        };
        let mut reports = Vec::with_capacity(subs.len());
        for sub in &subs {
            reports.push(self.send_to_subscription(sub, &payload).await);
        }
        Ok(reports)
    }

    async fn send_to_subscription(
        &self,
        sub: &PushSubscriptionRecord,
        payload: &PushNotificationPayload,
    ) -> PushDeliveryReport {
        let url = match validate_push_endpoint(&sub.endpoint) {
            Ok(u) => u,
            Err(err) => {
                let _ = self.db.delete_push_subscription(&sub.endpoint).await;
                return PushDeliveryReport {
                    endpoint_host: "invalid".to_string(),
                    status: 0,
                    ok: false,
                    error: Some(err.to_string()),
                };
            }
        };
        let host = url.host_str().unwrap_or("unknown").to_string();

        let _permit = match self.send_sem.clone().acquire_owned().await {
            Ok(p) => p,
            Err(_) => {
                return PushDeliveryReport {
                    endpoint_host: host,
                    status: 0,
                    ok: false,
                    error: Some("push dispatcher closed".to_string()),
                };
            }
        };

        // Resolve DNS and enforce every IP is publicly routable (prevents SSRF + DNS rebinding).
        let lookup_res = tokio::net::lookup_host((host.as_str(), 443))
            .await
            .map(|iter| iter.collect::<Vec<SocketAddr>>());
        let addrs: Vec<SocketAddr> = match lookup_res {
            Ok(list) => list,
            Err(err) => {
                return PushDeliveryReport {
                    endpoint_host: host,
                    status: 0,
                    ok: false,
                    error: Some(format!("DNS lookup failed: {err}")),
                };
            }
        };
        if addrs.is_empty() || addrs.iter().any(|a| !is_public_ip(a.ip())) {
            return PushDeliveryReport {
                endpoint_host: host,
                status: 0,
                ok: false,
                error: Some("push endpoint resolved to a non-public IP address".to_string()),
            };
        }

        let plaintext = match serde_json::to_vec(payload) {
            Ok(b) if b.len() <= MAX_PUSH_PAYLOAD_BYTES => b,
            Ok(_) => {
                return PushDeliveryReport {
                    endpoint_host: host,
                    status: 0,
                    ok: false,
                    error: Some("push payload too large".to_string()),
                };
            }
            Err(err) => {
                return PushDeliveryReport {
                    endpoint_host: host,
                    status: 0,
                    ok: false,
                    error: Some(err.to_string()),
                };
            }
        };

        let encrypted = match encrypt_web_push_payload(&sub.p256dh, &sub.auth, &plaintext, &self.rng)
        {
            Ok(b) => b,
            Err(err) => {
                return PushDeliveryReport {
                    endpoint_host: host,
                    status: 0,
                    ok: false,
                    error: Some(format!("encrypt push payload: {err}")),
                };
            }
        };

        let audience = format!("https://{host}");
        let vapid_jwt = match self.sign_vapid_jwt(&audience) {
            Ok(t) => t,
            Err(err) => {
                return PushDeliveryReport {
                    endpoint_host: host,
                    status: 0,
                    ok: false,
                    error: Some(format!("sign VAPID JWT: {err}")),
                };
            }
        };

        // Pin resolved public IPs and disable HTTP redirects so SSRF cannot bypass validation.
        let client = match reqwest::Client::builder()
            .timeout(Duration::from_secs(12))
            .redirect(reqwest::redirect::Policy::none())
            .resolve_to_addrs(&host, &addrs)
            .build()
        {
            Ok(c) => c,
            Err(err) => {
                return PushDeliveryReport {
                    endpoint_host: host,
                    status: 0,
                    ok: false,
                    error: Some(format!("build HTTP client: {err}")),
                };
            }
        };

        let auth_header = format!("vapid t={vapid_jwt}, k={}", self.vapid_public_b64url);
        let resp = client
            .post(url.as_str())
            .header("Authorization", auth_header)
            .header("Content-Encoding", "aes128gcm")
            .header("Content-Type", "application/octet-stream")
            .header("TTL", "86400")
            .header("Urgency", "high")
            .body(encrypted)
            .send()
            .await;

        match resp {
            Ok(r) => {
                let code = r.status().as_u16();
                if code == 404 || code == 410 {
                    // Subscription expired or revoked by the browser; prune it cleanly.
                    let _ = self.db.delete_push_subscription(&sub.endpoint).await;
                    warn!(host = %host, status = code, "pruned expired Web Push subscription");
                }
                let ok = r.status().is_success();
                let err_msg = if ok {
                    None
                } else {
                    Some(format!("push service returned HTTP {code}"))
                };
                PushDeliveryReport {
                    endpoint_host: host,
                    status: code,
                    ok,
                    error: err_msg,
                }
            }
            Err(err) => PushDeliveryReport {
                endpoint_host: host,
                status: 0,
                ok: false,
                error: Some(format!("push HTTP request failed: {err}")),
            },
        }
    }

    fn sign_vapid_jwt(&self, audience: &str) -> Result<String> {
        let header_b64 = URL_SAFE_NO_PAD.encode(r#"{"typ":"JWT","alg":"ES256"}"#);
        let exp = (now_ms() / 1000) + 12 * 3600;
        let sub = if self.public_url.starts_with("https://") {
            self.public_url.trim_end_matches('/').to_string()
        } else {
            "mailto:notifications@localhost.invalid".to_string()
        };
        let claims = serde_json::json!({
            "aud": audience,
            "exp": exp,
            "sub": sub,
        });
        let claims_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims)?);
        let signing_input = format!("{header_b64}.{claims_b64}");
        let sig = self
            .vapid_keypair
            .sign(&self.rng, signing_input.as_bytes())
            .map_err(|_| anyhow!("ECDSA sign VAPID JWT failed"))?;
        let sig_b64 = URL_SAFE_NO_PAD.encode(sig.as_ref());
        Ok(format!("{signing_input}.{sig_b64}"))
    }
}

pub fn normalize_preview_mode(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "sender_only" => "sender_only",
        "generic" => "generic",
        _ => "full",
    }
}

pub fn validate_push_endpoint(raw: &str) -> Result<Url> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_ENDPOINT_LEN {
        bail!("invalid push endpoint length");
    }
    let url = Url::parse(trimmed).context("invalid push endpoint URL")?;
    if url.scheme() != "https" {
        bail!("push endpoint must use https://");
    }
    if !url.username().is_empty() || url.password().is_some() {
        bail!("push endpoint must not contain credentials");
    }
    if let Some(port) = url.port()
        && port != 443
    {
        bail!("push endpoint must use standard HTTPS port 443");
    }
    match url.host() {
        Some(Host::Domain(domain)) => {
            let lower = domain.to_ascii_lowercase();
            if lower == "localhost"
                || lower.ends_with(".localhost")
                || lower.ends_with(".local")
                || lower.ends_with(".internal")
                || !lower.contains('.')
            {
                bail!("push endpoint must use a public domain name");
            }
        }
        _ => bail!("push endpoint must use a public domain name, not an IP literal"),
    }
    Ok(url)
}

fn validate_subscription_keys(p256dh_b64: &str, auth_b64: &str) -> Result<(Vec<u8>, Vec<u8>)> {
    let p256dh = decode_b64_flexible(p256dh_b64).context("decode p256dh key")?;
    if p256dh.len() != 65 || p256dh[0] != 0x04 {
        bail!("p256dh must be a 65-byte uncompressed P-256 public key");
    }
    let auth = decode_b64_flexible(auth_b64).context("decode auth secret")?;
    if auth.len() != 16 {
        bail!("auth secret must be 16 bytes");
    }
    Ok((p256dh, auth))
}

fn decode_b64_flexible(raw: &str) -> Result<Vec<u8>> {
    let trimmed = raw.trim().trim_end_matches('=');
    URL_SAFE_NO_PAD
        .decode(trimmed)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(trimmed))
        .context("invalid base64")
}

/// Encrypt a Web Push message according to RFC 8291 (`aes128gcm` content coding) and RFC 8188.
pub fn encrypt_web_push_payload(
    ua_p256dh_b64: &str,
    auth_secret_b64: &str,
    plaintext: &[u8],
    rng: &SystemRandom,
) -> Result<Vec<u8>> {
    let (ua_public, auth_secret) = validate_subscription_keys(ua_p256dh_b64, auth_secret_b64)?;

    let mut salt = [0u8; 16];
    rng.fill(&mut salt)
        .map_err(|_| anyhow!("generate RFC 8291 salt"))?;

    let ephemeral_priv = EphemeralPrivateKey::generate(&ECDH_P256, rng)
        .map_err(|_| anyhow!("generate ephemeral P-256 key"))?;
    let as_public = ephemeral_priv
        .compute_public_key()
        .map_err(|_| anyhow!("compute ephemeral public key"))?;
    let as_public_bytes = as_public.as_ref();
    if as_public_bytes.len() != 65 || as_public_bytes[0] != 0x04 {
        bail!("unexpected ephemeral P-256 public key length");
    }

    let peer_pub = UnparsedPublicKey::new(&ECDH_P256, &ua_public);
    let ecdh_secret = agree_ephemeral(ephemeral_priv, peer_pub, anyhow!("ECDH failed"), |k| {
        Ok(k.to_vec())
    })?;

    // RFC 8291 §3.3: IKM = HKDF-Expand(HKDF-Extract(auth_secret, ecdh_secret), "WebPush: info\0" || ua_pub || as_pub, 32)
    let prk_key = Hkdf::<Sha256>::new(Some(&auth_secret), &ecdh_secret);
    let mut key_info = Vec::with_capacity(14 + 65 + 65);
    key_info.extend_from_slice(b"WebPush: info\0");
    key_info.extend_from_slice(&ua_public);
    key_info.extend_from_slice(as_public_bytes);
    let mut ikm = [0u8; 32];
    prk_key
        .expand(&key_info, &mut ikm)
        .map_err(|_| anyhow!("HKDF expand IKM"))?;

    // RFC 8291 §3.4: CEK (16B) and NONCE (12B) from HKDF-Extract(salt, IKM)
    let prk = Hkdf::<Sha256>::new(Some(&salt), &ikm);
    let mut cek = [0u8; 16];
    prk.expand(b"Content-Encoding: aes128gcm\0", &mut cek)
        .map_err(|_| anyhow!("HKDF expand CEK"))?;
    let mut nonce_bytes = [0u8; 12];
    prk.expand(b"Content-Encoding: nonce\0", &mut nonce_bytes)
        .map_err(|_| anyhow!("HKDF expand NONCE"))?;

    // RFC 8188 §2: plaintext || 0x02 (final record delimiter)
    let mut record = Vec::with_capacity(plaintext.len() + 1 + 16);
    record.extend_from_slice(plaintext);
    record.push(0x02);

    let key = LessSafeKey::new(
        UnboundKey::new(&AES_128_GCM, &cek).map_err(|_| anyhow!("init AES-128-GCM key"))?,
    );
    let nonce = Nonce::assume_unique_for_key(nonce_bytes);
    key.seal_in_place_append_tag(nonce, Aad::empty(), &mut record)
        .map_err(|_| anyhow!("AES-128-GCM seal failed"))?;

    // RFC 8188 header: salt (16) || rs (4 BE) || idlen (1 = 65) || keyid (as_public, 65) || ciphertext
    let mut body = Vec::with_capacity(16 + 4 + 1 + 65 + record.len());
    body.extend_from_slice(&salt);
    body.extend_from_slice(&RECORD_SIZE.to_be_bytes());
    body.push(as_public_bytes.len() as u8);
    body.extend_from_slice(as_public_bytes);
    body.extend_from_slice(&record);
    Ok(body)
}

pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_public_ipv4(mapped);
            }
            is_public_ipv6(v6)
        }
    }
}

fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    if ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_multicast()
        || ip.is_unspecified()
    {
        return false;
    }
    // CGNAT 100.64.0.0/10 (includes Tailscale), 0.0.0.0/8, benchmarking 198.18.0.0/15, reserved >=240.
    if (a == 100 && (64..=127).contains(&b)) || a == 0 || (a == 198 && (b == 18 || b == 19)) || a >= 240
    {
        return false;
    }
    true
}

fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    let segs = ip.segments();
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    // Unique local fc00::/7, link-local fe80::/10, documentation 2001:db8::/32.
    if (segs[0] & 0xfe00) == 0xfc00
        || (segs[0] & 0xffc0) == 0xfe80
        || (segs[0] == 0x2001 && segs[1] == 0x0db8)
    {
        return false;
    }
    true
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED, UnparsedPublicKey as SigPublicKey};
    use tempfile::tempdir;

    #[test]
    fn rfc8291_aes128gcm_roundtrip_decrypts_to_exact_plaintext() {
        let rng = SystemRandom::new();
        let ua_priv = EphemeralPrivateKey::generate(&ECDH_P256, &rng).unwrap();
        let ua_pub = ua_priv.compute_public_key().unwrap();
        let mut auth_secret = [0u8; 16];
        rng.fill(&mut auth_secret).unwrap();

        let ua_pub_b64 = URL_SAFE_NO_PAD.encode(ua_pub.as_ref());
        let auth_b64 = URL_SAFE_NO_PAD.encode(auth_secret);
        let msg = br#"{"title":"Alice","body":"Hello Helium push!"}"#;

        let wire = encrypt_web_push_payload(&ua_pub_b64, &auth_b64, msg, &rng).unwrap();
        assert!(wire.len() > 86);

        // Parse RFC 8188 header and decrypt as the browser User-Agent.
        let salt = &wire[0..16];
        let rs = u32::from_be_bytes(wire[16..20].try_into().unwrap());
        assert_eq!(rs, 4096);
        let idlen = wire[20] as usize;
        assert_eq!(idlen, 65);
        let as_pub = &wire[21..21 + idlen];
        let mut ciphertext = wire[21 + idlen..].to_vec();

        let shared = agree_ephemeral(
            ua_priv,
            UnparsedPublicKey::new(&ECDH_P256, as_pub),
            anyhow!("ecdh"),
            |k| Ok(k.to_vec()),
        )
        .unwrap();

        let prk_key = Hkdf::<Sha256>::new(Some(&auth_secret), &shared);
        let mut info = Vec::new();
        info.extend_from_slice(b"WebPush: info\0");
        info.extend_from_slice(ua_pub.as_ref());
        info.extend_from_slice(as_pub);
        let mut ikm = [0u8; 32];
        prk_key.expand(&info, &mut ikm).unwrap();

        let prk = Hkdf::<Sha256>::new(Some(salt), &ikm);
        let mut cek = [0u8; 16];
        prk.expand(b"Content-Encoding: aes128gcm\0", &mut cek).unwrap();
        let mut nonce = [0u8; 12];
        prk.expand(b"Content-Encoding: nonce\0", &mut nonce).unwrap();

        let key = LessSafeKey::new(UnboundKey::new(&AES_128_GCM, &cek).unwrap());
        let pt = key
            .open_in_place(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut ciphertext)
            .unwrap();
        assert_eq!(*pt.last().unwrap(), 0x02);
        assert_eq!(&pt[..pt.len() - 1], msg);
    }

    #[tokio::test]
    async fn vapid_jwt_signature_verifies_with_exported_public_key() {
        let dir = tempdir().unwrap();
        let db = AppStore::open(&dir.path().join("app.db"), "test-key-0123456789abcdef")
            .await
            .unwrap();
        let push = PushService::new(db, "https://signal.example.com".into())
            .await
            .unwrap();
        let jwt = push.sign_vapid_jwt("https://push.helium.imput.net").unwrap();
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);
        let signing_input = format!("{}.{}", parts[0], parts[1]);
        let sig = URL_SAFE_NO_PAD.decode(parts[2]).unwrap();
        let pub_raw = URL_SAFE_NO_PAD.decode(push.vapid_public_key()).unwrap();
        assert_eq!(pub_raw.len(), 65);
        SigPublicKey::new(&ECDSA_P256_SHA256_FIXED, &pub_raw)
            .verify(signing_input.as_bytes(), &sig)
            .unwrap();
    }

    #[test]
    fn endpoint_and_ip_validation_blocks_ssrf_and_allows_real_push_servers() {
        assert!(validate_push_endpoint("https://fcm.googleapis.com/fcm/send/abc").is_ok());
        assert!(validate_push_endpoint("https://updates.push.services.mozilla.com/wpush/v2/xyz").is_ok());
        assert!(validate_push_endpoint("https://push.helium.imput.net/v1/send/123").is_ok());
        assert!(validate_push_endpoint("https://web.push.apple.com/QABCD").is_ok());

        assert!(validate_push_endpoint("http://fcm.googleapis.com/send").is_err());
        assert!(validate_push_endpoint("https://127.0.0.1/send").is_err());
        assert!(validate_push_endpoint("https://localhost/send").is_err());
        assert!(validate_push_endpoint("https://169.254.169.254/latest").is_err());
        let with_userinfo = format!("https://{}:{}@fcm.googleapis.com/send", "alice", "secret");
        assert!(validate_push_endpoint(&with_userinfo).is_err());
        assert!(validate_push_endpoint("https://fcm.googleapis.com:8443/send").is_err());

        assert!(!is_public_ip("127.0.0.1".parse().unwrap()));
        assert!(!is_public_ip("100.123.45.67".parse().unwrap())); // Tailscale CGNAT
        assert!(!is_public_ip("192.168.1.1".parse().unwrap()));
        assert!(!is_public_ip("::1".parse().unwrap()));
        assert!(!is_public_ip("fe80::1".parse().unwrap()));
        assert!(is_public_ip("142.250.185.78".parse().unwrap()));
    }
}
