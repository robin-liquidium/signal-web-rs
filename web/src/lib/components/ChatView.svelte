<script lang="ts">
  import { onDestroy, tick, untrack } from 'svelte';
  import { api } from '../api';
  import { formatDayLabel, sameCalendarDay } from '../format';
  import type { ChatMessage, Conversation } from '../types';
  import Avatar from './Avatar.svelte';
  import MessageBubble from './MessageBubble.svelte';

  interface Props {
    conversation: Conversation;
    ownAci: string | null;
    messages: ChatMessage[];
    hasMore: boolean;
    loadingOlder: boolean;
    typingSenders: string[];
    onBack: () => void;
    onLoadOlder: () => void;
    onMessageSent: (msg: ChatMessage, kind: 'new' | 'updated') => void;
    onToast: (msg: string, isError?: boolean) => void;
    onConversationChanged: (conv: Conversation) => void;
  }
  let {
    conversation,
    ownAci,
    messages,
    hasMore,
    loadingOlder,
    typingSenders,
    onBack,
    onLoadOlder,
    onMessageSent,
    onToast,
    onConversationChanged,
  }: Props = $props();

  let draftsByConv = $state<Record<string, string>>({});
  let draft = $state('');
  let sending = $state(false);
  let stagedFiles = $state<File[]>([]);
  let replyTo = $state<ChatMessage | null>(null);
  let editing = $state<ChatMessage | null>(null);
  let dragOver = $state(false);
  let lightbox = $state<{ url: string; alt: string } | null>(null);
  let openPopover = $state<{ id: string; kind: 'react' | 'more' } | null>(null);
  let highlightedMsgId = $state<string | null>(null);
  let highlightTimer: ReturnType<typeof setTimeout> | null = null;

  let scrollEl: HTMLDivElement | undefined = $state();
  let fileInputEl: HTMLInputElement | undefined = $state();
  let textareaEl: HTMLTextAreaElement | undefined = $state();
  let lastConvId = '';
  let lastMsgCount = 0;
  let lastFirstId: string | null = null;
  let lastLastId: string | null = null;
  let pendingScroll: { mode: 'bottom' } | { mode: 'preserve'; prevHeight: number; prevTop: number } | null = null;
  let typingSentAt = 0;

  const GROUP_WINDOW_MS = 3 * 60 * 1000;

  function canGroup(a: ChatMessage | undefined, b: ChatMessage | undefined): boolean {
    if (!a || !b) return false;
    if (a.deleted || b.deleted) return false;
    if (a.is_outgoing !== b.is_outgoing) return false;
    if (a.sender_aci !== b.sender_aci) return false;
    if (!sameCalendarDay(a.timestamp_ms, b.timestamp_ms)) return false;
    return Math.abs(b.timestamp_ms - a.timestamp_ms) <= GROUP_WINDOW_MS;
  }

  function resizeTextarea() {
    if (!textareaEl) return;
    textareaEl.style.height = 'auto';
    textareaEl.style.height = `${Math.min(textareaEl.scrollHeight, 140)}px`;
  }

  $effect.pre(() => {
    const convId = conversation.id;
    const count = messages.length;
    const firstId = messages[0]?.id ?? null;
    const lastId = messages.at(-1)?.id ?? null;
    const lastMsg = messages.at(-1);

    const convChanged = convId !== lastConvId;
    const prevId = lastConvId;
    const prevCount = lastMsgCount;
    const prevFirst = lastFirstId;
    const prevLast = lastLastId;

    lastConvId = convId;
    lastMsgCount = count;
    lastFirstId = firstId;
    lastLastId = lastId;

    if (convChanged) {
      untrack(() => {
        if (prevId) {
          draftsByConv = { ...draftsByConv, [prevId]: draft };
        }
        draft = draftsByConv[convId] ?? '';
        replyTo = null;
        editing = null;
        stagedFiles = [];
        openPopover = null;
        highlightedMsgId = null;
        if (highlightTimer) {
          clearTimeout(highlightTimer);
          highlightTimer = null;
        }
      });
      pendingScroll = { mode: 'bottom' };
      return;
    }

    if (prevCount === 0 && count > 0) {
      // Initial message batch arrived for the active conversation.
      pendingScroll = { mode: 'bottom' };
    } else if (
      scrollEl &&
      prevCount > 0 &&
      count > prevCount &&
      firstId !== prevFirst &&
      lastId === prevLast
    ) {
      // Older messages were prepended at the top: keep current viewport anchored.
      pendingScroll = {
        mode: 'preserve',
        prevHeight: scrollEl.scrollHeight,
        prevTop: scrollEl.scrollTop,
      };
    } else if (scrollEl && count > prevCount && lastId !== prevLast) {
      // New message(s) appended at the bottom: check near-bottom BEFORE DOM grows.
      const nearBottom =
        scrollEl.scrollHeight - scrollEl.scrollTop - scrollEl.clientHeight < 180;
      if (nearBottom || lastMsg?.is_outgoing) {
        pendingScroll = { mode: 'bottom' };
      }
    }
  });

  $effect(() => {
    // Depend on conversation and message list length/endpoints so this runs right after DOM updates.
    void conversation.id;
    void messages.length;
    void messages[0]?.id;
    void messages.at(-1)?.id;

    resizeTextarea();

    const action = pendingScroll;
    pendingScroll = null;
    if (!scrollEl || !action) return;

    if (action.mode === 'bottom') {
      scrollEl.scrollTop = scrollEl.scrollHeight;
    } else if (action.mode === 'preserve') {
      const delta = scrollEl.scrollHeight - action.prevHeight;
      scrollEl.scrollTop = action.prevTop + delta;
    }
  });

  async function submit() {
    if (sending) return;
    const targetConvId = conversation.id;
    const text = draft.trim();
    if (!text && stagedFiles.length === 0) return;

    sending = true;
    try {
      if (editing) {
        const res = await api.editMessage(targetConvId, editing.timestamp_ms, text);
        onMessageSent(res.message, 'updated');
        editing = null;
        if (conversation.id === targetConvId) draft = '';
        draftsByConv = { ...draftsByConv, [targetConvId]: '' };
      } else {
        const res = await api.sendMessage(targetConvId, {
          body: text || undefined,
          quote: replyTo
            ? {
                timestamp_ms: replyTo.timestamp_ms,
                author_aci: replyTo.sender_aci,
                text: replyTo.body,
              }
            : null,
          files: stagedFiles,
        });
        onMessageSent(res.message, 'new');
        if (conversation.id === targetConvId) draft = '';
        draftsByConv = { ...draftsByConv, [targetConvId]: '' };
        replyTo = null;
        stagedFiles = [];
      }
      await tick();
      resizeTextarea();
      if (scrollEl) scrollEl.scrollTop = scrollEl.scrollHeight;
    } catch (err) {
      onToast(err instanceof Error ? err.message : 'Failed to send message', true);
    } finally {
      sending = false;
    }
  }

  function onKeydown(e: KeyboardEvent) {
    if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) {
      e.preventDefault();
      submit();
      return;
    }
    const now = Date.now();
    if (now - typingSentAt > 4000) {
      typingSentAt = now;
      api.sendTyping(conversation.id, true).catch(() => {});
    }
  }

  function onPaste(e: ClipboardEvent) {
    const items = e.clipboardData?.files;
    if (items && items.length > 0) {
      stagedFiles = [...stagedFiles, ...Array.from(items)];
    }
  }

  function onDrop(e: DragEvent) {
    e.preventDefault();
    dragOver = false;
    if (e.dataTransfer?.files?.length) {
      stagedFiles = [...stagedFiles, ...Array.from(e.dataTransfer.files)];
    }
  }

  async function handleReact(msg: ChatMessage, emoji: string, remove: boolean) {
    try {
      await api.react(conversation.id, msg.sender_aci, msg.timestamp_ms, emoji, remove);
    } catch (err) {
      onToast(err instanceof Error ? err.message : 'Reaction failed', true);
    }
  }

  function jumpToQuote(timestampMs: number, authorAci: string | null) {
    const target =
      messages.find(
        (m) => m.timestamp_ms === timestampMs && (!authorAci || m.sender_aci === authorAci)
      ) ?? messages.find((m) => m.timestamp_ms === timestampMs);
    if (!target || !scrollEl) {
      onToast('Original message is older than loaded history');
      return;
    }
    const el = scrollEl.querySelector<HTMLElement>(`[data-msg-id="${CSS.escape(target.id)}"]`);
    if (el) {
      el.scrollIntoView({ behavior: 'smooth', block: 'center' });
      highlightedMsgId = target.id;
      if (highlightTimer) clearTimeout(highlightTimer);
      highlightTimer = setTimeout(() => {
        highlightedMsgId = null;
      }, 1600);
    }
  }

  async function handleDelete(msg: ChatMessage) {
    if (!confirm('Delete this message for everyone?')) return;
    try {
      await api.deleteMessage(conversation.id, msg.timestamp_ms);
    } catch (err) {
      onToast(err instanceof Error ? err.message : 'Delete failed', true);
    }
  }

  async function handleCopy(text: string) {
    try {
      await navigator.clipboard.writeText(text);
      onToast('Copied to clipboard');
    } catch {
      onToast('Could not copy text', true);
    }
  }

  async function togglePin() {
    try {
      const next = conversation.pinned_order === null ? 1 : null;
      const res = await api.updateConversation(conversation.id, { pinned_order: next });
      onConversationChanged(res.conversation);
    } catch (err) {
      onToast(err instanceof Error ? err.message : 'Failed to update chat', true);
    }
  }

  async function toggleArchive() {
    try {
      const res = await api.updateConversation(conversation.id, {
        archived: !conversation.archived,
      });
      onConversationChanged(res.conversation);
    } catch (err) {
      onToast(err instanceof Error ? err.message : 'Failed to update chat', true);
    }
  }

  onDestroy(() => {
    if (highlightTimer) clearTimeout(highlightTimer);
  });

  let canSend = $derived(!sending && (Boolean(draft.trim()) || stagedFiles.length > 0));
</script>

<svelte:window
  onclick={() => {
    if (openPopover) openPopover = null;
  }}
  onkeydown={(e) => {
    if (e.key === 'Escape' && !e.isComposing) {
      if (lightbox) lightbox = null;
      else if (openPopover) openPopover = null;
      else if (editing) {
        editing = null;
        draft = '';
        tick().then(resizeTextarea);
      } else if (replyTo) {
        replyTo = null;
      }
    }
  }}
/>

<!-- svelte-ignore a11y_no_static_element_interactions -->
<section
  class="chat-pane"
  class:drag-over={dragOver}
  ondragover={(e) => {
    e.preventDefault();
    dragOver = true;
  }}
  ondragleave={(e) => {
    if (!e.currentTarget.contains(e.relatedTarget as Node | null)) {
      dragOver = false;
    }
  }}
  ondrop={onDrop}
>
  <header class="chat-head">
    <div class="head-left">
      <button type="button" class="icon-btn back-btn" onclick={onBack} aria-label="Back">
        <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
          <line x1="19" y1="12" x2="5" y2="12" />
          <polyline points="12 19 5 12 12 5" />
        </svg>
      </button>
      <Avatar
        conversationId={conversation.id}
        title={conversation.title}
        kind={conversation.kind}
        size={36}
      />
      <div class="head-info">
        <div class="title">{conversation.title}</div>
        <div class="sub">
          {#if typingSenders.length > 0}
            <span class="typing">typing…</span>
          {:else if conversation.kind === 'group'}
            {conversation.member_count ?? 0} members
          {:else if conversation.phone_number}
            {conversation.phone_number}
          {:else if conversation.kind === 'self'}
            Note to Self
          {:else}
            Signal
          {/if}
        </div>
      </div>
    </div>
    <div class="head-right">
      <button
        type="button"
        class="icon-btn"
        class:active={conversation.pinned_order !== null}
        onclick={togglePin}
        title={conversation.pinned_order !== null ? 'Unpin chat' : 'Pin chat'}
        aria-label={conversation.pinned_order !== null ? 'Unpin chat' : 'Pin chat'}
      >
        <svg width="18" height="18" viewBox="0 0 24 24" fill={conversation.pinned_order !== null ? 'currentColor' : 'none'} stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
          <path d="M12 17v5" />
          <path d="M9 10.76a2 2 0 0 1-1.11 1.79l-1.78.9A2 2 0 0 0 5 15.24V16a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1v-.76a2 2 0 0 0-1.11-1.79l-1.78-.9A2 2 0 0 1 15 10.76V7a1 1 0 0 1 1-1 2 2 0 0 0 0-4H8a2 2 0 0 0 0 4 1 1 0 0 1 1 1z" />
        </svg>
      </button>
      <button
        type="button"
        class="icon-btn"
        class:active={conversation.archived}
        onclick={toggleArchive}
        title={conversation.archived ? 'Unarchive chat' : 'Archive chat'}
        aria-label={conversation.archived ? 'Unarchive chat' : 'Archive chat'}
      >
        <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
          <polyline points="21 8 21 21 3 21 3 8" />
          <rect x="1" y="3" width="22" height="5" rx="1" />
          <line x1="10" y1="12" x2="14" y2="12" />
        </svg>
      </button>
    </div>
  </header>

  <div class="messages" bind:this={scrollEl}>
    {#if hasMore}
      <div class="load-older">
        <button type="button" class="load-older-btn" onclick={onLoadOlder} disabled={loadingOlder}>
          {loadingOlder ? 'Loading…' : 'Load older messages'}
        </button>
      </div>
    {/if}

    {#each messages as msg, i (msg.id)}
      {@const prev = messages[i - 1]}
      {@const next = messages[i + 1]}
      {#if !prev || !sameCalendarDay(prev.timestamp_ms, msg.timestamp_ms)}
        <div class="date-sep">
          <span>{formatDayLabel(msg.timestamp_ms)}</span>
        </div>
      {/if}
      <MessageBubble
        message={msg}
        {ownAci}
        isGroup={conversation.kind === 'group'}
        groupedTop={canGroup(prev, msg)}
        groupedBottom={canGroup(msg, next)}
        popoverBelow={i < 2}
        highlighted={highlightedMsgId === msg.id}
        activePopover={openPopover?.id === msg.id ? openPopover.kind : null}
        onTogglePopover={(kind) => {
          openPopover = kind ? { id: msg.id, kind } : null;
        }}
        onReply={(m) => {
          editing = null;
          replyTo = m;
          textareaEl?.focus();
        }}
        onEdit={(m) => {
          replyTo = null;
          editing = m;
          draft = m.body || '';
          tick().then(() => {
            resizeTextarea();
            textareaEl?.focus();
          });
        }}
        onDelete={handleDelete}
        onReact={handleReact}
        onCopy={handleCopy}
        onOpenImage={(url, alt) => (lightbox = { url, alt })}
        onJumpToQuote={jumpToQuote}
      />
    {/each}
  </div>

  {#if replyTo || editing || stagedFiles.length > 0}
    <div class="composer-banner">
      {#if replyTo}
        <div class="banner-row accent">
          <div class="banner-text">
            <span class="banner-label">Replying to {replyTo.is_outgoing ? 'yourself' : replyTo.sender_name || conversation.title}</span>
            <span class="banner-preview">{replyTo.body?.slice(0, 100) || 'Attachment'}</span>
          </div>
          <button type="button" class="icon-btn" onclick={() => (replyTo = null)} aria-label="Cancel reply">
            <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round">
              <line x1="18" y1="6" x2="6" y2="18" />
              <line x1="6" y1="6" x2="18" y2="18" />
            </svg>
          </button>
        </div>
      {/if}
      {#if editing}
        <div class="banner-row accent">
          <div class="banner-text">
            <span class="banner-label">Editing message</span>
            <span class="banner-preview">{editing.body?.slice(0, 100)}</span>
          </div>
          <button
            type="button"
            class="icon-btn"
            onclick={() => {
              editing = null;
              draft = '';
              tick().then(resizeTextarea);
            }}
            aria-label="Cancel edit"
          >
            <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round">
              <line x1="18" y1="6" x2="6" y2="18" />
              <line x1="6" y1="6" x2="18" y2="18" />
            </svg>
          </button>
        </div>
      {/if}
      {#if stagedFiles.length > 0}
        <div class="staged-list">
          {#each stagedFiles as f, idx}
            <span class="staged-chip">
              <span class="staged-name">{f.name}</span>
              <button
                type="button"
                class="chip-x"
                onclick={() => (stagedFiles = stagedFiles.filter((_, i) => i !== idx))}
                aria-label="Remove file"
              >
                ×
              </button>
            </span>
          {/each}
        </div>
      {/if}
    </div>
  {/if}

  <form
    class="composer"
    onsubmit={(e) => {
      e.preventDefault();
      submit();
    }}
  >
    <input
      bind:this={fileInputEl}
      type="file"
      multiple
      hidden
      onchange={(e) => {
        const files = (e.currentTarget as HTMLInputElement).files;
        if (files?.length) stagedFiles = [...stagedFiles, ...Array.from(files)];
        (e.currentTarget as HTMLInputElement).value = '';
      }}
    />
    <button
      type="button"
      class="icon-btn"
      onclick={() => fileInputEl?.click()}
      title="Attach file"
      aria-label="Attach file"
    >
      <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
        <path d="M21.44 11.05l-9.19 9.19a6 6 0 0 1-8.49-8.49l9.19-9.19a4 4 0 0 1 5.66 5.66l-9.2 9.19a2 2 0 0 1-2.83-2.83l8.49-8.48" />
      </svg>
    </button>
    <div class="composer-pill">
      <textarea
        bind:this={textareaEl}
        class="composer-input"
        rows="1"
        bind:value={draft}
        oninput={resizeTextarea}
        onkeydown={onKeydown}
        onpaste={onPaste}
        placeholder="Signal message"
      ></textarea>
    </div>
    <button
      class="send-btn"
      class:ready={canSend}
      type="submit"
      disabled={!canSend}
      title={editing ? 'Save edit' : 'Send'}
      aria-label={editing ? 'Save edit' : 'Send'}
    >
      {#if editing}
        <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round">
          <polyline points="20 6 9 17 4 12" />
        </svg>
      {:else}
        <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round">
          <line x1="12" y1="19" x2="12" y2="5" />
          <polyline points="5 12 12 5 19 12" />
        </svg>
      {/if}
    </button>
  </form>
</section>

{#if lightbox}
  <!-- svelte-ignore a11y_click_events_have_key_events -->
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <div class="modal-backdrop" onclick={() => (lightbox = null)}>
    <img class="lightbox-img" src={lightbox.url} alt={lightbox.alt} />
  </div>
{/if}

<style>
  .chat-pane {
    flex: 1;
    display: flex;
    flex-direction: column;
    height: 100%;
    min-width: 0;
    background: var(--bg);
  }
  .chat-pane.drag-over {
    outline: 3px dashed var(--accent);
    outline-offset: -6px;
  }
  .chat-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 0.6rem 1rem;
    border-bottom: 1px solid var(--border);
    background: var(--bg-elevated);
    min-height: 58px;
  }
  .head-left {
    display: flex;
    align-items: center;
    gap: 0.7rem;
    min-width: 0;
  }
  .head-info {
    min-width: 0;
  }
  .back-btn {
    display: none;
  }
  .title {
    font-weight: 600;
    font-size: 0.96rem;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .sub {
    font-size: 0.76rem;
    color: var(--text-muted);
    line-height: 1.2;
  }
  .typing {
    color: var(--accent);
    font-weight: 500;
  }
  .head-right {
    display: flex;
    align-items: center;
    gap: 0.15rem;
    flex-shrink: 0;
  }
  .messages {
    flex: 1;
    overflow-y: auto;
    padding: 0.85rem 1.35rem 1rem;
    display: flex;
    flex-direction: column;
  }
  .load-older {
    display: flex;
    justify-content: center;
    margin-bottom: 0.8rem;
  }
  .load-older-btn {
    border: 1px solid var(--border);
    background: var(--date-pill-bg);
    color: var(--text-muted);
    border-radius: 999px;
    padding: 0.3rem 0.85rem;
    font-size: 0.78rem;
  }
  .load-older-btn:hover:not(:disabled) {
    color: var(--text);
    background: var(--bg-hover);
  }
  .date-sep {
    display: flex;
    justify-content: center;
    margin: 0.9rem 0 0.45rem;
  }
  .date-sep span {
    background: var(--date-pill-bg);
    color: var(--text-muted);
    font-size: 0.73rem;
    font-weight: 500;
    padding: 0.22rem 0.7rem;
    border-radius: 999px;
    user-select: none;
  }
  .composer-banner {
    border-top: 1px solid var(--border);
    background: var(--bg-elevated);
    padding: 0.45rem 1rem;
    font-size: 0.82rem;
    display: flex;
    flex-direction: column;
    gap: 0.35rem;
  }
  .banner-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 0.6rem;
  }
  .banner-row.accent {
    border-left: 3px solid var(--accent);
    padding-left: 0.6rem;
  }
  .banner-text {
    display: flex;
    flex-direction: column;
    min-width: 0;
  }
  .banner-label {
    font-weight: 600;
    font-size: 0.76rem;
    color: var(--accent);
  }
  .banner-preview {
    color: var(--text-muted);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .staged-list {
    display: flex;
    flex-wrap: wrap;
    gap: 0.35rem;
  }
  .staged-chip {
    display: inline-flex;
    align-items: center;
    gap: 0.35rem;
    background: var(--surface-elevated);
    border: 1px solid var(--border);
    border-radius: 999px;
    padding: 0.2rem 0.6rem;
    max-width: 240px;
  }
  .staged-name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 0.78rem;
  }
  .chip-x {
    border: none;
    background: transparent;
    padding: 0;
    color: var(--text-muted);
    font-size: 1rem;
    line-height: 1;
  }
  .composer {
    display: flex;
    align-items: flex-end;
    gap: 0.5rem;
    padding: 0.55rem 0.9rem 0.7rem;
    background: var(--bg);
  }
  .composer-pill {
    flex: 1;
    display: flex;
    align-items: center;
    background: var(--bg-elevated);
    border: 1px solid var(--border);
    border-radius: 22px;
    padding: 0.38rem 0.9rem;
    min-height: 40px;
    transition: border-color 0.14s;
  }
  .composer-pill:focus-within {
    border-color: var(--accent);
  }
  .composer-input {
    width: 100%;
    border: none;
    background: transparent;
    color: var(--text);
    outline: none;
    resize: none;
    padding: 0;
    margin: 0;
    font-size: 0.935rem;
    line-height: 1.4;
    max-height: 140px;
  }
  .composer-input::placeholder {
    color: var(--text-muted);
  }
  .send-btn {
    width: 38px;
    height: 38px;
    border: none;
    border-radius: 50%;
    background: var(--bg-hover);
    color: var(--text-muted);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    padding: 0;
    flex-shrink: 0;
    transition: background 0.14s, color 0.14s, transform 0.1s;
  }
  .send-btn.ready {
    background: var(--accent);
    color: #ffffff;
  }
  .send-btn.ready:hover {
    background: var(--accent-hover);
  }
  .send-btn:disabled {
    cursor: default;
    opacity: 0.55;
  }
  .lightbox-img {
    max-width: 92vw;
    max-height: 92vh;
    border-radius: 10px;
    box-shadow: var(--shadow);
  }

  @media (max-width: 768px) {
    .back-btn {
      display: inline-flex;
    }
    .messages {
      padding: 0.7rem 0.75rem;
    }
  }
</style>
