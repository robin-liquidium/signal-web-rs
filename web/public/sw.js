// Signal Web Service Worker — handles background Web Push notifications (Helium, Chrome, Firefox, Safari)
// even when all Signal Web tabs are closed.

let activeChatState = { conversationId: null, visible: false };

self.addEventListener('install', () => {
  self.skipWaiting();
});

self.addEventListener('activate', (event) => {
  event.waitUntil(self.clients.claim());
});

self.addEventListener('message', (event) => {
  const data = event.data;
  if (data && data.type === 'active_chat') {
    activeChatState = {
      conversationId: data.conversation_id || null,
      visible: Boolean(data.visible),
    };
  }
});

self.addEventListener('push', (event) => {
  let payload = {
    title: 'Signal',
    body: 'New message',
    conversation_id: null,
    tag: 'sig-message',
    timestamp_ms: Date.now(),
  };

  if (event.data) {
    try {
      const parsed = event.data.json();
      if (parsed && typeof parsed === 'object') {
        payload = {
          title: typeof parsed.title === 'string' && parsed.title ? parsed.title : 'Signal',
          body: typeof parsed.body === 'string' && parsed.body ? parsed.body : 'New message',
          conversation_id: typeof parsed.conversation_id === 'string' ? parsed.conversation_id : null,
          tag: typeof parsed.tag === 'string' && parsed.tag ? parsed.tag : 'sig-message',
          timestamp_ms: typeof parsed.timestamp_ms === 'number' ? parsed.timestamp_ms : Date.now(),
        };
      }
    } catch {
      try {
        const text = event.data.text();
        if (text) payload.body = text;
      } catch {
        // fallback defaults
      }
    }
  }

  event.waitUntil(
    self.clients.matchAll({ type: 'window', includeUncontrolled: true }).then((clients) => {
      const isTest = payload.tag === 'sig-test';
      const viewingSameChat =
        !isTest &&
        payload.conversation_id &&
        activeChatState.visible &&
        activeChatState.conversationId === payload.conversation_id &&
        clients.some((c) => c.visibilityState === 'visible' && c.focused);

      if (viewingSameChat) {
        return;
      }

      const targetUrl = payload.conversation_id
        ? `/?chat=${encodeURIComponent(payload.conversation_id)}`
        : '/';

      return self.registration.showNotification(payload.title, {
        body: payload.body,
        tag: payload.tag,
        renotify: true,
        icon: '/icon.svg',
        badge: '/icon.svg',
        timestamp: payload.timestamp_ms,
        data: {
          conversation_id: payload.conversation_id,
          url: targetUrl,
        },
      });
    })
  );
});

self.addEventListener('notificationclick', (event) => {
  event.notification.close();
  const data = event.notification.data || {};
  const targetUrl = typeof data.url === 'string' ? data.url : '/';
  const convId = typeof data.conversation_id === 'string' ? data.conversation_id : null;

  event.waitUntil(
    self.clients.matchAll({ type: 'window', includeUncontrolled: true }).then((clients) => {
      for (const client of clients) {
        if ('focus' in client) {
          return client.focus().then((focused) => {
            if (convId && focused) {
              focused.postMessage({ type: 'open_chat', conversation_id: convId });
            }
            return focused;
          });
        }
      }
      if (self.clients.openWindow) {
        return self.clients.openWindow(targetUrl);
      }
    })
  );
});
