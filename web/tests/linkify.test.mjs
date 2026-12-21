import test from 'node:test';
import assert from 'node:assert/strict';
import { linkifyText } from '../src/lib/linkify.ts';

test('linkifies multi-line message with long Google Docs URL', () => {
  const input =
    'Proposal for the new agreement:\n' +
    'https://docs.google.com/document/d/1AbCdEfGhIjKlMnOpQrStUvWxYz0123456789-AbCdEf/edit?usp=sharing\n\n' +
    'Let us review the timeline tomorrow.';
  const segs = linkifyText(input);
  assert.deepEqual(segs, [
    { text: 'Proposal for the new agreement:\n' },
    {
      text: 'https://docs.google.com/document/d/1AbCdEfGhIjKlMnOpQrStUvWxYz0123456789-AbCdEf/edit?usp=sharing',
      href: 'https://docs.google.com/document/d/1AbCdEfGhIjKlMnOpQrStUvWxYz0123456789-AbCdEf/edit?usp=sharing',
    },
    { text: '\n\nLet us review the timeline tomorrow.' },
  ]);
});

test('strips trailing punctuation while preserving balanced parentheses', () => {
  assert.deepEqual(linkifyText('See (https://en.wikipedia.org/wiki/Rust_(programming_language)).'), [
    { text: 'See (' },
    {
      text: 'https://en.wikipedia.org/wiki/Rust_(programming_language)',
      href: 'https://en.wikipedia.org/wiki/Rust_(programming_language)',
    },
    { text: ').' },
  ]);

  assert.deepEqual(linkifyText('Check https://example.com/path?a=1&b=2! Really?'), [
    { text: 'Check ' },
    { text: 'https://example.com/path?a=1&b=2', href: 'https://example.com/path?a=1&b=2' },
    { text: '! Really?' },
  ]);
});

test('handles www, bare domains, path-shorteners, and emails', () => {
  assert.deepEqual(linkifyText('Visit www.signal.org and liquidium.fi or t.me/alice'), [
    { text: 'Visit ' },
    { text: 'www.signal.org', href: 'https://www.signal.org/' },
    { text: ' and ' },
    { text: 'liquidium.fi', href: 'https://liquidium.fi/' },
    { text: ' or ' },
    { text: 't.me/alice', href: 'https://t.me/alice' },
  ]);

  assert.deepEqual(linkifyText('Email alice.smith+test@example.com or mailto:bob@example.org.'), [
    { text: 'Email ' },
    { text: 'alice.smith+test@example.com', href: 'mailto:alice.smith+test@example.com' },
    { text: ' or ' },
    { text: 'mailto:bob@example.org', href: 'mailto:bob@example.org' },
    { text: '.' },
  ]);
});

test('does not linkify unsafe schemes, Signal usernames, code filenames, or property accesses', () => {
  const safeInputs = [
    'javascript:alert(1)',
    'data:text/html,<script>alert(1)</script>',
    'vbscript:msgbox(1)',
    'file:///etc/passwd',
    'Add me at robin.01 on Signal',
    'Edit src/main.rs, app.ts, index.js, README.md, deploy.sh',
    'Check conv.id and arr.at(0) and version 1.2.3',
    'wait https://... not a real url',
  ];
  for (const input of safeInputs) {
    assert.deepEqual(linkifyText(input), [{ text: input }], `unexpected link in: ${input}`);
  }
});

test('keeps URLs with userinfo intact without splitting into email', () => {
  const input = 'https://user@example.com/path';
  assert.deepEqual(linkifyText(input), [
    { text: 'https://user@example.com/path', href: 'https://user@example.com/path' },
  ]);
});

test('handles scheme URLs immediately following a colon or quote', () => {
  assert.deepEqual(linkifyText('Link:https://example.com/a'), [
    { text: 'Link:' },
    { text: 'https://example.com/a', href: 'https://example.com/a' },
  ]);
});

test('handles localhost, IPv4, IPv6, intranet ports, uppercase schemes, IDN, and markdown-wrapped links', () => {
  assert.deepEqual(
    linkifyText('Local http://localhost:8080/health, http://bmax:80/, and https://bmax:443/app'),
    [
      { text: 'Local ' },
      { text: 'http://localhost:8080/health', href: 'http://localhost:8080/health' },
      { text: ', ' },
      { text: 'http://bmax:80/', href: 'http://bmax/' },
      { text: ', and ' },
      { text: 'https://bmax:443/app', href: 'https://bmax/app' },
    ]
  );

  assert.deepEqual(linkifyText('IPv6 http://[::1]:8080/test and [docs](https://example.com/a)'), [
    { text: 'IPv6 ' },
    { text: 'http://[::1]:8080/test', href: 'http://[::1]:8080/test' },
    { text: ' and [docs](' },
    { text: 'https://example.com/a', href: 'https://example.com/a' },
    { text: ')' },
  ]);

  assert.deepEqual(linkifyText('HTTPS://EXAMPLE.COM/FOO and https://münchen.de/info'), [
    { text: 'HTTPS://EXAMPLE.COM/FOO', href: 'https://example.com/FOO' },
    { text: ' and ' },
    { text: 'https://münchen.de/info', href: 'https://xn--mnchen-3ya.de/info' },
  ]);

  assert.deepEqual(linkifyText('Full port example.com:044300/docs stays intact'), [
    { text: 'Full port ' },
    { text: 'example.com:044300/docs', href: 'https://example.com:44300/docs' },
    { text: ' stays intact' },
  ]);
});

test('does not match domain inside non-http schemes or invalid email TLDs', () => {
  const safeInputs = [
    'javascript://example.com/%0aalert(1)',
    'ftp://files.example.com/a',
    'foo@bar.01',
    'www.---.com',
    'https://singlelabel',
    'example.com:99999/docs',
  ];
  for (const input of safeInputs) {
    assert.deepEqual(linkifyText(input), [{ text: input }], `unexpected link in: ${input}`);
  }
});

test('preserves apostrophes in URLs/emails and query parameters in mailto links', () => {
  assert.deepEqual(linkifyText("Read https://en.wikipedia.org/wiki/O'Brien today"), [
    { text: 'Read ' },
    {
      text: "https://en.wikipedia.org/wiki/O'Brien",
      href: "https://en.wikipedia.org/wiki/O'Brien",
    },
    { text: ' today' },
  ]);

  assert.deepEqual(linkifyText("Quoted 'https://en.wikipedia.org/wiki/O'Brien' works"), [
    { text: "Quoted '" },
    {
      text: "https://en.wikipedia.org/wiki/O'Brien",
      href: "https://en.wikipedia.org/wiki/O'Brien",
    },
    { text: "' works" },
  ]);

  assert.deepEqual(linkifyText("Contact o'connor@example.org or 'alice@example.org'."), [
    { text: 'Contact ' },
    { text: "o'connor@example.org", href: "mailto:o'connor@example.org" },
    { text: " or '" },
    { text: 'alice@example.org', href: 'mailto:alice@example.org' },
    { text: "'." },
  ]);

  assert.deepEqual(linkifyText('Mail mailto:alice@example.com?subject=Hello%20World!'), [
    { text: 'Mail ' },
    {
      text: 'mailto:alice@example.com?subject=Hello%20World',
      href: 'mailto:alice@example.com?subject=Hello%20World',
    },
    { text: '!' },
  ]);
});

test('handles very long non-link tokens in linear time', () => {
  const adversarialInputs = [
    'a'.repeat(100_000),
    `${'a'.repeat(100_000)}@`,
    `${'a'.repeat(100_000)}.invalidtld`,
    'a.'.repeat(50_000),
  ];
  const start = performance.now();
  for (const input of adversarialInputs) {
    assert.deepEqual(linkifyText(input), [{ text: input }]);
  }
  const suffixBang = `https://example.com/a${'!'.repeat(50_000)})`;
  assert.deepEqual(linkifyText(suffixBang), [
    { text: 'https://example.com/a', href: 'https://example.com/a' },
    { text: `${'!'.repeat(50_000)})` },
  ]);
  const suffixParen = `https://example.com/a${')'.repeat(50_000)}`;
  assert.deepEqual(linkifyText(suffixParen), [
    { text: 'https://example.com/a', href: 'https://example.com/a' },
    { text: ')'.repeat(50_000) },
  ]);
  const elapsedMs = performance.now() - start;
  assert.ok(elapsedMs < 250, `expected linear-time scan (<250ms), took ${elapsedMs.toFixed(1)}ms`);
});
