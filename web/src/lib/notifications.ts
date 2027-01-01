import type { ChatMessage, Conversation, PushPreviewMode } from './types';

export type NotificationMode = 'off' | 'web_push' | 'live_tab';
export type PushFallbackReason = 'push_service_unavailable' | 'push_unsupported';

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

export interface LiveNotificationPayload {
  title: string;
  body: string;
  tag: string;
  icon: string;
  conversationId: string;
  timestampMs: number;
}

export interface LiveNotificationDecisionInput {
  enabled: boolean;
  message: Pick<
    ChatMessage,
    'id' | 'conversation_id' | 'sender_name' | 'body' | 'attachments' | 'timestamp_ms' | 'is_outgoing' | 'deleted'
  >;
  conversation: Pick<Conversation, 'title' | 'kind' | 'muted_until_ms'> | null | undefined;
  activeConversationId: string | null;
  isVisible: boolean;
  isFocused: boolean;
  previewMode: PushPreviewMode;
  storage: StorageLike | null;
  nowMs?: number;
}

export const NOTIFICATION_ICON_PATH = '/icon-192.png';
export const SEEN_NOTIFICATIONS_KEY = 'signal_web_live_notif_seen_v1';
export const ACTIVE_CHAT_STORAGE_KEY = 'signal_web_active_chat_v1';

const SEEN_TTL_MS = 5 * 60 * 1000;
const SEEN_MAX_ENTRIES = 200;
const ACTIVE_CHAT_TTL_MS = 45 * 1000;

export function truncateChars(text: string, maxChars: number): string {
  const chars = Array.from(text);
  if (chars.length <= maxChars) return text;
  return `${chars.slice(0, maxChars).join('')}…`;
}

export function isConversationMuted(
  conversation: Pick<Conversation, 'muted_until_ms'> | null | undefined,
  nowMs = Date.now()
): boolean {
  const mutedUntil = conversation?.muted_until_ms;
  if (mutedUntil === null || mutedUntil === undefined) return false;
  return mutedUntil < 0 || mutedUntil > nowMs;
}

/**
 * Detect PushManager.subscribe() failures caused by browsers that strip or disable
 * Web Push / GCM / autopush services (e.g. Ardia, ungoogled-chromium, Helium without Web Push).
 */
export function isPushRegistrationFallbackError(err: unknown): boolean {
  if (!err) return false;
  const name =
    typeof err === 'object' && 'name' in err && typeof (err as { name: unknown }).name === 'string'
      ? (err as { name: string }).name
      : '';
  if (
    name === 'AbortError' ||
    name === 'NotSupportedError' ||
    name === 'NotAllowedError' ||
    name === 'NetworkError' ||
    name === 'InvalidStateError' ||
    name === 'UnknownError'
  ) {
    return true;
  }
  const msg = (err instanceof Error ? err.message : String(err)).toLowerCase();
  return (
    msg.includes('push service') ||
    msg.includes('registration failed') ||
    msg.includes('not supported') ||
    msg.includes('gcm') ||
    msg.includes('fcm') ||
    msg.includes('autopush')
  );
}

export function buildLiveNotificationPayload(
  message: Pick<ChatMessage, 'conversation_id' | 'sender_name' | 'body' | 'attachments' | 'timestamp_ms'>,
  conversation: Pick<Conversation, 'title' | 'kind'> | null | undefined,
  previewMode: PushPreviewMode
): LiveNotificationPayload {
  const convTitle = conversation?.title?.trim() || message.sender_name?.trim() || 'Signal';
  const isGroup = conversation?.kind === 'group';
  const trimmedBody = message.body?.trim() ?? '';
  const rawPreview = trimmedBody
    ? truncateChars(trimmedBody, 160)
    : message.attachments.length > 0
      ? 'Attachment'
      : 'New message';

  const tag = `sig-${message.conversation_id}`;

  if (previewMode === 'generic') {
    return {
      title: 'Signal',
      body: 'New message',
      tag,
      icon: NOTIFICATION_ICON_PATH,
      conversationId: message.conversation_id,
      timestampMs: message.timestamp_ms,
    };
  }

  if (previewMode === 'sender_only') {
    return {
      title: convTitle,
      body: 'New Signal message',
      tag,
      icon: NOTIFICATION_ICON_PATH,
      conversationId: message.conversation_id,
      timestampMs: message.timestamp_ms,
    };
  }

  const sender = message.sender_name?.trim();
  const body = isGroup && sender ? `${sender}: ${rawPreview}` : rawPreview;
  return {
    title: convTitle,
    body,
    tag,
    icon: NOTIFICATION_ICON_PATH,
    conversationId: message.conversation_id,
    timestampMs: message.timestamp_ms,
  };
}

function readJsonRecord(storage: StorageLike | null, key: string): Record<string, unknown> | null {
  if (!storage) return null;
  try {
    const raw = storage.getItem(key);
    if (!raw) return null;
    const parsed = JSON.parse(raw);
    if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
      return parsed as Record<string, unknown>;
    }
  } catch {
    // Ignore malformed or inaccessible storage entries.
  }
  return null;
}

/**
 * Claim a message ID in shared storage so multiple open Signal Web tabs do not
 * emit duplicate live notifications for the same incoming message.
 */
export function claimNotificationMessageId(
  messageId: string,
  storage: StorageLike | null,
  nowMs = Date.now()
): boolean {
  if (!messageId) return false;
  if (!storage) return true;

  const raw = readJsonRecord(storage, SEEN_NOTIFICATIONS_KEY);
  const entries: Array<[string, number]> = [];
  if (raw) {
    for (const [id, ts] of Object.entries(raw)) {
      if (typeof ts === 'number' && Number.isFinite(ts) && nowMs - ts <= SEEN_TTL_MS) {
        entries.push([id, ts]);
      }
    }
  }

  if (entries.some(([id]) => id === messageId)) {
    return false;
  }

  entries.push([messageId, nowMs]);
  if (entries.length > SEEN_MAX_ENTRIES) {
    entries.sort((a, b) => a[1] - b[1]);
    entries.splice(0, entries.length - SEEN_MAX_ENTRIES);
  }

  const next: Record<string, number> = {};
  for (const [id, ts] of entries) {
    next[id] = ts;
  }
  try {
    storage.setItem(SEEN_NOTIFICATIONS_KEY, JSON.stringify(next));
  } catch {
    // Storage quota/privacy errors should not break notifications.
  }
  return true;
}

export function updateSharedActiveChat(
  tabId: string,
  conversationId: string | null,
  visible: boolean,
  focused: boolean,
  storage: StorageLike | null,
  nowMs = Date.now()
): void {
  if (!storage) return;
  try {
    if (visible && focused && conversationId) {
      storage.setItem(
        ACTIVE_CHAT_STORAGE_KEY,
        JSON.stringify({ tabId, conversationId, ts: nowMs })
      );
      return;
    }
    const existing = readJsonRecord(storage, ACTIVE_CHAT_STORAGE_KEY);
    if (existing?.tabId === tabId) {
      storage.removeItem(ACTIVE_CHAT_STORAGE_KEY);
    }
  } catch {
    // Non-fatal.
  }
}

export function isConversationActivelyViewed(
  conversationId: string,
  localActiveId: string | null,
  localVisible: boolean,
  localFocused: boolean,
  storage: StorageLike | null,
  nowMs = Date.now()
): boolean {
  if (localVisible && localFocused && localActiveId === conversationId) {
    return true;
  }
  const shared = readJsonRecord(storage, ACTIVE_CHAT_STORAGE_KEY);
  if (
    shared &&
    shared.conversationId === conversationId &&
    typeof shared.ts === 'number' &&
    Number.isFinite(shared.ts) &&
    nowMs - shared.ts <= ACTIVE_CHAT_TTL_MS
  ) {
    return true;
  }
  return false;
}

export function evaluateLiveNotification(
  input: LiveNotificationDecisionInput
): LiveNotificationPayload | null {
  const nowMs = input.nowMs ?? Date.now();
  if (!input.enabled) return null;
  if (input.message.is_outgoing || input.message.deleted) return null;
  if (isConversationMuted(input.conversation, nowMs)) return null;

  if (
    isConversationActivelyViewed(
      input.message.conversation_id,
      input.activeConversationId,
      input.isVisible,
      input.isFocused,
      input.storage,
      nowMs
    )
  ) {
    // Mark as seen so background tabs do not fire for a chat the user is actively reading.
    claimNotificationMessageId(input.message.id, input.storage, nowMs);
    return null;
  }

  if (!claimNotificationMessageId(input.message.id, input.storage, nowMs)) {
    return null;
  }

  return buildLiveNotificationPayload(input.message, input.conversation, input.previewMode);
}
