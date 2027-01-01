import { api } from './api';
import {
  NOTIFICATION_ICON_PATH,
  evaluateLiveNotification,
  isPushRegistrationFallbackError,
  updateSharedActiveChat,
  type NotificationMode,
  type PushFallbackReason,
  type StorageLike,
} from './notifications';
import type { ChatMessage, Conversation, PushPreviewMode } from './types';

export type { NotificationMode, PushFallbackReason };

export interface PushUiState {
  supported: boolean;
  webPushSupported: boolean;
  permission: NotificationPermission | 'unsupported';
  mode: NotificationMode;
  subscribed: boolean;
  endpoint: string | null;
  previewMode: PushPreviewMode;
  fallbackReason: PushFallbackReason | null;
}

const PREVIEW_MODE_KEY = 'signal_web_push_preview_mode';
const LIVE_ENABLED_KEY = 'signal_web_live_notifications_enabled';
const FALLBACK_REASON_KEY = 'signal_web_live_notifications_reason';

const TAB_ID =
  typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
    ? crypto.randomUUID()
    : `tab-${Math.random().toString(36).slice(2)}-${Date.now()}`;

function safeLocalStorage(): StorageLike | null {
  try {
    return typeof localStorage !== 'undefined' ? localStorage : null;
  } catch {
    return null;
  }
}

export function getSavedPreviewMode(): PushPreviewMode {
  const v = safeLocalStorage()?.getItem(PREVIEW_MODE_KEY);
  if (v === 'sender_only' || v === 'generic') return v;
  return 'full';
}

export function savePreviewMode(mode: PushPreviewMode): void {
  safeLocalStorage()?.setItem(PREVIEW_MODE_KEY, mode);
}

export function isLiveTabNotificationsEnabled(): boolean {
  return safeLocalStorage()?.getItem(LIVE_ENABLED_KEY) === '1';
}

function getSavedFallbackReason(): PushFallbackReason | null {
  const v = safeLocalStorage()?.getItem(FALLBACK_REASON_KEY);
  if (v === 'push_service_unavailable' || v === 'push_unsupported') return v;
  return null;
}

function setLiveTabNotifications(enabled: boolean, reason: PushFallbackReason | null = null): void {
  const storage = safeLocalStorage();
  if (!storage) return;
  if (enabled) {
    storage.setItem(LIVE_ENABLED_KEY, '1');
    if (reason) {
      storage.setItem(FALLBACK_REASON_KEY, reason);
    } else {
      storage.removeItem(FALLBACK_REASON_KEY);
    }
  } else {
    storage.removeItem(LIVE_ENABLED_KEY);
    storage.removeItem(FALLBACK_REASON_KEY);
  }
}

function urlBase64ToUint8Array(base64Url: string): Uint8Array<ArrayBuffer> {
  const padding = '='.repeat((4 - (base64Url.length % 4)) % 4);
  const base64 = (base64Url + padding).replace(/-/g, '+').replace(/_/g, '/');
  const raw = atob(base64);
  const buffer = new ArrayBuffer(raw.length);
  const output = new Uint8Array(buffer);
  for (let i = 0; i < raw.length; i++) {
    output[i] = raw.charCodeAt(i);
  }
  return output;
}

function arrayBufferToBase64Url(buf: ArrayBuffer | null): string | null {
  if (!buf) return null;
  const bytes = new Uint8Array(buf);
  let binary = '';
  for (let i = 0; i < bytes.byteLength; i++) {
    binary += String.fromCharCode(bytes[i]);
  }
  return btoa(binary).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

export function isNotificationSupported(): boolean {
  return typeof window !== 'undefined' && 'Notification' in window;
}

export function isWebPushSupported(): boolean {
  return (
    isNotificationSupported() &&
    'serviceWorker' in navigator &&
    'PushManager' in window
  );
}

export function isPushSupported(): boolean {
  return isWebPushSupported();
}

export async function registerServiceWorker(): Promise<ServiceWorkerRegistration | null> {
  if (typeof navigator === 'undefined' || !('serviceWorker' in navigator)) return null;
  try {
    return await navigator.serviceWorker.register('/sw.js', { scope: '/' });
  } catch {
    return null;
  }
}

export async function getPushState(): Promise<PushUiState> {
  const previewMode = getSavedPreviewMode();
  const supported = isNotificationSupported();
  const webPushSupported = isWebPushSupported();

  if (!supported) {
    return {
      supported: false,
      webPushSupported: false,
      permission: 'unsupported',
      mode: 'off',
      subscribed: false,
      endpoint: null,
      previewMode,
      fallbackReason: null,
    };
  }

  const permission = Notification.permission;
  if (permission !== 'granted') {
    return {
      supported: true,
      webPushSupported,
      permission,
      mode: 'off',
      subscribed: false,
      endpoint: null,
      previewMode,
      fallbackReason: null,
    };
  }

  if (webPushSupported && !isLiveTabNotificationsEnabled()) {
    try {
      const reg =
        (await navigator.serviceWorker.getRegistration('/')) ?? (await registerServiceWorker());
      const sub = reg ? await reg.pushManager.getSubscription() : null;
      if (sub) {
        return {
          supported: true,
          webPushSupported: true,
          permission,
          mode: 'web_push',
          subscribed: true,
          endpoint: sub.endpoint,
          previewMode,
          fallbackReason: null,
        };
      }
    } catch {
      // Fall through to live_tab state check if PushManager is unavailable.
    }
  }

  if (isLiveTabNotificationsEnabled()) {
    return {
      supported: true,
      webPushSupported,
      permission,
      mode: 'live_tab',
      subscribed: true,
      endpoint: null,
      previewMode,
      fallbackReason:
        getSavedFallbackReason() ??
        (webPushSupported ? 'push_service_unavailable' : 'push_unsupported'),
    };
  }

  return {
    supported: true,
    webPushSupported,
    permission,
    mode: 'off',
    subscribed: false,
    endpoint: null,
    previewMode,
    fallbackReason: null,
  };
}

async function syncSubscriptionToServer(
  sub: PushSubscription,
  previewMode: PushPreviewMode
): Promise<void> {
  const json = sub.toJSON();
  const p256dh = json.keys?.p256dh ?? arrayBufferToBase64Url(sub.getKey('p256dh'));
  const auth = json.keys?.auth ?? arrayBufferToBase64Url(sub.getKey('auth'));
  if (!p256dh || !auth) {
    throw new Error('Browser push subscription is missing encryption keys');
  }
  await api.pushSubscribe({
    endpoint: sub.endpoint,
    p256dh,
    auth,
    preview_mode: previewMode,
  });
}

/** Silently re-sync an already-granted browser push subscription with the server on app boot. */
export async function syncExistingPushSubscription(): Promise<void> {
  if (!isWebPushSupported() || Notification.permission !== 'granted') return;
  try {
    const reg = (await registerServiceWorker()) ?? (await navigator.serviceWorker.ready);
    if (!reg) return;
    const sub = await reg.pushManager.getSubscription();
    if (!sub) return;
    await syncSubscriptionToServer(sub, getSavedPreviewMode());
    setLiveTabNotifications(false);
  } catch {
    // Non-fatal on startup; user can re-enable in Settings.
  }
}

function activateLiveTabFallback(
  previewMode: PushPreviewMode,
  webPushSupported: boolean,
  reason: PushFallbackReason
): PushUiState {
  setLiveTabNotifications(true, reason);
  return {
    supported: true,
    webPushSupported,
    permission: 'granted',
    mode: 'live_tab',
    subscribed: true,
    endpoint: null,
    previewMode,
    fallbackReason: reason,
  };
}

export async function enablePush(previewMode: PushPreviewMode): Promise<PushUiState> {
  savePreviewMode(previewMode);
  if (!isNotificationSupported()) {
    throw new Error('Notifications are not supported in this browser or context (HTTPS required)');
  }

  const perm = await Notification.requestPermission();
  if (perm !== 'granted') {
    throw new Error(
      perm === 'denied'
        ? 'Notifications are blocked in browser site settings — allow them for this site and retry'
        : 'Notification permission was dismissed'
    );
  }

  const webPushSupported = isWebPushSupported();
  if (!webPushSupported) {
    return activateLiveTabFallback(previewMode, false, 'push_unsupported');
  }

  const reg = (await registerServiceWorker()) ?? (await navigator.serviceWorker.ready.catch(() => null));
  if (!reg) {
    return activateLiveTabFallback(previewMode, true, 'push_unsupported');
  }
  await navigator.serviceWorker.ready;

  const cfg = await api.pushConfig();
  const appServerKey = urlBase64ToUint8Array(cfg.vapid_public_key);

  let sub: PushSubscription | null = null;
  let createdSub = false;
  try {
    sub = await reg.pushManager.getSubscription();
    if (sub) {
      // Re-subscribe if VAPID key changed on the server.
      const existingKey = sub.options?.applicationServerKey;
      const existingB64 = existingKey ? arrayBufferToBase64Url(existingKey) : null;
      if (existingB64 && existingB64 !== cfg.vapid_public_key) {
        await sub.unsubscribe().catch(() => {});
        sub = null;
      }
    }

    if (!sub) {
      sub = await reg.pushManager.subscribe({
        userVisibleOnly: true,
        applicationServerKey: appServerKey,
      });
      createdSub = true;
    }
  } catch (err) {
    if (isPushRegistrationFallbackError(err)) {
      return activateLiveTabFallback(previewMode, true, 'push_service_unavailable');
    }
    const detail = err instanceof Error ? err.message : String(err);
    throw new Error(`Browser push registration failed (${detail})`);
  }

  try {
    await syncSubscriptionToServer(sub, previewMode);
  } catch (err) {
    if (createdSub) {
      await sub.unsubscribe().catch(() => {});
    }
    throw err;
  }
  setLiveTabNotifications(false);
  return {
    supported: true,
    webPushSupported: true,
    permission: 'granted',
    mode: 'web_push',
    subscribed: true,
    endpoint: sub.endpoint,
    previewMode,
    fallbackReason: null,
  };
}

export async function updatePushPreviewMode(previewMode: PushPreviewMode): Promise<void> {
  if (!isWebPushSupported() || isLiveTabNotificationsEnabled()) {
    savePreviewMode(previewMode);
    return;
  }
  const reg = await navigator.serviceWorker.getRegistration('/');
  const sub = (await reg?.pushManager.getSubscription()) ?? null;
  if (sub) {
    await syncSubscriptionToServer(sub, previewMode);
  }
  savePreviewMode(previewMode);
}

export async function disablePush(): Promise<PushUiState> {
  const previewMode = getSavedPreviewMode();
  const supported = isNotificationSupported();
  const webPushSupported = isWebPushSupported();

  if (!supported) {
    setLiveTabNotifications(false);
    return {
      supported: false,
      webPushSupported: false,
      permission: 'unsupported',
      mode: 'off',
      subscribed: false,
      endpoint: null,
      previewMode,
      fallbackReason: null,
    };
  }

  if (isLiveTabNotificationsEnabled()) {
    setLiveTabNotifications(false);
    return {
      supported: true,
      webPushSupported,
      permission: Notification.permission,
      mode: 'off',
      subscribed: false,
      endpoint: null,
      previewMode,
      fallbackReason: null,
    };
  }

  if (webPushSupported) {
    const reg = await navigator.serviceWorker.getRegistration('/');
    const sub = await reg?.pushManager.getSubscription();
    if (sub) {
      const endpoint = sub.endpoint;
      await sub.unsubscribe().catch(() => {});
      await api.pushUnsubscribe(endpoint).catch(() => {});
    }
  }

  setLiveTabNotifications(false);
  return {
    supported: true,
    webPushSupported,
    permission: Notification.permission,
    mode: 'off',
    subscribed: false,
    endpoint: null,
    previewMode,
    fallbackReason: null,
  };
}

interface ExtendedNotificationOptions extends NotificationOptions {
  renotify?: boolean;
}

async function showBrowserNotification(
  title: string,
  opts: {
    body: string;
    tag: string;
    icon: string;
    conversationId: string | null;
    timestampMs?: number;
  },
  onDirectClick?: () => void
): Promise<boolean> {
  const targetUrl = opts.conversationId
    ? `/?chat=${encodeURIComponent(opts.conversationId)}`
    : '/';

  // Prefer ServiceWorkerRegistration.showNotification() when a SW is registered:
  // works on both desktop (including Ardia) and mobile browsers where `new Notification()` throws.
  if (typeof navigator !== 'undefined' && 'serviceWorker' in navigator) {
    try {
      const reg = await navigator.serviceWorker.getRegistration('/');
      if (reg && reg.active && typeof reg.showNotification === 'function') {
        const swOptions: ExtendedNotificationOptions = {
          body: opts.body,
          tag: opts.tag,
          renotify: true,
          icon: opts.icon,
          badge: NOTIFICATION_ICON_PATH,
          data: {
            conversation_id: opts.conversationId,
            url: targetUrl,
          },
        };
        await reg.showNotification(title, swOptions);
        return true;
      }
    } catch {
      // Fall back to direct Notification constructor below.
    }
  }

  const directOptions: ExtendedNotificationOptions = {
    body: opts.body,
    tag: opts.tag,
    renotify: true,
    icon: opts.icon,
  };
  const notif = new Notification(title, directOptions);
  notif.onclick = () => {
    window.focus();
    onDirectClick?.();
    notif.close();
  };
  return true;
}

export async function sendLiveTabTestNotification(): Promise<void> {
  if (!isNotificationSupported()) {
    throw new Error('Notifications are not supported in this browser');
  }
  if (Notification.permission !== 'granted') {
    throw new Error('Notification permission is not granted');
  }
  await showBrowserNotification('Signal Web', {
    body: 'Live tab notifications are working!',
    tag: 'sig-test',
    icon: NOTIFICATION_ICON_PATH,
    conversationId: null,
  });
}

export function dispatchLiveTabNotification(
  message: ChatMessage,
  conversation: Conversation | null | undefined,
  getActiveConversationId: () => string | null,
  onOpenConversation: (conversationId: string) => void
): Promise<boolean> {
  const claimAndBuild = () => {
    const enabled =
      isNotificationSupported() &&
      Notification.permission === 'granted' &&
      isLiveTabNotificationsEnabled();

    return evaluateLiveNotification({
      enabled,
      message,
      conversation,
      activeConversationId: getActiveConversationId(),
      isVisible: typeof document !== 'undefined' && document.visibilityState === 'visible',
      isFocused: typeof document !== 'undefined' && document.hasFocus(),
      previewMode: getSavedPreviewMode(),
      storage: safeLocalStorage(),
    });
  };

  const acquire =
    typeof navigator !== 'undefined' &&
    navigator.locks &&
    typeof navigator.locks.request === 'function'
      ? navigator.locks
          .request('signal-web-live-notif-claim', () => claimAndBuild())
          .catch(() => claimAndBuild())
      : Promise.resolve(claimAndBuild());

  return acquire.then(async (payload) => {
    if (!payload) return false;
    try {
      return await showBrowserNotification(
        payload.title,
        {
          body: payload.body,
          tag: payload.tag,
          icon: payload.icon,
          conversationId: payload.conversationId,
          timestampMs: payload.timestampMs,
        },
        () => onOpenConversation(payload.conversationId)
      );
    } catch {
      return false;
    }
  });
}

export function notifySwActiveChat(
  conversationId: string | null,
  visible: boolean,
  focused = typeof document !== 'undefined' ? document.hasFocus() : false
): void {
  updateSharedActiveChat(TAB_ID, conversationId, visible, focused, safeLocalStorage());
  if (typeof navigator === 'undefined' || !('serviceWorker' in navigator)) return;
  navigator.serviceWorker.controller?.postMessage({
    type: 'active_chat',
    conversation_id: conversationId,
    visible,
  });
}
