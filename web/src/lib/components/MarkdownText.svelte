<script lang="ts">
  import {
    parseInlinePreview,
    parseMarkdown,
    type InlineNode,
    type MarkdownBlock,
  } from '../markdown';

  interface Props {
    text: string;
    inline?: boolean;
    variant?: 'in' | 'out' | 'preview';
  }
  let { text, inline = false, variant = 'in' }: Props = $props();

  let revealedSpoilers = $state<Record<string, boolean>>({});

  $effect(() => {
    void text;
    revealedSpoilers = {};
  });

  let blocks = $derived(inline ? [] : parseMarkdown(text));
  let previewNodes = $derived(inline ? parseInlinePreview(text) : []);
  let isSingleParagraph = $derived(
    !inline && blocks.length === 1 && blocks[0].type === 'paragraph'
  );

  function toggleSpoiler(key: string) {
    revealedSpoilers = { ...revealedSpoilers, [key]: !revealedSpoilers[key] };
  }
</script>

{#snippet renderInlines(nodes: InlineNode[], pathPrefix: string, concealed = false)}
  {#each nodes as node, idx}
    {@const nodeKey = `${pathPrefix}.${idx}`}
    {#if node.type === 'text'}
      {node.text}
    {:else if node.type === 'break'}
      <br />
    {:else if node.type === 'code'}
      <code class="md-code">{node.text}</code>
    {:else if node.type === 'bold'}
      <strong>{@render renderInlines(node.children, nodeKey, concealed)}</strong>
    {:else if node.type === 'italic'}
      <em>{@render renderInlines(node.children, nodeKey, concealed)}</em>
    {:else if node.type === 'strike'}
      <del>{@render renderInlines(node.children, nodeKey, concealed)}</del>
    {:else if node.type === 'spoiler'}
      {#if inline}
        <span class="md-spoiler-inline" aria-label="Spoiler">Spoiler</span>
      {:else}
        {@const isRevealed = Boolean(revealedSpoilers[nodeKey])}
        <button
          type="button"
          class="md-spoiler"
          class:revealed={isRevealed}
          aria-pressed={isRevealed}
          title={isRevealed ? 'Hide spoiler' : 'Reveal spoiler'}
          onclick={(e) => {
            e.stopPropagation();
            toggleSpoiler(nodeKey);
          }}
        >
          <span aria-hidden={!isRevealed}>{@render renderInlines(node.children, nodeKey, concealed || !isRevealed)}</span>
        </button>
      {/if}
    {:else if node.type === 'link'}
      {#if inline || concealed}
        {@render renderInlines(node.children, nodeKey, concealed)}
      {:else}
        <a
          class="msg-link"
          href={node.href}
          target="_blank"
          rel="noopener noreferrer"
          onclick={(e) => e.stopPropagation()}
        >{@render renderInlines(node.children, nodeKey, false)}</a>
      {/if}
    {/if}
  {/each}
{/snippet}

{#snippet renderBlocks(list: MarkdownBlock[], pathPrefix: string)}
  {#each list as block, idx}
    {@const blockKey = `${pathPrefix}.b${idx}`}
    {#if block.type === 'paragraph'}
      <p class="md-p">{@render renderInlines(block.inlines, blockKey)}</p>
    {:else if block.type === 'heading'}
      <div class="md-h md-h{block.level}" role="heading" aria-level={block.level}>
        {@render renderInlines(block.inlines, blockKey)}
      </div>
    {:else if block.type === 'code_block'}
      <div class="md-pre-wrap">
        {#if block.language}
          <div class="md-code-lang">{block.language}</div>
        {/if}
        <pre class="md-pre"><code>{block.code}</code></pre>
      </div>
    {:else if block.type === 'blockquote'}
      <blockquote class="md-quote">
        {@render renderBlocks(block.blocks, blockKey)}
      </blockquote>
    {:else if block.type === 'hr'}
      <hr class="md-hr" />
    {:else if block.type === 'list'}
      {#if block.ordered}
        <ol class="md-list md-ol" start={block.start}>
          {#each block.items as item, itemIdx}
            <li>
              <span class="md-li-body">{@render renderInlines(item.inlines, `${blockKey}.i${itemIdx}`)}</span>
              {#if item.children}
                {@render renderBlocks(item.children, `${blockKey}.i${itemIdx}.c`)}
              {/if}
            </li>
          {/each}
        </ol>
      {:else}
        <ul class="md-list md-ul">
          {#each block.items as item, itemIdx}
            <li class:md-task={item.checked !== undefined}>
              {#if item.checked !== undefined}
                <span
                  class="md-checkbox"
                  class:checked={item.checked}
                  role="img"
                  aria-label={item.checked ? 'Completed task' : 'Incomplete task'}
                >
                  {item.checked ? '☑' : '☐'}
                </span>
              {/if}
              <span class="md-li-body">{@render renderInlines(item.inlines, `${blockKey}.i${itemIdx}`)}</span>
              {#if item.children}
                {@render renderBlocks(item.children, `${blockKey}.i${itemIdx}.c`)}
              {/if}
            </li>
          {/each}
        </ul>
      {/if}
    {/if}
  {/each}
{/snippet}

{#if inline}
  <span class="md-inline" data-variant={variant}>
    {@render renderInlines(previewNodes, 'p')}
  </span>
{:else if isSingleParagraph && blocks[0].type === 'paragraph'}
  <span class="md-inline-para" data-variant={variant}>
    {@render renderInlines(blocks[0].inlines, 's')}
  </span>
{:else}
  <div class="md-blocks" data-variant={variant}>
    {@render renderBlocks(blocks, 'r')}
  </div>
{/if}

<style>
  .md-inline,
  .md-inline-para {
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .md-inline {
    white-space: inherit;
  }
  .md-blocks {
    display: flex;
    flex-direction: column;
    gap: 0.36rem;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .md-p {
    margin: 0;
    white-space: pre-wrap;
  }
  .md-h {
    margin: 0.1rem 0 0;
    font-weight: 700;
    line-height: 1.28;
  }
  .md-h1 {
    font-size: 1.14em;
  }
  .md-h2 {
    font-size: 1.07em;
  }
  .md-h3,
  .md-h4,
  .md-h5,
  .md-h6 {
    font-size: 1em;
  }
  .md-code {
    font-family: ui-monospace, 'SFMono-Regular', Menlo, Monaco, Consolas, monospace;
    font-size: 0.86em;
    padding: 0.08rem 0.34rem;
    border-radius: 5px;
    background: rgba(128, 128, 128, 0.2);
  }
  [data-variant='out'] .md-code {
    background: rgba(0, 0, 0, 0.22);
  }
  .md-pre-wrap {
    border-radius: 8px;
    overflow: hidden;
    background: rgba(0, 0, 0, 0.14);
    border: 1px solid rgba(128, 128, 128, 0.22);
    max-width: 100%;
  }
  [data-variant='out'] .md-pre-wrap {
    background: rgba(0, 0, 0, 0.24);
    border-color: rgba(255, 255, 255, 0.18);
  }
  .md-code-lang {
    font-family: ui-monospace, 'SFMono-Regular', Menlo, Monaco, Consolas, monospace;
    font-size: 0.68rem;
    text-transform: lowercase;
    opacity: 0.72;
    padding: 0.22rem 0.6rem 0;
    user-select: none;
  }
  .md-pre {
    margin: 0;
    padding: 0.48rem 0.65rem;
    overflow-x: auto;
    font-family: ui-monospace, 'SFMono-Regular', Menlo, Monaco, Consolas, monospace;
    font-size: 0.82rem;
    line-height: 1.42;
    white-space: pre;
  }
  .md-pre code {
    font-family: inherit;
  }
  .md-quote {
    margin: 0;
    padding: 0.12rem 0 0.12rem 0.65rem;
    border-left: 3px solid color-mix(in srgb, currentColor 45%, transparent);
    opacity: 0.92;
    display: flex;
    flex-direction: column;
    gap: 0.25rem;
  }
  .md-hr {
    border: none;
    border-top: 1px solid color-mix(in srgb, currentColor 24%, transparent);
    margin: 0.2rem 0;
  }
  .md-list {
    margin: 0;
    padding-left: 1.25rem;
    display: flex;
    flex-direction: column;
    gap: 0.18rem;
  }
  .md-list li {
    margin: 0;
  }
  .md-list li.md-task {
    list-style: none;
    margin-left: -1.1rem;
  }
  .md-checkbox {
    display: inline-block;
    width: 1.1rem;
    opacity: 0.85;
  }
  .md-li-body {
    white-space: pre-wrap;
  }
  .md-spoiler {
    display: inline;
    border: none;
    padding: 0.02rem 0.28rem;
    border-radius: 5px;
    background: color-mix(in srgb, currentColor 26%, transparent);
    color: inherit;
    font: inherit;
    line-height: inherit;
    cursor: pointer;
    transition: background 0.14s ease;
  }
  .md-spoiler:not(.revealed) > span {
    opacity: 0;
  }
  .md-spoiler.revealed {
    background: color-mix(in srgb, currentColor 12%, transparent);
  }
  .md-spoiler-inline {
    background: color-mix(in srgb, currentColor 22%, transparent);
    border-radius: 4px;
    padding: 0 0.2rem;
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
  [data-variant='out'] .msg-link {
    color: var(--bubble-out-text);
    text-decoration-color: rgba(255, 255, 255, 0.82);
  }
  [data-variant='out'] .msg-link:hover {
    color: var(--bubble-out-text);
    text-decoration-color: #ffffff;
  }
</style>
