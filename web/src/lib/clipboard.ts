import { linkifyText, toSafeHref } from './linkify.ts';
import { hasMarkdownFormatting } from './markdown.ts';

const SKIP_TAGS = new Set([
  'SCRIPT',
  'STYLE',
  'META',
  'LINK',
  'TITLE',
  'HEAD',
  'NOSCRIPT',
  'TEMPLATE',
  'SVG',
  'BUTTON',
]);

const BLOCK_TAGS = new Set([
  'P',
  'DIV',
  'SECTION',
  'ARTICLE',
  'MAIN',
  'HEADER',
  'FOOTER',
  'ASIDE',
  'FIGURE',
  'FIGCAPTION',
  'H1',
  'H2',
  'H3',
  'H4',
  'H5',
  'H6',
  'UL',
  'OL',
  'LI',
  'BLOCKQUOTE',
  'PRE',
  'HR',
  'TABLE',
  'TR',
]);

function getStyleAttr(el: Element): string {
  return (el.getAttribute('style') ?? '').toLowerCase();
}

function hasBoldStyle(el: Element): boolean {
  const style = getStyleAttr(el);
  const m = /font-weight\s*:\s*([^;]+)/.exec(style);
  if (!m) return false;
  const val = m[1].trim();
  if (val === 'bold' || val === 'bolder') return true;
  const num = Number.parseInt(val, 10);
  return Number.isFinite(num) && num >= 600;
}

function hasExplicitNormalWeight(el: Element): boolean {
  const style = getStyleAttr(el);
  const m = /font-weight\s*:\s*([^;]+)/.exec(style);
  if (!m) return false;
  const val = m[1].trim();
  if (val === 'normal') return true;
  const num = Number.parseInt(val, 10);
  return Number.isFinite(num) && num <= 400;
}

function hasItalicStyle(el: Element): boolean {
  return /font-style\s*:\s*(?:italic|oblique)/.test(getStyleAttr(el));
}

function hasStrikeStyle(el: Element): boolean {
  return /text-decoration(?:-line)?\s*:[^;]*line-through/.test(getStyleAttr(el));
}

function countEdgeRun(str: string, ch: string, fromEnd: boolean): number {
  let count = 0;
  if (fromEnd) {
    for (let i = str.length - 1; i >= 0 && str[i] === ch; i--) count++;
  } else {
    for (let i = 0; i < str.length && str[i] === ch; i++) count++;
  }
  return count;
}

function wrapSingleLine(content: string, marker: string): string {
  if (!content.trim()) return content;
  const lead = /^\s*/.exec(content)?.[0] ?? '';
  const trail = /\s*$/.exec(content)?.[0] ?? '';
  const core = content.slice(lead.length, content.length - trail.length);
  if (!core) return content;
  return `${lead}${marker}${core}${marker}${trail}`;
}

function wrapInline(content: string, marker: string): string {
  if (!content.trim()) return content;
  if (!content.includes('\n')) return wrapSingleLine(content, marker);
  return content
    .split('\n')
    .map((line) => wrapSingleLine(line, marker))
    .join('\n');
}

function formatInlineCode(raw: string): string {
  const cleaned = raw.replace(/\r\n?/g, '\n').replace(/\n/g, ' ');
  if (!cleaned) return '';
  let maxTicks = 0;
  let run = 0;
  for (const ch of cleaned) {
    if (ch === '`') {
      run++;
      if (run > maxTicks) maxTicks = run;
    } else {
      run = 0;
    }
  }
  const fence = '`'.repeat(maxTicks + 1);
  const hasStrippableEdgeSpaces =
    cleaned.length >= 2 && cleaned.startsWith(' ') && cleaned.endsWith(' ') && /[^ ]/.test(cleaned);
  const needsSpace = cleaned.startsWith('`') || cleaned.endsWith('`') || hasStrippableEdgeSpaces;
  return needsSpace ? `${fence} ${cleaned} ${fence}` : `${fence}${cleaned}${fence}`;
}

function formatCodeBlock(raw: string, lang: string | null): string {
  const code = raw.replace(/\r\n?/g, '\n').replace(/\n+$/, '');
  let maxTicks = 2;
  let run = 0;
  for (const ch of code) {
    if (ch === '`') {
      run++;
      if (run > maxTicks) maxTicks = run;
    } else {
      run = 0;
    }
  }
  const fence = '`'.repeat(maxTicks + 1);
  const safeLang = lang ? lang.replace(/[^a-zA-Z0-9_+#.-]/g, '') : '';
  return `\n\n${fence}${safeLang}\n${code}\n${fence}\n\n`;
}

function extractCodeLanguage(el: Element): string | null {
  const candidates = [el.getAttribute('class') ?? ''];
  const childCode = el.querySelector?.('code');
  if (childCode) candidates.push(childCode.getAttribute('class') ?? '');
  for (const cls of candidates) {
    const m = /(?:^|\s)(?:language-|lang-)([a-zA-Z0-9_+#.-]+)/.exec(cls);
    if (m) return m[1];
  }
  return null;
}

interface WalkContext {
  listDepth: number;
  inPre: boolean;
  inBold: boolean;
  inItalic: boolean;
  inStrike: boolean;
  preservedBlocks: string[];
  preservedInline: string[];
}

function isEscapedAt(str: string, idx: number): boolean {
  let backslashes = 0;
  for (let i = idx - 1; i >= 0 && str[i] === '\\'; i--) backslashes++;
  return backslashes % 2 === 1;
}

function appendSerialized(acc: string, next: string): string {
  if (!acc || !next) return acc + next;
  // Merge touching identical emphasis spans (e.g. `<em>foo</em><em>bar</em>` -> `*foobar*`,
  // `<strong>a</strong><strong>b</strong>` -> `**ab**`, `<del>a</del><del>b</del>` -> `~~ab~~`)
  // so concatenated closing+opening markers never create ambiguous runs like `*foo**bar*`.
  // Skip when the trailing delimiter in `acc` is backslash-escaped (e.g. `2\*` + `*3*`).
  for (const ch of ['*', '~'] as const) {
    const endRun = countEdgeRun(acc, ch, true);
    const startRun = countEdgeRun(next, ch, false);
    if (
      endRun > 0 &&
      endRun === startRun &&
      (ch === '*' ? endRun <= 2 : endRun === 2) &&
      !isEscapedAt(acc, acc.length - endRun)
    ) {
      const before = acc[acc.length - endRun - 1];
      const after = next[startRun];
      if (before && !/\s/.test(before) && after && !/\s/.test(after)) {
        return acc.slice(0, acc.length - endRun) + next.slice(startRun);
      }
    }
  }
  return acc + next;
}

function serializeChildren(node: Node, ctx: WalkContext): string {
  let out = '';
  for (let child = node.firstChild; child; child = child.nextSibling) {
    out = appendSerialized(out, serializeNode(child, ctx));
  }
  return out;
}

function serializeList(el: Element, ordered: boolean, ctx: WalkContext): string {
  const indent = '  '.repeat(ctx.listDepth);
  const startAttr = Number.parseInt(el.getAttribute('start') ?? '1', 10);
  let index = Number.isFinite(startAttr) && startAttr > 0 ? startAttr : 1;
  const lines: string[] = [];

  for (let child = el.firstChild; child; child = child.nextSibling) {
    if (child.nodeType !== 1) continue;
    const childEl = child as Element;
    if (childEl.tagName !== 'LI') continue;

    let checkboxPrefix = '';
    let pendingInline = '';
    let emittedHeader = false;
    const marker = ordered ? `${index++}. ` : '- ';
    const flushPending = (forceHeader: boolean) => {
      const cleaned = pendingInline.replace(/\n+/g, ' ').replace(/[ \t]{2,}/g, ' ').trim();
      pendingInline = '';
      if (!emittedHeader) {
        if (cleaned || checkboxPrefix || forceHeader) {
          lines.push(`${indent}${marker}${checkboxPrefix}${cleaned}`.trimEnd());
          emittedHeader = true;
        }
      } else if (cleaned) {
        lines.push(`${indent}  ${cleaned}`);
      }
    };

    for (let liChild = childEl.firstChild; liChild; liChild = liChild.nextSibling) {
      if (liChild.nodeType === 1) {
        const liEl = liChild as Element;
        if (liEl.tagName === 'UL' || liEl.tagName === 'OL') {
          flushPending(true);
          const nested = serializeList(liEl, liEl.tagName === 'OL', {
            ...ctx,
            listDepth: ctx.listDepth + 1,
          });
          if (nested.trim()) {
            lines.push(nested.replace(/^\n+|\n+$/g, ''));
          }
          continue;
        }
        if (liEl.tagName === 'PRE' || liEl.tagName === 'BLOCKQUOTE') {
          flushPending(true);
          const blockOut = serializeNode(liEl, ctx).trim();
          if (blockOut) {
            lines.push('', blockOut, '');
          }
          continue;
        }
        if (
          liEl.tagName === 'INPUT' &&
          (liEl.getAttribute('type') ?? '').toLowerCase() === 'checkbox'
        ) {
          const checked = liEl.hasAttribute('checked') || (liEl as HTMLInputElement).checked;
          checkboxPrefix = checked ? '[x] ' : '[ ] ';
          continue;
        }
      }
      const chunk = serializeNode(liChild, ctx);
      if (chunk.includes('\uE000CODEBLOCK_')) {
        const parts = chunk.split(/(\uE000CODEBLOCK_\d+\uE001)/);
        for (const part of parts) {
          if (/^\uE000CODEBLOCK_\d+\uE001$/.test(part)) {
            flushPending(true);
            lines.push('', part, '');
          } else {
            pendingInline = appendSerialized(pendingInline, part);
          }
        }
      } else {
        pendingInline = appendSerialized(pendingInline, chunk);
      }
    }

    flushPending(false);
  }

  if (lines.length === 0) return '';
  return ctx.listDepth === 0 ? `\n\n${lines.join('\n')}\n\n` : `\n${lines.join('\n')}`;
}

function serializeTable(el: Element, ctx: WalkContext): string {
  const rows: string[][] = [];
  const trNodes = el.querySelectorAll ? Array.from(el.querySelectorAll('tr')) : [];
  for (const tr of trNodes) {
    const cells: string[] = [];
    for (let c = tr.firstChild; c; c = c.nextSibling) {
      if (c.nodeType === 1 && ((c as Element).tagName === 'TD' || (c as Element).tagName === 'TH')) {
        const text = serializeChildren(c, ctx).replace(/\s+/g, ' ').trim().replace(/\|/g, '\\|');
        cells.push(text);
      }
    }
    if (cells.length > 0) rows.push(cells);
  }
  if (rows.length === 0) return '';
  const colCount = Math.max(...rows.map((r) => r.length));
  const lines = rows.map((r) => {
    const padded = [...r];
    while (padded.length < colCount) padded.push('');
    return padded.join(' | ');
  });
  return `\n\n${lines.join('\n')}\n\n`;
}

function extractPreText(node: Node): string {
  if (node.nodeType === 3) return node.nodeValue ?? '';
  if (node.nodeType !== 1) return '';
  const el = node as Element;
  const tag = el.tagName.toUpperCase();
  if (SKIP_TAGS.has(tag)) return '';
  if (tag === 'BR') return '\n';

  let out = '';
  for (let child = el.firstChild; child; child = child.nextSibling) {
    out += extractPreText(child);
  }
  if ((tag === 'DIV' || tag === 'P') && el.nextSibling && !out.endsWith('\n')) {
    out += '\n';
  }
  return out;
}

function escapeMarkdownSegment(seg: string): string {
  // Escape backslashes and inline markdown syntax characters while keeping intraword underscores
  // (e.g. `foo_bar_baz`) readable and avoiding double-escaping.
  return seg
    .replace(/\\/g, '\\\\')
    .replace(/([*~`])/g, '\\$1')
    .replace(/\|\|/g, '\\|\\|')
    .replace(/\[(?=[^\]]*\]\()/g, '\\[')
    .replace(/_/g, (_m, offset: number, full: string) => {
      const prev = full[offset - 1];
      const next = full[offset + 1];
      // Leave intraword underscores (`foo_bar`) readable; escape boundary underscores (`_foo_`, `__x__`).
      if (prev && /[a-zA-Z0-9]/.test(prev) && next && /[a-zA-Z0-9]/.test(next)) return '_';
      return '\\_';
    });
}

function escapeRichTextNode(raw: string): string {
  const collapsed = raw.replace(/[\r\n\t]+/g, ' ').replace(/ {2,}/g, ' ');
  if (!/[\\*~`|_[]/.test(collapsed)) return collapsed;
  let out = '';
  for (const seg of linkifyText(collapsed)) {
    out += seg.href ? seg.text : escapeMarkdownSegment(seg.text);
  }
  return out;
}

function serializeNode(node: Node, ctx: WalkContext): string {
  if (node.nodeType === 3) {
    // Text node: escape literal backslashes and inline markdown punctuation outside code
    // so expressions like `<em>2*3</em>` or paths like `C:\Users\_archive` round-trip verbatim.
    const raw = node.nodeValue ?? '';
    if (ctx.inPre) return raw;
    return escapeRichTextNode(raw);
  }
  if (node.nodeType !== 1) return '';

  const el = node as Element;
  const tag = el.tagName.toUpperCase();
  if (SKIP_TAGS.has(tag)) return '';

  if (tag === 'BR') return '\n';
  if (tag === 'HR') return '\n\n---\n\n';

  if (tag === 'PRE') {
    const lang = extractCodeLanguage(el);
    const codeText = extractPreText(el);
    const token = `\uE000CODEBLOCK_${ctx.preservedBlocks.length}\uE001`;
    ctx.preservedBlocks.push(formatCodeBlock(codeText, lang));
    return `\n\n${token}\n\n`;
  }

  if (tag === 'CODE') {
    if (ctx.inPre) return el.textContent ?? '';
    const rawCode = el.textContent ?? '';
    if (!rawCode) return '';
    const token = `\uE000INLINECODE_${ctx.preservedInline.length}\uE001`;
    ctx.preservedInline.push(rawCode);
    return token;
  }

  if (tag === 'UL' || tag === 'OL') {
    return serializeList(el, tag === 'OL', ctx);
  }

  if (tag === 'TABLE') {
    return serializeTable(el, ctx);
  }

  if (tag === 'BLOCKQUOTE') {
    const inner = serializeChildren(el, ctx).trim();
    if (!inner) return '';
    const quoted = inner
      .split('\n')
      .map((l) => (l.trim() ? `> ${l}` : '>'))
      .join('\n');
    return `\n\n${quoted}\n\n`;
  }

  if (/^H[1-6]$/.test(tag)) {
    const level = Number.parseInt(tag[1], 10);
    const inner = serializeChildren(el, ctx).replace(/\s+/g, ' ').trim();
    if (!inner) return '';
    return `\n\n${'#'.repeat(level)} ${inner}\n\n`;
  }

  if (tag === 'A') {
    const rawHref = (el.getAttribute('href') ?? '').trim();
    const safeHref = toSafeHref(rawHref);
    const inner = serializeChildren(el, ctx).replace(/\s+/g, ' ').trim();
    if (!safeHref) return inner;
    if (!inner || inner === safeHref || `https://${inner}` === safeHref) {
      return safeHref;
    }
    const escapedLabel = inner.replace(/(?<!\\)([[\]])/g, '\\$1');
    const needsAngle = /[()\s<>]/.test(safeHref);
    const dest = needsAngle
      ? `<${safeHref.replace(/</g, '%3C').replace(/>/g, '%3E')}>`
      : safeHref;
    return `[${escapedLabel}](${dest})`;
  }

  // Inline semantic tags & Google Docs / rich-editor style attributes.
  // Track inherited emphasis in WalkContext so nested identical spans never emit duplicate markers
  // and outer wrappers like `<strong><strong>a</strong> b <strong>c</strong></strong>` stay intact.
  const isBold = (tag === 'STRONG' || (tag === 'B' && !hasExplicitNormalWeight(el))) || hasBoldStyle(el);
  const isItalic = tag === 'EM' || tag === 'I' || hasItalicStyle(el);
  const isStrike = tag === 'DEL' || tag === 'S' || tag === 'STRIKE' || hasStrikeStyle(el);

  const applyBold = isBold && !ctx.inBold;
  const applyItalic = isItalic && !ctx.inItalic;
  const applyStrike = isStrike && !ctx.inStrike;

  const childCtx: WalkContext =
    applyBold || applyItalic || applyStrike
      ? {
          ...ctx,
          inBold: ctx.inBold || applyBold,
          inItalic: ctx.inItalic || applyItalic,
          inStrike: ctx.inStrike || applyStrike,
        }
      : ctx;

  let content = serializeChildren(el, childCtx);

  if (applyStrike) content = wrapInline(content, '~~');
  if (applyItalic) content = wrapInline(content, '*');
  if (applyBold) content = wrapInline(content, '**');

  if (tag === 'P') {
    const trimmed = content.trim();
    return trimmed ? `\n\n${trimmed}\n\n` : '';
  }

  if (BLOCK_TAGS.has(tag)) {
    const trimmed = content.trim();
    return trimmed ? `\n${trimmed}\n` : '';
  }

  return content;
}

export function cleanConvertedMarkdown(raw: string): string {
  return raw
    .replace(/\r\n?/g, '\n')
    .replace(/[ \t]+\n/g, '\n')
    .replace(/\n{3,}/g, '\n\n')
    .trim();
}

/**
 * Converts a parsed HTML DOM root (e.g. `document.body` from `DOMParser`) into clean Markdown.
 */
export function domToMarkdown(root: Node): string {
  const ctx: WalkContext = {
    listDepth: 0,
    inPre: false,
    inBold: false,
    inItalic: false,
    inStrike: false,
    preservedBlocks: [],
    preservedInline: [],
  };
  const raw = serializeChildren(root, ctx);
  let cleaned = cleanConvertedMarkdown(raw);
  cleaned = cleaned.replace(/(?:\uE000INLINECODE_\d+\uE001)+/g, (run) => {
    let combined = '';
    for (const m of run.matchAll(/\uE000INLINECODE_(\d+)\uE001/g)) {
      const idx = Number.parseInt(m[1], 10);
      combined += ctx.preservedInline[idx] ?? '';
    }
    return formatInlineCode(combined);
  });
  for (let idx = 0; idx < ctx.preservedBlocks.length; idx++) {
    const token = `\uE000CODEBLOCK_${idx}\uE001`;
    const block = ctx.preservedBlocks[idx].replace(/^\n+|\n+$/g, '');
    const prefixedRe = new RegExp(`^([ \\t]*(?:>[ \\t]?)+)${token}$`, 'gm');
    cleaned = cleaned.replace(prefixedRe, (_match, prefix: string) =>
      block
        .split('\n')
        .map((line) => (line.length > 0 ? `${prefix}${line}` : prefix.trimEnd()))
        .join('\n')
    );
    cleaned = cleaned.replace(token, () => block);
  }
  return cleaned;
}

/**
 * Heuristic to detect IDE / code-editor HTML copies (like VS Code's single monospace wrapper)
 * that carry syntax colors rather than rich document formatting.
 */
function looksLikeCodeEditorHtml(html: string): boolean {
  const lower = html.toLowerCase();
  if (
    /<(?:strong|b|em|i|del|s|strike|h[1-6]|ul|ol|li|blockquote|a\s+href|code|pre)\b/.test(lower)
  ) {
    return false;
  }
  return /font-family\s*:[^;]*(?:monospace|menlo|consolas|monaco|courier|fira code|jetbrains)/i.test(
    lower
  );
}

/**
 * Given clipboard `text/html` and `text/plain`, returns converted Markdown if the HTML
 * adds real rich-text formatting that `text/plain` lacks; otherwise returns `null` so
 * the browser's native plain-text paste runs untouched.
 */
export function extractFormattedPaste(
  html: string,
  plain: string,
  parseHtml?: (markup: string) => Node | null
): string | null {
  if (!html || !html.trim()) return null;

  // If plain text already contains markdown syntax (e.g. copied from an editor or "Copy Markdown"),
  // keep plain text verbatim instead of re-converting syntax-highlighted HTML.
  if (plain && hasMarkdownFormatting(plain)) return null;

  if (looksLikeCodeEditorHtml(html)) return null;

  let root: Node | null = null;
  if (parseHtml) {
    root = parseHtml(html);
  } else if (typeof DOMParser !== 'undefined') {
    const doc = new DOMParser().parseFromString(html, 'text/html');
    root = doc.body;
  }
  if (!root) return null;

  const converted = domToMarkdown(root);
  if (!converted) return null;

  // Only override native paste if the converted result actually carries markdown formatting
  // or meaningful structure beyond plain text.
  if (!hasMarkdownFormatting(converted)) return null;

  return converted;
}
