<script lang="ts">
  import { senderColor } from '../format';
  import { linkifyText } from '../linkify';
  import type { Attachment, ChatMessage } from '../types';

  interface Props {
    message: ChatMessage;
    ownAci: string | null;
    isGroup: boolean;
    groupedTop: boolean;
    groupedBottom: boolean;
    popoverBelow?: boolean;
    highlighted?: boolean;
    activePopover: 'react' | 'more' | null;
    onTogglePopover: (kind: 'react' | 'more' | null) => void;
    onReply: (msg: ChatMessage) => void;
    onEdit: (msg: ChatMessage) => void;
    onDelete: (msg: ChatMessage) => void;
    onReact: (msg: ChatMessage, emoji: string, remove: boolean) => void;
    onCopy: (text: string) => void;
    onOpenImage: (url: string, alt: string) => void;
    onJumpToQuote?: (timestampMs: number, authorAci: string | null) => void;
  }
  let {
    message,
    ownAci,
    isGroup,
    groupedTop,
    groupedBottom,
    popoverBelow = false,
    highlighted = false,
    activePopover,
    onTogglePopover,
    onReply,
    onEdit,
    onDelete,
    onReact,
    onCopy,
    onOpenImage,
    onJumpToQuote,
  }: Props = $props();

  const quickEmojis = ['❤️', '👍', '👎', '😂', '😮', '😢', '🙏'];

  // Keep in sync with backend inline allowlist in src/api/media_routes.rs.
  const INLINE_IMAGE_TYPES = new Set([
    'image/jpeg',
    'image/png',
    'image/gif',
    'image/webp',
    'image/avif',
  ]);
  const INLINE_VIDEO_TYPES = new Set(['video/mp4', 'video/webm']);
  const INLINE_AUDIO_TYPES = new Set([
    'audio/mpeg',
    'audio/mp4',
    'audio/aac',
    'audio/ogg',
    'audio/webm',
    'audio/wav',
  ]);

  let failedImages = $state<Record<string, boolean>>({});

  function baseMime(ct: string): string {
    return ct.split(';', 1)[0].trim().toLowerCase();
  }

  function formatTime(ts: number): string {
    return new Date(ts).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
  }

  let groupedReactions = $derived.by(() => {
    const map = new Map<string, { count: number; mine: boolean }>();
    for (const r of message.reactions) {
      const existing = map.get(r.emoji);
      const isMine = Boolean(ownAci && r.author_aci === ownAci);
      if (existing) {
        existing.count += 1;
        if (isMine) existing.mine = true;
      } else {
        map.set(r.emoji, { count: 1, mine: isMine });
      }
    }
    return [...map.entries()].map(([emoji, info]) => ({ emoji, ...info }));
  });

  let ownReactionEmoji = $derived(
    ownAci ? (message.reactions.find((r) => r.author_aci === ownAci)?.emoji ?? null) : null
  );

  function isInlineImage(att: Attachment) {
    return INLINE_IMAGE_TYPES.has(baseMime(att.content_type));
  }
  function isInlineVideo(att: Attachment) {
    return INLINE_VIDEO_TYPES.has(baseMime(att.content_type));
  }
  function isInlineAudio(att: Attachment) {
    return INLINE_AUDIO_TYPES.has(baseMime(att.content_type));
  }
  function attUrl(att: Attachment) {
    return `/api/attachments/${encodeURIComponent(att.id)}`;
  }
  function formatSize(bytes: number | null) {
    if (!bytes) return '';
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }

  function statusLabel(status: string): string {
    switch (status) {
      case 'read':
        return 'Read';
      case 'delivered':
        return 'Delivered';
      case 'sent':
        return 'Sent';
      case 'pending':
        return 'Sending';
      case 'failed':
        return 'Failed to send';
      default:
        return '';
    }
  }

  function showCaption(att: Attachment): string | null {
    const cap = att.caption?.trim();
    if (!cap) return null;
    if (message.body && cap === message.body.trim()) return null;
    return cap;
  }

  let bodySegments = $derived(message.body ? linkifyText(message.body) : []);
  let hasReactions = $derived(message.reactions.length > 0 && !message.deleted);
  let hasQuote = $derived(
    !message.deleted && Boolean(message.quote_text || message.quote_timestamp_ms !== null)
  );
  let showSender = $derived(
    isGroup && !message.is_outgoing && !groupedTop && Boolean(message.sender_name)
  );
</script>

{#snippet statusIcon()}
  {#if message.is_outgoing}
    <span
      class="status-icon"
      class:failed={message.delivery_status === 'failed'}
      title={statusLabel(message.delivery_status)}
    >
      {#if message.delivery_status === 'read'}
        <svg width="18" height="12" viewBox="0 0 20 13" fill="none" aria-label="Read">
          <circle cx="6.5" cy="6.5" r="5.5" fill="currentColor" />
          <path d="M4.2 6.6L5.8 8.2L9 5" stroke="var(--bubble-out)" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" />
          <circle cx="13.5" cy="6.5" r="5.5" fill="currentColor" stroke="var(--bubble-out)" stroke-width="1.1" />
          <path d="M11.2 6.6L12.8 8.2L16 5" stroke="var(--bubble-out)" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" />
        </svg>
      {:else if message.delivery_status === 'delivered'}
        <svg width="18" height="12" viewBox="0 0 20 13" fill="none" aria-label="Delivered">
          <circle cx="6.5" cy="6.5" r="5" stroke="currentColor" stroke-width="1.25" />
          <path d="M4.3 6.6L5.8 8.1L8.7 5.1" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round" />
          <circle cx="13.5" cy="6.5" r="5" fill="var(--bubble-out)" stroke="currentColor" stroke-width="1.25" />
          <path d="M11.3 6.6L12.8 8.1L15.7 5.1" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round" />
        </svg>
      {:else if message.delivery_status === 'sent'}
        <svg width="12" height="12" viewBox="0 0 13 13" fill="none" aria-label="Sent">
          <circle cx="6.5" cy="6.5" r="5" stroke="currentColor" stroke-width="1.25" />
          <path d="M4.3 6.6L5.8 8.1L8.8 5.1" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round" />
        </svg>
      {:else if message.delivery_status === 'pending'}
        <svg width="12" height="12" viewBox="0 0 13 13" fill="none" aria-label="Sending">
          <circle cx="6.5" cy="6.5" r="5" stroke="currentColor" stroke-width="1.25" stroke-dasharray="2.1 2.1" />
        </svg>
      {:else if message.delivery_status === 'failed'}
        <svg width="12" height="12" viewBox="0 0 13 13" fill="none" aria-label="Failed">
          <circle cx="6.5" cy="6.5" r="5.2" fill="#ef4444" />
          <path d="M6.5 3.8V7.2" stroke="#fff" stroke-width="1.4" stroke-linecap="round" />
          <circle cx="6.5" cy="9.3" r="0.8" fill="#fff" />
        </svg>
      {/if}
    </span>
  {/if}
{/snippet}

<div
  class="msg-row"
  class:out={message.is_outgoing}
  class:grouped-top={groupedTop}
  class:grouped-bottom={groupedBottom}
  class:has-reactions={hasReactions}
  class:popover-open={activePopover !== null}
  class:highlighted
  data-msg-id={message.id}
  role="article"
>
  <div class="bubble-col" class:out={message.is_outgoing}>
    <div
      class="bubble"
      class:out={message.is_outgoing}
      class:grouped-top={groupedTop}
      class:grouped-bottom={groupedBottom}
      class:deleted={message.deleted}
    >
      {#if showSender && message.sender_name}
        <div class="sender" style="color: {senderColor(message.sender_aci)}">
          {message.sender_name}
        </div>
      {/if}

      {#if hasQuote}
        {#if message.quote_timestamp_ms !== null && onJumpToQuote}
          <button
            type="button"
            class="quote quote-btn"
            onclick={() => onJumpToQuote(message.quote_timestamp_ms!, message.quote_author_aci)}
          >
            <div class="quote-text">{message.quote_text || 'Attachment'}</div>
          </button>
        {:else}
          <div class="quote">
            <div class="quote-text">{message.quote_text || 'Attachment'}</div>
          </div>
        {/if}
      {/if}

      {#if message.deleted}
        <div class="body-row">
          <span class="body italic">This message was deleted</span>
          <span class="meta">
            <span>{formatTime(message.timestamp_ms)}</span>
          </span>
        </div>
      {:else}
        {#if message.attachments.length > 0}
          <div class="attachments" class:only={!message.body}>
            {#each message.attachments as att (att.id)}
              {@const caption = showCaption(att)}
              <div class="att-item">
                {#if isInlineImage(att) && !failedImages[att.id]}
                  <button
                    type="button"
                    class="img-btn"
                    onclick={() => onOpenImage(attUrl(att), att.file_name || 'Image')}
                  >
                    <img
                      src={attUrl(att)}
                      alt={att.file_name || 'Image'}
                      loading="lazy"
                      onerror={() => {
                        failedImages = { ...failedImages, [att.id]: true };
                      }}
                    />
                  </button>
                {:else if isInlineImage(att)}
                  <button
                    type="button"
                    class="file-card unavailable retry-btn"
                    onclick={() => {
                      const next = { ...failedImages };
                      delete next[att.id];
                      failedImages = next;
                    }}
                    title="Retry loading image"
                  >
                    <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                      <rect x="3" y="3" width="18" height="18" rx="2" ry="2" />
                      <circle cx="8.5" cy="8.5" r="1.5" />
                      <polyline points="21 15 16 10 5 21" />
                    </svg>
                    <span class="file-name">{att.file_name || 'Image unavailable'}</span>
                    <span class="file-size">Retry</span>
                  </button>
                {:else if isInlineVideo(att)}
                  <!-- svelte-ignore a11y_media_has_caption -->
                  <video class="media-vid" controls preload="metadata" src={attUrl(att)}></video>
                {:else if isInlineAudio(att)}
                  <audio class="media-aud" controls preload="metadata" src={attUrl(att)}></audio>
                {:else}
                  <a class="file-card" href={attUrl(att)} download={att.file_name || 'attachment'}>
                    <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                      <path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z" />
                      <polyline points="14 2 14 8 20 8" />
                    </svg>
                    <span class="file-name">{att.file_name || 'Attachment'}</span>
                    {#if att.size_bytes}
                      <span class="file-size">{formatSize(att.size_bytes)}</span>
                    {/if}
                  </a>
                {/if}
                {#if caption}
                  <div class="att-caption">{#each linkifyText(caption) as seg}{#if seg.href}<a class="msg-link" href={seg.href} target="_blank" rel="noopener noreferrer">{seg.text}</a>{:else}{seg.text}{/if}{/each}</div>
                {/if}
              </div>
            {/each}
          </div>
        {/if}

        {#if message.body}
          <div class="body-row">
            <span class="body">{#each bodySegments as seg}{#if seg.href}<a class="msg-link" href={seg.href} target="_blank" rel="noopener noreferrer">{seg.text}</a>{:else}{seg.text}{/if}{/each}</span>
            <span class="meta">
              {#if message.edited}
                <span class="edited">Edited</span>
              {/if}
              <span class="ts">{formatTime(message.timestamp_ms)}</span>
              {@render statusIcon()}
            </span>
          </div>
        {:else}
          <div class="meta meta-solo">
            <span class="ts">{formatTime(message.timestamp_ms)}</span>
            {@render statusIcon()}
          </div>
        {/if}
      {/if}
    </div>

    {#if hasReactions}
      <div class="reactions" class:out={message.is_outgoing}>
        {#each groupedReactions as { emoji, count, mine } (emoji)}
          <button
            type="button"
            class="react-pill"
            class:mine
            onclick={() => onReact(message, emoji, mine)}
            title={mine ? `Remove ${emoji}` : `React with ${emoji}`}
            aria-pressed={mine}
          >
            <span>{emoji}</span>{#if count > 1}<span class="react-count">{count}</span>{/if}
          </button>
        {/each}
      </div>
    {/if}
  </div>

  {#if !message.deleted}
    <div class="hover-actions" class:out={message.is_outgoing}>
      <button
        type="button"
        class="hover-btn"
        class:active={activePopover === 'react'}
        onclick={(e) => {
          e.stopPropagation();
          onTogglePopover(activePopover === 'react' ? null : 'react');
        }}
        title="React"
        aria-label="React"
      >
        <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
          <circle cx="12" cy="12" r="9.5" />
          <path d="M8.5 14.5s1.4 2 3.5 2 3.5-2 3.5-2" />
          <line x1="9" y1="9.5" x2="9.01" y2="9.5" stroke-width="2.4" />
          <line x1="15" y1="9.5" x2="15.01" y2="9.5" stroke-width="2.4" />
        </svg>
      </button>

      <button
        type="button"
        class="hover-btn"
        onclick={(e) => {
          e.stopPropagation();
          onTogglePopover(null);
          onReply(message);
        }}
        title="Reply"
        aria-label="Reply"
      >
        <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
          <polyline points="9 14 4 9 9 4" />
          <path d="M20 20v-7a4 4 0 0 0-4-4H4" />
        </svg>
      </button>

      <button
        type="button"
        class="hover-btn"
        class:active={activePopover === 'more'}
        onclick={(e) => {
          e.stopPropagation();
          onTogglePopover(activePopover === 'more' ? null : 'more');
        }}
        title="More"
        aria-label="More actions"
      >
        <svg width="17" height="17" viewBox="0 0 24 24" fill="currentColor">
          <circle cx="5" cy="12" r="1.8" />
          <circle cx="12" cy="12" r="1.8" />
          <circle cx="19" cy="12" r="1.8" />
        </svg>
      </button>

      {#if activePopover === 'react'}
        <!-- svelte-ignore a11y_click_events_have_key_events -->
        <!-- svelte-ignore a11y_no_static_element_interactions -->
        <div
          class="popover react-popover"
          class:out={message.is_outgoing}
          class:below={popoverBelow}
          onclick={(e) => e.stopPropagation()}
        >
          {#each quickEmojis as e}
            <button
              type="button"
              class="emoji-opt"
              class:mine={ownReactionEmoji === e}
              onclick={() => {
                onReact(message, e, ownReactionEmoji === e);
                onTogglePopover(null);
              }}
              title={ownReactionEmoji === e ? `Remove ${e}` : `React ${e}`}
            >
              {e}
            </button>
          {/each}
        </div>
      {/if}

      {#if activePopover === 'more'}
        <!-- svelte-ignore a11y_click_events_have_key_events -->
        <!-- svelte-ignore a11y_no_static_element_interactions -->
        <div
          class="popover more-popover"
          class:out={message.is_outgoing}
          class:below={popoverBelow}
          onclick={(e) => e.stopPropagation()}
        >
          {#if message.body}
            <button
              type="button"
              class="menu-item"
              onclick={() => {
                onCopy(message.body!);
                onTogglePopover(null);
              }}
            >
              Copy text
            </button>
          {/if}
          {#if message.is_outgoing && message.body}
            <button
              type="button"
              class="menu-item"
              onclick={() => {
                onEdit(message);
                onTogglePopover(null);
              }}
            >
              Edit message
            </button>
          {/if}
          {#if message.is_outgoing}
            <button
              type="button"
              class="menu-item danger"
              onclick={() => {
                onTogglePopover(null);
                onDelete(message);
              }}
            >
              Delete for everyone
            </button>
          {/if}
        </div>
      {/if}
    </div>
  {/if}
</div>

<style>
  .msg-row {
    display: flex;
    align-items: center;
    gap: 0.35rem;
    margin-top: 0.55rem;
    position: relative;
    border-radius: 14px;
    transition: background-color 0.35s ease;
  }
  .msg-row.grouped-top {
    margin-top: 2px;
  }
  .msg-row.has-reactions {
    margin-bottom: 0.55rem;
  }
  .msg-row.out {
    flex-direction: row-reverse;
  }
  .msg-row.popover-open {
    z-index: 20;
  }
  .msg-row.highlighted .bubble {
    box-shadow: 0 0 0 2px var(--accent);
  }

  .bubble-col {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    max-width: min(72%, 560px);
    min-width: 0;
  }
  .bubble-col.out {
    align-items: flex-end;
  }

  .bubble {
    padding: 0.48rem 0.78rem 0.44rem;
    border-radius: 18px;
    background: var(--bubble-in);
    color: var(--bubble-in-text);
    word-break: break-word;
    overflow-wrap: anywhere;
    position: relative;
    max-width: 100%;
    transition: box-shadow 0.25s ease;
  }
  .bubble.out {
    background: var(--bubble-out);
    color: var(--bubble-out-text);
  }
  /* Signal grouped bubble corner shaping */
  .bubble:not(.out).grouped-top {
    border-top-left-radius: 5px;
  }
  .bubble:not(.out).grouped-bottom {
    border-bottom-left-radius: 5px;
  }
  .bubble.out.grouped-top {
    border-top-right-radius: 5px;
  }
  .bubble.out.grouped-bottom {
    border-bottom-right-radius: 5px;
  }
  .bubble.deleted {
    opacity: 0.62;
  }

  .sender {
    font-size: 0.77rem;
    font-weight: 600;
    margin-bottom: 0.16rem;
    line-height: 1.25;
  }
  .quote {
    border-left: 3px solid rgba(255, 255, 255, 0.7);
    padding: 0.25rem 0.55rem;
    margin-bottom: 0.35rem;
    border-radius: 6px;
    background: rgba(0, 0, 0, 0.14);
    font-size: 0.82rem;
    width: 100%;
    text-align: left;
  }
  .quote-btn {
    border-top: none;
    border-right: none;
    border-bottom: none;
    display: block;
  }
  .quote-btn:hover {
    filter: brightness(1.08);
  }
  .bubble:not(.out) .quote {
    border-left-color: var(--accent);
    background: rgba(128, 128, 128, 0.14);
  }
  .quote-text {
    display: -webkit-box;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow: hidden;
    opacity: 0.9;
  }

  .body-row {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-end;
    justify-content: flex-end;
    column-gap: 0.5rem;
    row-gap: 0.12rem;
  }
  .body {
    flex: 1 1 auto;
    min-width: 0;
    max-width: 100%;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    font-size: 0.935rem;
    line-height: 1.38;
  }
  .msg-link {
    color: var(--bubble-in-link);
    text-decoration: underline;
    text-underline-offset: 2px;
    text-decoration-thickness: 1px;
    overflow-wrap: anywhere;
    word-break: break-word;
  }
  .msg-link:hover {
    color: var(--bubble-in-link-hover);
    text-decoration-thickness: 1.5px;
  }
  .bubble.out .msg-link {
    color: var(--bubble-out-text);
    text-decoration-color: rgba(255, 255, 255, 0.82);
  }
  .bubble.out .msg-link:hover {
    color: var(--bubble-out-text);
    text-decoration-color: #ffffff;
  }
  .italic {
    font-style: italic;
  }

  .meta {
    display: inline-flex;
    align-items: center;
    gap: 0.24rem;
    font-size: 0.68rem;
    line-height: 1;
    opacity: 0.76;
    white-space: nowrap;
    flex-shrink: 0;
    margin-bottom: 1px;
    user-select: none;
  }
  .meta-solo {
    display: flex;
    justify-content: flex-end;
    margin-top: 0.28rem;
  }
  .edited {
    font-style: italic;
  }
  .status-icon {
    display: inline-flex;
    align-items: center;
    color: rgba(255, 255, 255, 0.92);
  }
  .status-icon.failed {
    opacity: 1;
  }

  .attachments {
    display: flex;
    flex-direction: column;
    gap: 0.35rem;
    margin-bottom: 0.35rem;
  }
  .attachments.only {
    margin-bottom: 0;
  }
  .att-item {
    display: flex;
    flex-direction: column;
    gap: 0.22rem;
  }
  .att-caption {
    font-size: 0.86rem;
    line-height: 1.35;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .img-btn {
    border: none;
    background: none;
    padding: 0;
    display: block;
    border-radius: 12px;
    overflow: hidden;
  }
  .img-btn img {
    max-width: 100%;
    max-height: 320px;
    display: block;
    border-radius: 12px;
    object-fit: cover;
  }
  .media-vid {
    max-width: 100%;
    max-height: 280px;
    border-radius: 12px;
  }
  .media-aud {
    width: 240px;
    max-width: 100%;
  }
  .file-card {
    display: flex;
    align-items: center;
    gap: 0.5rem;
    padding: 0.45rem 0.65rem;
    border-radius: 10px;
    background: rgba(0, 0, 0, 0.16);
    color: inherit;
    text-decoration: none;
    font-size: 0.84rem;
  }
  .file-card.unavailable {
    opacity: 0.8;
  }
  .file-card.retry-btn {
    border: none;
    width: 100%;
    text-align: left;
  }
  .file-card.retry-btn:hover {
    opacity: 1;
  }
  .file-name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    flex: 1;
  }
  .file-size {
    opacity: 0.75;
    font-size: 0.74rem;
    flex-shrink: 0;
  }

  /* Floating reactions tucked onto the bottom corner of the bubble like Signal */
  .reactions {
    display: flex;
    flex-wrap: wrap;
    gap: 0.22rem;
    margin-top: -8px;
    padding: 0 0.55rem;
    z-index: 2;
  }
  .react-pill {
    display: inline-flex;
    align-items: center;
    gap: 0.2rem;
    border: 2px solid var(--bg);
    background: var(--surface-elevated);
    color: var(--text);
    border-radius: 999px;
    padding: 0.08rem 0.42rem;
    font-size: 0.78rem;
    line-height: 1.25;
    box-shadow: 0 1px 4px rgba(0, 0, 0, 0.22);
  }
  .react-pill.mine {
    background: color-mix(in srgb, var(--accent) 24%, var(--surface-elevated));
    box-shadow: 0 0 0 1px color-mix(in srgb, var(--accent) 65%, transparent), 0 1px 4px rgba(0, 0, 0, 0.22);
  }
  .react-pill:hover {
    background: var(--bg-hover);
  }
  .react-pill.mine:hover {
    background: color-mix(in srgb, var(--accent) 32%, var(--surface-elevated));
  }
  .react-count {
    font-size: 0.72rem;
    color: var(--text-muted);
    font-weight: 600;
  }

  /* Subtle flat Signal hover action buttons (zero heavy pill container) */
  .hover-actions {
    position: relative;
    display: flex;
    align-items: center;
    gap: 0.1rem;
    opacity: 0;
    pointer-events: none;
    transition: opacity 0.12s ease;
    flex-shrink: 0;
  }
  .hover-actions.out {
    flex-direction: row-reverse;
  }
  .msg-row:hover .hover-actions,
  .msg-row:focus-within .hover-actions,
  .msg-row.popover-open .hover-actions {
    opacity: 1;
    pointer-events: auto;
  }

  .hover-btn {
    width: 28px;
    height: 28px;
    border: none;
    border-radius: 50%;
    background: transparent;
    color: var(--text-muted);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    padding: 0;
    transition: background 0.12s, color 0.12s;
  }
  .hover-btn:hover,
  .hover-btn.active {
    background: var(--bg-hover);
    color: var(--text);
  }

  .popover {
    position: absolute;
    bottom: calc(100% + 6px);
    left: 0;
    background: var(--surface-elevated);
    border: 1px solid var(--border);
    box-shadow: var(--shadow);
    z-index: 30;
  }
  .popover.below {
    bottom: auto;
    top: calc(100% + 6px);
  }
  .popover.out {
    left: auto;
    right: 0;
  }
  .react-popover {
    display: flex;
    align-items: center;
    gap: 0.12rem;
    border-radius: 999px;
    padding: 0.25rem 0.4rem;
  }
  .emoji-opt {
    width: 32px;
    height: 32px;
    border: none;
    border-radius: 50%;
    background: transparent;
    font-size: 1.15rem;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    padding: 0;
    transition: transform 0.12s, background 0.12s;
  }
  .emoji-opt.mine {
    background: color-mix(in srgb, var(--accent) 26%, transparent);
  }
  .emoji-opt:hover {
    background: var(--bg-hover);
    transform: scale(1.18);
  }

  .more-popover {
    min-width: 158px;
    border-radius: 12px;
    padding: 0.3rem;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .menu-item {
    border: none;
    background: transparent;
    color: var(--text);
    text-align: left;
    padding: 0.45rem 0.65rem;
    border-radius: 8px;
    font-size: 0.84rem;
    white-space: nowrap;
  }
  .menu-item:hover {
    background: var(--bg-hover);
  }
  .menu-item.danger {
    color: var(--danger);
  }
</style>
