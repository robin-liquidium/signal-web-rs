import test from 'node:test';
import assert from 'node:assert/strict';
import {
  NOTIFICATION_ICON_PATH,
  buildLiveNotificationPayload,
  claimNotificationMessageId,
  evaluateLiveNotification,
  isConversationMuted,
  isPushRegistrationFallbackError,
  truncateChars,
  updateSharedActiveChat,
} from '../src/lib/notifications.ts';

function createMemoryStorage() {
  const map = new Map();
  return {
    getItem(key) {
      return map.has(key) ? map.get(key) : null;
    },
    setItem(key, value) {
      map.set(key, String(value));
    },
    removeItem(key) {
      map.delete(key);
    },
  };
}

function makeMessage(overrides = {}) {
  return {
    id: 'msg-1',
    conversation_id: 'conv-alice',
    sender_name: 'Alice',
    body: 'Hey there',
    attachments: [],
    timestamp_ms: 1_700_000_000_000,
    is_outgoing: false,
    deleted: false,
    ...overrides,
  };
}

function makeConv(overrides = {}) {
  return {
    title: 'Alice',
    kind: 'contact',
    muted_until_ms: null,
    ...overrides,
  };
}

test('buildLiveNotificationPayload matches backend preview modes and group formatting', () => {
  const dm = makeMessage({ body: 'Lunch at 1?' });
  const conv = makeConv({ title: 'Alice', kind: 'contact' });

  const full = buildLiveNotificationPayload(dm, conv, 'full');
  assert.deepEqual(full, {
    title: 'Alice',
    body: 'Lunch at 1?',
    tag: 'sig-conv-alice',
    icon: NOTIFICATION_ICON_PATH,
    conversationId: 'conv-alice',
    timestampMs: 1_700_000_000_000,
  });

  const senderOnly = buildLiveNotificationPayload(dm, conv, 'sender_only');
  assert.equal(senderOnly.title, 'Alice');
  assert.equal(senderOnly.body, 'New Signal message');

  const generic = buildLiveNotificationPayload(dm, conv, 'generic');
  assert.equal(generic.title, 'Signal');
  assert.equal(generic.body, 'New message');

  const groupMsg = makeMessage({
    conversation_id: 'group-1',
    sender_name: 'Bob',
    body: 'Shipped!',
  });
  const groupConv = makeConv({ title: 'Core Team', kind: 'group' });
  const groupFull = buildLiveNotificationPayload(groupMsg, groupConv, 'full');
  assert.equal(groupFull.title, 'Core Team');
  assert.equal(groupFull.body, 'Bob: Shipped!');
  assert.equal(groupFull.tag, 'sig-group-1');

  const attachmentOnly = makeMessage({
    body: '   ',
    attachments: [{ id: 'att-1' }],
  });
  assert.equal(
    buildLiveNotificationPayload(attachmentOnly, conv, 'full').body,
    'Attachment'
  );

  const emptyNoConv = makeMessage({ body: null, sender_name: null, attachments: [] });
  const fallback = buildLiveNotificationPayload(emptyNoConv, null, 'full');
  assert.equal(fallback.title, 'Signal');
  assert.equal(fallback.body, 'New message');
});

test('truncateChars preserves Unicode surrogate pairs cleanly', () => {
  const emojis = '🚀'.repeat(170);
  const truncated = truncateChars(emojis, 160);
  assert.equal(Array.from(truncated).length, 161);
  assert.ok(truncated.endsWith('…'));
  assert.equal(truncateChars('short', 160), 'short');
});

test('isConversationMuted handles forever mute, active timed mute, and expired mute', () => {
  const now = 1_700_000_000_000;
  assert.equal(isConversationMuted(makeConv({ muted_until_ms: null }), now), false);
  assert.equal(isConversationMuted(makeConv({ muted_until_ms: -1 }), now), true);
  assert.equal(isConversationMuted(makeConv({ muted_until_ms: now + 60_000 }), now), true);
  assert.equal(isConversationMuted(makeConv({ muted_until_ms: now - 1 }), now), false);
  assert.equal(isConversationMuted(makeConv({ muted_until_ms: now }), now), false);
});

test('evaluateLiveNotification ignores disabled, outgoing, deleted, and muted messages', () => {
  const storage = createMemoryStorage();
  const now = 1_700_000_000_000;

  assert.equal(
    evaluateLiveNotification({
      enabled: false,
      message: makeMessage({ id: 'm1' }),
      conversation: makeConv(),
      activeConversationId: null,
      isVisible: false,
      isFocused: false,
      previewMode: 'full',
      storage,
      nowMs: now,
    }),
    null
  );

  assert.equal(
    evaluateLiveNotification({
      enabled: true,
      message: makeMessage({ id: 'm2', is_outgoing: true }),
      conversation: makeConv(),
      activeConversationId: null,
      isVisible: false,
      isFocused: false,
      previewMode: 'full',
      storage,
      nowMs: now,
    }),
    null
  );

  assert.equal(
    evaluateLiveNotification({
      enabled: true,
      message: makeMessage({ id: 'm3', deleted: true }),
      conversation: makeConv(),
      activeConversationId: null,
      isVisible: false,
      isFocused: false,
      previewMode: 'full',
      storage,
      nowMs: now,
    }),
    null
  );

  assert.equal(
    evaluateLiveNotification({
      enabled: true,
      message: makeMessage({ id: 'm4' }),
      conversation: makeConv({ muted_until_ms: -1 }),
      activeConversationId: null,
      isVisible: false,
      isFocused: false,
      previewMode: 'full',
      storage,
      nowMs: now,
    }),
    null
  );
});

test('evaluateLiveNotification suppresses active focused chat and deduplicates across tabs', () => {
  const storage = createMemoryStorage();
  const now = 1_700_000_000_000;
  const msg = makeMessage({ id: 'm-active' });

  // Active & focused on the same chat -> suppressed, and claimed so Tab 2 doesn't fire either.
  assert.equal(
    evaluateLiveNotification({
      enabled: true,
      message: msg,
      conversation: makeConv(),
      activeConversationId: 'conv-alice',
      isVisible: true,
      isFocused: true,
      previewMode: 'full',
      storage,
      nowMs: now,
    }),
    null
  );
  assert.equal(
    evaluateLiveNotification({
      enabled: true,
      message: msg,
      conversation: makeConv(),
      activeConversationId: 'conv-other',
      isVisible: false,
      isFocused: false,
      previewMode: 'full',
      storage,
      nowMs: now,
    }),
    null
  );

  // Visible but unfocused (e.g. second monitor behind another app) -> notifies once, dedupes second tab.
  const msg2 = makeMessage({ id: 'm-unfocused' });
  const firstTab = evaluateLiveNotification({
    enabled: true,
    message: msg2,
    conversation: makeConv(),
    activeConversationId: 'conv-alice',
    isVisible: true,
    isFocused: false,
    previewMode: 'full',
    storage,
    nowMs: now,
  });
  assert.ok(firstTab);
  assert.equal(firstTab.body, 'Hey there');

  const secondTab = evaluateLiveNotification({
    enabled: true,
    message: msg2,
    conversation: makeConv(),
    activeConversationId: 'conv-other',
    isVisible: false,
    isFocused: false,
    previewMode: 'full',
    storage,
    nowMs: now,
  });
  assert.equal(secondTab, null);

  // Another tab advertises active focus on conv-alice -> background tab suppresses even if it arrives first.
  updateSharedActiveChat('tab-a', 'conv-alice', true, true, storage, now);
  assert.equal(
    evaluateLiveNotification({
      enabled: true,
      message: makeMessage({ id: 'm-cross-tab' }),
      conversation: makeConv(),
      activeConversationId: 'conv-other',
      isVisible: false,
      isFocused: false,
      previewMode: 'full',
      storage,
      nowMs: now + 5_000,
    }),
    null
  );

  // Clearing tab-a focus allows notifications again.
  updateSharedActiveChat('tab-a', 'conv-alice', true, false, storage, now + 6_000);
  const afterBlur = evaluateLiveNotification({
    enabled: true,
    message: makeMessage({ id: 'm-after-blur' }),
    conversation: makeConv(),
    activeConversationId: 'conv-other',
    isVisible: false,
    isFocused: false,
    previewMode: 'full',
    storage,
    nowMs: now + 6_000,
  });
  assert.ok(afterBlur);
});

test('claimNotificationMessageId expires old entries after TTL', () => {
  const storage = createMemoryStorage();
  const t0 = 1_700_000_000_000;
  assert.equal(claimNotificationMessageId('dup-1', storage, t0), true);
  assert.equal(claimNotificationMessageId('dup-1', storage, t0 + 1000), false);
  // After 5m TTL, same id can be claimed again.
  assert.equal(claimNotificationMessageId('dup-1', storage, t0 + 6 * 60 * 1000), true);
});

test('isPushRegistrationFallbackError identifies Ardia / ungoogled-chromium push errors', () => {
  const ardiaErr = Object.assign(new Error('Registration failed - push service error'), {
    name: 'AbortError',
  });
  assert.equal(isPushRegistrationFallbackError(ardiaErr), true);

  const unsupported = Object.assign(new Error('Push messaging is not supported'), {
    name: 'NotSupportedError',
  });
  assert.equal(isPushRegistrationFallbackError(unsupported), true);

  const genericPush = new Error('GCM service unavailable');
  assert.equal(isPushRegistrationFallbackError(genericPush), true);

  const unrelated = new TypeError('Invalid applicationServerKey');
  assert.equal(isPushRegistrationFallbackError(unrelated), false);
});
