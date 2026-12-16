import { api } from './api';
import type { PushPreviewMode } from './types';

export interface PushUiState {
  supported: boolean;
  permission: NotificationPermission | 'unsupported';
  subscribed: boolean;
  endpoint: string | null;
  previewMode: PushPreviewMode;
}

const PREVIEW_MODE_KEY = 'signal_web_push_preview_mode';

export function getSavedPreviewMode(): PushPreviewMode {
  const v = localStorage.getItem(PREVIEW_MODE_KEY);
  if (v === 'sender_only' || v === 'generic') return v;
  return 'full';
}

export function savePreviewMode(mode: PushPreviewMode): void {
  localStorage.setItem(PREVIEW_MODE_KEY, mode);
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

export function isPushSupported(): boolean {
  return (
    typeof window !== 'undefined' &&
    'serviceWorker' in navigator &&
    'PushManager' in window &&
    'Notification' in window
  );
}

export async function registerServiceWorker(): Promise<ServiceWorkerRegistration | null> {
  if (!('serviceWorker' in navigator)) return null;
  try {
    return await navigator.serviceWorker.register('/sw.js', { scope: '/' });
  } catch {
    return null;
  }
}

export async function getPushState(): Promise<PushUiState> {
  const previewMode = getSavedPreviewMode();
  if (!isPushSupported()) {
    return {
      supported: false,
      permission: 'unsupported',
      subscribed: false,
      endpoint: null,
      previewMode,
    };
  }
  const permission = Notification.permission;
  const reg = (await navigator.serviceWorker.getRegistration('/')) ?? (await registerServiceWorker());
  if (!reg) {
    return { supported: false, permission, subscribed: false, endpoint: null, previewMode };
  }
  try {
    const sub = await reg.pushManager.getSubscription();
    return {
      supported: true,
      permission,
      subscribed: Boolean(sub),
      endpoint: sub?.endpoint ?? null,
      previewMode,
    };
  } catch {
    return { supported: true, permission, subscribed: false, endpoint: null, previewMode };
  }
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
  if (!isPushSupported() || Notification.permission !== 'granted') return;
  try {
    const reg = (await registerServiceWorker()) ?? (await navigator.serviceWorker.ready);
    if (!reg) return;
    const sub = await reg.pushManager.getSubscription();
    if (!sub) return;
    await syncSubscriptionToServer(sub, getSavedPreviewMode());
  } catch {
    // Non-fatal on startup; user can re-enable in Settings.
  }
}

export async function enablePush(previewMode: PushPreviewMode): Promise<PushUiState> {
  savePreviewMode(previewMode);
  if (!isPushSupported()) {
    throw new Error('Web Push is not supported in this browser or context (HTTPS required)');
  }

  const perm = await Notification.requestPermission();
  if (perm !== 'granted') {
    throw new Error(
      perm === 'denied'
        ? 'Notifications are blocked in browser site settings — allow them for this site and retry'
        : 'Notification permission was dismissed'
    );
  }

  const reg = (await registerServiceWorker()) ?? (await navigator.serviceWorker.ready);
  if (!reg) {
    throw new Error('Failed to register Service Worker (/sw.js)');
  }
  await navigator.serviceWorker.ready;

  const cfg = await api.pushConfig();
  const appServerKey = urlBase64ToUint8Array(cfg.vapid_public_key);

  let sub = await reg.pushManager.getSubscription();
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
    try {
      sub = await reg.pushManager.subscribe({
        userVisibleOnly: true,
        applicationServerKey: appServerKey,
      });
    } catch (err) {
      const detail = err instanceof Error ? err.message : String(err);
      throw new Error(
        `Browser push registration failed (${detail}). In Helium, make sure Helium Services → Web Push is enabled in browser settings.`
      );
    }
  }

  await syncSubscriptionToServer(sub, previewMode);
  return {
    supported: true,
    permission: 'granted',
    subscribed: true,
    endpoint: sub.endpoint,
    previewMode,
  };
}

export async function updatePushPreviewMode(previewMode: PushPreviewMode): Promise<void> {
  savePreviewMode(previewMode);
  if (!isPushSupported()) return;
  const reg = await navigator.serviceWorker.getRegistration('/');
  const sub = await reg?.pushManager.getSubscription();
  if (sub) {
    await syncSubscriptionToServer(sub, previewMode);
  }
}

export async function disablePush(): Promise<PushUiState> {
  const previewMode = getSavedPreviewMode();
  if (!isPushSupported()) {
    return {
      supported: false,
      permission: 'unsupported',
      subscribed: false,
      endpoint: null,
      previewMode,
    };
  }
  const reg = await navigator.serviceWorker.getRegistration('/');
  const sub = await reg?.pushManager.getSubscription();
  if (sub) {
    const endpoint = sub.endpoint;
    await sub.unsubscribe().catch(() => {});
    await api.pushUnsubscribe(endpoint).catch(() => {});
  }
  return {
    supported: true,
    permission: Notification.permission,
    subscribed: false,
    endpoint: null,
    previewMode,
  };
}

export function notifySwActiveChat(conversationId: string | null, visible: boolean): void {
  if (!('serviceWorker' in navigator)) return;
  navigator.serviceWorker.controller?.postMessage({
    type: 'active_chat',
    conversation_id: conversationId,
    visible,
  });
}
