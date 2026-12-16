import type {
  AuthStatus,
  ChatMessage,
  Contact,
  Conversation,
  DeviceStatus,
  PushConfig,
  PushDeliveryReport,
  PushPreviewMode,
  SearchHit,
  ServerEvent,
} from './types';

async function request<T>(path: string, init?: RequestInit): Promise<T> {
  const res = await fetch(path, {
    credentials: 'same-origin',
    ...init,
  });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) {
    throw new Error(data.error || `HTTP ${res.status}`);
  }
  return data as T;
}

export const api = {
  authStatus: () => request<AuthStatus>('/api/auth/status'),
  login: (password: string) =>
    request<{ ok: boolean }>('/api/auth/login', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ password }),
    }),
  logout: () => request<{ ok: boolean }>('/api/auth/logout', { method: 'POST' }),
  logoutAll: () => request<{ ok: boolean }>('/api/auth/logout-all', { method: 'POST' }),

  linkStatus: () => request<DeviceStatus>('/api/link/status'),
  startLink: (deviceName?: string) =>
    request<{ ok: boolean }>('/api/link/start', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ device_name: deviceName || undefined }),
    }),
  cancelLink: () => request<{ ok: boolean }>('/api/link/cancel', { method: 'POST' }),
  skipHistory: () => request<{ ok: boolean }>('/api/link/skip-history', { method: 'POST' }),
  unlink: () => request<{ ok: boolean }>('/api/link/unlink', { method: 'POST' }),
  syncStorage: () =>
    request<{ ok: boolean; contacts: number; groups: number }>('/api/sync', { method: 'POST' }),

  listConversations: () => request<{ conversations: Conversation[] }>('/api/conversations'),
  listContacts: () => request<{ contacts: Contact[] }>('/api/contacts'),
  startChat: (identifier: string) =>
    request<{ conversation: Conversation }>('/api/conversations', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ identifier }),
    }),
  updateConversation: (
    id: string,
    patch: { archived?: boolean; pinned_order?: number | null; muted_until_ms?: number | null }
  ) =>
    request<{ conversation: Conversation }>(`/api/conversations/${encodeURIComponent(id)}`, {
      method: 'PATCH',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(patch),
    }),

  listMessages: (conversationId: string, beforeTs?: number, limit = 60) => {
    const qs = new URLSearchParams({ limit: String(limit) });
    if (beforeTs !== undefined) qs.set('before_ts', String(beforeTs));
    return request<{ messages: ChatMessage[]; has_more: boolean }>(
      `/api/conversations/${encodeURIComponent(conversationId)}/messages?${qs.toString()}`
    );
  },

  sendMessage: (
    conversationId: string,
    opts: {
      body?: string;
      quote?: { timestamp_ms: number; author_aci: string; text?: string | null } | null;
      files?: File[];
    }
  ) => {
    const url = `/api/conversations/${encodeURIComponent(conversationId)}/messages`;
    if (opts.files && opts.files.length > 0) {
      const form = new FormData();
      if (opts.body?.trim()) form.append('body', opts.body);
      if (opts.quote) {
        form.append('quote_timestamp_ms', String(opts.quote.timestamp_ms));
        form.append('quote_author_aci', opts.quote.author_aci);
        if (opts.quote.text) form.append('quote_text', opts.quote.text);
      }
      for (const file of opts.files) {
        form.append('files', file, file.name);
      }
      return request<{ message: ChatMessage }>(url, { method: 'POST', body: form });
    }
    return request<{ message: ChatMessage }>(url, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        body: opts.body,
        quote_timestamp_ms: opts.quote?.timestamp_ms,
        quote_author_aci: opts.quote?.author_aci,
        quote_text: opts.quote?.text ?? undefined,
      }),
    });
  },

  markRead: (conversationId: string, senderAci?: string, timestamps: number[] = []) =>
    request<{ ok: boolean }>(`/api/conversations/${encodeURIComponent(conversationId)}/read`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ sender_aci: senderAci, timestamps }),
    }),

  sendTyping: (conversationId: string, started: boolean) =>
    request<{ ok: boolean }>(`/api/conversations/${encodeURIComponent(conversationId)}/typing`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ started }),
    }),

  react: (
    conversationId: string,
    targetAuthorAci: string,
    targetTimestampMs: number,
    emoji: string,
    remove = false
  ) =>
    request<{ ok: boolean }>('/api/messages/react', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        conversation_id: conversationId,
        target_author_aci: targetAuthorAci,
        target_timestamp_ms: targetTimestampMs,
        emoji,
        remove,
      }),
    }),

  editMessage: (conversationId: string, targetTimestampMs: number, body: string) =>
    request<{ message: ChatMessage }>('/api/messages/edit', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        conversation_id: conversationId,
        target_timestamp_ms: targetTimestampMs,
        body,
      }),
    }),

  deleteMessage: (conversationId: string, targetTimestampMs: number) =>
    request<{ ok: boolean }>('/api/messages/delete', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        conversation_id: conversationId,
        target_timestamp_ms: targetTimestampMs,
      }),
    }),

  search: (q: string, conversationId?: string) => {
    const qs = new URLSearchParams({ q });
    if (conversationId) qs.set('conversation_id', conversationId);
    return request<{ results: SearchHit[] }>(`/api/search?${qs.toString()}`);
  },

  pushConfig: () => request<PushConfig>('/api/push/config'),
  pushSubscribe: (body: {
    endpoint: string;
    p256dh: string;
    auth: string;
    preview_mode: PushPreviewMode;
  }) =>
    request<{ ok: boolean }>('/api/push/subscribe', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body),
    }),
  pushUnsubscribe: (endpoint: string) =>
    request<{ ok: boolean }>('/api/push/unsubscribe', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ endpoint }),
    }),
  pushTest: (endpoint?: string | null) =>
    request<{ ok: boolean; results: PushDeliveryReport[] }>('/api/push/test', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ endpoint: endpoint || undefined }),
    }),
};

export function connectEvents(
  onEvent: (ev: ServerEvent) => void,
  onConnectionChange: (open: boolean) => void
): () => void {
  let closed = false;
  let ws: WebSocket | null = null;
  let retryTimer: ReturnType<typeof setTimeout> | null = null;
  let attempt = 0;

  function open() {
    if (closed) return;
    const proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
    ws = new WebSocket(`${proto}//${location.host}/api/ws`);
    ws.onopen = () => {
      attempt = 0;
      onConnectionChange(true);
    };
    ws.onmessage = (e) => {
      try {
        onEvent(JSON.parse(e.data) as ServerEvent);
      } catch {
        // ignore malformed frame
      }
    };
    ws.onclose = () => {
      onConnectionChange(false);
      if (!closed) {
        const delay = Math.min(1000 * Math.pow(1.6, attempt++), 15000);
        retryTimer = setTimeout(open, delay);
      }
    };
    ws.onerror = () => {
      ws?.close();
    };
  }

  open();
  return () => {
    closed = true;
    if (retryTimer) clearTimeout(retryTimer);
    ws?.close();
  };
}
