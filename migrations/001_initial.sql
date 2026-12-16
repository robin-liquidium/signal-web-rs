-- Encrypted application database schema (SQLCipher + external-content rowid FTS5)
-- Kept separate from presage.db so upstream presage-store-sqlite migrations never collide.

CREATE TABLE IF NOT EXISTS kv (
    key TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS conversations (
    id TEXT PRIMARY KEY NOT NULL,          -- "contact:<uuid>" | "group:<opaque_sha256_prefix>"
    kind TEXT NOT NULL,                    -- "contact" | "group" | "self"
    title TEXT NOT NULL,
    phone_number TEXT,
    username TEXT,
    avatar_path TEXT,
    avatar_color TEXT,
    group_master_key_hex TEXT,             -- server-side only; never serialized to browser
    group_v2_id_hex TEXT,                  -- derived GroupV2 identifier for typing/lookup
    archived INTEGER NOT NULL DEFAULT 0,
    pinned_order INTEGER,
    muted_until_ms INTEGER,
    marked_unread INTEGER NOT NULL DEFAULT 0,
    unread_count INTEGER NOT NULL DEFAULT 0,
    expire_timer_seconds INTEGER NOT NULL DEFAULT 0,
    blocked INTEGER NOT NULL DEFAULT 0,
    last_message_ts INTEGER,
    last_message_preview TEXT,
    last_message_sender TEXT,
    member_count INTEGER,
    members_json TEXT,                     -- JSON array of group members {aci, name, role}
    updated_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_conversations_sort
    ON conversations (archived ASC, pinned_order ASC, last_message_ts DESC);

CREATE INDEX IF NOT EXISTS idx_conversations_group_v2
    ON conversations (group_v2_id_hex) WHERE group_v2_id_hex IS NOT NULL;

CREATE TABLE IF NOT EXISTS contacts (
    aci TEXT PRIMARY KEY NOT NULL,
    pni TEXT,
    phone_number TEXT,
    username TEXT,
    display_name TEXT NOT NULL,
    profile_key_b64 TEXT,                  -- server-side only; never returned by /api/contacts
    avatar_path TEXT,
    blocked INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS messages (
    id TEXT PRIMARY KEY NOT NULL,          -- "<conversation_id>:<sender_aci>:<timestamp_ms>"
    conversation_id TEXT NOT NULL,
    sender_aci TEXT NOT NULL,
    sender_name TEXT,
    timestamp_ms INTEGER NOT NULL,
    received_at_ms INTEGER NOT NULL,
    is_outgoing INTEGER NOT NULL DEFAULT 0,
    body TEXT,
    quote_timestamp_ms INTEGER,
    quote_author_aci TEXT,
    quote_text TEXT,
    delivery_status TEXT NOT NULL DEFAULT 'sent', -- "pending" | "sent" | "delivered" | "read" | "failed"
    edited INTEGER NOT NULL DEFAULT 0,
    deleted INTEGER NOT NULL DEFAULT 0,
    expires_in_seconds INTEGER,
    expire_start_ms INTEGER,
    message_kind TEXT NOT NULL DEFAULT 'standard', -- "standard" | "sticker" | "system" | "view_once" | "contact"
    raw_meta_json TEXT,
    FOREIGN KEY (conversation_id) REFERENCES conversations(id) ON DELETE CASCADE
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_messages_conv_sender_ts
    ON messages (conversation_id, sender_aci, timestamp_ms);

CREATE INDEX IF NOT EXISTS idx_messages_conv_ts
    ON messages (conversation_id, timestamp_ms DESC);

CREATE INDEX IF NOT EXISTS idx_messages_sender_ts
    ON messages (sender_aci, timestamp_ms);

CREATE INDEX IF NOT EXISTS idx_messages_expiring
    ON messages (expire_start_ms, expires_in_seconds)
    WHERE expires_in_seconds IS NOT NULL AND expires_in_seconds > 0;

-- External-content rowid-keyed FTS5 index (O(log N) updates & deletes, zero quadratic scans)
CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
    body,
    content = 'messages',
    content_rowid = 'rowid',
    tokenize = 'unicode61 remove_diacritics 2'
);

CREATE TRIGGER IF NOT EXISTS messages_ai AFTER INSERT ON messages WHEN NEW.body IS NOT NULL AND NEW.deleted = 0 BEGIN
    INSERT INTO messages_fts (rowid, body) VALUES (NEW.rowid, NEW.body);
END;

CREATE TRIGGER IF NOT EXISTS messages_au AFTER UPDATE OF body, deleted ON messages BEGIN
    INSERT INTO messages_fts (messages_fts, rowid, body)
    SELECT 'delete', OLD.rowid, OLD.body
    WHERE OLD.body IS NOT NULL AND OLD.deleted = 0;

    INSERT INTO messages_fts (rowid, body)
    SELECT NEW.rowid, NEW.body
    WHERE NEW.body IS NOT NULL AND NEW.deleted = 0;
END;

CREATE TRIGGER IF NOT EXISTS messages_ad AFTER DELETE ON messages WHEN OLD.body IS NOT NULL AND OLD.deleted = 0 BEGIN
    INSERT INTO messages_fts (messages_fts, rowid, body) VALUES ('delete', OLD.rowid, OLD.body);
END;

CREATE TABLE IF NOT EXISTS reactions (
    message_id TEXT NOT NULL,
    author_aci TEXT NOT NULL,
    emoji TEXT NOT NULL,
    sent_timestamp_ms INTEGER NOT NULL,
    PRIMARY KEY (message_id, author_aci),
    FOREIGN KEY (message_id) REFERENCES messages(id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_reactions_message
    ON reactions (message_id);

CREATE TABLE IF NOT EXISTS attachments (
    id TEXT PRIMARY KEY NOT NULL,          -- deterministic hash ID per (message_id, index)
    message_id TEXT NOT NULL,
    conversation_id TEXT NOT NULL,
    content_type TEXT NOT NULL,
    file_name TEXT,
    caption TEXT,
    size_bytes INTEGER,
    width INTEGER,
    height INTEGER,
    is_voice_note INTEGER NOT NULL DEFAULT 0,
    is_gif INTEGER NOT NULL DEFAULT 0,
    blur_hash TEXT,
    pointer_json TEXT,
    local_blob_path TEXT,
    downloaded INTEGER NOT NULL DEFAULT 0,
    download_error TEXT,
    created_at INTEGER NOT NULL,
    FOREIGN KEY (message_id) REFERENCES messages(id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_attachments_message
    ON attachments (message_id);

CREATE TABLE IF NOT EXISTS sessions (
    token_hash TEXT PRIMARY KEY NOT NULL,  -- SHA-256 hex of opaque session token
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    last_seen_at INTEGER NOT NULL,
    user_agent TEXT,
    ip_addr TEXT
);

CREATE INDEX IF NOT EXISTS idx_sessions_expires
    ON sessions (expires_at);
