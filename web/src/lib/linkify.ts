export interface TextSegment {
  text: string;
  href?: string;
}

// Common TLDs safe to linkify as bare domains (without scheme or path).
// Intentionally excludes code/file extensions (.rs, .ts, .js, .py, .md, .sh, .go, .so, .cc)
// and short words often used in property access (.id, .at, .in, .to, .is, .it, .me, .no).
const BARE_DOMAIN_TLDS = new Set([
  'com',
  'org',
  'net',
  'edu',
  'gov',
  'mil',
  'int',
  'io',
  'co',
  'ai',
  'app',
  'dev',
  'fi',
  'wtf',
  'build',
  'xyz',
  'gg',
  'tv',
  'page',
  'link',
  'site',
  'cloud',
  'tech',
  'info',
  'biz',
  'news',
  'wiki',
  'social',
  'chat',
  'live',
  'online',
  'store',
  'blog',
  'email',
  'tools',
  'money',
  'finance',
  'exchange',
  'crypto',
  'de',
  'uk',
  'eu',
  'ch',
  'fr',
  'nl',
  'es',
  'ca',
  'au',
  'nz',
  'jp',
  'kr',
  'sg',
  'hk',
  'br',
  'mx',
  'se',
  'dk',
  'pl',
  'cz',
  'ie',
  'pt',
  'il',
  'ua',
  'za',
]);

// Short TLDs that commonly appear in URLs with an explicit path (e.g. t.me/user, youtu.be/id, bit.ly/x).
const PATH_REQUIRED_TLDS = new Set([
  'me',
  'be',
  'ly',
  'to',
  'so',
  'at',
  'it',
  'in',
  'no',
  'us',
  'vc',
  'fm',
  'is',
  'im',
  'pro',
]);

// Linear-time candidate matcher with lookbehind start boundaries and RFC-bounded lengths
// so long non-link tokens never trigger quadratic rescanning:
// 1. Explicit http(s):// URLs (allows internal apostrophes like Wikipedia's /O'Brien)
// 2. Explicit mailto: URLs (with optional ?subject=... query params)
// 3. www.<domain> URLs
// 4. Plain email addresses (local@domain.tld, RFC 5321 <=64-char local part)
// 5. Bare domains with optional port and path/query/hash
const CANDIDATE_RE =
  /(?<![a-z0-9_])(https?:\/\/[^\s<>"`]+)|(?<![a-z0-9_])(mailto:[a-z0-9][a-z0-9._%+'-]{0,63}@[a-z0-9-]{1,63}(?:\.[a-z0-9-]{1,63}){1,126}(?:\?[^\s<>"`]+)?)|(?<=^|[\s([{"'«“‘<—–])(www\.[a-z0-9-]{1,63}(?:\.[a-z0-9-]{1,63}){1,126}(?:[/?#:][^\s<>"`]*)?)|(?<=^|[\s([{"'«“‘<—–])([a-z0-9][a-z0-9._%+'-]{0,63}@[a-z0-9-]{1,63}(?:\.[a-z0-9-]{1,63}){1,126})|(?<=^|[\s([{"'«“‘<—–])((?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.){1,126}[a-z]{2,24}(?::\d+)?(?:[/?#][^\s<>"`]*)?)/gi;

const TRAILING_PUNCT_RE = /[.,;:!?'"”’»›…]+$/;

const BRACKET_PAIRS: Record<string, string> = {
  ')': '(',
  ']': '[',
  '}': '{',
  '>': '<',
};

function countChar(s: string, ch: string): number {
  let count = 0;
  for (let i = 0; i < s.length; i++) {
    if (s[i] === ch) count++;
  }
  return count;
}

function trimTrailingPunctuation(raw: string): string {
  let s = raw;
  while (s.length > 0) {
    const prev = s;
    s = s.replace(TRAILING_PUNCT_RE, '');
    if (s.length === 0) break;
    const last = s[s.length - 1];
    const opener = BRACKET_PAIRS[last];
    if (opener && countChar(s, last) > countChar(s, opener)) {
      s = s.slice(0, -1);
    }
    if (s === prev) break;
  }
  return s;
}

function hasValidLeftBoundary(text: string, index: number): boolean {
  if (index === 0) return true;
  const prev = text[index - 1];
  // An apostrophe preceded by a word character is inside a name/word (e.g. o'connor), not an opening quote.
  if (prev === "'" && index >= 2 && /[a-z0-9]/i.test(text[index - 2])) {
    return false;
  }
  // Never start a link mid-word, mid-path, mid-email, or right after a dot/underscore.
  return /[\s([{"'«“‘<—–]/.test(prev);
}

function isValidHttpHostname(hostname: string, hasPort = false): boolean {
  if (!hostname || hostname.length > 253) return false;
  if (hostname === 'localhost') return true;
  // IPv6 literal (e.g. [::1]) or IPv4 literal
  if (hostname.startsWith('[') && hostname.endsWith(']')) return true;
  if (/^\d{1,3}(?:\.\d{1,3}){3}$/.test(hostname)) return true;
  const labels = hostname.split('.');
  if (labels.length < 2 && !hasPort) return false;
  return labels.every(
    (label) =>
      label.length > 0 &&
      label.length <= 63 &&
      /^[a-z0-9-]+$/i.test(label) &&
      !label.startsWith('-') &&
      !label.endsWith('-')
  );
}

function toSafeHref(candidate: string): string | null {
  try {
    const url = new URL(candidate);
    if (url.protocol === 'http:' || url.protocol === 'https:') {
      if (!isValidHttpHostname(url.hostname, Boolean(url.port))) return null;
      return url.href;
    }
    if (url.protocol === 'mailto:') {
      const addr = url.pathname;
      if (!addr || !addr.includes('@')) return null;
      return url.href;
    }
    return null;
  } catch {
    return null;
  }
}

function isAllowedBareDomain(trimmed: string, fullText: string, endIndex: number): boolean {
  // Reject method-call lookalikes like `arr.at(0)` when there is no path.
  const nextChar = fullText[endIndex];
  const hasPath = /[/?#]/.test(trimmed);
  if (!hasPath && nextChar === '(') return false;

  const hostPort = trimmed.split(/[/?#]/, 1)[0];
  const host = hostPort.split(':', 1)[0].toLowerCase();
  if (!isValidHttpHostname(host)) return false;

  const labels = host.split('.');
  if (labels.length < 2) return false;
  const tld = labels[labels.length - 1];

  // Require at least one alphabetic character in the registrable name to avoid numeric-like junk.
  const sld = labels[labels.length - 2];
  if (!/[a-z]/.test(sld)) return false;

  if (BARE_DOMAIN_TLDS.has(tld)) return true;
  if (hasPath && PATH_REQUIRED_TLDS.has(tld)) return true;
  return false;
}

function isValidEmail(trimmed: string): boolean {
  const at = trimmed.indexOf('@');
  if (at <= 0 || at !== trimmed.lastIndexOf('@')) return false;
  const local = trimmed.slice(0, at);
  const domain = trimmed.slice(at + 1).toLowerCase();
  if (local.startsWith('.') || local.endsWith('.') || local.includes('..')) return false;
  if (!isValidHttpHostname(domain)) return false;
  const labels = domain.split('.');
  const tld = labels[labels.length - 1];
  return /^[a-z]{2,24}$/.test(tld);
}

function pushText(segments: TextSegment[], text: string): void {
  if (!text) return;
  const last = segments[segments.length - 1];
  if (last && !last.href) {
    last.text += text;
  } else {
    segments.push({ text });
  }
}

/**
 * Splits plain message text into safe text and link segments for declarative rendering.
 * Never returns HTML; only `http:`, `https:`, and `mailto:` hrefs are produced.
 */
export function linkifyText(text: string): TextSegment[] {
  if (!text) return [];
  // Fast path: plain text with no dot, @, or scheme separator cannot contain any link.
  if (!text.includes('.') && !text.includes('@') && !text.includes('://')) {
    return [{ text }];
  }
  const segments: TextSegment[] = [];
  let cursor = 0;

  CANDIDATE_RE.lastIndex = 0;
  let match: RegExpExecArray | null;

  while ((match = CANDIDATE_RE.exec(text)) !== null) {
    const raw = match[0];
    const start = match.index;
    const isHttp = Boolean(match[1]);
    const isMailto = Boolean(match[2]);
    const isWww = Boolean(match[3]);
    const isEmail = Boolean(match[4]);
    const isBare = Boolean(match[5]);

    // For scheme URLs allow any non-word prefix (e.g. `URL:https://...`),
    // while bare/www/email matches require a clean left boundary.
    if (isHttp || isMailto) {
      if (start > 0 && /[a-z0-9_]/i.test(text[start - 1])) {
        continue;
      }
    } else if (!hasValidLeftBoundary(text, start)) {
      continue;
    }

    const trimmed = trimTrailingPunctuation(raw);
    if (!trimmed) continue;

    let href: string | null = null;
    if (isHttp) {
      href = toSafeHref(trimmed);
    } else if (isMailto) {
      const addrPart = trimmed.slice('mailto:'.length).split('?', 1)[0];
      if (isValidEmail(addrPart)) {
        href = toSafeHref(trimmed);
      }
    } else if (isWww) {
      href = toSafeHref(`https://${trimmed}`);
    } else if (isEmail) {
      if (isValidEmail(trimmed)) {
        href = toSafeHref(`mailto:${trimmed}`);
      }
    } else if (isBare) {
      if (isAllowedBareDomain(trimmed, text, start + trimmed.length)) {
        href = toSafeHref(`https://${trimmed}`);
      }
    }

    if (!href) continue;

    if (start > cursor) {
      pushText(segments, text.slice(cursor, start));
    }
    segments.push({ text: trimmed, href });
    cursor = start + trimmed.length;
    // Resume scanning right after the trimmed link so stripped trailing text isn't skipped.
    CANDIDATE_RE.lastIndex = cursor;
  }

  if (cursor < text.length) {
    pushText(segments, text.slice(cursor));
  }

  return segments;
}
