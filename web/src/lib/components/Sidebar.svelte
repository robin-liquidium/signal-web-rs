<script lang="ts">
  import { api } from '../api';
  import { extractDroppedFiles, isFileDrag } from '../files';
  import type { Conversation, DeviceStatus, SearchHit } from '../types';
  import Avatar from './Avatar.svelte';
  import MarkdownText from './MarkdownText.svelte';

  interface Props {
    conversations: Conversation[];
    activeId: string | null;
    status: DeviceStatus;
    wsConnected: boolean;
    draggingFiles?: boolean;
    onSelect: (id: string) => void;
    onOpenNewChat: () => void;
    onOpenSettings: () => void;
    onDropFiles?: (convId: string, files: File[], skippedDirectories: number) => void;
  }
  let {
    conversations,
    activeId,
    status,
    wsConnected,
    draggingFiles = false,
    onSelect,
    onOpenNewChat,
    onOpenSettings,
    onDropFiles,
  }: Props = $props();

  let query = $state('');
  let showArchived = $state(false);
  let searchHits = $state<SearchHit[]>([]);
  let searching = $state(false);
  let dropTargetId = $state<string | null>(null);
  let searchTimer: ReturnType<typeof setTimeout> | null = null;
  let searchSeq = 0;

  $effect(() => {
    if (!draggingFiles) {
      dropTargetId = null;
    }
  });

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
    const seq = ++searchSeq;
    const trimmed = query.trim();
    searchHits = [];
    if (trimmed.length < 2) {
      searching = false;
      return;
    }
    searching = true;
    searchTimer = setTimeout(async () => {
      try {
        const res = await api.search(trimmed);
        if (seq !== searchSeq) return;
        searchHits = res.results;
      } catch {
        if (seq !== searchSeq) return;
        searchHits = [];
      } finally {
        if (seq === searchSeq) searching = false;
      }
    }, 220);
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
      <span class="brand-title">Chats</span>
    </div>
    <div class="head-actions">
      <button type="button" class="icon-btn" onclick={onOpenNewChat} title="New chat" aria-label="New chat">
        <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
          <path d="M11 4H4a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2v-7" />
          <path d="M18.5 2.5a2.121 2.121 0 0 1 3 3L12 15l-4 1 1-4 9.5-9.5z" />
        </svg>
      </button>
      <button type="button" class="icon-btn" onclick={onOpenSettings} title="Settings" aria-label="Settings">
        <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
          <circle cx="12" cy="12" r="3" />
          <path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z" />
        </svg>
      </button>
    </div>
  </header>

  <div class="search-wrap">
    <div class="search-pill">
      <svg class="search-icon" width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
        <circle cx="11" cy="11" r="8" />
        <line x1="21" y1="21" x2="16.65" y2="16.65" />
      </svg>
      <input
        class="search-input"
        type="search"
        bind:value={query}
        oninput={onQueryInput}
        placeholder="Search"
      />
    </div>
  </div>

  <div class="list">
    {#if query.trim().length >= 2}
      <div class="section-label">
        Messages {#if searching}(searching…){/if}
      </div>
      {#each searchHits as hit (hit.message_id)}
        <button
          type="button"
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
        type="button"
        class="conv-row"
        class:active={conv.id === activeId}
        class:unread={conv.unread_count > 0}
        class:drop-target={dropTargetId === conv.id}
        onclick={() => onSelect(conv.id)}
        ondragover={(e) => {
          if (!isFileDrag(e.dataTransfer)) return;
          e.preventDefault();
          e.stopPropagation();
          if (e.dataTransfer) e.dataTransfer.dropEffect = 'copy';
          dropTargetId = conv.id;
        }}
        ondragleave={(e) => {
          if (!e.currentTarget.contains(e.relatedTarget as Node | null) && dropTargetId === conv.id) {
            dropTargetId = null;
          }
        }}
        ondrop={(e) => {
          if (!isFileDrag(e.dataTransfer)) return;
          e.preventDefault();
          e.stopPropagation();
          dropTargetId = null;
          const { files, skippedDirectories } = extractDroppedFiles(e.dataTransfer);
          onDropFiles?.(conv.id, files, skippedDirectories);
        }}
      >
        <Avatar
          conversationId={conv.id}
          title={conv.title}
          kind={conv.kind}
          size={44}
        />
        <div class="conv-body">
          <div class="conv-top">
            <span class="conv-title">{conv.title}</span>
            <span class="conv-meta">
              {#if conv.pinned_order !== null}
                <svg class="pin-icon" width="12" height="12" viewBox="0 0 24 24" fill="currentColor" aria-label="Pinned">
                  <path d="M12 17v5M9 10.76a2 2 0 0 1-1.11 1.79l-1.78.9A2 2 0 0 0 5 15.24V16a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1v-.76a2 2 0 0 0-1.11-1.79l-1.78-.9A2 2 0 0 1 15 10.76V7a1 1 0 0 1 1-1 2 2 0 0 0 0-4H8a2 2 0 0 0 0 4 1 1 0 0 1 1 1z" />
                </svg>
              {/if}
              <span class="time">{formatTime(conv.last_message_ts)}</span>
            </span>
          </div>
          <div class="conv-bottom">
            <span class="preview">
              {#if dropTargetId === conv.id}
                <span class="drop-hint">Drop to attach files…</span>
              {:else if conv.last_message_preview}
                <MarkdownText text={conv.last_message_preview} inline />
              {:else}
                {conv.kind === 'group' ? 'Group chat' : 'No messages yet'}
              {/if}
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
      <button type="button" class="archived-toggle" onclick={() => (showArchived = !showArchived)}>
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
    padding: 0.65rem 0.9rem;
    min-height: 58px;
  }
  .brand {
    display: flex;
    align-items: center;
    gap: 0.5rem;
    font-weight: 700;
    font-size: 1.15rem;
  }
  .dot {
    width: 8px;
    height: 8px;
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
    align-items: center;
    gap: 0.15rem;
  }
  .search-wrap {
    padding: 0 0.75rem 0.6rem;
  }
  .search-pill {
    display: flex;
    align-items: center;
    gap: 0.45rem;
    background: var(--bg);
    border: 1px solid var(--border);
    border-radius: 999px;
    padding: 0.38rem 0.75rem;
    transition: border-color 0.14s;
  }
  .search-pill:focus-within {
    border-color: var(--accent);
  }
  .search-icon {
    color: var(--text-muted);
    flex-shrink: 0;
  }
  .search-input {
    width: 100%;
    border: none;
    background: transparent;
    color: var(--text);
    outline: none;
    font-size: 0.87rem;
    padding: 0;
  }
  .search-input::placeholder {
    color: var(--text-muted);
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
    gap: 0.75rem;
    padding: 0.55rem 0.6rem;
    border-radius: 12px;
    text-align: left;
    transition: background 0.12s;
  }
  .conv-row:hover {
    background: var(--bg-hover);
  }
  .conv-row.active {
    background: var(--bg-active);
  }
  .conv-row.drop-target {
    background: color-mix(in srgb, var(--accent) 18%, var(--bg-hover));
    box-shadow: inset 0 0 0 2px var(--accent);
  }
  .drop-hint {
    color: var(--accent);
    font-weight: 600;
  }
  .conv-body {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 0.14rem;
  }
  .conv-top,
  .conv-bottom,
  .hit-top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 0.45rem;
  }
  .conv-title {
    font-weight: 500;
    font-size: 0.93rem;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .conv-row.unread .conv-title {
    font-weight: 700;
  }
  .conv-meta {
    display: inline-flex;
    align-items: center;
    gap: 0.3rem;
    flex-shrink: 0;
  }
  .pin-icon {
    color: var(--text-muted);
  }
  .time {
    font-size: 0.72rem;
    color: var(--text-muted);
    flex-shrink: 0;
  }
  .preview {
    font-size: 0.83rem;
    color: var(--text-muted);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .conv-row.unread .preview {
    color: var(--text);
    font-weight: 500;
  }
  .badge {
    background: var(--accent);
    color: #fff;
    font-size: 0.71rem;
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
