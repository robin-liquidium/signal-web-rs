-- Minimal tombstones for physically reaped disappearing messages so redelivery cannot resurrect them.
CREATE TABLE IF NOT EXISTS expired_message_tombstones (
    message_id TEXT PRIMARY KEY,
    expired_at_ms INTEGER NOT NULL
);

-- Encrypted Web Push (RFC 8291/8292) subscriptions for background notifications (Helium, Chrome, Firefox, Safari).
CREATE TABLE IF NOT EXISTS push_subscriptions (
    endpoint TEXT PRIMARY KEY,
    p256dh TEXT NOT NULL,
    auth TEXT NOT NULL,
    preview_mode TEXT NOT NULL DEFAULT 'full', -- 'full' | 'sender_only' | 'generic'
    user_agent TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
