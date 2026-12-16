use std::io::Write;
use std::path::Path;

use aes_gcm::{
    Aes256Gcm, Nonce,
    aead::{Aead, KeyInit, Payload},
};
use anyhow::{Context, Result, bail};
use argon2::{Algorithm, Argon2, Params, Version};
use hkdf::Hkdf;
use rand::RngCore;
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, ZeroizeOnDrop};

const BLOB_MAGIC: &[u8; 4] = b"SWB1";
const NONCE_LEN: usize = 12;
const KDF_SALT_FILE: &str = ".kdf_salt";

/// Domain-separated keys derived from `DB_KEY` via Argon2id (with per-installation random salt) + HKDF-SHA256.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct MasterKeys {
    presage_db_passphrase: String,
    app_db_passphrase: String,
    attachment_key: [u8; 32],
}

impl std::fmt::Debug for MasterKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MasterKeys([REDACTED])")
    }
}

impl MasterKeys {
    /// Stretch `master_secret` with Argon2id using a persisted random 16-byte salt in `data_dir`,
    /// then derive independent subkeys via HKDF-SHA256.
    pub fn derive_in_dir(master_secret: &str, data_dir: &Path) -> Result<Self> {
        ensure_private_dir(data_dir)?;
        let salt_path = data_dir.join(KDF_SALT_FILE);
        let salt = if salt_path.exists() {
            let bytes = std::fs::read(&salt_path)
                .with_context(|| format!("read {}", salt_path.display()))?;
            if bytes.len() != 16 {
                bail!("corrupted KDF salt file at {}", salt_path.display());
            }
            let mut arr = [0u8; 16];
            arr.copy_from_slice(&bytes);
            arr
        } else {
            let mut arr = [0u8; 16];
            rand::rng().fill_bytes(&mut arr);
            write_private_file_atomic(&salt_path, &arr)?;
            arr
        };
        Self::derive_with_salt(master_secret, &salt)
    }

    pub fn derive_with_salt(master_secret: &str, salt: &[u8; 16]) -> Result<Self> {
        // 19 MiB, 2 iterations, 1 lane (OWASP Argon2id baseline; runs once at process startup).
        let params = Params::new(19 * 1024, 2, 1, Some(32))
            .map_err(|e| anyhow::anyhow!("argon2 params: {e}"))?;
        let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
        let mut stretched = [0u8; 32];
        argon2
            .hash_password_into(master_secret.as_bytes(), salt, &mut stretched)
            .map_err(|e| anyhow::anyhow!("argon2 KDF failed: {e}"))?;

        let hk = Hkdf::<Sha256>::new(Some(salt), &stretched);
        stretched.zeroize();

        let mut presage_raw = [0u8; 32];
        hk.expand(b"signal-web-rs:presage-db:v2", &mut presage_raw)
            .expect("32-byte HKDF expand");

        let mut app_raw = [0u8; 32];
        hk.expand(b"signal-web-rs:app-db:v2", &mut app_raw)
            .expect("32-byte HKDF expand");

        let mut attachment_key = [0u8; 32];
        hk.expand(b"signal-web-rs:attachments:v2", &mut attachment_key)
            .expect("32-byte HKDF expand");

        let presage_db_passphrase = hex::encode(presage_raw);
        let app_db_passphrase = hex::encode(app_raw);
        presage_raw.zeroize();
        app_raw.zeroize();

        Ok(Self {
            presage_db_passphrase,
            app_db_passphrase,
            attachment_key,
        })
    }

    pub fn presage_db_passphrase(&self) -> &str {
        &self.presage_db_passphrase
    }

    pub fn app_db_passphrase(&self) -> &str {
        &self.app_db_passphrase
    }

    /// Encrypt an attachment blob with AES-256-GCM bound to `aad` (attachment ID).
    pub fn encrypt_blob(&self, aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>> {
        let cipher = Aes256Gcm::new_from_slice(&self.attachment_key)
            .context("init AES-256-GCM cipher")?;
        let mut nonce_bytes = [0u8; NONCE_LEN];
        rand::rng().fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from(nonce_bytes);

        let ciphertext = cipher
            .encrypt(
                &nonce,
                Payload {
                    msg: plaintext,
                    aad,
                },
            )
            .map_err(|_| anyhow::anyhow!("failed to encrypt media blob"))?;

        let mut out = Vec::with_capacity(BLOB_MAGIC.len() + NONCE_LEN + ciphertext.len());
        out.extend_from_slice(BLOB_MAGIC);
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&ciphertext);
        Ok(out)
    }

    /// Decrypt an attachment blob encrypted by [`Self::encrypt_blob`].
    pub fn decrypt_blob(&self, aad: &[u8], encrypted: &[u8]) -> Result<Vec<u8>> {
        if encrypted.len() < BLOB_MAGIC.len() + NONCE_LEN + 16 {
            bail!("encrypted media blob is truncated");
        }
        if &encrypted[..BLOB_MAGIC.len()] != BLOB_MAGIC {
            bail!("encrypted media blob has invalid header");
        }
        let nonce_start = BLOB_MAGIC.len();
        let ct_start = nonce_start + NONCE_LEN;
        let nonce_arr: [u8; NONCE_LEN] = encrypted[nonce_start..ct_start]
            .try_into()
            .context("invalid media blob nonce length")?;
        let nonce = Nonce::from(nonce_arr);
        let cipher = Aes256Gcm::new_from_slice(&self.attachment_key)
            .context("init AES-256-GCM cipher")?;

        cipher
            .decrypt(
                &nonce,
                Payload {
                    msg: &encrypted[ct_start..],
                    aad,
                },
            )
            .map_err(|_| anyhow::anyhow!("media blob authentication failed"))
    }
}

pub fn ensure_private_dir(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path)
        .with_context(|| format!("create directory {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

/// Write `bytes` atomically to `path` with mode `0600` on Unix.
pub fn write_private_file_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    ensure_private_dir(parent)?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".tmp-")
        .tempfile_in(parent)
        .with_context(|| format!("create temp file in {}", parent.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)
        .map_err(|e| anyhow::anyhow!("persist {}: {}", path.display(), e.error))?;
    Ok(())
}

pub fn sha256_hex(input: &[u8]) -> String {
    hex::encode(Sha256::digest(input))
}

pub fn random_token_b64(bytes: usize) -> String {
    use base64::Engine;
    let mut buf = vec![0u8; bytes];
    rand::rng().fill_bytes(&mut buf);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subkeys_are_distinct_and_deterministic() {
        let salt = [0x11u8; 16];
        let a = MasterKeys::derive_with_salt("super-secret-master-key-for-testing", &salt).unwrap();
        let b = MasterKeys::derive_with_salt("super-secret-master-key-for-testing", &salt).unwrap();
        let c = MasterKeys::derive_with_salt("different-secret-master-key-for-testing", &salt).unwrap();

        assert_eq!(a.presage_db_passphrase(), b.presage_db_passphrase());
        assert_eq!(a.app_db_passphrase(), b.app_db_passphrase());
        assert_ne!(a.presage_db_passphrase(), a.app_db_passphrase());
        assert_ne!(a.presage_db_passphrase(), c.presage_db_passphrase());
    }

    #[test]
    fn blob_encryption_roundtrip_and_aad_enforcement() {
        let dir = tempfile::tempdir().unwrap();
        let keys = MasterKeys::derive_in_dir("test-master-key-with-plenty-of-entropy", dir.path()).unwrap();
        let plaintext = b"hello encrypted signal attachment bytes";
        let aad = b"att-uuid-1234";

        let ct = keys.encrypt_blob(aad, plaintext).unwrap();
        assert_ne!(&ct[16..], plaintext);

        let pt = keys.decrypt_blob(aad, &ct).unwrap();
        assert_eq!(pt, plaintext);

        // Wrong AAD fails authentication
        assert!(keys.decrypt_blob(b"wrong-att-id", &ct).is_err());

        // Tampered ciphertext fails authentication
        let mut tampered = ct.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        assert!(keys.decrypt_blob(aad, &tampered).is_err());
    }
}
