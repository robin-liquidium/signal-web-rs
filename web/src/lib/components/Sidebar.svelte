<script lang="ts">
  import { api } from '../api';
  import type { Conversation, DeviceStatus, SearchHit } from '../types';

  interface Props {
    conversations: Conversation[];
    activeId: string | null;
    status: DeviceStatus;
    wsConnected: boolean;
    onSelect: (id: string) => void;
    onOpenNewChat: () => void;
    onOpenSettings: () => void;
  }
  let {
    conversations,
    activeId,
    status,
    wsConnected,
    onSelect,
    onOpenNewChat,
    onOpenSettings,
  }: Props = $props();

  let query = $state('');
  let showArchived = $state(false);
  let searchHits = $state<SearchHit[]>([]);
  let searching = $state(false);
  let searchTimer: ReturnType<typeof setTimeout> | null = null;

  let filtered = $derived.by(() => {
    const q = query.trim().toLowerCase();
    return conversations.filter((c) => {
      if (!showArchived && c.archived && !q) return false;
      if (!q) return true;
      return (
        c.title.toLowerCase().includes(q) ||
        (c.phone_number && c.phone_number.toLowerCase().includes(q)) ||
        (c.last_message_preview && c.last_message_preview.toLowerCase().includes(q))
      );
    });
  });

  function onQueryInput() {
    if (searchTimer) clearTimeout(searchTimer);
    const trimmed = query.trim();
    if (trimmed.length < 2) {
      searchHits = [];
      return;
    }
    searchTimer = setTimeout(async () => {
      searching = true;
      try {
        const res = await api.search(trimmed);
        searchHits = res.results;
      } catch {
        searchHits = [];
      } finally {
        searching = false;
      }
    }, 220);
  }

  function initials(title: string): string {
    const parts = title.trim().split(/\s+/);
    if (parts.length >= 2) return (parts[0][0] + parts[1][0]).toUpperCase();
    return title.slice(0, 2).toUpperCase() || '?';
  }

  function colorFor(id: string): string {
    const palette = ['#3a76f0', '#0ea5e9', '#10b981', '#8b5cf6', '#f59e0b', '#ec4899', '#14b8a6'];
    let h = 0;
    for (let i = 0; i < id.length; i++) h = (h * 31 + id.charCodeAt(i)) | 0;
    return palette[Math.abs(h) % palette.length];
  }

  function formatTime(ts: number | null): string {
    if (!ts) return '';
    const d = new Date(ts);
    const now = new Date();
    if (d.toDateString() === now.toDateString()) {
      return d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
    }
    const diffDays = (now.getTime() - d.getTime()) / 86_400_000;
    if (diffDays < 7) {
      return d.toLocaleDateString([], { weekday: 'short' });
    }
    return d.toLocaleDateString([], { month: 'short', day: 'numeric' });
  }
</script>

<aside class="sidebar">
  <header class="side-head">
    <div class="brand">
      <span
        class="dot"
        class:ok={wsConnected && status.state === 'connected'}
        class:warn={!wsConnected || status.state === 'reconnecting'}
        title={wsConnected ? status.state : 'WebSocket reconnecting'}
      ></span>
      <span class="brand-title">Signal</span>
    </div>
    <div class="head-actions">
      <button class="btn btn-ghost" onclick={onOpenNewChat} title="New chat">✏️</button>
      <button class="btn btn-ghost" onclick={onOpenSettings} title="Settings">⚙️</button>
    </div>
  </header>

  <div class="search-wrap">
    <input
      class="input search-input"
      type="search"
      bind:value={query}
      oninput={onQueryInput}
      placeholder="Search chats & messages…"
    />
  </div>

  <div class="list">
    {#if query.trim().length >= 2}
      <div class="section-label">
        Messages {#if searching}(searching…){/if}
      </div>
      {#each searchHits as hit (hit.message_id)}
        <button
          class="hit-row"
          onclick={() => {
            onSelect(hit.conversation_id);
          }}
        >
          <div class="hit-top">
            <strong>{hit.conversation_title}</strong>
            <span class="time">{formatTime(hit.timestamp_ms)}</span>
          </div>
          <div class="hit-snippet">
            {#each hit.segments as seg}
              {#if seg.matched}<mark>{seg.text}</mark>{:else}{seg.text}{/if}
            {/each}
          </div>
        </button>
      {/each}
      {#if !searching && searchHits.length === 0}
        <div class="empty-mini">No message matches</div>
      {/if}
      <div class="section-label">Conversations</div>
    {/if}

    {#each filtered as conv (conv.id)}
      <button
        class="conv-row"
        class:active={conv.id === activeId}
        onclick={() => onSelect(conv.id)}
      >
        <div class="avatar" style="background: {colorFor(conv.id)}">
          {conv.kind === 'self' ? '📝' : initials(conv.title)}
        </div>
        <div class="conv-body">
          <div class="conv-top">
            <span class="conv-title">
              {#if conv.pinned_order !== null}📌 {/if}
              {conv.title}
            </span>
            <span class="time">{formatTime(conv.last_message_ts)}</span>
          </div>
          <div class="conv-bottom">
            <span class="preview">
              {conv.last_message_preview || (conv.kind === 'group' ? 'Group chat' : 'No messages yet')}
            </span>
            {#if conv.unread_count > 0}
              <span class="badge">{conv.unread_count}</span>
            {/if}
          </div>
        </div>
      </button>
    {/each}

    {#if filtered.length === 0}
      <div class="empty-mini">No conversations yet</div>
    {/if}

    {#if conversations.some((c) => c.archived)}
      <button class="archived-toggle" onclick={() => (showArchived = !showArchived)}>
        {showArchived ? 'Hide archived chats' : 'Show archived chats'}
      </button>
    {/if}
  </div>
</aside>

<style>
  .sidebar {
    width: 320px;
    min-width: 280px;
    border-right: 1px solid var(--border);
    background: var(--bg-elevated);
    display: flex;
    flex-direction: column;
    height: 100%;
  }
  .side-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 0.8rem 0.9rem;
    border-bottom: 1px solid var(--border);
  }
  .brand {
    display: flex;
    align-items: center;
    gap: 0.5rem;
    font-weight: 700;
    font-size: 1.05rem;
  }
  .dot {
    width: 9px;
    height: 9px;
    border-radius: 50%;
    background: var(--text-muted);
  }
  .dot.ok {
    background: var(--success);
  }
  .dot.warn {
    background: var(--warn);
  }
  .head-actions {
    display: flex;
    gap: 0.2rem;
  }
  .search-wrap {
    padding: 0.65rem 0.8rem;
  }
  .search-input {
    padding: 0.48rem 0.75rem;
    font-size: 0.88rem;
  }
  .list {
    flex: 1;
    overflow-y: auto;
    padding: 0 0.45rem 0.75rem;
  }
  .section-label {
    font-size: 0.72rem;
    font-weight: 600;
    text-transform: uppercase;
    letter-spacing: 0.04em;
    color: var(--text-muted);
    padding: 0.6rem 0.5rem 0.3rem;
  }
  .conv-row {
    width: 100%;
    border: none;
    background: transparent;
    display: flex;
    align-items: center;
    gap: 0.7rem;
    padding: 0.6rem 0.55rem;
    border-radius: 12px;
    text-align: left;
  }
  .conv-row:hover {
    background: var(--bg-hover);
  }
  .conv-row.active {
    background: var(--bg-active);
  }
  .conv-body {
    flex: 1;
    min-width: 0;
  }
  .conv-top,
  .conv-bottom,
  .hit-top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 0.4rem;
  }
  .conv-title {
    font-weight: 600;
    font-size: 0.92rem;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .time {
    font-size: 0.73rem;
    color: var(--text-muted);
    flex-shrink: 0;
  }
  .preview {
    font-size: 0.82rem;
    color: var(--text-muted);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .badge {
    background: var(--accent);
    color: #fff;
    font-size: 0.72rem;
    font-weight: 700;
    min-width: 20px;
    height: 20px;
    padding: 0 6px;
    border-radius: 999px;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
  }
  .hit-row {
    width: 100%;
    border: none;
    background: transparent;
    text-align: left;
    padding: 0.5rem 0.55rem;
    border-radius: 10px;
    display: flex;
    flex-direction: column;
    gap: 0.2rem;
  }
  .hit-row:hover {
    background: var(--bg-hover);
  }
  .hit-snippet {
    font-size: 0.8rem;
    color: var(--text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .hit-snippet :global(mark) {
    background: color-mix(in srgb, var(--accent) 28%, transparent);
    color: var(--text);
    border-radius: 3px;
    padding: 0 2px;
  }
  .empty-mini {
    text-align: center;
    color: var(--text-muted);
    font-size: 0.82rem;
    padding: 0.9rem 0.5rem;
  }
  .archived-toggle {
    width: 100%;
    border: none;
    background: transparent;
    color: var(--text-muted);
    font-size: 0.8rem;
    padding: 0.7rem;
  }
  .archived-toggle:hover {
    color: var(--text);
  }

  @media (max-width: 768px) {
    .sidebar {
      width: 100%;
      border-right: none;
    }
  }
</style>
