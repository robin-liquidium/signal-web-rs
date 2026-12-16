<script lang="ts">
  import { avatarColor, initials } from '../format';

  interface Props {
    conversationId: string;
    title: string;
    kind: string;
    size?: number;
  }
  let { conversationId, title, kind, size = 40 }: Props = $props();

  let imgLoaded = $state(false);
  let imgFailed = $state(false);

  let avatarSrc = $derived(
    kind === 'self' ? null : `/api/conversations/${encodeURIComponent(conversationId)}/avatar`
  );

  $effect(() => {
    // Reset load state whenever conversation changes.
    void conversationId;
    imgLoaded = false;
    imgFailed = false;
  });
</script>

<div
  class="av"
  style="width: {size}px; height: {size}px; background: {kind === 'self' ? '#2c6bed' : avatarColor(conversationId)}; font-size: {Math.round(size * 0.36)}px;"
>
  {#if kind === 'self'}
    <svg
      width={Math.round(size * 0.48)}
      height={Math.round(size * 0.48)}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      stroke-width="2"
      stroke-linecap="round"
      stroke-linejoin="round"
      aria-hidden="true"
    >
      <path d="M19 21l-7-5-7 5V5a2 2 0 0 1 2-2h10a2 2 0 0 1 2 2z" />
    </svg>
  {:else}
    <span class="av-initials" class:hidden={imgLoaded}>{initials(title)}</span>
    {#if avatarSrc && !imgFailed}
      <img
        class="av-img"
        class:loaded={imgLoaded}
        src={avatarSrc}
        alt=""
        loading="lazy"
        decoding="async"
        onload={() => (imgLoaded = true)}
        onerror={() => (imgFailed = true)}
      />
    {/if}
  {/if}
</div>

<style>
  .av {
    border-radius: 50%;
    position: relative;
    overflow: hidden;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    font-weight: 600;
    letter-spacing: 0.01em;
    color: #ffffff;
    flex-shrink: 0;
    user-select: none;
  }
  .av-initials {
    line-height: 1;
  }
  .av-initials.hidden {
    opacity: 0;
  }
  .av-img {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    object-fit: cover;
    opacity: 0;
    transition: opacity 0.14s ease-out;
  }
  .av-img.loaded {
    opacity: 1;
  }
</style>
