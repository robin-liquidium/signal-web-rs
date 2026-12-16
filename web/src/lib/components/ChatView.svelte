<script lang="ts">
  import { tick } from 'svelte';
  import { api } from '../api';
  import type { ChatMessage, Conversation } from '../types';
  import MessageBubble from './MessageBubble.svelte';

  interface Props {
    conversation: Conversation;
    messages: ChatMessage[];
    hasMore: boolean;
    loadingOlder: boolean;
    typingSenders: string[];
    onBack: () => void;
    onLoadOlder: () => void;
    onMessageSent: (msg: ChatMessage) => void;
    onToast: (msg: string, isError?: boolean) => void;
    onConversationChanged: (conv: Conversation) => void;
  }
  let {
    conversation,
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

  let scrollEl: HTMLDivElement | undefined = $state();
  let fileInputEl: HTMLInputElement | undefined = $state();
  let lastConvId = '';
  let lastMsgCount = 0;
  let typingSentAt = 0;

  $effect(() => {
    const convChanged = conversation.id !== lastConvId;
    const addedAtEnd = messages.length > lastMsgCount;
    const prevId = lastConvId;
    lastConvId = conversation.id;
    lastMsgCount = messages.length;

    if (convChanged) {
      if (prevId) {
        draftsByConv = { ...draftsByConv, [prevId]: draft };
      }
      draft = draftsByConv[conversation.id] ?? '';
      replyTo = null;
      editing = null;
      stagedFiles = [];
      tick().then(() => {
        if (scrollEl) scrollEl.scrollTop = scrollEl.scrollHeight;
      });
    } else if (addedAtEnd && scrollEl) {
      const nearBottom =
        scrollEl.scrollHeight - scrollEl.scrollTop - scrollEl.clientHeight < 180;
      if (nearBottom) {
        tick().then(() => {
          if (scrollEl) scrollEl.scrollTop = scrollEl.scrollHeight;
        });
      }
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
        onMessageSent(res.message);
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
        onMessageSent(res.message);
        if (conversation.id === targetConvId) draft = '';
        draftsByConv = { ...draftsByConv, [targetConvId]: '' };
        replyTo = null;
        stagedFiles = [];
      }
      await tick();
      if (scrollEl) scrollEl.scrollTop = scrollEl.scrollHeight;
    } catch (err) {
      onToast(err instanceof Error ? err.message : 'Failed to send message', true);
    } finally {
      sending = false;
    }
  }

  function onKeydown(e: KeyboardEvent) {
    if (e.key === 'Enter' && !e.shiftKey) {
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

  async function handleReact(msg: ChatMessage, emoji: string) {
    try {
      await api.react(conversation.id, msg.sender_aci, msg.timestamp_ms, emoji, false);
    } catch (err) {
      onToast(err instanceof Error ? err.message : 'Reaction failed', true);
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
</script>

<!-- svelte-ignore a11y_no_static_element_interactions -->
<section
  class="chat-pane"
  class:drag-over={dragOver}
  ondragover={(e) => {
    e.preventDefault();
    dragOver = true;
  }}
  ondragleave={() => (dragOver = false)}
  ondrop={onDrop}
>
  <header class="chat-head">
    <div class="head-left">
      <button class="btn btn-ghost back-btn" onclick={onBack}>←</button>
      <div>
        <div class="title">{conversation.title}</div>
        <div class="sub">
          {#if typingSenders.length > 0}
            <span class="typing">typing…</span>
          {:else if conversation.kind === 'group'}
            {conversation.member_count ?? 0} members
          {:else if conversation.phone_number}
            {conversation.phone_number}
          {:else if conversation.kind === 'self'}
            Personal notes
          {:else}
            Direct chat
          {/if}
        </div>
      </div>
    </div>
    <div class="head-right">
      <button class="btn btn-ghost" onclick={togglePin} title="Pin / Unpin">
        {conversation.pinned_order !== null ? '📌' : '📍'}
      </button>
      <button class="btn btn-ghost" onclick={toggleArchive} title="Archive / Unarchive">
        {conversation.archived ? '📤' : '📥'}
      </button>
    </div>
  </header>

  <div class="messages" bind:this={scrollEl}>
    {#if hasMore}
      <div class="load-older">
        <button class="btn" onclick={onLoadOlder} disabled={loadingOlder}>
          {loadingOlder ? 'Loading…' : 'Load older messages'}
        </button>
      </div>
    {/if}

    {#each messages as msg (msg.id)}
      <MessageBubble
        message={msg}
        isGroup={conversation.kind === 'group'}
        onReply={(m) => {
          editing = null;
          replyTo = m;
        }}
        onEdit={(m) => {
          replyTo = null;
          editing = m;
          draft = m.body || '';
        }}
        onDelete={handleDelete}
        onReact={handleReact}
        onOpenImage={(url, alt) => (lightbox = { url, alt })}
      />
    {/each}
  </div>

  {#if replyTo || editing || stagedFiles.length > 0}
    <div class="composer-banner">
      {#if replyTo}
        <div class="banner-row">
          <span>Replying to: <strong>{replyTo.body?.slice(0, 80) || 'Attachment'}</strong></span>
          <button class="btn btn-ghost" onclick={() => (replyTo = null)}>✕</button>
        </div>
      {/if}
      {#if editing}
        <div class="banner-row">
          <span>Editing message</span>
          <button
            class="btn btn-ghost"
            onclick={() => {
              editing = null;
              draft = '';
            }}>✕</button
          >
        </div>
      {/if}
      {#if stagedFiles.length > 0}
        <div class="staged-list">
          {#each stagedFiles as f, idx}
            <span class="staged-chip">
              📎 {f.name}
              <button
                class="chip-x"
                onclick={() => (stagedFiles = stagedFiles.filter((_, i) => i !== idx))}>✕</button
              >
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
      class="btn btn-ghost"
      onclick={() => fileInputEl?.click()}
      title="Attach file"
    >
      📎
    </button>
    <textarea
      class="input composer-input"
      rows="1"
      bind:value={draft}
      onkeydown={onKeydown}
      onpaste={onPaste}
      placeholder="Signal message…"
    ></textarea>
    <button class="btn btn-primary" type="submit" disabled={sending || (!draft.trim() && stagedFiles.length === 0)}>
      {editing ? 'Save' : 'Send'}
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
    padding: 0.7rem 1rem;
    border-bottom: 1px solid var(--border);
    background: var(--surface);
  }
  .head-left {
    display: flex;
    align-items: center;
    gap: 0.55rem;
    min-width: 0;
  }
  .back-btn {
    display: none;
  }
  .title {
    font-weight: 600;
    font-size: 0.98rem;
  }
  .sub {
    font-size: 0.78rem;
    color: var(--text-muted);
  }
  .typing {
    color: var(--accent);
    font-weight: 500;
  }
  .head-right {
    display: flex;
    gap: 0.2rem;
  }
  .messages {
    flex: 1;
    overflow-y: auto;
    padding: 1rem 1.25rem;
    display: flex;
    flex-direction: column;
  }
  .load-older {
    display: flex;
    justify-content: center;
    margin-bottom: 0.9rem;
  }
  .composer-banner {
    border-top: 1px solid var(--border);
    background: var(--bg-elevated);
    padding: 0.45rem 0.9rem;
    font-size: 0.83rem;
    display: flex;
    flex-direction: column;
    gap: 0.35rem;
  }
  .banner-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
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
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: 8px;
    padding: 0.2rem 0.5rem;
  }
  .chip-x {
    border: none;
    background: transparent;
    padding: 0;
    color: var(--text-muted);
  }
  .composer {
    display: flex;
    align-items: flex-end;
    gap: 0.5rem;
    padding: 0.65rem 0.9rem;
    border-top: 1px solid var(--border);
    background: var(--surface);
  }
  .composer-input {
    resize: none;
    min-height: 40px;
    max-height: 140px;
    line-height: 1.4;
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
      padding: 0.75rem;
    }
  }
</style>
