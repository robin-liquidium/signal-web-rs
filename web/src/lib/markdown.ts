import { linkifyText, toSafeHref } from './linkify.ts';

export type InlineNode =
  | { type: 'text'; text: string }
  | { type: 'break' }
  | { type: 'code'; text: string }
  | { type: 'link'; href: string; children: InlineNode[]; explicit?: boolean }
  | { type: 'bold'; children: InlineNode[] }
  | { type: 'italic'; children: InlineNode[] }
  | { type: 'strike'; children: InlineNode[] }
  | { type: 'spoiler'; children: InlineNode[] };

export interface MarkdownListItem {
  inlines: InlineNode[];
  checked?: boolean;
  children?: MarkdownBlock[];
}

export type MarkdownBlock =
  | { type: 'paragraph'; inlines: InlineNode[] }
  | { type: 'heading'; level: 1 | 2 | 3 | 4 | 5 | 6; inlines: InlineNode[] }
  | { type: 'code_block'; language: string | null; code: string }
  | { type: 'blockquote'; blocks: MarkdownBlock[] }
  | { type: 'list'; ordered: boolean; start: number; items: MarkdownListItem[] }
  | { type: 'hr' };

const MAX_BLOCK_DEPTH = 4;
const MAX_INLINE_DEPTH = 6;
const ESCAPABLE_ASCII = new Set(['\\', '*', '_', '~', '`', '[', ']', '(', ')', '|', '#', '>']);

function isWordChar(ch: string | undefined): boolean {
  if (!ch) return false;
  return /[\p{L}\p{N}]/u.test(ch);
}

function isSpaceChar(ch: string | undefined): boolean {
  return ch === ' ' || ch === '\t' || ch === '\n' || ch === '\r';
}

function pushInlineText(out: InlineNode[], text: string): void {
  if (!text) return;
  const last = out[out.length - 1];
  if (last && last.type === 'text') {
    last.text += text;
  } else {
    out.push({ type: 'text', text });
  }
}

function pushLinkifiedText(out: InlineNode[], text: string, allowLinks: boolean): void {
  if (!text) return;
  if (!allowLinks) {
    pushInlineText(out, text);
    return;
  }
  const segs = linkifyText(text);
  for (const seg of segs) {
    if (seg.href) {
      out.push({ type: 'link', href: seg.href, children: [{ type: 'text', text: seg.text }] });
    } else {
      pushInlineText(out, seg.text);
    }
  }
}

const MAX_LINK_DEST_LEN = 2048;

/**
 * Finds the end of a balanced parenthesized destination for `[label](url)`,
 * starting at the opening `(` index. Returns -1 if unterminated, exceeds `MAX_LINK_DEST_LEN`,
 * or contains raw whitespace/newlines.
 */
function findLinkDestinationEnd(text: string, openParenIdx: number): number {
  const maxIdx = Math.min(text.length, openParenIdx + MAX_LINK_DEST_LEN);
  let depth = 1;
  let i = openParenIdx + 1;
  if (i < maxIdx && text[i] === '<') {
    // Angle-bracketed destination: [label](<https://example.com/a b>)
    const closeAngle = text.indexOf('>', i + 1);
    if (closeAngle !== -1 && closeAngle < maxIdx && text[closeAngle + 1] === ')') {
      return closeAngle + 1;
    }
    return -1;
  }
  while (i < maxIdx) {
    const ch = text[i];
    if (ch === '\n' || ch === '\r' || ch === ' ' || ch === '\t') return -1;
    if (ch === '\\' && i + 1 < maxIdx) {
      i += 2;
      continue;
    }
    if (ch === '(') {
      depth++;
    } else if (ch === ')') {
      depth--;
      if (depth === 0) return i;
    }
    i++;
  }
  return -1;
}

const MAX_LINK_LABEL_LEN = 1024;

/**
 * Finds the matching closing `]` for a markdown link label starting at `[` index.
 * Respects inline code spans and escaped brackets so `[foo `]` bar](url)` works cleanly.
 * Bounded to `MAX_LINK_LABEL_LEN` characters to guarantee linear-time worst-case behavior.
 */
function findLinkLabelEnd(text: string, openBracketIdx: number): number {
  const maxIdx = Math.min(text.length, openBracketIdx + MAX_LINK_LABEL_LEN);
  let depth = 1;
  let i = openBracketIdx + 1;
  while (i < maxIdx) {
    const ch = text[i];
    if (ch === '\n') return -1;
    if (ch === '\\' && i + 1 < maxIdx) {
      i += 2;
      continue;
    }
    if (ch === '`') {
      let tickLen = 1;
      while (i + tickLen < maxIdx && text[i + tickLen] === '`') tickLen++;
      const closeTick = text.indexOf('`'.repeat(tickLen), i + tickLen);
      if (closeTick !== -1 && closeTick < maxIdx) {
        i = closeTick + tickLen;
        continue;
      }
      i += tickLen;
      continue;
    }
    if (ch === '[') {
      depth++;
    } else if (ch === ']') {
      depth--;
      if (depth === 0) return i;
    }
    i++;
  }
  return -1;
}

/**
 * Finds a matching inline delimiter (`**`, `__`, `~~`, `||`, `*`, `_`) in linear-bounded scan.
 * Never crosses newlines so stray markers in one line never swallow an entire message.
 */
function findClosingDelimiter(
  text: string,
  fromIdx: number,
  delim: string,
  requireWordBoundary: boolean,
  noDelimUntil: Map<string, number>
): number {
  const key = requireWordBoundary ? `${delim}:w` : delim;
  if ((noDelimUntil.get(key) ?? -1) >= fromIdx) {
    return -1;
  }
  const lineEnd = text.indexOf('\n', fromIdx);
  const limit = lineEnd === -1 ? text.length : lineEnd;
  const dLen = delim.length;
  let i = fromIdx;
  let innerDoubleOpen = false;
  let innerSingleOpen = false;

  while (i <= limit - dLen) {
    const ch = text[i];
    if (ch === '\\' && i + 1 < limit) {
      i += 2;
      continue;
    }
    if (ch === '`') {
      let tickLen = 1;
      while (i + tickLen < limit && text[i + tickLen] === '`') tickLen++;
      const closeTick = text.indexOf('`'.repeat(tickLen), i + tickLen);
      if (closeTick !== -1 && closeTick < limit) {
        i = closeTick + tickLen;
        continue;
      }
      i += tickLen;
      continue;
    }
    // Skip interior punctuation inside scheme URLs (e.g. `*https://example.com/a*b*`)
    // while preserving closing emphasis delimiters even when followed by sentence punctuation
    // or unmatched closing brackets (e.g. `**https://example.com**.`, `(*https://example.com*)`,
    // `**[docs](https://example.com)**.`).
    if (
      (ch === 'h' || ch === 'H' || ch === 'm' || ch === 'M') &&
      (i === fromIdx || !/[a-zA-Z0-9_]/.test(text[i - 1]))
    ) {
      const urlMatch = /^(?:https?:\/\/(?:(?!\|\|)[^\s<>"`])+|mailto:(?:(?!\|\|)[^\s<>"`])+)/i.exec(
        text.slice(i, limit)
      );
      if (urlMatch) {
        const rawUrl = urlMatch[0];
        let urlLen = rawUrl.length;
        const bracketCounts: Record<string, number> = {};
        for (let k = 0; k < urlLen; k++) {
          const c = rawUrl[k];
          if (c === '(' || c === ')' || c === '[' || c === ']' || c === '{' || c === '}' || c === '<' || c === '>') {
            bracketCounts[c] = (bracketCounts[c] ?? 0) + 1;
          }
        }
        let trimmed = true;
        while (trimmed && urlLen > 0) {
          trimmed = false;
          while (urlLen > 0 && /[.,;:!?'"”’»›…]/.test(rawUrl[urlLen - 1])) {
            urlLen--;
            trimmed = true;
          }
          while (urlLen > 0 && rawUrl[urlLen - 1] === delim[0]) {
            urlLen--;
            trimmed = true;
          }
          if (urlLen > 0) {
            const last = rawUrl[urlLen - 1];
            const opener = last === ')' ? '(' : last === ']' ? '[' : last === '}' ? '{' : last === '>' ? '<' : '';
            if (opener && (bracketCounts[last] ?? 0) > (bracketCounts[opener] ?? 0)) {
              bracketCounts[last]--;
              urlLen--;
              trimmed = true;
            }
          }
        }
        if (urlLen > 0) {
          i += urlLen;
          continue;
        }
      }
    }
    if (dLen === 2 && (delim === '**' || delim === '__') && ch === delim[0] && text[i + 1] !== delim[0]) {
      const prevSingle = i > fromIdx ? text[i - 1] : undefined;
      const nextSingle = i + 1 < limit ? text[i + 1] : undefined;
      if (!innerSingleOpen && nextSingle !== undefined && !isSpaceChar(nextSingle)) {
        innerSingleOpen = true;
      } else if (innerSingleOpen && prevSingle !== undefined && !isSpaceChar(prevSingle)) {
        innerSingleOpen = false;
      }
      i++;
      continue;
    }
    if (text.startsWith(delim, i)) {
      if (dLen === 1) {
        // Measure the full contiguous delimiter run so nested `**...**` inside `*...*`
        // (e.g. `*italic **middle** end*`, `*a **b***`) and adjacent `*foo***bar**` all parse accurately.
        let runEnd = i + 1;
        while (runEnd < limit && text[runEnd] === delim) runEnd++;
        const runLen = runEnd - i;
        const prev = i > fromIdx ? text[i - 1] : undefined;
        const nextAfterRun = runEnd < limit ? text[runEnd] : undefined;
        if (runLen === 2) {
          if (!innerDoubleOpen && nextAfterRun !== undefined && !isSpaceChar(nextAfterRun)) {
            innerDoubleOpen = true;
          } else if (innerDoubleOpen && prev !== undefined && !isSpaceChar(prev)) {
            innerDoubleOpen = false;
          }
          i = runEnd;
          continue;
        }
        if (runLen >= 3) {
          if (prev !== undefined && !isSpaceChar(prev)) {
            if (innerDoubleOpen) {
              if (!requireWordBoundary || !isWordChar(text[i + 3])) {
                // Close inner `**` on the first two chars and outer `*` on the 3rd (`*a **b***`, `*a**b******c*d**`).
                return i + 2;
              }
            } else if (!requireWordBoundary || !isWordChar(text[i + 1])) {
              // No inner `**` open: close outer `*` on the 1st char so adjacent `**bar**` / `***bar***` parses.
              return i;
            }
          }
          i = runEnd;
          continue;
        }
        if (
          prev !== undefined &&
          !isSpaceChar(prev) &&
          (!requireWordBoundary || !isWordChar(nextAfterRun))
        ) {
          return i;
        }
        i = runEnd;
        continue;
      }

      const prev = i > fromIdx ? text[i - 1] : undefined;
      const next = i + dLen < limit ? text[i + dLen] : undefined;
      if (
        prev !== undefined &&
        !isSpaceChar(prev) &&
        (!requireWordBoundary || !isWordChar(next))
      ) {
        if (
          dLen === 2 &&
          (delim === '**' || delim === '__') &&
          next === delim[0] &&
          innerSingleOpen &&
          i + dLen < limit &&
          (!requireWordBoundary || !isWordChar(text[i + dLen + 1]))
        ) {
          // For `**Bold and *italic***`, let the open inner single delimiter claim the first char of the run.
          return i + 1;
        }
        return i;
      }
    }
    i++;
  }
  noDelimUntil.set(key, limit);
  return -1;
}

/**
 * Protects explicit URLs/emails before inline emphasis parsing so underscores or asterisks
 * inside URLs (e.g. `https://en.wikipedia.org/wiki/Rust_(programming_language)`) are never mangled.
 */
function parseInlineWithProtectedUrls(
  text: string,
  depth: number,
  allowLinks: boolean,
  concealUnclosedSpoilers = false
): InlineNode[] {
  if (!text) return [];
  if (depth > MAX_INLINE_DEPTH) {
    const out: InlineNode[] = [];
    pushLinkifiedText(out, text, allowLinks);
    return out;
  }

  const out: InlineNode[] = [];
  const noDelimUntil = new Map<string, number>();
  let noCloseBracketUntil = -1;
  let noCloseParenUntil = -1;
  let plainBuf = '';
  let i = 0;

  const flushPlain = () => {
    if (!plainBuf) return;
    pushLinkifiedText(out, plainBuf, allowLinks);
    plainBuf = '';
  };

  while (i < text.length) {
    const ch = text[i];

    // Hard line break inside a paragraph
    if (ch === '\n') {
      flushPlain();
      out.push({ type: 'break' });
      i++;
      continue;
    }

    // Backslash escape for markdown punctuation
    if (ch === '\\' && i + 1 < text.length && ESCAPABLE_ASCII.has(text[i + 1])) {
      plainBuf += text[i + 1];
      i += 2;
      continue;
    }

    // Protect explicit scheme URLs (http://, https://, mailto:) and clean-boundary www./bare-path URLs
    // so `_` / `*` / `~` inside URLs are untouched, while preserving emails like `sales@www.example.com`
    // and stopping before `||` spoiler delimiters.
    if (
      (ch === 'h' || ch === 'H' || ch === 'm' || ch === 'M') &&
      (i === 0 || !/[a-zA-Z0-9_]/.test(text[i - 1]))
    ) {
      const rest = text.slice(i);
      const schemeMatch =
        /^(?:https?:\/\/(?:(?!\|\|)[^\s<>"`])+|mailto:(?:(?!\|\|)[^\s<>"`])+)/i.exec(rest);
      if (schemeMatch) {
        const segs = linkifyText(schemeMatch[0]);
        if (segs.length > 0 && segs[0].href) {
          flushPlain();
          if (allowLinks) {
            out.push({ type: 'link', href: segs[0].href, children: [{ type: 'text', text: segs[0].text }] });
          } else {
            pushInlineText(out, segs[0].text);
          }
          i += segs[0].text.length;
          continue;
        }
      }
    }

    if (
      (ch === 'w' || ch === 'W') &&
      (i === 0 || /[\s([{"'«“‘<—–]/.test(text[i - 1]))
    ) {
      const rest = text.slice(i);
      const wwwMatch =
        /^www\.[a-z0-9-]{1,63}(?:\.[a-z0-9-]{1,63})+(?:[/?#:](?:(?!\|\|)[^\s<>"`])*)?/i.exec(rest);
      if (wwwMatch) {
        const segs = linkifyText(wwwMatch[0]);
        if (segs.length > 0 && segs[0].href) {
          flushPlain();
          if (allowLinks) {
            out.push({ type: 'link', href: segs[0].href, children: [{ type: 'text', text: segs[0].text }] });
          } else {
            pushInlineText(out, segs[0].text);
          }
          i += segs[0].text.length;
          continue;
        }
      }
    }

    // Protect plain email addresses (e.g. `john._doe_@example.com`, `john+_alerts_@example.com`)
    // and bare domains with paths/queries/hashes (e.g. `example.com/_report_.pdf`) so `_`/`*`/`~`
    // inside addresses/paths are not parsed as inline emphasis.
    if (
      /[a-z0-9]/i.test(ch) &&
      (i === 0 || /[\s([{"'«“‘<—–]/.test(text[i - 1]))
    ) {
      const rest = text.slice(i);
      const emailMatch =
        /^[a-z0-9][a-z0-9._%+'-]{0,63}@[a-z0-9-]{1,63}(?:\.[a-z0-9-]{1,63}){1,126}/i.exec(rest);
      if (emailMatch) {
        const segs = linkifyText(emailMatch[0]);
        if (segs.length > 0 && segs[0].href) {
          flushPlain();
          if (allowLinks) {
            out.push({ type: 'link', href: segs[0].href, children: [{ type: 'text', text: segs[0].text }] });
          } else {
            pushInlineText(out, segs[0].text);
          }
          i += segs[0].text.length;
          continue;
        }
      }

      const bareMatch =
        /^(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.){1,126}[a-z]{2,24}(?::\d+)?[/?#](?:(?!\|\|)[^\s<>"`])*/i.exec(
          rest
        );
      if (bareMatch) {
        const segs = linkifyText(bareMatch[0]);
        if (segs.length > 0 && segs[0].href) {
          flushPlain();
          if (allowLinks) {
            out.push({ type: 'link', href: segs[0].href, children: [{ type: 'text', text: segs[0].text }] });
          } else {
            pushInlineText(out, segs[0].text);
          }
          i += segs[0].text.length;
          continue;
        }
      }
    }

    // Inline code span: `code` or ``code with ` tick``
    if (ch === '`') {
      let tickLen = 1;
      while (i + tickLen < text.length && text[i + tickLen] === '`') tickLen++;
      const delim = '`'.repeat(tickLen);
      const lineEnd = text.indexOf('\n', i + tickLen);
      const searchEnd = lineEnd === -1 ? text.length : lineEnd;
      let closeIdx = text.indexOf(delim, i + tickLen);
      // Ensure exact tickLen match at closeIdx
      while (closeIdx !== -1 && closeIdx < searchEnd) {
        const beforeOk = text[closeIdx - 1] !== '`';
        const afterOk = text[closeIdx + tickLen] !== '`';
        if (beforeOk && afterOk) break;
        closeIdx = text.indexOf(delim, closeIdx + 1);
      }
      if (closeIdx !== -1 && closeIdx < searchEnd && closeIdx > i + tickLen) {
        let code = text.slice(i + tickLen, closeIdx);
        // CommonMark rule: strip one leading + trailing space if both present and non-empty
        if (code.length >= 2 && code.startsWith(' ') && code.endsWith(' ') && /[^ ]/.test(code)) {
          code = code.slice(1, -1);
        }
        flushPlain();
        out.push({ type: 'code', text: code });
        i = closeIdx + tickLen;
        continue;
      }
      plainBuf += delim;
      i += tickLen;
      continue;
    }

    // Markdown link: [label](url)
    if (ch === '[' && i >= noCloseBracketUntil) {
      const lineEnd = text.indexOf('\n', i + 1);
      const limit = lineEnd === -1 ? text.length : lineEnd;
      const firstClose = text.indexOf(']', i + 1);
      if (firstClose === -1 || firstClose >= limit) {
        noCloseBracketUntil = limit;
      } else {
        const labelEnd = findLinkLabelEnd(text, i);
        if (labelEnd > i + 1 && text[labelEnd + 1] === '(' && labelEnd + 1 >= noCloseParenUntil) {
          const firstParenClose = text.indexOf(')', labelEnd + 2);
          if (firstParenClose === -1 || firstParenClose >= limit) {
            noCloseParenUntil = limit;
          } else {
            const destEnd = findLinkDestinationEnd(text, labelEnd + 1);
            if (destEnd !== -1) {
              const rawLabel = text.slice(i + 1, labelEnd);
              let rawUrl = text.slice(labelEnd + 2, destEnd).trim();
              if (rawUrl.startsWith('<') && rawUrl.endsWith('>')) {
                rawUrl = rawUrl.slice(1, -1).trim();
              }
              rawUrl = rawUrl.replace(/\\([!"#$%&'()*+,\-./:;<=>?@[\\\]^_`{|}~])/g, '$1');
              const href = toSafeHref(rawUrl);
              if (href) {
                flushPlain();
                const children = parseInlineWithProtectedUrls(
                  rawLabel,
                  depth + 1,
                  false,
                  concealUnclosedSpoilers
                );
                if (allowLinks) {
                  out.push({ type: 'link', href, children, explicit: true });
                } else {
                  out.push(...children);
                }
                i = destEnd + 1;
                continue;
              }
            }
          }
        }
      }
    }

    // Runs of 4+ identical emphasis chars (e.g. `****`, `~~~~`) are literal text, not nested emphasis.
    if ((ch === '*' || ch === '_' || ch === '~' || ch === '|') && text.startsWith(ch.repeat(4), i)) {
      let runEnd = i + 4;
      while (runEnd < text.length && text[runEnd] === ch) runEnd++;
      plainBuf += text.slice(i, runEnd);
      i = runEnd;
      continue;
    }

    // Triple-star opener (`***`): resolve bold (`**`) and italic (`*`) independently so
    // `***both***`, `***first* middle *last***`, `***first* middle**`, and `***bold** tail*`
    // all nest accurately without collapsing intermediate spans.
    if (text.startsWith('***', i) && !isSpaceChar(text[i + 3])) {
      const doubleClose = findClosingDelimiter(text, i + 2, '**', false, noDelimUntil);
      const innerHasClosingStar =
        doubleClose > i + 3 &&
        (text[doubleClose - 1] === '*' || text.slice(i + 3, doubleClose).includes('*'));
      if (doubleClose > i + 2 && innerHasClosingStar) {
        flushPlain();
        const inner = parseInlineWithProtectedUrls(
          text.slice(i + 2, doubleClose),
          depth + 1,
          allowLinks,
          concealUnclosedSpoilers
        );
        out.push({ type: 'bold', children: inner });
        i = doubleClose + 2;
        continue;
      }
      const singleClose = findClosingDelimiter(text, i + 1, '*', false, noDelimUntil);
      if (singleClose > i + 1) {
        flushPlain();
        const inner = parseInlineWithProtectedUrls(
          text.slice(i + 1, singleClose),
          depth + 1,
          allowLinks,
          concealUnclosedSpoilers
        );
        out.push({ type: 'italic', children: inner });
        i = singleClose + 1;
        continue;
      }
    }

    // Bold: **text** or __text__ (word-boundary guarded for __)
    if (
      (text.startsWith('**', i) && !isSpaceChar(text[i + 2])) ||
      (text.startsWith('__', i) && !isWordChar(text[i - 1]) && !isSpaceChar(text[i + 2]))
    ) {
      const delim = text.slice(i, i + 2);
      const closeIdx = findClosingDelimiter(text, i + 2, delim, delim === '__', noDelimUntil);
      if (closeIdx > i + 2) {
        flushPlain();
        const inner = parseInlineWithProtectedUrls(
          text.slice(i + 2, closeIdx),
          depth + 1,
          allowLinks,
          concealUnclosedSpoilers
        );
        out.push({ type: 'bold', children: inner });
        i = closeIdx + 2;
        continue;
      }
    }

    // Strikethrough: ~~text~~
    if (text.startsWith('~~', i) && !isSpaceChar(text[i + 2])) {
      const closeIdx = findClosingDelimiter(text, i + 2, '~~', false, noDelimUntil);
      if (closeIdx > i + 2) {
        flushPlain();
        const inner = parseInlineWithProtectedUrls(
          text.slice(i + 2, closeIdx),
          depth + 1,
          allowLinks,
          concealUnclosedSpoilers
        );
        out.push({ type: 'strike', children: inner });
        i = closeIdx + 2;
        continue;
      }
    }

    // Signal Spoiler: ||text|| (and unclosed ||... in truncated compact previews)
    if (text.startsWith('||', i) && !isSpaceChar(text[i + 2])) {
      const closeIdx = findClosingDelimiter(text, i + 2, '||', false, noDelimUntil);
      if (closeIdx > i + 2) {
        flushPlain();
        const inner = parseInlineWithProtectedUrls(
          text.slice(i + 2, closeIdx),
          depth + 1,
          allowLinks,
          concealUnclosedSpoilers
        );
        out.push({ type: 'spoiler', children: inner });
        i = closeIdx + 2;
        continue;
      }
      if (concealUnclosedSpoilers && i + 2 < text.length) {
        const lineEnd = text.indexOf('\n', i + 2);
        const end = lineEnd === -1 ? text.length : lineEnd;
        flushPlain();
        out.push({ type: 'spoiler', children: [{ type: 'text', text: text.slice(i + 2, end) }] });
        i = end;
        continue;
      }
    }

    // Italic: *text* or _text_ (word-boundary guarded for _)
    if (
      (ch === '*' && text[i + 1] !== '*' && !isSpaceChar(text[i + 1])) ||
      (ch === '_' && text[i + 1] !== '_' && !isWordChar(text[i - 1]) && !isSpaceChar(text[i + 1]))
    ) {
      const closeIdx = findClosingDelimiter(text, i + 1, ch, ch === '_', noDelimUntil);
      if (closeIdx > i + 1) {
        flushPlain();
        const inner = parseInlineWithProtectedUrls(
          text.slice(i + 1, closeIdx),
          depth + 1,
          allowLinks,
          concealUnclosedSpoilers
        );
        out.push({ type: 'italic', children: inner });
        i = closeIdx + 1;
        continue;
      }
    }

    plainBuf += ch;
    i++;
  }

  flushPlain();
  return out;
}

export function parseInline(
  text: string,
  allowLinks = true,
  concealUnclosedSpoilers = false
): InlineNode[] {
  return parseInlineWithProtectedUrls(text, 0, allowLinks, concealUnclosedSpoilers);
}

const FENCE_OPEN_RE = /^[ ]{0,3}(`{3,}|~{3,})[ \t]*([^\s`~]*)[ \t]*$/;
const HEADING_RE = /^[ ]{0,3}(#{1,6})[ \t]+(.+?)(?:[ \t]+#+[ \t]*)?$/;
const HR_RE = /^[ ]{0,3}(?:(\*[ \t]*){3,}|(-[ \t]*){3,}|(_[ \t]*){3,})$/;
const BLOCKQUOTE_RE = /^[ ]{0,3}>(?:[ \t]?(.*))?$/;
const UL_ITEM_RE = /^([ ]*)([-*+])[ \t]+(.*)$/;
const OL_ITEM_RE = /^([ ]*)(\d{1,9})([.)])[ \t]+(.*)$/;
const TASK_PREFIX_RE = /^\[([ xX])\][ \t]+(.*)$/;

function isBlockStarter(line: string): boolean {
  return (
    FENCE_OPEN_RE.test(line) ||
    HEADING_RE.test(line) ||
    HR_RE.test(line) ||
    BLOCKQUOTE_RE.test(line) ||
    UL_ITEM_RE.test(line) ||
    OL_ITEM_RE.test(line)
  );
}

function parseBlocks(
  lines: string[],
  depth: number,
  concealUnclosedSpoilers = false
): MarkdownBlock[] {
  const blocks: MarkdownBlock[] = [];
  let i = 0;

  while (i < lines.length) {
    const line = lines[i];

    // Blank line separator
    if (line.trim() === '') {
      i++;
      continue;
    }

    // Fenced code block (``` or ~~~)
    const fenceMatch = FENCE_OPEN_RE.exec(line);
    if (fenceMatch) {
      const fenceChar = fenceMatch[1][0];
      const fenceLen = fenceMatch[1].length;
      const language = fenceMatch[2] ? fenceMatch[2].trim() : null;
      const codeLines: string[] = [];
      let closed = false;
      let j = i + 1;
      while (j < lines.length) {
        const closeLine = lines[j].trim();
        if (
          closeLine.length >= fenceLen &&
          [...closeLine].every((c) => c === fenceChar)
        ) {
          closed = true;
          j++;
          break;
        }
        codeLines.push(lines[j]);
        j++;
      }
      if (closed || codeLines.length > 0) {
        blocks.push({
          type: 'code_block',
          language: language || null,
          code: codeLines.join('\n'),
        });
        i = j;
        continue;
      }
    }

    // ATX Heading (# .. ######)
    const headingMatch = HEADING_RE.exec(line);
    if (headingMatch) {
      const level = headingMatch[1].length as 1 | 2 | 3 | 4 | 5 | 6;
      blocks.push({
        type: 'heading',
        level,
        inlines: parseInline(headingMatch[2].trim(), true, concealUnclosedSpoilers),
      });
      i++;
      continue;
    }

    // Horizontal rule (---, ***, ___)
    if (HR_RE.test(line)) {
      blocks.push({ type: 'hr' });
      i++;
      continue;
    }

    // Blockquote (> ...)
    if (BLOCKQUOTE_RE.test(line) && depth < MAX_BLOCK_DEPTH) {
      const quoteLines: string[] = [];
      while (i < lines.length) {
        const m = BLOCKQUOTE_RE.exec(lines[i]);
        if (!m) break;
        quoteLines.push(m[1] ?? '');
        i++;
      }
      blocks.push({
        type: 'blockquote',
        blocks: parseBlocks(quoteLines, depth + 1, concealUnclosedSpoilers),
      });
      continue;
    }

    // Unordered or ordered list
    const ulMatch = UL_ITEM_RE.exec(line);
    const olMatch = !ulMatch ? OL_ITEM_RE.exec(line) : null;
    if ((ulMatch || olMatch) && depth < MAX_BLOCK_DEPTH) {
      const ordered = Boolean(olMatch);
      const baseIndent = (ulMatch ? ulMatch[1] : olMatch![1]).length;
      const start = olMatch ? Number.parseInt(olMatch[2], 10) : 1;
      const items: MarkdownListItem[] = [];

      while (i < lines.length) {
        const cur = lines[i];
        const m = ordered ? OL_ITEM_RE.exec(cur) : UL_ITEM_RE.exec(cur);
        if (!m || m[1].length !== baseIndent) break;

        let content = ordered ? m[4] : m[3];
        let checked: boolean | undefined;
        if (!ordered) {
          const taskMatch = TASK_PREFIX_RE.exec(content);
          if (taskMatch) {
            checked = taskMatch[1].toLowerCase() === 'x';
            content = taskMatch[2];
          }
        }
        i++;

        // Collect nested list lines or indented continuation lines
        const nestedLines: string[] = [];
        const contLines: string[] = [content];
        while (i < lines.length) {
          const next = lines[i];
          if (next.trim() === '') break;
          const nextUl = UL_ITEM_RE.exec(next);
          const nextOl = OL_ITEM_RE.exec(next);
          const nextListIndent = nextUl ? nextUl[1].length : nextOl ? nextOl[1].length : -1;
          if (nextListIndent !== -1) {
            if (nextListIndent > baseIndent) {
              nestedLines.push(next.slice(Math.min(baseIndent + 2, nextListIndent)));
              i++;
              continue;
            }
            break;
          }
          const leadingSpaces = next.length - next.trimStart().length;
          if (leadingSpaces >= baseIndent + 2 && !isBlockStarter(next.trimStart())) {
            if (nestedLines.length > 0) {
              nestedLines.push(next.slice(baseIndent + 2));
            } else {
              contLines.push(next.trim());
            }
            i++;
            continue;
          }
          break;
        }

        const item: MarkdownListItem = {
          inlines: parseInline(contLines.join('\n'), true, concealUnclosedSpoilers),
        };
        if (checked !== undefined) item.checked = checked;
        if (nestedLines.length > 0) {
          item.children = parseBlocks(nestedLines, depth + 1, concealUnclosedSpoilers);
        }
        items.push(item);
      }

      blocks.push({ type: 'list', ordered, start, items });
      continue;
    }

    // Paragraph (absorbs consecutive non-blank, non-block-starter lines)
    const paraLines: string[] = [line];
    i++;
    while (i < lines.length && lines[i].trim() !== '' && !isBlockStarter(lines[i])) {
      paraLines.push(lines[i]);
      i++;
    }
    blocks.push({
      type: 'paragraph',
      inlines: parseInline(paraLines.join('\n'), true, concealUnclosedSpoilers),
    });
  }

  return blocks;
}

/**
 * Parses message text into a declarative Markdown AST.
 * Never outputs raw HTML; all links are strictly validated via `toSafeHref`.
 */
export function parseMarkdown(text: string): MarkdownBlock[] {
  if (!text) return [];
  const normalized = text.replace(/\r\n?/g, '\n');
  return parseBlocks(normalized.split('\n'), 0);
}

function hasFormattedInline(nodes: InlineNode[]): boolean {
  for (const n of nodes) {
    if (
      n.type === 'bold' ||
      n.type === 'italic' ||
      n.type === 'strike' ||
      n.type === 'code' ||
      n.type === 'spoiler'
    ) {
      return true;
    }
    if (n.type === 'link' && n.explicit) {
      return true;
    }
  }
  return false;
}

/**
 * Returns true if the message contains actual Markdown formatting constructs
 * (headings, code blocks, lists, blockquotes, hr, bold, italic, strike, code, spoiler, or markdown links).
 * Plain text and bare auto-linked URLs return false so the composer preview only opens for formatted text.
 */
export function hasMarkdownFormatting(text: string): boolean {
  if (!text.trim()) return false;
  const blocks = parseMarkdown(text);
  for (const b of blocks) {
    if (b.type !== 'paragraph') return true;
    if (hasFormattedInline(b.inlines)) return true;
  }
  return false;
}

export function inlineToPlainText(nodes: InlineNode[]): string {
  let out = '';
  for (const n of nodes) {
    switch (n.type) {
      case 'text':
      case 'code':
        out += n.text;
        break;
      case 'break':
        out += ' ';
        break;
      case 'link':
      case 'bold':
      case 'italic':
      case 'strike':
      case 'spoiler':
        out += inlineToPlainText(n.children);
        break;
    }
  }
  return out;
}

/**
 * Produces single-line inline nodes (without interactive `<a>` tags) suitable for compact previews
 * inside buttons (sidebar conversation list, reply banner, quoted message preview).
 * Preserves spoilers inside headings and conceals truncated unclosed `||...` spoilers.
 */
export function parseInlinePreview(text: string): InlineNode[] {
  if (!text) return [];
  const normalized = text.replace(/\r\n?/g, '\n');
  const blocks = parseBlocks(normalized.split('\n'), 0, true);
  const out: InlineNode[] = [];

  const appendSpace = () => {
    if (out.length === 0) return;
    const last = out[out.length - 1];
    if (last.type === 'text' && last.text.endsWith(' ')) return;
    pushInlineText(out, ' ');
  };

  const stripLinksAndBreaks = (nodes: InlineNode[]): InlineNode[] => {
    const res: InlineNode[] = [];
    for (const c of nodes) {
      if (c.type === 'link') {
        res.push(...stripLinksAndBreaks(c.children));
      } else if (c.type === 'break') {
        pushInlineText(res, ' ');
      } else if (
        c.type === 'bold' ||
        c.type === 'italic' ||
        c.type === 'strike' ||
        c.type === 'spoiler'
      ) {
        res.push({ type: c.type, children: stripLinksAndBreaks(c.children) });
      } else {
        res.push(c);
      }
    }
    return res;
  };

  const flattenInlines = (nodes: InlineNode[]) => {
    for (const n of stripLinksAndBreaks(nodes)) {
      if (n.type === 'text') {
        pushInlineText(out, n.text);
      } else {
        out.push(n);
      }
    }
  };

  const visitBlocks = (list: MarkdownBlock[]) => {
    for (const b of list) {
      if (out.length > 0) appendSpace();
      switch (b.type) {
        case 'paragraph':
          flattenInlines(b.inlines);
          break;
        case 'heading':
          out.push({
            type: 'bold',
            children: stripLinksAndBreaks(b.inlines),
          });
          break;
        case 'code_block': {
          const firstLine = b.code.split('\n').find((l) => l.trim().length > 0) ?? b.code;
          out.push({ type: 'code', text: firstLine.trim() });
          break;
        }
        case 'blockquote':
          visitBlocks(b.blocks);
          break;
        case 'list':
          b.items.forEach((item, idx) => {
            if (idx > 0) appendSpace();
            pushInlineText(out, b.ordered ? `${b.start + idx}. ` : '• ');
            flattenInlines(item.inlines);
            if (item.children) visitBlocks(item.children);
          });
          break;
        case 'hr':
          pushInlineText(out, '—');
          break;
      }
    }
  };

  visitBlocks(blocks);
  return out;
}
