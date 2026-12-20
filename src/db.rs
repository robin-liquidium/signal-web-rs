use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{
    Row, SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
};

use crate::crypto::ensure_private_dir;

const SESSION_TOUCH_INTERVAL_MS: i64 = 5 * 60 * 1000; // 5 minutes
const SESSION_ABS_MAX_MS: i64 = 90 * 24 * 60 * 60 * 1000; // 90 days absolute cap
const FTS_MARK_START: char = '\u{0002}';
const FTS_MARK_END: char = '\u{0003}';

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversationRecord {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub phone_number: Option<String>,
    pub username: Option<String>,
    pub avatar_path: Option<String>,
    pub avatar_color: Option<String>,
    #[serde(skip_serializing, default)]
    pub group_master_key_hex: Option<String>,
    #[serde(skip_serializing, default)]
    pub group_v2_id_hex: Option<String>,
    pub archived: bool,
    pub pinned_order: Option<i64>,
    pub muted_until_ms: Option<i64>,
    pub marked_unread: bool,
    pub unread_count: i64,
    pub expire_timer_seconds: i64,
    pub blocked: bool,
    pub last_message_ts: Option<i64>,
    pub last_message_preview: Option<String>,
    pub last_message_sender: Option<String>,
    pub member_count: Option<i64>,
    pub members_json: Option<String>,
    pub updated_at: i64,
}

#[derive(Debug, Clone)]
pub struct ContactRecord {
    pub aci: String,
    pub pni: Option<String>,
    pub phone_number: Option<String>,
    pub username: Option<String>,
    pub display_name: String,
    pub profile_key_b64: Option<String>,
    pub avatar_path: Option<String>,
    pub blocked: bool,
    pub updated_at: i64,
}

/// Public DTO returned by `/api/contacts` (omits profile key material).
#[derive(Debug, Clone, Serialize)]
pub struct ContactPublicView {
    pub aci: String,
    pub pni: Option<String>,
    pub phone_number: Option<String>,
    pub username: Option<String>,
    pub display_name: String,
    pub blocked: bool,
}

impl From<ContactRecord> for ContactPublicView {
    fn from(c: ContactRecord) -> Self {
        Self {
            aci: c.aci,
            pni: c.pni,
            phone_number: c.phone_number,
            username: c.username,
            display_name: c.display_name,
            blocked: c.blocked,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReactionView {
    pub author_aci: String,
    pub emoji: String,
    pub sent_timestamp_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttachmentView {
    pub id: String,
    pub message_id: String,
    pub conversation_id: String,
    pub content_type: String,
    pub file_name: Option<String>,
    pub caption: Option<String>,
    pub size_bytes: Option<i64>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub is_voice_note: bool,
    pub is_gif: bool,
    pub blur_hash: Option<String>,
    pub downloaded: bool,
    pub download_error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct AttachmentRow {
    pub view: AttachmentView,
    pub pointer_json: Option<String>,
    pub local_blob_path: Option<String>,
    pub parent_deleted: bool,
    pub parent_expired: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessageView {
    pub id: String,
    pub conversation_id: String,
    pub sender_aci: String,
    pub sender_name: Option<String>,
    pub timestamp_ms: i64,
    pub received_at_ms: i64,
    pub is_outgoing: bool,
    pub body: Option<String>,
    pub quote_timestamp_ms: Option<i64>,
    pub quote_author_aci: Option<String>,
    pub quote_text: Option<String>,
    pub delivery_status: String,
    pub edited: bool,
    pub deleted: bool,
    pub expires_in_seconds: Option<i64>,
    pub expire_start_ms: Option<i64>,
    pub message_kind: String,
    pub reactions: Vec<ReactionView>,
    pub attachments: Vec<AttachmentView>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SearchSegment {
    pub text: String,
    pub matched: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    pub message_id: String,
    pub conversation_id: String,
    pub conversation_title: String,
    pub sender_name: Option<String>,
    pub timestamp_ms: i64,
    pub segments: Vec<SearchSegment>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushSubscriptionRecord {
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
    pub preview_mode: String,
    pub user_agent: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone)]
pub struct NewMessage {
    pub id: String,
    pub conversation_id: String,
    pub sender_aci: String,
    pub sender_name: Option<String>,
    pub timestamp_ms: i64,
    pub received_at_ms: i64,
    pub is_outgoing: bool,
    pub body: Option<String>,
    pub quote_timestamp_ms: Option<i64>,
    pub quote_author_aci: Option<String>,
    pub quote_text: Option<String>,
    pub delivery_status: String,
    pub edited: bool,
    pub deleted: bool,
    pub expires_in_seconds: Option<i64>,
    pub expire_start_ms: Option<i64>,
    pub message_kind: String,
}

#[derive(Debug, Clone)]
pub struct NewAttachment {
    pub id: String,
    pub message_id: String,
    pub conversation_id: String,
    pub content_type: String,
    pub file_name: Option<String>,
    pub caption: Option<String>,
    pub size_bytes: Option<i64>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub is_voice_note: bool,
    pub is_gif: bool,
    pub blur_hash: Option<String>,
    pub pointer_json: Option<String>,
    pub local_blob_path: Option<String>,
    pub downloaded: bool,
}

pub type ImportedReaction = (String, String, i64);
pub type ImportRecord = (NewMessage, Vec<NewAttachment>, Vec<ImportedReaction>);

#[derive(Debug, Clone)]
pub struct AppStore {
    pool: SqlitePool,
}

/// Deterministic opaque conversation ID for a GroupV2 master key (never exposes raw key in URLs/logs).
pub fn group_conversation_id(master_key: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"signal-web-rs:group-id:v1:");
    hasher.update(master_key);
    let digest = hasher.finalize();
    format!("group:{}", hex::encode(&digest[..16]))
}

/// Deterministic attachment ID per `(message_id, index)` so redelivery/reimport never creates duplicates.
pub fn deterministic_attachment_id(message_id: &str, index: usize) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"signal-web-rs:att-id:v1:");
    hasher.update(message_id.as_bytes());
    hasher.update(b":");
    hasher.update((index as u64).to_be_bytes());
    let digest = hasher.finalize();
    hex::encode(&digest[..16])
}

pub fn make_message_id(conversation_id: &str, sender_aci: &str, timestamp_ms: i64) -> String {
    format!("{conversation_id}:{sender_aci}:{timestamp_ms}")
}

pub fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

impl AppStore {
    pub async fn open(path: &Path, passphrase: &str) -> Result<Self> {
        if let Some(parent) = path.parent() {
            ensure_private_dir(parent)?;
        }
        let escaped = passphrase.replace('\'', "''");
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .foreign_keys(true)
            .pragma("key", format!("'{escaped}'"))
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Full)
            .busy_timeout(Duration::from_secs(30));

        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options)
            .await
            .context("open encrypted app.db (check DB_KEY)")?;

        sqlx::query("SELECT count(*) FROM sqlite_master")
            .fetch_one(&pool)
            .await
            .context("verify SQLCipher key for app.db (wrong DB_KEY?)")?;

        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .context("run app.db migrations")?;

        Ok(Self { pool })
    }

    pub async fn close(&self) {
        self.pool.close().await;
    }

    // --- KV ---

    pub async fn kv_get(&self, key: &str) -> Result<Option<String>> {
        let row = sqlx::query("SELECT value FROM kv WHERE key = ?1")
            .bind(key)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(|r| r.get::<String, _>(0)))
    }

    pub async fn kv_set(&self, key: &str, value: &str) -> Result<()> {
        sqlx::query(
            "INSERT INTO kv (key, value, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
        )
        .bind(key)
        .bind(value)
        .bind(now_ms())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Atomically update the stored password hash and revoke all browser sessions when rotating.
    pub async fn rotate_password_hash_and_revoke_sessions(
        &self,
        key: &str,
        hash: &str,
        revoke_sessions: bool,
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO kv (key, value, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
        )
        .bind(key)
        .bind(hash)
        .bind(now_ms())
        .execute(&mut *tx)
        .await?;
        if revoke_sessions {
            sqlx::query("DELETE FROM sessions").execute(&mut *tx).await?;
            sqlx::query("DELETE FROM push_subscriptions")
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    // --- Sessions ---

    pub async fn create_session(
        &self,
        token_hash: &str,
        expires_at: i64,
        user_agent: Option<&str>,
        ip_addr: Option<&str>,
    ) -> Result<()> {
        let now = now_ms();
        sqlx::query(
            "INSERT INTO sessions (token_hash, created_at, expires_at, last_seen_at, user_agent, ip_addr)
             VALUES (?1, ?2, ?3, ?2, ?4, ?5)",
        )
        .bind(token_hash)
        .bind(now)
        .bind(expires_at)
        .bind(user_agent)
        .bind(ip_addr)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Validate a session without writing on every request (throttles `last_seen_at` to every 5 min)
    /// and enforces a 90-day absolute lifetime cap.
    pub async fn validate_session(&self, token_hash: &str, rolling_extend_to_ms: i64) -> Result<bool> {
        let now = now_ms();
        let row = sqlx::query(
            "SELECT created_at, expires_at, last_seen_at FROM sessions WHERE token_hash = ?1",
        )
        .bind(token_hash)
        .fetch_optional(&self.pool)
        .await?;

        let Some(r) = row else {
            return Ok(false);
        };
        let created_at: i64 = r.get(0);
        let expires_at: i64 = r.get(1);
        let last_seen_at: i64 = r.get(2);
        let abs_deadline = created_at.saturating_add(SESSION_ABS_MAX_MS);

        if expires_at <= now || now >= abs_deadline {
            let _ = self.delete_session(token_hash).await;
            return Ok(false);
        }

        if now.saturating_sub(last_seen_at) >= SESSION_TOUCH_INTERVAL_MS {
            let capped_expiry = rolling_extend_to_ms.min(abs_deadline);
            let _ = sqlx::query(
                "UPDATE sessions SET last_seen_at = ?2, expires_at = ?3 WHERE token_hash = ?1",
            )
            .bind(token_hash)
            .bind(now)
            .bind(capped_expiry)
            .execute(&self.pool)
            .await;
        }
        Ok(true)
    }

    pub async fn delete_session(&self, token_hash: &str) -> Result<()> {
        sqlx::query("DELETE FROM sessions WHERE token_hash = ?1")
            .bind(token_hash)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn delete_all_sessions(&self) -> Result<()> {
        sqlx::query("DELETE FROM sessions")
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn purge_expired_sessions(&self) -> Result<()> {
        sqlx::query("DELETE FROM sessions WHERE expires_at <= ?1")
            .bind(now_ms())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    // --- Contacts ---

    pub async fn upsert_contact(&self, contact: &ContactRecord) -> Result<()> {
        self.upsert_contact_inner(contact, false).await
    }

    /// Authoritative contact sync: replaces mutable phone/username fields so reassigned
    /// numbers or cleared usernames do not remain bound to a former owner.
    pub async fn upsert_contact_authoritative(&self, contact: &ContactRecord) -> Result<()> {
        self.upsert_contact_inner(contact, true).await
    }

    async fn upsert_contact_inner(&self, contact: &ContactRecord, authoritative: bool) -> Result<()> {
        let sql = if authoritative {
            "INSERT INTO contacts (aci, pni, phone_number, username, display_name, profile_key_b64, avatar_path, blocked, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(aci) DO UPDATE SET
               pni = COALESCE(excluded.pni, contacts.pni),
               phone_number = excluded.phone_number,
               username = excluded.username,
               display_name = CASE WHEN excluded.display_name != '' THEN excluded.display_name ELSE contacts.display_name END,
               profile_key_b64 = COALESCE(excluded.profile_key_b64, contacts.profile_key_b64),
               avatar_path = COALESCE(excluded.avatar_path, contacts.avatar_path),
               blocked = MAX(contacts.blocked, excluded.blocked),
               updated_at = excluded.updated_at"
        } else {
            "INSERT INTO contacts (aci, pni, phone_number, username, display_name, profile_key_b64, avatar_path, blocked, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(aci) DO UPDATE SET
               pni = COALESCE(excluded.pni, contacts.pni),
               phone_number = COALESCE(excluded.phone_number, contacts.phone_number),
               username = COALESCE(excluded.username, contacts.username),
               display_name = CASE WHEN excluded.display_name != '' THEN excluded.display_name ELSE contacts.display_name END,
               profile_key_b64 = COALESCE(excluded.profile_key_b64, contacts.profile_key_b64),
               avatar_path = COALESCE(excluded.avatar_path, contacts.avatar_path),
               blocked = MAX(contacts.blocked, excluded.blocked),
               updated_at = excluded.updated_at"
        };
        sqlx::query(sql)
            .bind(&contact.aci)
            .bind(&contact.pni)
            .bind(&contact.phone_number)
            .bind(&contact.username)
            .bind(&contact.display_name)
            .bind(&contact.profile_key_b64)
            .bind(&contact.avatar_path)
            .bind(if contact.blocked { 1i64 } else { 0i64 })
            .bind(contact.updated_at)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn list_contacts(&self) -> Result<Vec<ContactRecord>> {
        let rows = sqlx::query(
            "SELECT aci, pni, phone_number, username, display_name, profile_key_b64, avatar_path, blocked, updated_at
             FROM contacts ORDER BY LOWER(display_name) ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| ContactRecord {
                aci: r.get(0),
                pni: r.get(1),
                phone_number: r.get(2),
                username: r.get(3),
                display_name: r.get(4),
                profile_key_b64: r.get(5),
                avatar_path: r.get(6),
                blocked: r.get::<i64, _>(7) != 0,
                updated_at: r.get(8),
            })
            .collect())
    }

    pub async fn contact_display_name(&self, aci: &str) -> Result<Option<String>> {
        let row = sqlx::query("SELECT display_name FROM contacts WHERE aci = ?1")
            .bind(aci)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row
            .map(|r| r.get::<String, _>(0))
            .filter(|s| !s.is_empty()))
    }

    pub async fn get_contact_profile_key(&self, aci: &str) -> Result<Option<String>> {
        let row = sqlx::query("SELECT profile_key_b64 FROM contacts WHERE aci = ?1")
            .bind(aci)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row
            .and_then(|r| r.get::<Option<String>, _>(0))
            .filter(|s| !s.is_empty()))
    }

    // --- Conversations ---

    /// Upsert conversation metadata while preserving local `archived` / `blocked` when syncing.
    pub async fn upsert_conversation(&self, conv: &ConversationRecord, preserve_local_flags: bool) -> Result<()> {
        if preserve_local_flags {
            sqlx::query(
                "INSERT INTO conversations (
                   id, kind, title, phone_number, username, avatar_path, avatar_color,
                   group_master_key_hex, group_v2_id_hex,
                   archived, pinned_order, muted_until_ms, marked_unread, unread_count,
                   expire_timer_seconds, blocked, last_message_ts, last_message_preview,
                   last_message_sender, member_count, members_json, updated_at
                 ) VALUES (
                   ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                   ?8, ?9,
                   ?10, ?11, ?12, ?13, ?14,
                   ?15, ?16, ?17, ?18,
                   ?19, ?20, ?21, ?22
                 )
                 ON CONFLICT(id) DO UPDATE SET
                   title = CASE WHEN excluded.title != '' THEN excluded.title ELSE conversations.title END,
                   phone_number = COALESCE(excluded.phone_number, conversations.phone_number),
                   username = COALESCE(excluded.username, conversations.username),
                   avatar_path = COALESCE(excluded.avatar_path, conversations.avatar_path),
                   avatar_color = COALESCE(excluded.avatar_color, conversations.avatar_color),
                   group_master_key_hex = COALESCE(excluded.group_master_key_hex, conversations.group_master_key_hex),
                   group_v2_id_hex = COALESCE(excluded.group_v2_id_hex, conversations.group_v2_id_hex),
                   expire_timer_seconds = excluded.expire_timer_seconds,
                   member_count = COALESCE(excluded.member_count, conversations.member_count),
                   members_json = COALESCE(excluded.members_json, conversations.members_json),
                   updated_at = excluded.updated_at",
            )
            .bind(&conv.id)
            .bind(&conv.kind)
            .bind(&conv.title)
            .bind(&conv.phone_number)
            .bind(&conv.username)
            .bind(&conv.avatar_path)
            .bind(&conv.avatar_color)
            .bind(&conv.group_master_key_hex)
            .bind(&conv.group_v2_id_hex)
            .bind(if conv.archived { 1i64 } else { 0i64 })
            .bind(conv.pinned_order)
            .bind(conv.muted_until_ms)
            .bind(if conv.marked_unread { 1i64 } else { 0i64 })
            .bind(conv.unread_count)
            .bind(conv.expire_timer_seconds)
            .bind(if conv.blocked { 1i64 } else { 0i64 })
            .bind(conv.last_message_ts)
            .bind(&conv.last_message_preview)
            .bind(&conv.last_message_sender)
            .bind(conv.member_count)
            .bind(&conv.members_json)
            .bind(conv.updated_at)
            .execute(&self.pool)
            .await?;
        } else {
            sqlx::query(
                "INSERT INTO conversations (
                   id, kind, title, phone_number, username, avatar_path, avatar_color,
                   group_master_key_hex, group_v2_id_hex,
                   archived, pinned_order, muted_until_ms, marked_unread, unread_count,
                   expire_timer_seconds, blocked, last_message_ts, last_message_preview,
                   last_message_sender, member_count, members_json, updated_at
                 ) VALUES (
                   ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                   ?8, ?9,
                   ?10, ?11, ?12, ?13, ?14,
                   ?15, ?16, ?17, ?18,
                   ?19, ?20, ?21, ?22
                 )
                 ON CONFLICT(id) DO UPDATE SET
                   title = CASE WHEN excluded.title != '' THEN excluded.title ELSE conversations.title END,
                   phone_number = COALESCE(excluded.phone_number, conversations.phone_number),
                   username = COALESCE(excluded.username, conversations.username),
                   avatar_path = COALESCE(excluded.avatar_path, conversations.avatar_path),
                   avatar_color = COALESCE(excluded.avatar_color, conversations.avatar_color),
                   group_master_key_hex = COALESCE(excluded.group_master_key_hex, conversations.group_master_key_hex),
                   group_v2_id_hex = COALESCE(excluded.group_v2_id_hex, conversations.group_v2_id_hex),
                   archived = excluded.archived,
                   pinned_order = COALESCE(excluded.pinned_order, conversations.pinned_order),
                   muted_until_ms = COALESCE(excluded.muted_until_ms, conversations.muted_until_ms),
                   expire_timer_seconds = excluded.expire_timer_seconds,
                   blocked = excluded.blocked,
                   member_count = COALESCE(excluded.member_count, conversations.member_count),
                   members_json = COALESCE(excluded.members_json, conversations.members_json),
                   updated_at = excluded.updated_at",
            )
            .bind(&conv.id)
            .bind(&conv.kind)
            .bind(&conv.title)
            .bind(&conv.phone_number)
            .bind(&conv.username)
            .bind(&conv.avatar_path)
            .bind(&conv.avatar_color)
            .bind(&conv.group_master_key_hex)
            .bind(&conv.group_v2_id_hex)
            .bind(if conv.archived { 1i64 } else { 0i64 })
            .bind(conv.pinned_order)
            .bind(conv.muted_until_ms)
            .bind(if conv.marked_unread { 1i64 } else { 0i64 })
            .bind(conv.unread_count)
            .bind(conv.expire_timer_seconds)
            .bind(if conv.blocked { 1i64 } else { 0i64 })
            .bind(conv.last_message_ts)
            .bind(&conv.last_message_preview)
            .bind(&conv.last_message_sender)
            .bind(conv.member_count)
            .bind(&conv.members_json)
            .bind(conv.updated_at)
            .execute(&self.pool)
            .await?;
        }
        Ok(())
    }

    pub async fn get_conversation(&self, id: &str) -> Result<Option<ConversationRecord>> {
        let row = sqlx::query(
            "SELECT id, kind, title, phone_number, username, avatar_path, avatar_color,
                    group_master_key_hex, group_v2_id_hex,
                    archived, pinned_order, muted_until_ms, marked_unread, unread_count,
                    expire_timer_seconds, blocked, last_message_ts, last_message_preview,
                    last_message_sender, member_count, members_json, updated_at
             FROM conversations WHERE id = ?1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(row_to_conversation))
    }

    pub async fn get_group_master_key(&self, conversation_id: &str) -> Result<Option<[u8; 32]>> {
        let row = sqlx::query("SELECT group_master_key_hex FROM conversations WHERE id = ?1")
            .bind(conversation_id)
            .fetch_optional(&self.pool)
            .await?;
        let Some(hex_str) = row.and_then(|r| r.get::<Option<String>, _>(0)) else {
            return Ok(None);
        };
        let bytes = hex::decode(hex_str).context("decode stored group master key")?;
        let arr: [u8; 32] = bytes
            .try_into()
            .map_err(|_| anyhow::anyhow!("stored group master key has invalid length"))?;
        Ok(Some(arr))
    }

    pub async fn find_conversation_by_group_v2_id(&self, group_v2_id_hex: &str) -> Result<Option<String>> {
        let row = sqlx::query("SELECT id FROM conversations WHERE group_v2_id_hex = ?1 LIMIT 1")
            .bind(group_v2_id_hex)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(|r| r.get::<String, _>(0)))
    }

    pub async fn list_conversations(&self) -> Result<Vec<ConversationRecord>> {
        let rows = sqlx::query(
            "SELECT id, kind, title, phone_number, username, avatar_path, avatar_color,
                    group_master_key_hex, group_v2_id_hex,
                    archived, pinned_order, muted_until_ms, marked_unread, unread_count,
                    expire_timer_seconds, blocked, last_message_ts, last_message_preview,
                    last_message_sender, member_count, members_json, updated_at
             FROM conversations
             ORDER BY archived ASC,
                      CASE WHEN pinned_order IS NULL THEN 1 ELSE 0 END ASC,
                      pinned_order ASC,
                      COALESCE(last_message_ts, 0) DESC,
                      LOWER(title) ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(row_to_conversation).collect())
    }

    pub async fn update_conversation_flags(
        &self,
        id: &str,
        archived: Option<bool>,
        pinned_order: Option<Option<i64>>,
        muted_until_ms: Option<Option<i64>>,
    ) -> Result<Option<ConversationRecord>> {
        if let Some(archived) = archived {
            sqlx::query("UPDATE conversations SET archived = ?2, updated_at = ?3 WHERE id = ?1")
                .bind(id)
                .bind(if archived { 1i64 } else { 0i64 })
                .bind(now_ms())
                .execute(&self.pool)
                .await?;
        }
        if let Some(pinned) = pinned_order {
            sqlx::query("UPDATE conversations SET pinned_order = ?2, updated_at = ?3 WHERE id = ?1")
                .bind(id)
                .bind(pinned)
                .bind(now_ms())
                .execute(&self.pool)
                .await?;
        }
        if let Some(muted) = muted_until_ms {
            sqlx::query("UPDATE conversations SET muted_until_ms = ?2, updated_at = ?3 WHERE id = ?1")
                .bind(id)
                .bind(muted)
                .bind(now_ms())
                .execute(&self.pool)
                .await?;
        }
        self.get_conversation(id).await
    }

    pub async fn mark_conversation_read(&self, id: &str) -> Result<()> {
        let now = now_ms();
        sqlx::query(
            "UPDATE conversations SET unread_count = 0, marked_unread = 0, updated_at = ?2 WHERE id = ?1",
        )
        .bind(id)
        .bind(now)
        .execute(&self.pool)
        .await?;
        // Start disappearing timers on incoming messages once read.
        sqlx::query(
            "UPDATE messages SET expire_start_ms = ?2
             WHERE conversation_id = ?1 AND is_outgoing = 0
               AND expires_in_seconds IS NOT NULL AND expires_in_seconds > 0
               AND expire_start_ms IS NULL",
        )
        .bind(id)
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn increment_unread(&self, id: &str) -> Result<()> {
        sqlx::query(
            "UPDATE conversations SET unread_count = unread_count + 1, updated_at = ?2 WHERE id = ?1",
        )
        .bind(id)
        .bind(now_ms())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn refresh_conversation_preview(&self, conversation_id: &str) -> Result<()> {
        let now = now_ms();
        let row = sqlx::query(
            "SELECT timestamp_ms, body, sender_name, deleted, message_kind,
                    (SELECT COUNT(*) FROM attachments a WHERE a.message_id = messages.id) as att_count
             FROM messages
             WHERE conversation_id = ?1
               AND (expires_in_seconds IS NULL OR expires_in_seconds <= 0 OR expire_start_ms IS NULL OR (expire_start_ms + expires_in_seconds * 1000) > ?2)
             ORDER BY timestamp_ms DESC
             LIMIT 1",
        )
        .bind(conversation_id)
        .bind(now)
        .fetch_optional(&self.pool)
        .await?;

        if let Some(r) = row {
            let ts: i64 = r.get(0);
            let body: Option<String> = r.get(1);
            let sender: Option<String> = r.get(2);
            let deleted: i64 = r.get(3);
            let kind: String = r.get(4);
            let att_count: i64 = r.get(5);
            let preview = if deleted != 0 {
                "Message deleted".to_string()
            } else if kind == "view_once" {
                "View-once media".to_string()
            } else if let Some(b) = body.filter(|s| !s.trim().is_empty()) {
                b.chars().take(120).collect()
            } else if kind == "sticker" {
                "Sticker".to_string()
            } else if att_count > 0 {
                if att_count == 1 {
                    "Attachment".to_string()
                } else {
                    format!("{att_count} attachments")
                }
            } else {
                String::new()
            };

            sqlx::query(
                "UPDATE conversations
                 SET last_message_ts = ?2, last_message_preview = ?3, last_message_sender = ?4, updated_at = ?5
                 WHERE id = ?1",
            )
            .bind(conversation_id)
            .bind(ts)
            .bind(preview)
            .bind(sender)
            .bind(now)
            .execute(&self.pool)
            .await?;
        } else {
            sqlx::query(
                "UPDATE conversations
                 SET last_message_ts = NULL, last_message_preview = NULL, last_message_sender = NULL, updated_at = ?2
                 WHERE id = ?1",
            )
            .bind(conversation_id)
            .bind(now)
            .execute(&self.pool)
            .await?;
        }
        Ok(())
    }

    // --- Messages ---

    /// Returns `true` if a new row was inserted (false if it already existed / redelivered).
    pub async fn insert_message(&self, msg: &NewMessage, attachments: &[NewAttachment]) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let inserted = insert_message_in_tx(&mut tx, msg, attachments).await?;
        tx.commit().await?;
        Ok(inserted)
    }

    /// Batched transactional write used by the Link-and-Sync history importer (fast & atomic per batch).
    pub async fn insert_import_batch(&self, items: &[ImportRecord]) -> Result<()> {
        if items.is_empty() {
            return Ok(());
        }
        let mut tx = self.pool.begin().await?;
        for (msg, atts, reactions) in items {
            insert_message_in_tx(&mut tx, msg, atts).await?;
            for (author_aci, emoji, sent_ts) in reactions {
                sqlx::query(
                    "INSERT INTO reactions (message_id, author_aci, emoji, sent_timestamp_ms)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(message_id, author_aci) DO UPDATE SET
                       emoji = excluded.emoji,
                       sent_timestamp_ms = excluded.sent_timestamp_ms",
                )
                .bind(&msg.id)
                .bind(author_aci)
                .bind(emoji)
                .bind(*sent_ts)
                .execute(&mut *tx)
                .await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn get_message(&self, message_id: &str) -> Result<Option<MessageView>> {
        let now = now_ms();
        let row = sqlx::query(
            "SELECT id, conversation_id, sender_aci, sender_name, timestamp_ms, received_at_ms,
                    is_outgoing, body, quote_timestamp_ms, quote_author_aci, quote_text,
                    delivery_status, edited, deleted, expires_in_seconds, expire_start_ms, message_kind
             FROM messages
             WHERE id = ?1
               AND (expires_in_seconds IS NULL OR expires_in_seconds <= 0 OR expire_start_ms IS NULL OR (expire_start_ms + expires_in_seconds * 1000) > ?2)",
        )
        .bind(message_id)
        .bind(now)
        .fetch_optional(&self.pool)
        .await?;

        let Some(row) = row else {
            return Ok(None);
        };
        let mut msgs = vec![row_to_message(row)];
        self.hydrate_messages(&mut msgs).await?;
        Ok(msgs.pop())
    }

    pub async fn find_conversation_for_sender_ts(
        &self,
        sender_aci: &str,
        timestamp_ms: i64,
    ) -> Result<Option<String>> {
        let row = sqlx::query(
            "SELECT conversation_id FROM messages WHERE sender_aci = ?1 AND timestamp_ms = ?2 LIMIT 1",
        )
        .bind(sender_aci)
        .bind(timestamp_ms)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| r.get::<String, _>(0)))
    }

    pub async fn list_messages(
        &self,
        conversation_id: &str,
        before_ts: Option<i64>,
        limit: i64,
    ) -> Result<Vec<MessageView>> {
        let limit = limit.clamp(1, 200);
        let now = now_ms();
        let rows = if let Some(before) = before_ts {
            sqlx::query(
                "SELECT id, conversation_id, sender_aci, sender_name, timestamp_ms, received_at_ms,
                        is_outgoing, body, quote_timestamp_ms, quote_author_aci, quote_text,
                        delivery_status, edited, deleted, expires_in_seconds, expire_start_ms, message_kind
                 FROM messages
                 WHERE conversation_id = ?1 AND timestamp_ms < ?2
                   AND (expires_in_seconds IS NULL OR expires_in_seconds <= 0 OR expire_start_ms IS NULL OR (expire_start_ms + expires_in_seconds * 1000) > ?3)
                 ORDER BY timestamp_ms DESC
                 LIMIT ?4",
            )
            .bind(conversation_id)
            .bind(before)
            .bind(now)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query(
                "SELECT id, conversation_id, sender_aci, sender_name, timestamp_ms, received_at_ms,
                        is_outgoing, body, quote_timestamp_ms, quote_author_aci, quote_text,
                        delivery_status, edited, deleted, expires_in_seconds, expire_start_ms, message_kind
                 FROM messages
                 WHERE conversation_id = ?1
                   AND (expires_in_seconds IS NULL OR expires_in_seconds <= 0 OR expire_start_ms IS NULL OR (expire_start_ms + expires_in_seconds * 1000) > ?2)
                 ORDER BY timestamp_ms DESC
                 LIMIT ?3",
            )
            .bind(conversation_id)
            .bind(now)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?
        };

        let mut msgs: Vec<MessageView> = rows.into_iter().map(row_to_message).collect();
        msgs.reverse();
        self.hydrate_messages(&mut msgs).await?;
        Ok(msgs)
    }

    async fn hydrate_messages(&self, msgs: &mut [MessageView]) -> Result<()> {
        if msgs.is_empty() {
            return Ok(());
        }

        let mut react_qb = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
            "SELECT message_id, author_aci, emoji, sent_timestamp_ms FROM reactions WHERE message_id IN (",
        );
        {
            let mut sep = react_qb.separated(", ");
            for m in msgs.iter() {
                sep.push_bind(&m.id);
            }
        }
        react_qb.push(") ORDER BY sent_timestamp_ms ASC");
        let react_rows = react_qb.build().fetch_all(&self.pool).await?;
        let mut react_map: HashMap<String, Vec<ReactionView>> = HashMap::new();
        for r in react_rows {
            let mid: String = r.get(0);
            react_map.entry(mid).or_default().push(ReactionView {
                author_aci: r.get(1),
                emoji: r.get(2),
                sent_timestamp_ms: r.get(3),
            });
        }

        let mut att_qb = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
            "SELECT id, message_id, conversation_id, content_type, file_name, caption, \
             size_bytes, width, height, is_voice_note, is_gif, blur_hash, \
             downloaded, download_error FROM attachments WHERE message_id IN (",
        );
        {
            let mut sep = att_qb.separated(", ");
            for m in msgs.iter() {
                sep.push_bind(&m.id);
            }
        }
        att_qb.push(") ORDER BY created_at ASC");
        let att_rows = att_qb.build().fetch_all(&self.pool).await?;
        let mut att_map: HashMap<String, Vec<AttachmentView>> = HashMap::new();
        for r in att_rows {
            let mid: String = r.get(1);
            att_map.entry(mid).or_default().push(AttachmentView {
                id: r.get(0),
                message_id: r.get(1),
                conversation_id: r.get(2),
                content_type: r.get(3),
                file_name: r.get(4),
                caption: r.get(5),
                size_bytes: r.get(6),
                width: r.get(7),
                height: r.get(8),
                is_voice_note: r.get::<i64, _>(9) != 0,
                is_gif: r.get::<i64, _>(10) != 0,
                blur_hash: r.get(11),
                downloaded: r.get::<i64, _>(12) != 0,
                download_error: r.get(13),
            });
        }

        for m in msgs.iter_mut() {
            if m.deleted {
                m.quote_text = None;
                m.quote_author_aci = None;
                m.quote_timestamp_ms = None;
                m.attachments.clear();
                continue;
            }
            if let Some(r) = react_map.remove(&m.id) {
                m.reactions = r;
            }
            if let Some(a) = att_map.remove(&m.id) {
                m.attachments = a;
            }
        }
        Ok(())
    }

    pub async fn edit_message_body(&self, message_id: &str, new_body: &str) -> Result<bool> {
        let res = sqlx::query(
            "UPDATE messages SET body = ?2, edited = 1 WHERE id = ?1 AND deleted = 0",
        )
        .bind(message_id)
        .bind(new_body)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    /// Tombstone a message and purge its quote metadata, attachment rows, and return blob paths to unlink.
    pub async fn mark_message_deleted(&self, message_id: &str) -> Result<(bool, Vec<String>)> {
        let mut tx = self.pool.begin().await?;
        let blob_rows = sqlx::query(
            "SELECT local_blob_path FROM attachments WHERE message_id = ?1 AND local_blob_path IS NOT NULL",
        )
        .bind(message_id)
        .fetch_all(&mut *tx)
        .await?;
        let blobs: Vec<String> = blob_rows.into_iter().map(|r| r.get::<String, _>(0)).collect();

        sqlx::query("DELETE FROM attachments WHERE message_id = ?1")
            .bind(message_id)
            .execute(&mut *tx)
            .await?;

        let res = sqlx::query(
            "UPDATE messages
             SET deleted = 1, body = NULL, quote_text = NULL, quote_author_aci = NULL, quote_timestamp_ms = NULL
             WHERE id = ?1",
        )
        .bind(message_id)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok((res.rows_affected() > 0, blobs))
    }

    /// Permanently delete expired disappearing messages and return `(blob_paths, touched_conversation_ids)`.
    pub async fn reap_expired_messages(&self) -> Result<(Vec<String>, Vec<String>)> {
        let now = now_ms();
        let mut tx = self.pool.begin().await?;

        let expired_rows = sqlx::query(
            "SELECT id, conversation_id FROM messages
             WHERE expires_in_seconds IS NOT NULL AND expires_in_seconds > 0
               AND expire_start_ms IS NOT NULL
               AND (expire_start_ms + expires_in_seconds * 1000) <= ?1",
        )
        .bind(now)
        .fetch_all(&mut *tx)
        .await?;

        if expired_rows.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }

        let mut msg_ids: Vec<String> = Vec::with_capacity(expired_rows.len());
        let mut conv_ids: HashSet<String> = HashSet::new();
        for r in expired_rows {
            msg_ids.push(r.get(0));
            conv_ids.insert(r.get(1));
        }

        let mut blob_paths = Vec::new();
        for chunk in msg_ids.chunks(200) {
            let mut qb = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
                "SELECT local_blob_path FROM attachments WHERE local_blob_path IS NOT NULL AND message_id IN (",
            );
            {
                let mut sep = qb.separated(", ");
                for id in chunk {
                    sep.push_bind(id);
                }
            }
            qb.push(")");
            let rows = qb.build().fetch_all(&mut *tx).await?;
            for r in rows {
                blob_paths.push(r.get::<String, _>(0));
            }

            let mut tomb = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
                "INSERT OR IGNORE INTO expired_message_tombstones (message_id, expired_at_ms) ",
            );
            tomb.push_values(chunk, |mut b, id| {
                b.push_bind(id).push_bind(now);
            });
            tomb.build().execute(&mut *tx).await?;

            let mut del = sqlx::QueryBuilder::<sqlx::Sqlite>::new("DELETE FROM messages WHERE id IN (");
            {
                let mut sep = del.separated(", ");
                for id in chunk {
                    sep.push_bind(id);
                }
            }
            del.push(")");
            del.build().execute(&mut *tx).await?;
        }

        tx.commit().await?;
        let touched: Vec<String> = conv_ids.into_iter().collect();
        for cid in &touched {
            let _ = self.refresh_conversation_preview(cid).await;
        }
        Ok((blob_paths, touched))
    }

    /// Update delivery status only when the receipt sender is authorized for that conversation.
    pub async fn update_delivery_status_for_receipt(
        &self,
        own_aci: &str,
        receipt_sender_aci: &str,
        timestamp_ms: i64,
        new_status: &str,
    ) -> Result<Option<(String, String)>> {
        let rank = |s: &str| -> u8 {
            match s {
                "failed" => 0,
                "pending" => 1,
                "sent" => 2,
                "delivered" => 3,
                "read" => 4,
                _ => 1,
            }
        };

        let expected_dm_conv = format!("contact:{receipt_sender_aci}");
        let rows = sqlx::query(
            "SELECT m.id, m.conversation_id, m.delivery_status, c.kind, c.members_json
             FROM messages m
             JOIN conversations c ON c.id = m.conversation_id
             WHERE m.sender_aci = ?1 AND m.timestamp_ms = ?2",
        )
        .bind(own_aci)
        .bind(timestamp_ms)
        .fetch_all(&self.pool)
        .await?;

        for r in rows {
            let id: String = r.get(0);
            let conv_id: String = r.get(1);
            let cur_status: String = r.get(2);
            let kind: String = r.get(3);
            let members_json: Option<String> = r.get(4);

            let authorized = if kind == "group" {
                members_json
                    .as_deref()
                    .is_some_and(|j| j.contains(receipt_sender_aci))
            } else {
                conv_id == expected_dm_conv || receipt_sender_aci == own_aci
            };

            if authorized && rank(new_status) > rank(&cur_status) {
                sqlx::query("UPDATE messages SET delivery_status = ?2 WHERE id = ?1")
                    .bind(&id)
                    .bind(new_status)
                    .execute(&self.pool)
                    .await?;
                return Ok(Some((conv_id, id)));
            }
        }
        Ok(None)
    }

    pub async fn upsert_reaction(
        &self,
        message_id: &str,
        author_aci: &str,
        emoji: &str,
        sent_timestamp_ms: i64,
        remove: bool,
    ) -> Result<()> {
        if remove {
            sqlx::query("DELETE FROM reactions WHERE message_id = ?1 AND author_aci = ?2")
                .bind(message_id)
                .bind(author_aci)
                .execute(&self.pool)
                .await?;
        } else {
            sqlx::query(
                "INSERT INTO reactions (message_id, author_aci, emoji, sent_timestamp_ms)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(message_id, author_aci) DO UPDATE SET
                   emoji = excluded.emoji,
                   sent_timestamp_ms = excluded.sent_timestamp_ms",
            )
            .bind(message_id)
            .bind(author_aci)
            .bind(emoji)
            .bind(sent_timestamp_ms)
            .execute(&self.pool)
            .await?;
        }
        Ok(())
    }

    // --- Attachments ---

    pub async fn get_attachment(&self, attachment_id: &str) -> Result<Option<AttachmentRow>> {
        let now = now_ms();
        let row = sqlx::query(
            "SELECT a.id, a.message_id, a.conversation_id, a.content_type, a.file_name, a.caption,
                    a.size_bytes, a.width, a.height, a.is_voice_note, a.is_gif, a.blur_hash,
                    a.pointer_json, a.local_blob_path, a.downloaded, a.download_error,
                    m.deleted,
                    CASE WHEN m.expires_in_seconds IS NOT NULL AND m.expires_in_seconds > 0
                              AND m.expire_start_ms IS NOT NULL
                              AND (m.expire_start_ms + m.expires_in_seconds * 1000) <= ?2
                         THEN 1 ELSE 0 END AS is_expired
             FROM attachments a
             JOIN messages m ON m.id = a.message_id
             WHERE a.id = ?1",
        )
        .bind(attachment_id)
        .bind(now)
        .fetch_optional(&self.pool)
        .await?;

        Ok(row.map(|r| AttachmentRow {
            view: AttachmentView {
                id: r.get(0),
                message_id: r.get(1),
                conversation_id: r.get(2),
                content_type: r.get(3),
                file_name: r.get(4),
                caption: r.get(5),
                size_bytes: r.get(6),
                width: r.get(7),
                height: r.get(8),
                is_voice_note: r.get::<i64, _>(9) != 0,
                is_gif: r.get::<i64, _>(10) != 0,
                blur_hash: r.get(11),
                downloaded: r.get::<i64, _>(14) != 0,
                download_error: r.get(15),
            },
            pointer_json: r.get(12),
            local_blob_path: r.get(13),
            parent_deleted: r.get::<i64, _>(16) != 0,
            parent_expired: r.get::<i64, _>(17) != 0,
        }))
    }

    /// Returns `Ok(true)` if the attachment's parent message is still live and the row was updated.
    /// Returns `Ok(false)` if the message was deleted or expired while downloading.
    pub async fn mark_attachment_downloaded(
        &self,
        attachment_id: &str,
        local_blob_path: &str,
        size_bytes: i64,
    ) -> Result<bool> {
        let now = now_ms();
        let res = sqlx::query(
            "UPDATE attachments
             SET local_blob_path = ?2, downloaded = 1, download_error = NULL, size_bytes = COALESCE(size_bytes, ?3)
             WHERE id = ?1
               AND EXISTS (
                 SELECT 1 FROM messages m
                 WHERE m.id = attachments.message_id
                   AND m.deleted = 0
                   AND (m.expires_in_seconds IS NULL OR m.expires_in_seconds <= 0 OR m.expire_start_ms IS NULL OR (m.expire_start_ms + m.expires_in_seconds * 1000) > ?4)
               )",
        )
        .bind(attachment_id)
        .bind(local_blob_path)
        .bind(size_bytes)
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn mark_attachment_error(&self, attachment_id: &str, err: &str) -> Result<()> {
        sqlx::query("UPDATE attachments SET download_error = ?2 WHERE id = ?1")
            .bind(attachment_id)
            .bind(err)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    // --- FTS5 Search (structured segments, zero raw HTML) ---

    pub async fn search_messages(
        &self,
        raw_query: &str,
        conversation_id: Option<&str>,
        limit: i64,
    ) -> Result<Vec<SearchHit>> {
        let fts_query = sanitize_fts_query(raw_query);
        if fts_query.is_empty() {
            return Ok(Vec::new());
        }
        let limit = limit.clamp(1, 100);
        let now = now_ms();
        let mark_start = FTS_MARK_START.to_string();
        let mark_end = FTS_MARK_END.to_string();

        let rows = if let Some(conv_id) = conversation_id {
            sqlx::query(
                "SELECT m.id, m.conversation_id, COALESCE(c.title, m.conversation_id),
                        m.sender_name, m.timestamp_ms,
                        snippet(messages_fts, 0, ?1, ?2, '…', 18)
                 FROM messages_fts
                 JOIN messages m ON m.rowid = messages_fts.rowid
                 LEFT JOIN conversations c ON c.id = m.conversation_id
                 WHERE messages_fts MATCH ?3
                   AND m.conversation_id = ?4
                   AND m.deleted = 0
                   AND (m.expires_in_seconds IS NULL OR m.expires_in_seconds <= 0 OR m.expire_start_ms IS NULL OR (m.expire_start_ms + m.expires_in_seconds * 1000) > ?5)
                 ORDER BY m.timestamp_ms DESC
                 LIMIT ?6",
            )
            .bind(&mark_start)
            .bind(&mark_end)
            .bind(&fts_query)
            .bind(conv_id)
            .bind(now)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query(
                "SELECT m.id, m.conversation_id, COALESCE(c.title, m.conversation_id),
                        m.sender_name, m.timestamp_ms,
                        snippet(messages_fts, 0, ?1, ?2, '…', 18)
                 FROM messages_fts
                 JOIN messages m ON m.rowid = messages_fts.rowid
                 LEFT JOIN conversations c ON c.id = m.conversation_id
                 WHERE messages_fts MATCH ?3
                   AND m.deleted = 0
                   AND (m.expires_in_seconds IS NULL OR m.expires_in_seconds <= 0 OR m.expire_start_ms IS NULL OR (m.expire_start_ms + m.expires_in_seconds * 1000) > ?4)
                 ORDER BY m.timestamp_ms DESC
                 LIMIT ?5",
            )
            .bind(&mark_start)
            .bind(&mark_end)
            .bind(&fts_query)
            .bind(now)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?
        };

        Ok(rows
            .into_iter()
            .map(|r| {
                let raw_snip: String = r.get(5);
                SearchHit {
                    message_id: r.get(0),
                    conversation_id: r.get(1),
                    conversation_title: r.get(2),
                    sender_name: r.get(3),
                    timestamp_ms: r.get(4),
                    segments: parse_snippet_segments(&raw_snip),
                }
            })
            .collect())
    }

    // --- Web Push Subscriptions ---

    pub async fn upsert_push_subscription(
        &self,
        endpoint: &str,
        p256dh: &str,
        auth: &str,
        preview_mode: &str,
        user_agent: Option<&str>,
    ) -> Result<()> {
        let now = now_ms();
        sqlx::query(
            "INSERT INTO push_subscriptions (endpoint, p256dh, auth, preview_mode, user_agent, created_at_ms, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)
             ON CONFLICT(endpoint) DO UPDATE SET
               p256dh = excluded.p256dh,
               auth = excluded.auth,
               preview_mode = excluded.preview_mode,
               user_agent = COALESCE(excluded.user_agent, push_subscriptions.user_agent),
               updated_at_ms = excluded.updated_at_ms",
        )
        .bind(endpoint)
        .bind(p256dh)
        .bind(auth)
        .bind(preview_mode)
        .bind(user_agent)
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn delete_push_subscription(&self, endpoint: &str) -> Result<()> {
        sqlx::query("DELETE FROM push_subscriptions WHERE endpoint = ?1")
            .bind(endpoint)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn delete_all_push_subscriptions(&self) -> Result<()> {
        sqlx::query("DELETE FROM push_subscriptions")
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn list_push_subscriptions(&self) -> Result<Vec<PushSubscriptionRecord>> {
        let rows = sqlx::query(
            "SELECT endpoint, p256dh, auth, preview_mode, user_agent, created_at_ms, updated_at_ms
             FROM push_subscriptions ORDER BY updated_at_ms DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| PushSubscriptionRecord {
                endpoint: r.get(0),
                p256dh: r.get(1),
                auth: r.get(2),
                preview_mode: r.get(3),
                user_agent: r.get(4),
                created_at_ms: r.get(5),
                updated_at_ms: r.get(6),
            })
            .collect())
    }

    pub async fn clear_signal_data(&self) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM reactions").execute(&mut *tx).await?;
        sqlx::query("DELETE FROM attachments").execute(&mut *tx).await?;
        // Delete messages first so rowid-keyed FTS delete triggers run against a consistent index,
        // then rebuild/clear FTS cleanly.
        sqlx::query("DELETE FROM messages").execute(&mut *tx).await?;
        sqlx::query("INSERT INTO messages_fts(messages_fts) VALUES('delete-all')")
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM expired_message_tombstones")
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM conversations").execute(&mut *tx).await?;
        sqlx::query("DELETE FROM contacts").execute(&mut *tx).await?;
        // Revoke browser sessions and push subscriptions when unlinking/replacing a Signal account.
        sqlx::query("DELETE FROM push_subscriptions")
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM sessions").execute(&mut *tx).await?;
        tx.commit().await?;
        let _ = sqlx::query("VACUUM").execute(&self.pool).await;
        Ok(())
    }
}

async fn insert_message_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    msg: &NewMessage,
    attachments: &[NewAttachment],
) -> Result<bool> {
    // Never resurrect a previously reaped disappearing message on redelivery.
    let expired_tomb =
        sqlx::query("SELECT 1 FROM expired_message_tombstones WHERE message_id = ?1")
            .bind(&msg.id)
            .fetch_optional(&mut **tx)
            .await?;
    if expired_tomb.is_some() {
        return Ok(false);
    }

    let existing = sqlx::query("SELECT deleted FROM messages WHERE id = ?1")
        .bind(&msg.id)
        .fetch_optional(&mut **tx)
        .await?;

    if existing.is_some() {
        // Treat duplicate message IDs as idempotent replays; legitimate edits go through edit_message_body.
        return Ok(false);
    }

    // Strip any control sentinels from body before storing so FTS5 snippet parsing is unambiguous.
    let clean_body = msg
        .body
        .as_deref()
        .map(|b| b.replace([FTS_MARK_START, FTS_MARK_END], ""));

    sqlx::query(
        "INSERT INTO messages (
           id, conversation_id, sender_aci, sender_name, timestamp_ms, received_at_ms,
           is_outgoing, body, quote_timestamp_ms, quote_author_aci, quote_text,
           delivery_status, edited, deleted, expires_in_seconds, expire_start_ms, message_kind
         ) VALUES (
           ?1, ?2, ?3, ?4, ?5, ?6,
           ?7, ?8, ?9, ?10, ?11,
           ?12, ?13, ?14, ?15, ?16, ?17
         )",
    )
    .bind(&msg.id)
    .bind(&msg.conversation_id)
    .bind(&msg.sender_aci)
    .bind(&msg.sender_name)
    .bind(msg.timestamp_ms)
    .bind(msg.received_at_ms)
    .bind(if msg.is_outgoing { 1i64 } else { 0i64 })
    .bind(&clean_body)
    .bind(msg.quote_timestamp_ms)
    .bind(&msg.quote_author_aci)
    .bind(&msg.quote_text)
    .bind(&msg.delivery_status)
    .bind(if msg.edited { 1i64 } else { 0i64 })
    .bind(if msg.deleted { 1i64 } else { 0i64 })
    .bind(msg.expires_in_seconds)
    .bind(msg.expire_start_ms)
    .bind(&msg.message_kind)
    .execute(&mut **tx)
    .await?;

    let created = now_ms();
    for att in attachments {
        sqlx::query(
            "INSERT OR IGNORE INTO attachments (
               id, message_id, conversation_id, content_type, file_name, caption,
               size_bytes, width, height, is_voice_note, is_gif, blur_hash,
               pointer_json, local_blob_path, downloaded, created_at
             ) VALUES (
               ?1, ?2, ?3, ?4, ?5, ?6,
               ?7, ?8, ?9, ?10, ?11, ?12,
               ?13, ?14, ?15, ?16
             )",
        )
        .bind(&att.id)
        .bind(&att.message_id)
        .bind(&att.conversation_id)
        .bind(&att.content_type)
        .bind(&att.file_name)
        .bind(&att.caption)
        .bind(att.size_bytes)
        .bind(att.width)
        .bind(att.height)
        .bind(if att.is_voice_note { 1i64 } else { 0i64 })
        .bind(if att.is_gif { 1i64 } else { 0i64 })
        .bind(&att.blur_hash)
        .bind(&att.pointer_json)
        .bind(&att.local_blob_path)
        .bind(if att.downloaded { 1i64 } else { 0i64 })
        .bind(created)
        .execute(&mut **tx)
        .await?;
    }

    Ok(true)
}

fn sanitize_fts_query(raw: &str) -> String {
    raw.split_whitespace()
        .map(|tok| tok.replace(['"', '\0', FTS_MARK_START, FTS_MARK_END], ""))
        .filter(|tok| !tok.is_empty())
        .take(12)
        .map(|tok| format!("\"{tok}\"*"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn parse_snippet_segments(raw: &str) -> Vec<SearchSegment> {
    let mut segments = Vec::new();
    let mut current = String::new();
    let mut matched = false;
    for ch in raw.chars() {
        if ch == FTS_MARK_START {
            if !current.is_empty() {
                segments.push(SearchSegment {
                    text: std::mem::take(&mut current),
                    matched,
                });
            }
            matched = true;
        } else if ch == FTS_MARK_END {
            if !current.is_empty() {
                segments.push(SearchSegment {
                    text: std::mem::take(&mut current),
                    matched,
                });
            }
            matched = false;
        } else {
            current.push(ch);
        }
    }
    if !current.is_empty() {
        segments.push(SearchSegment {
            text: current,
            matched,
        });
    }
    segments
}

fn row_to_conversation(r: sqlx::sqlite::SqliteRow) -> ConversationRecord {
    ConversationRecord {
        id: r.get(0),
        kind: r.get(1),
        title: r.get(2),
        phone_number: r.get(3),
        username: r.get(4),
        avatar_path: r.get(5),
        avatar_color: r.get(6),
        group_master_key_hex: r.get(7),
        group_v2_id_hex: r.get(8),
        archived: r.get::<i64, _>(9) != 0,
        pinned_order: r.get(10),
        muted_until_ms: r.get(11),
        marked_unread: r.get::<i64, _>(12) != 0,
        unread_count: r.get(13),
        expire_timer_seconds: r.get(14),
        blocked: r.get::<i64, _>(15) != 0,
        last_message_ts: r.get(16),
        last_message_preview: r.get(17),
        last_message_sender: r.get(18),
        member_count: r.get(19),
        members_json: r.get(20),
        updated_at: r.get(21),
    }
}

fn row_to_message(r: sqlx::sqlite::SqliteRow) -> MessageView {
    MessageView {
        id: r.get(0),
        conversation_id: r.get(1),
        sender_aci: r.get(2),
        sender_name: r.get(3),
        timestamp_ms: r.get(4),
        received_at_ms: r.get(5),
        is_outgoing: r.get::<i64, _>(6) != 0,
        body: r.get(7),
        quote_timestamp_ms: r.get(8),
        quote_author_aci: r.get(9),
        quote_text: r.get(10),
        delivery_status: r.get(11),
        edited: r.get::<i64, _>(12) != 0,
        deleted: r.get::<i64, _>(13) != 0,
        expires_in_seconds: r.get(14),
        expire_start_ms: r.get(15),
        message_kind: r.get(16),
        reactions: Vec::new(),
        attachments: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sqlcipher_fts5_safe_segments_delete_and_expiry() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("app.db");
        let store = AppStore::open(&db_path, "correct-horse-battery-staple").await.unwrap();

        let conv = ConversationRecord {
            id: "contact:11111111-1111-1111-1111-111111111111".into(),
            kind: "contact".into(),
            title: "Alice".into(),
            phone_number: Some("+15551234567".into()),
            username: None,
            avatar_path: None,
            avatar_color: None,
            group_master_key_hex: None,
            group_v2_id_hex: None,
            archived: false,
            pinned_order: None,
            muted_until_ms: None,
            marked_unread: false,
            unread_count: 1,
            expire_timer_seconds: 0,
            blocked: false,
            last_message_ts: Some(1_700_000_000_000),
            last_message_preview: Some("Meet at corner cafe".into()),
            last_message_sender: Some("Alice".into()),
            member_count: None,
            members_json: None,
            updated_at: now_ms(),
        };
        store.upsert_conversation(&conv, false).await.unwrap();

        // Hostile HTML payload in a Signal message must come back as plain text segments, never HTML.
        let msg_id = make_message_id(&conv.id, "11111111-1111-1111-1111-111111111111", 1_700_000_000_000);
        let att_id = deterministic_attachment_id(&msg_id, 0);
        let inserted = store
            .insert_message(
                &NewMessage {
                    id: msg_id.clone(),
                    conversation_id: conv.id.clone(),
                    sender_aci: "11111111-1111-1111-1111-111111111111".into(),
                    sender_name: Some("Alice".into()),
                    timestamp_ms: 1_700_000_000_000,
                    received_at_ms: 1_700_000_000_001,
                    is_outgoing: false,
                    body: Some("<img src=x onerror=alert(1)> corner café".into()),
                    quote_timestamp_ms: Some(1_699_999_000_000),
                    quote_author_aci: Some("11111111-1111-1111-1111-111111111111".into()),
                    quote_text: Some("secret quote".into()),
                    delivery_status: "read".into(),
                    edited: false,
                    deleted: false,
                    expires_in_seconds: None,
                    expire_start_ms: None,
                    message_kind: "standard".into(),
                },
                &[NewAttachment {
                    id: att_id.clone(),
                    message_id: msg_id.clone(),
                    conversation_id: conv.id.clone(),
                    content_type: "image/png".into(),
                    file_name: Some("pic.png".into()),
                    caption: None,
                    size_bytes: Some(42),
                    width: None,
                    height: None,
                    is_voice_note: false,
                    is_gif: false,
                    blur_hash: None,
                    pointer_json: None,
                    local_blob_path: Some("pic.enc".into()),
                    downloaded: true,
                }],
            )
            .await
            .unwrap();
        assert!(inserted);

        let hits = store.search_messages("cafe", None, 20).await.unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].segments.iter().any(|s| s.matched && s.text.contains("caf")));
        assert!(hits[0].segments.iter().any(|s| !s.matched && s.text.contains("<img")));

        // Delete purges attachments, quote text, and FTS5 entry
        let (deleted, blobs) = store.mark_message_deleted(&msg_id).await.unwrap();
        assert!(deleted);
        assert_eq!(blobs, vec!["pic.enc".to_string()]);
        assert!(store.search_messages("cafe", None, 20).await.unwrap().is_empty());
        assert!(store.get_attachment(&att_id).await.unwrap().is_none());

        // Expired disappearing message is reaped cleanly
        let exp_id = make_message_id(&conv.id, "11111111-1111-1111-1111-111111111111", 1_700_000_100_000);
        store
            .insert_message(
                &NewMessage {
                    id: exp_id.clone(),
                    conversation_id: conv.id.clone(),
                    sender_aci: "11111111-1111-1111-1111-111111111111".into(),
                    sender_name: Some("Alice".into()),
                    timestamp_ms: 1_700_000_100_000,
                    received_at_ms: 1_700_000_100_000,
                    is_outgoing: true,
                    body: Some("ephemeral secret".into()),
                    quote_timestamp_ms: None,
                    quote_author_aci: None,
                    quote_text: None,
                    delivery_status: "sent".into(),
                    edited: false,
                    deleted: false,
                    expires_in_seconds: Some(10),
                    expire_start_ms: Some(1_700_000_100_000),
                    message_kind: "standard".into(),
                },
                &[],
            )
            .await
            .unwrap();
        assert!(store.search_messages("ephemeral", None, 10).await.unwrap().is_empty());
        let (_blobs, touched) = store.reap_expired_messages().await.unwrap();
        assert_eq!(touched, vec![conv.id.clone()]);

        // Reaped disappearing message cannot be resurrected on redelivery (expiry tombstone).
        let reinserted = store
            .insert_message(
                &NewMessage {
                    id: exp_id.clone(),
                    conversation_id: conv.id.clone(),
                    sender_aci: "11111111-1111-1111-1111-111111111111".into(),
                    sender_name: Some("Alice".into()),
                    timestamp_ms: 1_700_000_100_000,
                    received_at_ms: 1_700_000_200_000,
                    is_outgoing: true,
                    body: Some("ephemeral secret".into()),
                    quote_timestamp_ms: None,
                    quote_author_aci: None,
                    quote_text: None,
                    delivery_status: "sent".into(),
                    edited: false,
                    deleted: false,
                    expires_in_seconds: Some(10),
                    expire_start_ms: None,
                    message_kind: "standard".into(),
                },
                &[],
            )
            .await
            .unwrap();
        assert!(!reinserted);
        assert!(store.get_message(&exp_id).await.unwrap().is_none());

        // Duplicate message ID cannot silently overwrite an existing message body.
        let dup_id = make_message_id(&conv.id, "11111111-1111-1111-1111-111111111111", 1_700_000_300_000);
        let base_msg = NewMessage {
            id: dup_id.clone(),
            conversation_id: conv.id.clone(),
            sender_aci: "11111111-1111-1111-1111-111111111111".into(),
            sender_name: Some("Alice".into()),
            timestamp_ms: 1_700_000_300_000,
            received_at_ms: 1_700_000_300_000,
            is_outgoing: false,
            body: Some("original text".into()),
            quote_timestamp_ms: None,
            quote_author_aci: None,
            quote_text: None,
            delivery_status: "delivered".into(),
            edited: false,
            deleted: false,
            expires_in_seconds: None,
            expire_start_ms: None,
            message_kind: "standard".into(),
        };
        assert!(store.insert_message(&base_msg, &[]).await.unwrap());
        let mut replay = base_msg.clone();
        replay.body = Some("tampered text".into());
        assert!(!store.insert_message(&replay, &[]).await.unwrap());
        assert_eq!(
            store.get_message(&dup_id).await.unwrap().unwrap().body.as_deref(),
            Some("original text")
        );

        // clear_signal_data cleanly wipes indexed messages, tombstones, sessions, and push subscriptions.
        store
            .create_session("sess-hash-1", now_ms() + 60_000, None, None)
            .await
            .unwrap();
        store
            .upsert_push_subscription("https://push.helium.imput.net/sub/1", "key", "auth", "full", None)
            .await
            .unwrap();
        store.clear_signal_data().await.unwrap();
        assert!(store.list_conversations().await.unwrap().is_empty());
        assert!(store.search_messages("original", None, 10).await.unwrap().is_empty());
        assert!(!store.validate_session("sess-hash-1", now_ms() + 60_000).await.unwrap());
        assert!(store.list_push_subscriptions().await.unwrap().is_empty());

        store.close().await;
        assert!(AppStore::open(&db_path, "wrong-key").await.is_err());
    }
}
