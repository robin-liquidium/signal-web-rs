use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::{
    Row, SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversationRecord {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub phone_number: Option<String>,
    pub username: Option<String>,
    pub avatar_path: Option<String>,
    pub avatar_color: Option<String>,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    pub message_id: String,
    pub conversation_id: String,
    pub conversation_title: String,
    pub sender_name: Option<String>,
    pub timestamp_ms: i64,
    pub snippet: String,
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

#[derive(Debug, Clone)]
pub struct AppStore {
    pool: SqlitePool,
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
            tokio::fs::create_dir_all(parent)
                .await
                .with_context(|| format!("create DB dir {}", parent.display()))?;
        }
        let escaped = passphrase.replace('\'', "''");
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .foreign_keys(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Full)
            .busy_timeout(Duration::from_secs(30))
            .pragma("key", format!("'{escaped}'"));

        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options)
            .await
            .context("open encrypted app.db (check DB_KEY)")?;

        // Verify decryption succeeded immediately.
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

    pub async fn validate_session(&self, token_hash: &str, extend_to_ms: i64) -> Result<bool> {
        let now = now_ms();
        let res = sqlx::query(
            "UPDATE sessions SET last_seen_at = ?2, expires_at = ?3
             WHERE token_hash = ?1 AND expires_at > ?2",
        )
        .bind(token_hash)
        .bind(now)
        .bind(extend_to_ms)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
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
        sqlx::query(
            "INSERT INTO contacts (aci, pni, phone_number, username, display_name, profile_key_b64, avatar_path, blocked, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(aci) DO UPDATE SET
               pni = COALESCE(excluded.pni, contacts.pni),
               phone_number = COALESCE(excluded.phone_number, contacts.phone_number),
               username = COALESCE(excluded.username, contacts.username),
               display_name = CASE WHEN excluded.display_name != '' THEN excluded.display_name ELSE contacts.display_name END,
               profile_key_b64 = COALESCE(excluded.profile_key_b64, contacts.profile_key_b64),
               avatar_path = COALESCE(excluded.avatar_path, contacts.avatar_path),
               blocked = excluded.blocked,
               updated_at = excluded.updated_at",
        )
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

    // --- Conversations ---

    pub async fn upsert_conversation(&self, conv: &ConversationRecord) -> Result<()> {
        sqlx::query(
            "INSERT INTO conversations (
               id, kind, title, phone_number, username, avatar_path, avatar_color,
               archived, pinned_order, muted_until_ms, marked_unread, unread_count,
               expire_timer_seconds, blocked, last_message_ts, last_message_preview,
               last_message_sender, member_count, members_json, updated_at
             ) VALUES (
               ?1, ?2, ?3, ?4, ?5, ?6, ?7,
               ?8, ?9, ?10, ?11, ?12,
               ?13, ?14, ?15, ?16,
               ?17, ?18, ?19, ?20
             )
             ON CONFLICT(id) DO UPDATE SET
               title = CASE WHEN excluded.title != '' THEN excluded.title ELSE conversations.title END,
               phone_number = COALESCE(excluded.phone_number, conversations.phone_number),
               username = COALESCE(excluded.username, conversations.username),
               avatar_path = COALESCE(excluded.avatar_path, conversations.avatar_path),
               avatar_color = COALESCE(excluded.avatar_color, conversations.avatar_color),
               archived = excluded.archived,
               pinned_order = COALESCE(excluded.pinned_order, conversations.pinned_order),
               muted_until_ms = COALESCE(excluded.muted_until_ms, conversations.muted_until_ms),
               expire_timer_seconds = CASE WHEN excluded.expire_timer_seconds > 0 THEN excluded.expire_timer_seconds ELSE conversations.expire_timer_seconds END,
               blocked = excluded.blocked,
               last_message_ts = MAX(COALESCE(conversations.last_message_ts, 0), COALESCE(excluded.last_message_ts, 0)),
               last_message_preview = CASE
                 WHEN COALESCE(excluded.last_message_ts, 0) >= COALESCE(conversations.last_message_ts, 0)
                 THEN COALESCE(excluded.last_message_preview, conversations.last_message_preview)
                 ELSE conversations.last_message_preview END,
               last_message_sender = CASE
                 WHEN COALESCE(excluded.last_message_ts, 0) >= COALESCE(conversations.last_message_ts, 0)
                 THEN COALESCE(excluded.last_message_sender, conversations.last_message_sender)
                 ELSE conversations.last_message_sender END,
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
        Ok(())
    }

    pub async fn get_conversation(&self, id: &str) -> Result<Option<ConversationRecord>> {
        let row = sqlx::query(
            "SELECT id, kind, title, phone_number, username, avatar_path, avatar_color,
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

    pub async fn list_conversations(&self) -> Result<Vec<ConversationRecord>> {
        let rows = sqlx::query(
            "SELECT id, kind, title, phone_number, username, avatar_path, avatar_color,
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
        sqlx::query(
            "UPDATE conversations SET unread_count = 0, marked_unread = 0, updated_at = ?2 WHERE id = ?1",
        )
        .bind(id)
        .bind(now_ms())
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
        let row = sqlx::query(
            "SELECT timestamp_ms, body, sender_name, deleted, message_kind,
                    (SELECT COUNT(*) FROM attachments a WHERE a.message_id = messages.id) as att_count
             FROM messages
             WHERE conversation_id = ?1
             ORDER BY timestamp_ms DESC
             LIMIT 1",
        )
        .bind(conversation_id)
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
            .bind(now_ms())
            .execute(&self.pool)
            .await?;
        }
        Ok(())
    }

    // --- Messages ---

    pub async fn insert_message(&self, msg: &NewMessage, attachments: &[NewAttachment]) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO messages (
               id, conversation_id, sender_aci, sender_name, timestamp_ms, received_at_ms,
               is_outgoing, body, quote_timestamp_ms, quote_author_aci, quote_text,
               delivery_status, edited, deleted, expires_in_seconds, expire_start_ms, message_kind
             ) VALUES (
               ?1, ?2, ?3, ?4, ?5, ?6,
               ?7, ?8, ?9, ?10, ?11,
               ?12, ?13, ?14, ?15, ?16, ?17
             )
             ON CONFLICT(id) DO UPDATE SET
               body = COALESCE(excluded.body, messages.body),
               sender_name = COALESCE(excluded.sender_name, messages.sender_name),
               delivery_status = excluded.delivery_status,
               edited = MAX(messages.edited, excluded.edited),
               deleted = MAX(messages.deleted, excluded.deleted)",
        )
        .bind(&msg.id)
        .bind(&msg.conversation_id)
        .bind(&msg.sender_aci)
        .bind(&msg.sender_name)
        .bind(msg.timestamp_ms)
        .bind(msg.received_at_ms)
        .bind(if msg.is_outgoing { 1i64 } else { 0i64 })
        .bind(&msg.body)
        .bind(msg.quote_timestamp_ms)
        .bind(&msg.quote_author_aci)
        .bind(&msg.quote_text)
        .bind(&msg.delivery_status)
        .bind(if msg.edited { 1i64 } else { 0i64 })
        .bind(if msg.deleted { 1i64 } else { 0i64 })
        .bind(msg.expires_in_seconds)
        .bind(msg.expire_start_ms)
        .bind(&msg.message_kind)
        .execute(&mut *tx)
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
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        Ok(())
    }

    pub async fn get_message(&self, message_id: &str) -> Result<Option<MessageView>> {
        let row = sqlx::query(
            "SELECT id, conversation_id, sender_aci, sender_name, timestamp_ms, received_at_ms,
                    is_outgoing, body, quote_timestamp_ms, quote_author_aci, quote_text,
                    delivery_status, edited, deleted, expires_in_seconds, expire_start_ms, message_kind
             FROM messages WHERE id = ?1",
        )
        .bind(message_id)
        .fetch_optional(&self.pool)
        .await?;

        let Some(row) = row else {
            return Ok(None);
        };
        let mut msgs = vec![row_to_message(row)];
        self.hydrate_messages(&mut msgs).await?;
        Ok(msgs.pop())
    }

    pub async fn list_messages(
        &self,
        conversation_id: &str,
        before_ts: Option<i64>,
        limit: i64,
    ) -> Result<Vec<MessageView>> {
        let limit = limit.clamp(1, 200);
        let rows = if let Some(before) = before_ts {
            sqlx::query(
                "SELECT id, conversation_id, sender_aci, sender_name, timestamp_ms, received_at_ms,
                        is_outgoing, body, quote_timestamp_ms, quote_author_aci, quote_text,
                        delivery_status, edited, deleted, expires_in_seconds, expire_start_ms, message_kind
                 FROM messages
                 WHERE conversation_id = ?1 AND timestamp_ms < ?2
                 ORDER BY timestamp_ms DESC
                 LIMIT ?3",
            )
            .bind(conversation_id)
            .bind(before)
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
                 ORDER BY timestamp_ms DESC
                 LIMIT ?2",
            )
            .bind(conversation_id)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?
        };

        let mut msgs: Vec<MessageView> = rows.into_iter().map(row_to_message).collect();
        msgs.reverse(); // chronological oldest -> newest for UI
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
        let res = sqlx::query("UPDATE messages SET body = ?2, edited = 1 WHERE id = ?1")
            .bind(message_id)
            .bind(new_body)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn mark_message_deleted(&self, message_id: &str) -> Result<bool> {
        let res = sqlx::query("UPDATE messages SET deleted = 1, body = NULL WHERE id = ?1")
            .bind(message_id)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn update_delivery_status(
        &self,
        sender_aci: &str,
        timestamp_ms: i64,
        new_status: &str,
    ) -> Result<Option<(String, String)>> {
        // Only upgrade delivery status forward: pending -> sent -> delivered -> read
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
        let row = sqlx::query(
            "SELECT id, conversation_id, delivery_status FROM messages WHERE sender_aci = ?1 AND timestamp_ms = ?2 LIMIT 1",
        )
        .bind(sender_aci)
        .bind(timestamp_ms)
        .fetch_optional(&self.pool)
        .await?;

        let Some(r) = row else {
            return Ok(None);
        };
        let id: String = r.get(0);
        let conv_id: String = r.get(1);
        let cur_status: String = r.get(2);
        if rank(new_status) > rank(&cur_status) {
            sqlx::query("UPDATE messages SET delivery_status = ?2 WHERE id = ?1")
                .bind(&id)
                .bind(new_status)
                .execute(&self.pool)
                .await?;
            return Ok(Some((conv_id, id)));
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
        let row = sqlx::query(
            "SELECT id, message_id, conversation_id, content_type, file_name, caption,
                    size_bytes, width, height, is_voice_note, is_gif, blur_hash,
                    pointer_json, local_blob_path, downloaded, download_error
             FROM attachments WHERE id = ?1",
        )
        .bind(attachment_id)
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
        }))
    }

    pub async fn mark_attachment_downloaded(
        &self,
        attachment_id: &str,
        local_blob_path: &str,
        size_bytes: i64,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE attachments
             SET local_blob_path = ?2, downloaded = 1, download_error = NULL, size_bytes = COALESCE(size_bytes, ?3)
             WHERE id = ?1",
        )
        .bind(attachment_id)
        .bind(local_blob_path)
        .bind(size_bytes)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn mark_attachment_error(&self, attachment_id: &str, err: &str) -> Result<()> {
        sqlx::query("UPDATE attachments SET download_error = ?2 WHERE id = ?1")
            .bind(attachment_id)
            .bind(err)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    // --- FTS5 Search ---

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
        let rows = if let Some(conv_id) = conversation_id {
            sqlx::query(
                "SELECT m.id, m.conversation_id, COALESCE(c.title, m.conversation_id),
                        m.sender_name, m.timestamp_ms,
                        snippet(messages_fts, 2, '<mark>', '</mark>', '…', 18)
                 FROM messages_fts
                 JOIN messages m ON m.id = messages_fts.message_id
                 LEFT JOIN conversations c ON c.id = m.conversation_id
                 WHERE messages_fts MATCH ?1 AND m.conversation_id = ?2 AND m.deleted = 0
                 ORDER BY m.timestamp_ms DESC
                 LIMIT ?3",
            )
            .bind(&fts_query)
            .bind(conv_id)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?
        } else {
            sqlx::query(
                "SELECT m.id, m.conversation_id, COALESCE(c.title, m.conversation_id),
                        m.sender_name, m.timestamp_ms,
                        snippet(messages_fts, 2, '<mark>', '</mark>', '…', 18)
                 FROM messages_fts
                 JOIN messages m ON m.id = messages_fts.message_id
                 LEFT JOIN conversations c ON c.id = m.conversation_id
                 WHERE messages_fts MATCH ?1 AND m.deleted = 0
                 ORDER BY m.timestamp_ms DESC
                 LIMIT ?2",
            )
            .bind(&fts_query)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?
        };

        Ok(rows
            .into_iter()
            .map(|r| SearchHit {
                message_id: r.get(0),
                conversation_id: r.get(1),
                conversation_title: r.get(2),
                sender_name: r.get(3),
                timestamp_ms: r.get(4),
                snippet: r.get(5),
            })
            .collect())
    }

    pub async fn clear_signal_data(&self) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM reactions").execute(&mut *tx).await?;
        sqlx::query("DELETE FROM attachments").execute(&mut *tx).await?;
        sqlx::query("DELETE FROM messages").execute(&mut *tx).await?;
        sqlx::query("DELETE FROM conversations").execute(&mut *tx).await?;
        sqlx::query("DELETE FROM contacts").execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }
}

fn sanitize_fts_query(raw: &str) -> String {
    raw.split_whitespace()
        .map(|tok| tok.replace('"', ""))
        .filter(|tok| !tok.is_empty())
        .map(|tok| format!("\"{tok}\"*"))
        .collect::<Vec<_>>()
        .join(" ")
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
        archived: r.get::<i64, _>(7) != 0,
        pinned_order: r.get(8),
        muted_until_ms: r.get(9),
        marked_unread: r.get::<i64, _>(10) != 0,
        unread_count: r.get(11),
        expire_timer_seconds: r.get(12),
        blocked: r.get::<i64, _>(13) != 0,
        last_message_ts: r.get(14),
        last_message_preview: r.get(15),
        last_message_sender: r.get(16),
        member_count: r.get(17),
        members_json: r.get(18),
        updated_at: r.get(19),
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
    async fn sqlcipher_encryption_and_fts5_search() {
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
            archived: false,
            pinned_order: None,
            muted_until_ms: None,
            marked_unread: false,
            unread_count: 1,
            expire_timer_seconds: 0,
            blocked: false,
            last_message_ts: Some(1_700_000_000_000),
            last_message_preview: Some("Meet at Bali cafe".into()),
            last_message_sender: Some("Alice".into()),
            member_count: None,
            members_json: None,
            updated_at: now_ms(),
        };
        store.upsert_conversation(&conv).await.unwrap();

        let msg_id = make_message_id(&conv.id, "11111111-1111-1111-1111-111111111111", 1_700_000_000_000);
        store
            .insert_message(
                &NewMessage {
                    id: msg_id.clone(),
                    conversation_id: conv.id.clone(),
                    sender_aci: "11111111-1111-1111-1111-111111111111".into(),
                    sender_name: Some("Alice".into()),
                    timestamp_ms: 1_700_000_000_000,
                    received_at_ms: 1_700_000_000_001,
                    is_outgoing: false,
                    body: Some("Meet at Bali café tomorrow!".into()),
                    quote_timestamp_ms: None,
                    quote_author_aci: None,
                    quote_text: None,
                    delivery_status: "read".into(),
                    edited: false,
                    deleted: false,
                    expires_in_seconds: None,
                    expire_start_ms: None,
                    message_kind: "standard".into(),
                },
                &[],
            )
            .await
            .unwrap();

        store
            .upsert_reaction(&msg_id, "22222222-2222-2222-2222-222222222222", "🔥", 1_700_000_001_000, false)
            .await
            .unwrap();

        let hits = store.search_messages("cafe", None, 20).await.unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].message_id, msg_id);

        let msgs = store.list_messages(&conv.id, None, 50).await.unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].reactions.len(), 1);
        assert_eq!(msgs[0].reactions[0].emoji, "🔥");

        // Deleting removes from FTS5 too
        store.mark_message_deleted(&msg_id).await.unwrap();
        let hits_after = store.search_messages("cafe", None, 20).await.unwrap();
        assert!(hits_after.is_empty());

        store.close().await;

        // Wrong SQLCipher key must fail
        assert!(AppStore::open(&db_path, "wrong-key").await.is_err());
    }
}
