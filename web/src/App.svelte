<script lang="ts">
  import { onMount } from 'svelte';
  import { api, connectEvents } from './lib/api';
  import {
    notifySwActiveChat,
    registerServiceWorker,
    syncExistingPushSubscription,
  } from './lib/push';
  import type { AuthStatus, ChatMessage, Conversation, DeviceStatus, ServerEvent } from './lib/types';
  import LoginScreen from './lib/components/LoginScreen.svelte';
  import LinkScreen from './lib/components/LinkScreen.svelte';
  import Sidebar from './lib/components/Sidebar.svelte';
  import ChatView from './lib/components/ChatView.svelte';
  import NewChatModal from './lib/components/NewChatModal.svelte';
  import SettingsModal from './lib/components/SettingsModal.svelte';

  let auth = $state<AuthStatus | null>(null);
  let status = $state<DeviceStatus | null>(null);
  let wsConnected = $state(false);
  let conversations = $state<Conversation[]>([]);
  let activeId = $state<string | null>(null);
  let messagesByConv = $state<Record<string, ChatMessage[]>>({});
  let hasMoreByConv = $state<Record<string, boolean>>({});
  let loadingOlderByConv = $state<Record<string, boolean>>({});
  let typingByConv = $state<Record<string, string[]>>({});
  let showNewChat = $state(false);
  let showSettings = $state(false);
  let toast = $state<{ msg: string; error: boolean } | null>(null);
  let theme = $state<'light' | 'dark'>('dark');

  let stopWs: (() => void) | null = null;
  let toastTimer: ReturnType<typeof setTimeout> | null = null;
  let selectSeq = 0;
  const convFetchEpoch = new Map<string, number>();
  const oldestFetchedTsByConv = new Map<string, number>();
  const inflightFetchBuffers = new Map<string, Set<ServerEvent[]>>();

  function bumpConvEpoch(convId: string): number {
    const next = (convFetchEpoch.get(convId) ?? 0) + 1;
    convFetchEpoch.set(convId, next);
    return next;
  }

  function isExpiredMessage(msg: ChatMessage, now = Date.now()): boolean {
    return (
      msg.expires_in_seconds !== null &&
      msg.expires_in_seconds > 0 &&
      msg.expire_start_ms !== null &&
      msg.expire_start_ms + msg.expires_in_seconds * 1000 <= now
    );
  }

  function beginFetchBuffer(convId: string): { events: ServerEvent[]; release: () => void } {
    const events: ServerEvent[] = [];
    let buffers = inflightFetchBuffers.get(convId);
    if (!buffers) {
      buffers = new Set();
      inflightFetchBuffers.set(convId, buffers);
    }
    buffers.add(events);
    return {
      events,
      release: () => {
        buffers.delete(events);
        if (buffers.size === 0) inflightFetchBuffers.delete(convId);
      },
    };
  }

  function showToast(msg: string, error = false) {
    toast = { msg, error };
    if (toastTimer) clearTimeout(toastTimer);
    toastTimer = setTimeout(() => (toast = null), 4200);
  }

  function applyTheme(t: 'light' | 'dark') {
    theme = t;
    document.documentElement.dataset.theme = t;
    localStorage.setItem('signal_web_theme', t);
  }

  function sortConversations(list: Conversation[]): Conversation[] {
    return [...list].sort((a, b) => {
      if (a.archived !== b.archived) return a.archived ? 1 : -1;
      const ap = a.pinned_order ?? Number.MAX_SAFE_INTEGER;
      const bp = b.pinned_order ?? Number.MAX_SAFE_INTEGER;
      if (ap !== bp) return ap - bp;
      return (b.last_message_ts ?? 0) - (a.last_message_ts ?? 0);
    });
  }

  function upsertConv(conv: Conversation) {
    const idx = conversations.findIndex((c) => c.id === conv.id);
    if (idx >= 0) {
      conversations[idx] = conv;
      conversations = sortConversations(conversations);
    } else {
      conversations = sortConversations([conv, ...conversations]);
    }
  }

  function upsertMsg(msg: ChatMessage, allowInsert = true) {
    const list = messagesByConv[msg.conversation_id] ?? [];
    const idx = list.findIndex((m) => m.id === msg.id);
    if (isExpiredMessage(msg)) {
      if (idx >= 0) {
        messagesByConv = {
          ...messagesByConv,
          [msg.conversation_id]: list.filter((m) => m.id !== msg.id),
        };
      }
      return;
    }
    if (idx >= 0) {
      // Never let a stale edit/response overwrite a deletion tombstone.
      if (list[idx].deleted && !msg.deleted) return;
      const next = [...list];
      next[idx] = msg;
      messagesByConv = { ...messagesByConv, [msg.conversation_id]: next };
    } else if (allowInsert) {
      const next = [...list, msg].sort((a, b) => a.timestamp_ms - b.timestamp_ms);
      messagesByConv = { ...messagesByConv, [msg.conversation_id]: next };
    }
  }

  function applyMessageEvent(ev: ServerEvent) {
    switch (ev.type) {
      case 'message_new':
        upsertMsg(ev.message, true);
        break;
      case 'message_updated':
        upsertMsg(ev.message, false);
        break;
      case 'message_deleted': {
        const list = messagesByConv[ev.conversation_id];
        if (list) {
          messagesByConv = {
            ...messagesByConv,
            [ev.conversation_id]: list.map((m) =>
              m.id === ev.message_id ? { ...m, deleted: true, body: null } : m
            ),
          };
        }
        break;
      }
      case 'reaction_updated': {
        const list = messagesByConv[ev.conversation_id];
        if (list) {
          messagesByConv = {
            ...messagesByConv,
            [ev.conversation_id]: list.map((m) => {
              if (m.id !== ev.message_id) return m;
              const filtered = m.reactions.filter((r) => r.author_aci !== ev.author_aci);
              if (!ev.removed) {
                filtered.push({
                  author_aci: ev.author_aci,
                  emoji: ev.emoji,
                  sent_timestamp_ms: Date.now(),
                });
              }
              return { ...m, reactions: filtered };
            }),
          };
        }
        break;
      }
      case 'receipt_updated': {
        const list = messagesByConv[ev.conversation_id];
        if (list) {
          messagesByConv = {
            ...messagesByConv,
            [ev.conversation_id]: list.map((m) =>
              m.id === ev.message_id ? { ...m, delivery_status: ev.delivery_status } : m
            ),
          };
        }
        break;
      }
    }
  }

  function recordInflightEvent(convId: string, ev: ServerEvent) {
    const buffers = inflightFetchBuffers.get(convId);
    if (!buffers) return;
    for (const buf of buffers) {
      buf.push(ev);
    }
  }

  function handleEvent(ev: ServerEvent) {
    switch (ev.type) {
      case 'status': {
        const wasLinked = status?.linked ?? false;
        status = ev.status;
        if (ev.status.linked && ev.status.state === 'connected' && !wasLinked) {
          loadConversations();
        }
        break;
      }
      case 'link_qr':
        if (status) {
          status = { ...status, qr_svg: ev.qr_svg, qr_url: ev.qr_url, state: 'awaiting_qr_scan' };
        }
        break;
      case 'history_transfer':
        if (status) {
          status = { ...status, history_transfer: ev.progress };
        }
        if (ev.progress.phase === 'completed') {
          showToast(
            `Imported ${ev.progress.messages_imported.toLocaleString()} messages from your phone`
          );
          loadConversations();
        }
        break;
      case 'conversation_updated': {
        upsertConv(ev.conversation);
        const existing = messagesByConv[ev.conversation.id];
        if (existing?.some((m) => isExpiredMessage(m))) {
          messagesByConv = {
            ...messagesByConv,
            [ev.conversation.id]: existing.filter((m) => !isExpiredMessage(m)),
          };
        }
        break;
      }
      case 'message_new':
      case 'message_updated':
        recordInflightEvent(ev.message.conversation_id, ev);
        applyMessageEvent(ev);
        if (
          ev.type === 'message_new' &&
          ev.message.conversation_id === activeId &&
          !ev.message.is_outgoing &&
          document.visibilityState === 'visible'
        ) {
          api.markRead(ev.message.conversation_id, ev.message.sender_aci, [ev.message.timestamp_ms]).catch(() => {});
        }
        break;
      case 'message_deleted':
      case 'reaction_updated':
      case 'receipt_updated':
        recordInflightEvent(ev.conversation_id, ev);
        applyMessageEvent(ev);
        break;
      case 'typing': {
        const cur = typingByConv[ev.conversation_id] ?? [];
        const next = ev.started
          ? [...new Set([...cur, ev.sender_aci])]
          : cur.filter((s) => s !== ev.sender_aci);
        typingByConv = { ...typingByConv, [ev.conversation_id]: next };
        break;
      }
      case 'sync_completed':
        loadConversations();
        break;
      case 'notice':
        showToast(ev.message, ev.level === 'error');
        break;
    }
  }

  async function loadConversations() {
    try {
      const res = await api.listConversations();
      conversations = sortConversations(res.conversations);
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to load chats', true);
    }
  }

  async function selectConversation(id: string) {
    activeId = id;
    const seq = ++selectSeq;
    const epoch = bumpConvEpoch(id);
    const buf = beginFetchBuffer(id);
    try {
      const res = await api.listMessages(id, undefined, 60);
      if (seq !== selectSeq || activeId !== id || (convFetchEpoch.get(id) ?? 0) !== epoch) {
        return;
      }
      if (res.messages.length > 0) {
        oldestFetchedTsByConv.set(id, res.messages[0].timestamp_ms);
      } else {
        oldestFetchedTsByConv.delete(id);
      }
      const freshMessages = res.messages.filter((m) => !isExpiredMessage(m));
      messagesByConv = { ...messagesByConv, [id]: freshMessages };
      for (const ev of buf.events) {
        applyMessageEvent(ev);
      }
      hasMoreByConv = { ...hasMoreByConv, [id]: res.has_more };
      const latest = messagesByConv[id] ?? freshMessages;
      const conv = conversations.find((c) => c.id === id);
      if (conv && conv.unread_count > 0 && activeId === id) {
        const readUpToTs = latest.at(-1)?.timestamp_ms ?? 0;
        const unreadIncoming = latest.filter((m) => !m.is_outgoing).slice(-10);
        const lastSender = unreadIncoming.at(-1)?.sender_aci;
        const tsList = unreadIncoming
          .filter((m) => m.sender_aci === lastSender)
          .map((m) => m.timestamp_ms);
        try {
          await api.markRead(id, lastSender, tsList);
          const currentConv = conversations.find((c) => c.id === id);
          if (
            currentConv &&
            seq === selectSeq &&
            activeId === id &&
            (currentConv.last_message_ts ?? 0) <= readUpToTs
          ) {
            upsertConv({ ...currentConv, unread_count: 0, marked_unread: false });
          }
        } catch {
          // Keep unread badge if marking read failed.
        }
      }
    } catch (err) {
      if (seq !== selectSeq || activeId !== id) return;
      showToast(err instanceof Error ? err.message : 'Failed to load messages', true);
    } finally {
      buf.release();
    }
  }

  async function loadOlder() {
    const convId = activeId;
    if (!convId || loadingOlderByConv[convId]) return;
    const oldest = oldestFetchedTsByConv.get(convId) ?? messagesByConv[convId]?.[0]?.timestamp_ms;
    if (!oldest) return;
    const epoch = convFetchEpoch.get(convId) ?? 0;
    loadingOlderByConv = { ...loadingOlderByConv, [convId]: true };
    const buf = beginFetchBuffer(convId);
    try {
      const res = await api.listMessages(convId, oldest, 60);
      // Discard if a full refresh invalidated this pagination cursor while in flight.
      if (
        (convFetchEpoch.get(convId) ?? 0) !== epoch ||
        oldestFetchedTsByConv.get(convId) !== oldest
      ) {
        return;
      }
      if (res.messages.length > 0) {
        oldestFetchedTsByConv.set(convId, res.messages[0].timestamp_ms);
      }
      const latest = (messagesByConv[convId] ?? []).filter((m) => !isExpiredMessage(m));
      const existingIds = new Set(latest.map((m) => m.id));
      const olderUnique = res.messages.filter(
        (m) => !isExpiredMessage(m) && !existingIds.has(m.id)
      );
      messagesByConv = {
        ...messagesByConv,
        [convId]: [...olderUnique, ...latest].sort((a, b) => a.timestamp_ms - b.timestamp_ms),
      };
      for (const ev of buf.events) {
        applyMessageEvent(ev);
      }
      hasMoreByConv = { ...hasMoreByConv, [convId]: res.has_more };
    } finally {
      buf.release();
      loadingOlderByConv = { ...loadingOlderByConv, [convId]: false };
    }
  }

  async function bootstrap() {
    try {
      auth = await api.authStatus();
      if (!auth.authenticated) return;
      registerServiceWorker().then(() => syncExistingPushSubscription());
      status = await api.linkStatus();
      if (status.linked && status.state === 'connected') {
        await loadConversations();
        const urlChat = new URLSearchParams(window.location.search).get('chat');
        if (urlChat && conversations.some((c) => c.id === urlChat)) {
          await selectConversation(urlChat);
          window.history.replaceState({}, '', '/');
        }
      }
      if (stopWs) stopWs();
      stopWs = connectEvents(handleEvent, (open) => (wsConnected = open));
    } catch (err) {
      showToast(err instanceof Error ? err.message : 'Failed to connect', true);
    }
  }

  $effect(() => {
    notifySwActiveChat(activeId, document.visibilityState === 'visible');
  });

  onMount(() => {
    const saved = localStorage.getItem('signal_web_theme') as 'light' | 'dark' | null;
    const prefersDark = window.matchMedia('(prefers-color-scheme: dark)').matches;
    applyTheme(saved ?? (prefersDark ? 'dark' : 'light'));
    bootstrap();

    const onVisibility = () => {
      notifySwActiveChat(activeId, document.visibilityState === 'visible');
    };
    const onSwMessage = (ev: MessageEvent) => {
      const data = ev.data;
      if (data && data.type === 'open_chat' && typeof data.conversation_id === 'string') {
        selectConversation(data.conversation_id);
      }
    };
    document.addEventListener('visibilitychange', onVisibility);
    if ('serviceWorker' in navigator) {
      navigator.serviceWorker.addEventListener('message', onSwMessage);
    }

    return () => {
      document.removeEventListener('visibilitychange', onVisibility);
      if ('serviceWorker' in navigator) {
        navigator.serviceWorker.removeEventListener('message', onSwMessage);
      }
      if (stopWs) stopWs();
    };
  });

  let activeConv = $derived(conversations.find((c) => c.id === activeId) ?? null);
</script>

{#if !auth}
  <div class="boot"><div class="spinner"></div></div>
{:else if !auth.authenticated}
  <LoginScreen onSuccess={bootstrap} authMode={auth.auth_mode} />
{:else if !status}
  <div class="boot"><div class="spinner"></div></div>
{:else if !status.linked || status.state === 'awaiting_qr_scan' || status.state === 'linked_syncing_history'}
  <LinkScreen {status} onToast={showToast} />
{:else}
  <main class="shell" class:has-active={Boolean(activeConv)}>
    <div class="pane-side">
      <Sidebar
        {conversations}
        {activeId}
        {status}
        {wsConnected}
        onSelect={selectConversation}
        onOpenNewChat={() => (showNewChat = true)}
        onOpenSettings={() => (showSettings = true)}
      />
    </div>
    <div class="pane-main">
      {#if activeConv}
        <ChatView
          conversation={activeConv}
          ownAci={status.aci}
          messages={messagesByConv[activeConv.id] ?? []}
          hasMore={hasMoreByConv[activeConv.id] ?? false}
          loadingOlder={Boolean(loadingOlderByConv[activeConv.id])}
          typingSenders={typingByConv[activeConv.id] ?? []}
          onBack={() => {
            selectSeq++;
            activeId = null;
          }}
          onLoadOlder={loadOlder}
          onMessageSent={(msg, kind) => {
            const ev: ServerEvent =
              kind === 'new'
                ? { type: 'message_new', message: msg }
                : { type: 'message_updated', message: msg };
            recordInflightEvent(msg.conversation_id, ev);
            applyMessageEvent(ev);
          }}
          onToast={showToast}
          onConversationChanged={upsertConv}
        />
      {:else}
        <div class="empty-chat">
          <div class="empty-inner">
            <svg class="empty-logo" width="56" height="56" viewBox="0 0 100 100" aria-hidden="true">
              <circle cx="50" cy="50" r="44" fill="var(--accent)" opacity="0.16" />
              <path d="M30 48c0-11 9-20 20-20s20 9 20 20-9 20-20 20c-3 0-6-.7-9-2l-10 3 3-9c-2.5-3.3-4-7.5-4-12z" fill="var(--accent)" />
            </svg>
            <h2>Signal</h2>
            <p>Select a conversation to start messaging.</p>
          </div>
        </div>
      {/if}
    </div>
  </main>

  {#if showNewChat}
    <NewChatModal
      onClose={() => (showNewChat = false)}
      onStarted={(conv) => {
        upsertConv(conv);
        selectConversation(conv.id);
      }}
      onToast={showToast}
    />
  {/if}

  {#if showSettings}
    <SettingsModal
      {status}
      {auth}
      {theme}
      onToggleTheme={() => applyTheme(theme === 'dark' ? 'light' : 'dark')}
      onClose={() => (showSettings = false)}
      onLoggedOut={() => {
        if (stopWs) stopWs();
        auth = auth ? { ...auth, authenticated: false, identity: null } : null;
      }}
      onToast={showToast}
    />
  {/if}
{/if}

{#if toast}
  <div class="toast" class:error={toast.error}>{toast.msg}</div>
{/if}

<style>
  .boot {
    height: 100%;
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .shell {
    display: flex;
    width: 100%;
    height: 100%;
  }
  .pane-side {
    display: flex;
    height: 100%;
  }
  .pane-main {
    flex: 1;
    display: flex;
    height: 100%;
    min-width: 0;
  }
  .empty-chat {
    flex: 1;
    display: flex;
    align-items: center;
    justify-content: center;
    color: var(--text-muted);
    text-align: center;
  }
  .empty-inner h2 {
    margin: 0 0 0.35rem;
    color: var(--text);
  }
  .empty-inner p {
    margin: 0;
    font-size: 0.92rem;
  }

  @media (max-width: 768px) {
    .shell:not(.has-active) .pane-main {
      display: none;
    }
    .shell.has-active .pane-side {
      display: none;
    }
    .pane-side {
      width: 100%;
    }
  }
</style>
