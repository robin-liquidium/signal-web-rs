<script lang="ts">
  import { onDestroy, tick, untrack } from 'svelte';
  import { api } from '../api';
  import { extractFormattedPaste } from '../clipboard';
  import {
    MAX_ATTACHMENTS,
    extractDroppedFiles,
    formatFileSize,
    isFileDrag,
    isPreviewableImage,
    stagedFileKind,
    validateIncomingFiles,
    type StagedFileKind,
  } from '../files';
  import { formatDayLabel, sameCalendarDay } from '../format';
  import { hasMarkdownFormatting } from '../markdown';
  import type { ChatMessage, Conversation } from '../types';
  import Avatar from './Avatar.svelte';
  import MarkdownText from './MarkdownText.svelte';
  import MessageBubble from './MessageBubble.svelte';

  export interface IncomingDropBatch {
    id: number;
    convId: string;
    files: File[];
    skippedDirectories: number;
  }

  interface StagedAttachment {
    id: string;
    file: File;
    previewUrl: string | null;
    kind: StagedFileKind;
  }

  interface Props {
    conversation: Conversation;
    ownAci: string | null;
    messages: ChatMessage[];
    hasMore: boolean;
    loadingOlder: boolean;
    typingSenders: string[];
    windowDraggingFiles?: boolean;
    incomingDrop?: IncomingDropBatch | null;
    onBack: () => void;
    onLoadOlder: () => void;
    onMessageSent: (msg: ChatMessage, kind: 'new' | 'updated') => void;
    onToast: (msg: string, isError?: boolean) => void;
    onConversationChanged: (conv: Conversation) => void;
    onDropConsumed?: (id: number) => void;
    onDragEnded?: () => void;
    onSendingChange?: (sending: boolean) => void;
  }
  let {
    conversation,
    ownAci,
    messages,
    hasMore,
    loadingOlder,
    typingSenders,
    windowDraggingFiles = false,
    incomingDrop = null,
    onBack,
    onLoadOlder,
    onMessageSent,
    onToast,
    onConversationChanged,
    onDropConsumed,
    onDragEnded,
    onSendingChange,
  }: Props = $props();

  let draftsByConv = $state<Record<string, string>>({});
  let draft = $state('');
  let sending = $state(false);
  let stagedAttachments = $state<StagedAttachment[]>([]);
  let replyTo = $state<ChatMessage | null>(null);
  let editing = $state<ChatMessage | null>(null);
  let paneDragDepth = $state(0);
  let previewHidden = $state(false);
  let lightbox = $state<{ url: string; alt: string } | null>(null);
  let openPopover = $state<{ id: string; kind: 'react' | 'more' } | null>(null);
  let highlightedMsgId = $state<string | null>(null);
  let highlightTimer: ReturnType<typeof setTimeout> | null = null;
  let stagedSeq = 0;
  let lastHandledDropId = 0;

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

  function revokeAttachments(items: StagedAttachment[]) {
    for (const item of items) {
      if (item.previewUrl) {
        if (lightbox?.url === item.previewUrl) lightbox = null;
        URL.revokeObjectURL(item.previewUrl);
      }
    }
  }

  function clearStagedAttachments() {
    revokeAttachments(stagedAttachments);
    stagedAttachments = [];
  }

  function removeStagedAttachment(id: string) {
    const target = stagedAttachments.find((item) => item.id === id);
    if (target) revokeAttachments([target]);
    stagedAttachments = stagedAttachments.filter((item) => item.id !== id);
  }

  function stageIncomingFiles(incoming: File[], skippedDirectories = 0) {
    if (editing) {
      onToast('Finish or cancel editing before attaching files', true);
      return;
    }

    const warnings: string[] = [];
    if (skippedDirectories > 0) {
      warnings.push(
        skippedDirectories === 1
          ? 'Skipped 1 folder (drop individual files instead)'
          : `Skipped ${skippedDirectories} folders (drop individual files instead)`
      );
    }

    const { added, warnings: validationWarnings } = validateIncomingFiles(
      stagedAttachments.map((s) => s.file),
      incoming
    );
    warnings.push(...validationWarnings);

    if (added.length > 0) {
      const nextItems: StagedAttachment[] = added.map((file) => ({
        id: `staged-${++stagedSeq}`,
        file,
        previewUrl: isPreviewableImage(file) ? URL.createObjectURL(file) : null,
        kind: stagedFileKind(file),
      }));
      stagedAttachments = [...stagedAttachments, ...nextItems];
      tick().then(() => textareaEl?.focus());
    } else if (warnings.length === 0 && incoming.length === 0 && skippedDirectories === 0) {
      return;
    }

    if (warnings.length > 0) {
      onToast(warnings.join(' · '), added.length === 0);
    }
  }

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
        clearStagedAttachments();
        paneDragDepth = 0;
        previewHidden = false;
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

  $effect(() => {
    const drop = incomingDrop;
    if (!drop || drop.id === lastHandledDropId || drop.convId !== conversation.id) return;
    lastHandledDropId = drop.id;
    untrack(() => {
      stageIncomingFiles(drop.files, drop.skippedDirectories);
      onDropConsumed?.(drop.id);
    });
  });

  $effect(() => {
    if (!draft.trim()) {
      previewHidden = false;
    }
  });

  async function submit() {
    if (sending) return;
    const targetConvId = conversation.id;
    const text = draft.trim();
    const snapshot = stagedAttachments;
    const filesToSend = snapshot.map((s) => s.file);
    const sentIds = new Set(snapshot.map((s) => s.id));
    if (!text && filesToSend.length === 0) return;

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
          files: filesToSend,
        });
        onMessageSent(res.message, 'new');
        if (conversation.id === targetConvId) {
          draft = '';
          const sentItems = stagedAttachments.filter((item) => sentIds.has(item.id));
          revokeAttachments(sentItems);
          stagedAttachments = stagedAttachments.filter((item) => !sentIds.has(item.id));
        }
        draftsByConv = { ...draftsByConv, [targetConvId]: '' };
        replyTo = null;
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

  function insertIntoDraft(inserted: string) {
    if (!textareaEl) {
      draft = draft ? `${draft}${inserted}` : inserted;
      return;
    }
    textareaEl.focus();
    const start = textareaEl.selectionStart ?? draft.length;
    const end = textareaEl.selectionEnd ?? start;
    const expected = draft.slice(0, start) + inserted + draft.slice(end);
    let insertedViaExec = false;
    try {
      insertedViaExec =
        typeof document.execCommand === 'function' &&
        document.execCommand('insertText', false, inserted) &&
        textareaEl.value === expected;
    } catch {
      insertedViaExec = false;
    }
    if (insertedViaExec) {
      draft = textareaEl.value;
      tick().then(resizeTextarea);
      return;
    }
    draft = expected;
    const nextPos = start + inserted.length;
    tick().then(() => {
      if (textareaEl) {
        textareaEl.selectionStart = nextPos;
        textareaEl.selectionEnd = nextPos;
      }
      resizeTextarea();
    });
  }

  function onPaste(e: ClipboardEvent) {
    const dt = e.clipboardData;
    if (!dt) return;

    const files = dt.files ? Array.from(dt.files) : [];
    const plain = dt.getData('text/plain');
    if (files.length > 0) {
      if (!plain) e.preventDefault();
      stageIncomingFiles(files, 0);
      return;
    }

    const html = dt.getData('text/html');
    const converted = extractFormattedPaste(html, plain);
    if (converted !== null) {
      e.preventDefault();
      previewHidden = false;
      insertIntoDraft(converted);
      return;
    }

    if (plain && hasMarkdownFormatting(plain)) {
      previewHidden = false;
    }
  }

  function onPaneDragEnter(e: DragEvent) {
    if (!isFileDrag(e.dataTransfer)) return;
    e.preventDefault();
    paneDragDepth += 1;
  }

  $effect(() => {
    onSendingChange?.(sending);
  });

  function onPaneDragOver(e: DragEvent) {
    if (!isFileDrag(e.dataTransfer)) return;
    e.preventDefault();
    e.stopPropagation();
    if (e.dataTransfer) {
      e.dataTransfer.dropEffect = editing ? 'none' : 'copy';
    }
  }

  function onPaneDragLeave(e: DragEvent) {
    if (!isFileDrag(e.dataTransfer)) return;
    paneDragDepth = Math.max(0, paneDragDepth - 1);
  }

  function onDrop(e: DragEvent) {
    if (!isFileDrag(e.dataTransfer)) return;
    e.preventDefault();
    e.stopPropagation();
    paneDragDepth = 0;
    onDragEnded?.();
    const { files, skippedDirectories } = extractDroppedFiles(e.dataTransfer);
    stageIncomingFiles(files, skippedDirectories);
  }

  async function handleReact(msg: ChatMessage, emoji: string, remove: boolean) {
    try {
      await api.react(conversation.id, msg.sender_aci, msg.timestamp_ms, emoji, remove);
    } catch (err) {
      onToast(err instanceof Error ? err.message : 'Reaction failed', true);
    }
  }

  function jumpToQuote(timestampMs: number, authorAci: string | null) {
    const target = messages.find(
      (m) => m.timestamp_ms === timestampMs && (!authorAci || m.sender_aci === authorAci)
    );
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
    onSendingChange?.(false);
    revokeAttachments(stagedAttachments);
  });

  let showDropOverlay = $derived(paneDragDepth > 0 || windowDraggingFiles);
  let hasDraftMarkdown = $derived(hasMarkdownFormatting(draft));
  let showMarkdownPreview = $derived(hasDraftMarkdown && !previewHidden);
  let totalStagedBytes = $derived(
    stagedAttachments.reduce((sum, item) => sum + item.file.size, 0)
  );
  let canSend = $derived(!sending && (Boolean(draft.trim()) || stagedAttachments.length > 0));
</script>

<svelte:window
  onclick={() => {
    if (openPopover) openPopover = null;
  }}
  ondragend={() => {
    paneDragDepth = 0;
  }}
  onblur={() => {
    paneDragDepth = 0;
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
  class:drag-over={showDropOverlay}
  ondragenter={onPaneDragEnter}
  ondragover={onPaneDragOver}
  ondragleave={onPaneDragLeave}
  ondrop={onDrop}
>
  {#if showDropOverlay}
    <div class="drop-overlay" class:blocked={Boolean(editing)} aria-live="polite">
      <div class="drop-card">
        <div class="drop-icon" aria-hidden="true">
          <svg width="34" height="34" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
            <path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4" />
            <polyline points="17 8 12 3 7 8" />
            <line x1="12" y1="3" x2="12" y2="15" />
          </svg>
        </div>
        {#if editing}
          <div class="drop-title">Finish editing first</div>
          <div class="drop-sub">Cancel or save your edit before attaching files.</div>
        {:else}
          <div class="drop-title">Drop files to attach</div>
          <div class="drop-sub">
            Send to {conversation.title} · photos, videos, or documents (max {MAX_ATTACHMENTS} files, 55 MB)
          </div>
        {/if}
      </div>
    </div>
  {/if}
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

  {#if replyTo || editing || stagedAttachments.length > 0 || hasDraftMarkdown}
    <div class="composer-banner">
      {#if replyTo}
        <div class="banner-row accent">
          <div class="banner-text">
            <span class="banner-label">Replying to {replyTo.is_outgoing ? 'yourself' : replyTo.sender_name || conversation.title}</span>
            <span class="banner-preview">
              {#if replyTo.body}
                <MarkdownText text={replyTo.body} inline />
              {:else}
                Attachment
              {/if}
            </span>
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
            <span class="banner-preview">
              {#if editing.body}
                <MarkdownText text={editing.body} inline />
              {/if}
            </span>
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
      {#if stagedAttachments.length > 0}
        <div class="staged-section">
          <div class="staged-meta">
            <span>
              {stagedAttachments.length} {stagedAttachments.length === 1 ? 'attachment' : 'attachments'}
              {#if totalStagedBytes > 0}
                · {formatFileSize(totalStagedBytes)}
              {/if}
            </span>
            {#if stagedAttachments.length > 1}
              <button type="button" class="text-action" onclick={clearStagedAttachments}>
                Clear all
              </button>
            {/if}
          </div>
          <div class="staged-list">
            {#each stagedAttachments as item (item.id)}
              {#if item.previewUrl}
                <div class="staged-thumb" title={`${item.file.name} (${formatFileSize(item.file.size)})`}>
                  <button
                    type="button"
                    class="thumb-open"
                    onclick={() => (lightbox = { url: item.previewUrl!, alt: item.file.name })}
                    aria-label={`Preview ${item.file.name}`}
                  >
                    <img src={item.previewUrl} alt={item.file.name} />
                  </button>
                  <button
                    type="button"
                    class="thumb-remove"
                    onclick={() => removeStagedAttachment(item.id)}
                    aria-label={`Remove ${item.file.name}`}
                  >
                    ×
                  </button>
                </div>
              {:else}
                <div class="staged-file-card" title={item.file.name}>
                  <span class="staged-file-icon" aria-hidden="true">
                    {#if item.kind === 'video'}
                      <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                        <rect x="2" y="4" width="20" height="16" rx="2" />
                        <polygon points="10 9 15 12 10 15 10 9" fill="currentColor" stroke="none" />
                      </svg>
                    {:else if item.kind === 'audio'}
                      <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                        <path d="M9 18V5l12-2v13" />
                        <circle cx="6" cy="18" r="3" />
                        <circle cx="18" cy="16" r="3" />
                      </svg>
                    {:else}
                      <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                        <path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z" />
                        <polyline points="14 2 14 8 20 8" />
                      </svg>
                    {/if}
                  </span>
                  <div class="staged-file-info">
                    <span class="staged-name">{item.file.name}</span>
                    <span class="staged-size">{formatFileSize(item.file.size)}</span>
                  </div>
                  <button
                    type="button"
                    class="chip-x"
                    onclick={() => removeStagedAttachment(item.id)}
                    aria-label={`Remove ${item.file.name}`}
                  >
                    ×
                  </button>
                </div>
              {/if}
            {/each}
            {#if stagedAttachments.length < MAX_ATTACHMENTS}
              <button
                type="button"
                class="staged-add-btn"
                onclick={() => fileInputEl?.click()}
                title="Add more files"
                aria-label="Add more files"
              >
                +
              </button>
            {/if}
          </div>
        </div>
      {/if}
      {#if showMarkdownPreview}
        <div class="md-preview-box">
          <div class="md-preview-head">
            <span class="md-preview-label">Message preview</span>
            <button
              type="button"
              class="text-action"
              onclick={() => (previewHidden = true)}
              aria-label="Hide message preview"
            >
              Hide
            </button>
          </div>
          <div class="md-preview-bubble">
            <MarkdownText text={draft} variant="out" />
          </div>
        </div>
      {:else if hasDraftMarkdown}
        <div class="md-preview-collapsed">
          <button
            type="button"
            class="text-action"
            onclick={() => (previewHidden = false)}
          >
            Show formatted preview
          </button>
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
        if (files?.length) stageIncomingFiles(Array.from(files), 0);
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
    position: relative;
    flex: 1;
    display: flex;
    flex-direction: column;
    height: 100%;
    min-width: 0;
    background: var(--bg);
  }
  .drop-overlay {
    position: absolute;
    inset: 0;
    z-index: 40;
    background: color-mix(in srgb, var(--bg) 82%, transparent);
    backdrop-filter: blur(4px);
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 1.5rem;
    pointer-events: none;
  }
  .drop-card {
    width: 100%;
    max-width: 420px;
    border: 2px dashed var(--accent);
    background: color-mix(in srgb, var(--surface-elevated) 92%, transparent);
    border-radius: 18px;
    padding: 2rem 1.5rem;
    text-align: center;
    box-shadow: var(--shadow);
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 0.5rem;
  }
  .drop-overlay.blocked .drop-card {
    border-color: var(--warn);
  }
  .drop-icon {
    width: 58px;
    height: 58px;
    border-radius: 50%;
    background: color-mix(in srgb, var(--accent) 16%, transparent);
    color: var(--accent);
    display: flex;
    align-items: center;
    justify-content: center;
    margin-bottom: 0.2rem;
  }
  .drop-overlay.blocked .drop-icon {
    background: color-mix(in srgb, var(--warn) 16%, transparent);
    color: var(--warn);
  }
  .drop-title {
    font-size: 1.05rem;
    font-weight: 600;
    color: var(--text);
  }
  .drop-sub {
    font-size: 0.84rem;
    color: var(--text-muted);
    line-height: 1.4;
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
  .staged-section {
    display: flex;
    flex-direction: column;
    gap: 0.35rem;
  }
  .staged-meta {
    display: flex;
    align-items: center;
    justify-content: space-between;
    font-size: 0.74rem;
    color: var(--text-muted);
  }
  .text-action {
    border: none;
    background: transparent;
    color: var(--accent);
    font-size: 0.75rem;
    font-weight: 500;
    padding: 0.1rem 0.25rem;
    border-radius: 6px;
  }
  .text-action:hover {
    background: color-mix(in srgb, var(--accent) 12%, transparent);
  }
  .staged-list {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 0.45rem;
    max-height: 150px;
    overflow-y: auto;
    padding: 7px 7px 2px 0;
  }
  .staged-thumb {
    position: relative;
    width: 62px;
    height: 62px;
    border-radius: 10px;
    flex-shrink: 0;
  }
  .thumb-open {
    width: 100%;
    height: 100%;
    padding: 0;
    border: 1px solid var(--border);
    border-radius: 10px;
    overflow: hidden;
    background: var(--surface-elevated);
    display: block;
  }
  .thumb-open img {
    width: 100%;
    height: 100%;
    object-fit: cover;
    display: block;
  }
  .thumb-remove {
    position: absolute;
    top: -6px;
    right: -6px;
    width: 20px;
    height: 20px;
    border-radius: 50%;
    border: 1.5px solid var(--bg-elevated);
    background: var(--text);
    color: var(--bg);
    font-size: 0.85rem;
    line-height: 1;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    padding: 0;
  }
  .thumb-remove:hover {
    background: var(--danger);
    color: #fff;
  }
  .staged-file-card {
    display: inline-flex;
    align-items: center;
    gap: 0.45rem;
    background: var(--surface-elevated);
    border: 1px solid var(--border);
    border-radius: 10px;
    padding: 0.38rem 0.55rem;
    max-width: 240px;
  }
  .staged-file-icon {
    color: var(--accent);
    display: inline-flex;
    align-items: center;
    flex-shrink: 0;
  }
  .staged-file-info {
    display: flex;
    flex-direction: column;
    min-width: 0;
    gap: 1px;
  }
  .staged-name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 0.78rem;
    font-weight: 500;
    color: var(--text);
  }
  .staged-size {
    font-size: 0.7rem;
    color: var(--text-muted);
  }
  .staged-add-btn {
    width: 36px;
    height: 36px;
    border-radius: 10px;
    border: 1.5px dashed var(--border);
    background: transparent;
    color: var(--text-muted);
    font-size: 1.15rem;
    line-height: 1;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
  }
  .staged-add-btn:hover {
    border-color: var(--accent);
    color: var(--accent);
    background: color-mix(in srgb, var(--accent) 8%, transparent);
  }
  .chip-x {
    border: none;
    background: transparent;
    padding: 0 0.1rem;
    color: var(--text-muted);
    font-size: 1rem;
    line-height: 1;
    flex-shrink: 0;
  }
  .chip-x:hover {
    color: var(--danger);
  }
  .md-preview-box {
    display: flex;
    flex-direction: column;
    gap: 0.3rem;
  }
  .md-preview-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
  }
  .md-preview-label {
    font-size: 0.74rem;
    font-weight: 600;
    color: var(--text-muted);
  }
  .md-preview-bubble {
    align-self: flex-end;
    max-width: min(85%, 560px);
    max-height: 180px;
    overflow-y: auto;
    padding: 0.5rem 0.8rem;
    border-radius: 16px;
    background: var(--bubble-out);
    color: var(--bubble-out-text);
    font-size: 0.91rem;
    line-height: 1.38;
  }
  .md-preview-collapsed {
    display: flex;
    justify-content: flex-end;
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
    .md-preview-bubble {
      max-width: 100%;
      max-height: 130px;
    }
  }
</style>
