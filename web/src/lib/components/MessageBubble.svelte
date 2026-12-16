<script lang="ts">
  import type { Attachment, ChatMessage } from '../types';

  interface Props {
    message: ChatMessage;
    isGroup: boolean;
    onReply: (msg: ChatMessage) => void;
    onEdit: (msg: ChatMessage) => void;
    onDelete: (msg: ChatMessage) => void;
    onReact: (msg: ChatMessage, emoji: string) => void;
    onOpenImage: (url: string, alt: string) => void;
  }
  let { message, isGroup, onReply, onEdit, onDelete, onReact, onOpenImage }: Props = $props();

  let showActions = $state(false);
  const quickEmojis = ['👍', '❤️', '😂', '😮', '😢', '🔥'];

  function formatTime(ts: number): string {
    return new Date(ts).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
  }

  function groupedReactions() {
    const map = new Map<string, number>();
    for (const r of message.reactions) {
      map.set(r.emoji, (map.get(r.emoji) ?? 0) + 1);
    }
    return [...map.entries()];
  }

  function isImage(att: Attachment) {
    return att.content_type.startsWith('image/');
  }
  function isVideo(att: Attachment) {
    return att.content_type.startsWith('video/');
  }
  function isAudio(att: Attachment) {
    return att.content_type.startsWith('audio/') || att.is_voice_note;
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

  function statusGlyph(status: string): string {
    switch (status) {
      case 'read':
        return '✓✓';
      case 'delivered':
        return '✓✓';
      case 'sent':
        return '✓';
      case 'pending':
        return '○';
      case 'failed':
        return '!';
      default:
        return '';
    }
  }
</script>

<div
  class="msg-row"
  class:out={message.is_outgoing}
  onmouseenter={() => (showActions = true)}
  onmouseleave={() => (showActions = false)}
  role="article"
>
  <div class="bubble" class:out={message.is_outgoing} class:deleted={message.deleted}>
    {#if isGroup && !message.is_outgoing && message.sender_name}
      <div class="sender">{message.sender_name}</div>
    {/if}

    {#if message.quote_text && !message.deleted}
      <div class="quote">
        <div class="quote-text">{message.quote_text}</div>
      </div>
    {/if}

    {#if message.deleted}
      <div class="body italic">This message was deleted</div>
    {:else}
      {#if message.attachments.length > 0}
        <div class="attachments">
          {#each message.attachments as att (att.id)}
            {#if isImage(att)}
              <button
                class="img-btn"
                onclick={() => onOpenImage(attUrl(att), att.file_name || 'Image')}
              >
                <img src={attUrl(att)} alt={att.file_name || 'Image'} loading="lazy" />
              </button>
            {:else if isVideo(att)}
              <!-- svelte-ignore a11y_media_has_caption -->
              <video class="media-vid" controls preload="metadata" src={attUrl(att)}></video>
            {:else if isAudio(att)}
              <audio class="media-aud" controls preload="metadata" src={attUrl(att)}></audio>
            {:else}
              <a class="file-card" href={attUrl(att)} download={att.file_name || 'attachment'}>
                <span>📎 {att.file_name || 'Attachment'}</span>
                {#if att.size_bytes}
                  <span class="file-size">{formatSize(att.size_bytes)}</span>
                {/if}
              </a>
            {/if}
          {/each}
        </div>
      {/if}

      {#if message.body}
        <div class="body">{message.body}</div>
      {/if}
    {/if}

    <div class="meta">
      {#if message.edited && !message.deleted}
        <span>edited</span>
      {/if}
      <span>{formatTime(message.timestamp_ms)}</span>
      {#if message.is_outgoing}
        <span class="ticks" class:read={message.delivery_status === 'read'}>
          {statusGlyph(message.delivery_status)}
        </span>
      {/if}
    </div>

    {#if message.reactions.length > 0}
      <div class="reactions">
        {#each groupedReactions() as [emoji, count]}
          <button class="react-pill" onclick={() => onReact(message, emoji)}>
            {emoji}{#if count > 1} <span>{count}</span>{/if}
          </button>
        {/each}
      </div>
    {/if}
  </div>

  {#if showActions && !message.deleted}
    <div class="actions" class:out={message.is_outgoing}>
      <div class="emoji-bar">
        {#each quickEmojis as e}
          <button class="act-btn" onclick={() => onReact(message, e)} title={`React ${e}`}>
            {e}
          </button>
        {/each}
      </div>
      <button class="act-btn" onclick={() => onReply(message)} title="Reply">↩</button>
      {#if message.is_outgoing && message.body}
        <button class="act-btn" onclick={() => onEdit(message)} title="Edit">✎</button>
      {/if}
      {#if message.is_outgoing}
        <button class="act-btn" onclick={() => onDelete(message)} title="Delete for everyone">🗑</button>
      {/if}
    </div>
  {/if}
</div>

<style>
  .msg-row {
    display: flex;
    align-items: flex-end;
    gap: 0.4rem;
    margin-bottom: 0.35rem;
    position: relative;
  }
  .msg-row.out {
    flex-direction: row-reverse;
  }
  .bubble {
    max-width: min(72%, 540px);
    padding: 0.5rem 0.75rem 0.4rem;
    border-radius: 16px;
    background: var(--bubble-in);
    color: var(--bubble-in-text);
    word-break: break-word;
    position: relative;
  }
  .bubble.out {
    background: var(--bubble-out);
    color: var(--bubble-out-text);
    border-bottom-right-radius: 5px;
  }
  .bubble:not(.out) {
    border-bottom-left-radius: 5px;
  }
  .bubble.deleted {
    opacity: 0.65;
  }
  .sender {
    font-size: 0.76rem;
    font-weight: 600;
    color: var(--accent);
    margin-bottom: 0.2rem;
  }
  .quote {
    border-left: 3px solid currentColor;
    opacity: 0.85;
    padding: 0.25rem 0.5rem;
    margin-bottom: 0.35rem;
    border-radius: 6px;
    background: rgba(0, 0, 0, 0.12);
    font-size: 0.82rem;
  }
  .quote-text {
    display: -webkit-box;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow: hidden;
  }
  .body {
    white-space: pre-wrap;
    font-size: 0.93rem;
    line-height: 1.42;
  }
  .italic {
    font-style: italic;
  }
  .meta {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: 0.3rem;
    margin-top: 0.2rem;
    font-size: 0.7rem;
    opacity: 0.75;
  }
  .ticks.read {
    color: #93c5fd;
    font-weight: 700;
    opacity: 1;
  }
  .attachments {
    display: flex;
    flex-direction: column;
    gap: 0.35rem;
    margin-bottom: 0.35rem;
  }
  .img-btn {
    border: none;
    background: none;
    padding: 0;
    display: block;
    border-radius: 10px;
    overflow: hidden;
  }
  .img-btn img {
    max-width: 100%;
    max-height: 300px;
    display: block;
    border-radius: 10px;
    object-fit: cover;
  }
  .media-vid {
    max-width: 100%;
    max-height: 280px;
    border-radius: 10px;
  }
  .media-aud {
    width: 240px;
    max-width: 100%;
  }
  .file-card {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 0.6rem;
    padding: 0.45rem 0.65rem;
    border-radius: 10px;
    background: rgba(0, 0, 0, 0.14);
    color: inherit;
    text-decoration: none;
    font-size: 0.84rem;
  }
  .file-size {
    opacity: 0.75;
    font-size: 0.75rem;
  }
  .reactions {
    display: flex;
    flex-wrap: wrap;
    gap: 0.25rem;
    margin-top: 0.3rem;
  }
  .react-pill {
    border: 1px solid var(--border);
    background: var(--surface);
    color: var(--text);
    border-radius: 999px;
    padding: 0.1rem 0.42rem;
    font-size: 0.78rem;
  }
  .actions {
    display: flex;
    align-items: center;
    gap: 0.15rem;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: 999px;
    padding: 0.15rem 0.35rem;
    box-shadow: var(--shadow);
    z-index: 5;
  }
  .emoji-bar {
    display: flex;
    gap: 0.05rem;
  }
  .act-btn {
    border: none;
    background: transparent;
    padding: 0.2rem 0.3rem;
    border-radius: 999px;
    font-size: 0.85rem;
  }
  .act-btn:hover {
    background: var(--bg-hover);
  }
</style>
