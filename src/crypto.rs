use aes_gcm::{
    Aes256Gcm, Nonce,
    aead::{Aead, KeyInit, Payload},
};
use anyhow::{Context, Result, bail};
use hkdf::Hkdf;
use rand::RngCore;
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, ZeroizeOnDrop};

const BLOB_MAGIC: &[u8; 4] = b"SWB1";
const NONCE_LEN: usize = 12;

/// Domain-separated keys derived from the single user-supplied `DB_KEY`.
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
    pub fn derive(master_secret: &str) -> Self {
        let hk = Hkdf::<Sha256>::new(Some(b"signal-web-rs-master-salt-v1"), master_secret.as_bytes());

        let mut presage_raw = [0u8; 32];
        hk.expand(b"signal-web-rs:presage-db:v1", &mut presage_raw)
            .expect("32-byte HKDF expand");

        let mut app_raw = [0u8; 32];
        hk.expand(b"signal-web-rs:app-db:v1", &mut app_raw)
            .expect("32-byte HKDF expand");

        let mut attachment_key = [0u8; 32];
        hk.expand(b"signal-web-rs:attachments:v1", &mut attachment_key)
            .expect("32-byte HKDF expand");

        let presage_db_passphrase = hex::encode(presage_raw);
        let app_db_passphrase = hex::encode(app_raw);
        presage_raw.zeroize();
        app_raw.zeroize();

        Self {
            presage_db_passphrase,
            app_db_passphrase,
            attachment_key,
        }
    }

    pub fn presage_db_passphrase(&self) -> &str {
        &self.presage_db_passphrase
    }

    pub fn app_db_passphrase(&self) -> &str {
        &self.app_db_passphrase
    }

    /// Encrypt an attachment/avatar blob with AES-256-GCM bound to `aad` (e.g. attachment ID).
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

    /// Decrypt an attachment/avatar blob encrypted by [`Self::encrypt_blob`].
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
        let a = MasterKeys::derive("super-secret-master-key-for-testing");
        let b = MasterKeys::derive("super-secret-master-key-for-testing");
        let c = MasterKeys::derive("different-secret-master-key-for-testing");

        assert_eq!(a.presage_db_passphrase(), b.presage_db_passphrase());
        assert_eq!(a.app_db_passphrase(), b.app_db_passphrase());
        assert_ne!(a.presage_db_passphrase(), a.app_db_passphrase());
        assert_ne!(a.presage_db_passphrase(), c.presage_db_passphrase());
    }

    #[test]
    fn blob_encryption_roundtrip_and_aad_enforcement() {
        let keys = MasterKeys::derive("test-master-key-with-plenty-of-entropy");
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
