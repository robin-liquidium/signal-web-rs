import test from 'node:test';
import assert from 'node:assert/strict';
import {
  hasMarkdownFormatting,
  inlineToPlainText,
  parseInline,
  parseInlinePreview,
  parseMarkdown,
} from '../src/lib/markdown.ts';

test('parses inline bold, italic, bold-italic, strikethrough, code, spoiler, and links', () => {
  assert.deepEqual(
    parseInline('Hello **bold** _italic_ ***both*** ~~gone~~ `code` ||secret|| [docs](https://example.com/a)'),
    [
      { type: 'text', text: 'Hello ' },
      { type: 'bold', children: [{ type: 'text', text: 'bold' }] },
      { type: 'text', text: ' ' },
      { type: 'italic', children: [{ type: 'text', text: 'italic' }] },
      { type: 'text', text: ' ' },
      { type: 'bold', children: [{ type: 'italic', children: [{ type: 'text', text: 'both' }] }] },
      { type: 'text', text: ' ' },
      { type: 'strike', children: [{ type: 'text', text: 'gone' }] },
      { type: 'text', text: ' ' },
      { type: 'code', text: 'code' },
      { type: 'text', text: ' ' },
      { type: 'spoiler', children: [{ type: 'text', text: 'secret' }] },
      { type: 'text', text: ' ' },
      {
        type: 'link',
        href: 'https://example.com/a',
        children: [{ type: 'text', text: 'docs' }],
        explicit: true,
      },
    ]
  );
});

test('does not mangle intraword underscores, math expressions, or URLs with underscores/parens', () => {
  assert.deepEqual(parseInline('foo_bar_baz and привет_мир_тест and 2 * 3 * 4'), [
    { type: 'text', text: 'foo_bar_baz and привет_мир_тест and 2 * 3 * 4' },
  ]);

  assert.deepEqual(
    parseInline('See https://en.wikipedia.org/wiki/Rust_(programming_language) today'),
    [
      { type: 'text', text: 'See ' },
      {
        type: 'link',
        href: 'https://en.wikipedia.org/wiki/Rust_(programming_language)',
        children: [{ type: 'text', text: 'https://en.wikipedia.org/wiki/Rust_(programming_language)' }],
      },
      { type: 'text', text: ' today' },
    ]
  );

  assert.deepEqual(
    parseInline('Read [Rust](https://en.wikipedia.org/wiki/Rust_(programming_language))'),
    [
      { type: 'text', text: 'Read ' },
      {
        type: 'link',
        href: 'https://en.wikipedia.org/wiki/Rust_(programming_language)',
        children: [{ type: 'text', text: 'Rust' }],
        explicit: true,
      },
    ]
  );
});

test('rejects unsafe markdown link schemes', () => {
  const nodes = parseInline('Click [bad](javascript:alert(1)) or [data](data:text/html,hi)');
  assert.equal(
    nodes.some((n) => n.type === 'link'),
    false
  );
});

test('parses headings, lists, nested lists, task lists, blockquotes, hr, and fenced code blocks', () => {
  const md = [
    '## Release Notes',
    '',
    '> Important **update**',
    '> second line',
    '',
    '- [x] Drag and drop',
    '- [ ] Markdown preview',
    '  - Nested *item*',
    '',
    '1. First',
    '2. Second',
    '',
    '---',
    '',
    '```ts',
    'const ok = true;',
    '```',
  ].join('\n');

  const blocks = parseMarkdown(md);
  assert.equal(blocks.length, 6);
  assert.equal(blocks[0].type, 'heading');
  assert.equal(blocks[0].level, 2);
  assert.equal(blocks[1].type, 'blockquote');
  assert.equal(blocks[2].type, 'list');
  assert.equal(blocks[2].ordered, false);
  assert.equal(blocks[2].items[0].checked, true);
  assert.equal(blocks[2].items[1].checked, false);
  assert.equal(blocks[2].items[1].children?.[0].type, 'list');
  assert.equal(blocks[3].type, 'list');
  assert.equal(blocks[3].ordered, true);
  assert.equal(blocks[4].type, 'hr');
  assert.deepEqual(blocks[5], {
    type: 'code_block',
    language: 'ts',
    code: 'const ok = true;',
  });
});

test('hasMarkdownFormatting returns false for plain text and bare URLs, true for formatted markdown', () => {
  assert.equal(hasMarkdownFormatting('Hey see you at 5pm'), false);
  assert.equal(hasMarkdownFormatting('Check https://example.com and www.signal.org'), false);
  assert.equal(hasMarkdownFormatting('Edit foo_bar_baz.rs and 2 * 3 * 4'), false);

  assert.equal(hasMarkdownFormatting('Hello **world**'), true);
  assert.equal(hasMarkdownFormatting('Check [docs](https://example.com)'), true);
  assert.equal(hasMarkdownFormatting('- item 1\n- item 2'), true);
  assert.equal(hasMarkdownFormatting('# Heading'), true);
  assert.equal(hasMarkdownFormatting('> quoted'), true);
  assert.equal(hasMarkdownFormatting('Run `npm test`'), true);
  assert.equal(hasMarkdownFormatting('```\ncode\n```'), true);
});

test('parseInlinePreview flattens markdown cleanly without link nodes', () => {
  const nodes = parseInlinePreview('## Plan\n- Check **this** [doc](https://example.com)');
  const hasLinks = (arr) =>
    arr.some((n) => n.type === 'link' || ('children' in n && hasLinks(n.children)));
  assert.equal(hasLinks(nodes), false);
  assert.equal(inlineToPlainText(nodes), 'Plan • Check this doc');

  const nested = parseInlinePreview('- Tasks\n  - Call Alice\n  - Send invoice');
  assert.equal(inlineToPlainText(nested), '• Tasks • Call Alice • Send invoice');
});

test('preserves emails on www subdomains and parses nested bold+italic endings cleanly', () => {
  assert.deepEqual(parseInline('Contact sales@www.example.com for details'), [
    { type: 'text', text: 'Contact ' },
    {
      type: 'link',
      href: 'mailto:sales@www.example.com',
      children: [{ type: 'text', text: 'sales@www.example.com' }],
    },
    { type: 'text', text: ' for details' },
  ]);

  assert.deepEqual(parseInline('**Bold and *italic***'), [
    {
      type: 'bold',
      children: [
        { type: 'text', text: 'Bold and ' },
        { type: 'italic', children: [{ type: 'text', text: 'italic' }] },
      ],
    },
  ]);

  assert.deepEqual(parseInline('*italic **middle** end*'), [
    {
      type: 'italic',
      children: [
        { type: 'text', text: 'italic ' },
        { type: 'bold', children: [{ type: 'text', text: 'middle' }] },
        { type: 'text', text: ' end' },
      ],
    },
  ]);

  assert.deepEqual(parseInline('*italic and **bold***'), [
    {
      type: 'italic',
      children: [
        { type: 'text', text: 'italic and ' },
        { type: 'bold', children: [{ type: 'text', text: 'bold' }] },
      ],
    },
  ]);

  assert.deepEqual(parseInline('*foo***bar**'), [
    { type: 'italic', children: [{ type: 'text', text: 'foo' }] },
    { type: 'bold', children: [{ type: 'text', text: 'bar' }] },
  ]);

  assert.deepEqual(parseInline('***first* middle *last***'), [
    {
      type: 'bold',
      children: [
        { type: 'italic', children: [{ type: 'text', text: 'first' }] },
        { type: 'text', text: ' middle ' },
        { type: 'italic', children: [{ type: 'text', text: 'last' }] },
      ],
    },
  ]);

  assert.deepEqual(parseInline('***first* middle**'), [
    {
      type: 'bold',
      children: [
        { type: 'italic', children: [{ type: 'text', text: 'first' }] },
        { type: 'text', text: ' middle' },
      ],
    },
  ]);

  assert.deepEqual(parseInline('***bold** tail*'), [
    {
      type: 'italic',
      children: [
        { type: 'bold', children: [{ type: 'text', text: 'bold' }] },
        { type: 'text', text: ' tail' },
      ],
    },
  ]);

  assert.deepEqual(parseInline('[docs](https://example.com/a\\(b\\))'), [
    {
      type: 'link',
      href: 'https://example.com/a(b)',
      children: [{ type: 'text', text: 'docs' }],
      explicit: true,
    },
  ]);

  assert.deepEqual(parseInline('**https://example.com**.'), [
    {
      type: 'bold',
      children: [
        {
          type: 'link',
          href: 'https://example.com/',
          children: [{ type: 'text', text: 'https://example.com' }],
        },
      ],
    },
    { type: 'text', text: '.' },
  ]);

  assert.deepEqual(parseInline('(*https://example.com*)'), [
    { type: 'text', text: '(' },
    {
      type: 'italic',
      children: [
        {
          type: 'link',
          href: 'https://example.com/',
          children: [{ type: 'text', text: 'https://example.com' }],
        },
      ],
    },
    { type: 'text', text: ')' },
  ]);

  assert.deepEqual(parseInline('**[docs](https://example.com)**.'), [
    {
      type: 'bold',
      children: [
        {
          type: 'link',
          href: 'https://example.com/',
          children: [{ type: 'text', text: 'docs' }],
          explicit: true,
        },
      ],
    },
    { type: 'text', text: '.' },
  ]);

  assert.deepEqual(parseInline('See [Q4](<https://example.com/Q4)notes>)'), [
    { type: 'text', text: 'See ' },
    {
      type: 'link',
      href: 'https://example.com/Q4)notes',
      children: [{ type: 'text', text: 'Q4' }],
      explicit: true,
    },
  ]);

  assert.deepEqual(parseInline('Download example.com/_report_.pdf now'), [
    { type: 'text', text: 'Download ' },
    {
      type: 'link',
      href: 'https://example.com/_report_.pdf',
      children: [{ type: 'text', text: 'example.com/_report_.pdf' }],
    },
    { type: 'text', text: ' now' },
  ]);

  const headingPreview = parseInlinePreview('# Release ||private notes||');
  assert.equal(headingPreview[0].type, 'bold');
  assert.equal(headingPreview[0].children.some((c) => c.type === 'spoiler'), true);

  const truncatedSpoiler = parseInlinePreview('Intro text ||secret value…');
  assert.equal(truncatedSpoiler.some((c) => c.type === 'spoiler'), true);

  const truncatedFormattedSpoiler = parseInlinePreview('Intro ||**draft code**');
  assert.deepEqual(truncatedFormattedSpoiler, [
    { type: 'text', text: 'Intro ' },
    { type: 'spoiler', children: [{ type: 'text', text: '**draft code**' }] },
  ]);

  const escapedPipes = parseInlinePreview('Use a\\|\\|b in the example.');
  assert.deepEqual(escapedPipes, [{ type: 'text', text: 'Use a||b in the example.' }]);

  assert.deepEqual(parseInline('Contact john._doe_@example.com or john+_alerts_@example.com'), [
    { type: 'text', text: 'Contact ' },
    {
      type: 'link',
      href: 'mailto:john._doe_@example.com',
      children: [{ type: 'text', text: 'john._doe_@example.com' }],
    },
    { type: 'text', text: ' or ' },
    {
      type: 'link',
      href: 'mailto:john+_alerts_@example.com',
      children: [{ type: 'text', text: 'john+_alerts_@example.com' }],
    },
  ]);

  assert.deepEqual(parseInline('See (example.com/docs)||draft code||'), [
    { type: 'text', text: 'See (' },
    {
      type: 'link',
      href: 'https://example.com/docs',
      children: [{ type: 'text', text: 'example.com/docs' }],
    },
    { type: 'text', text: ')' },
    { type: 'spoiler', children: [{ type: 'text', text: 'draft code' }] },
  ]);
});

test('handles adversarial long markdown inputs in linear time', () => {
  const adversarial = [
    '*'.repeat(40_000),
    '['.repeat(40_000),
    '[a]('.repeat(10_000),
    '~'.repeat(40_000),
    '`'.repeat(40_000),
    '> '.repeat(200) + 'deep',
  ];
  const start = performance.now();
  for (const input of adversarial) {
    parseMarkdown(input);
  }
  const elapsedMs = performance.now() - start;
  assert.ok(elapsedMs < 300, `expected fast linear parse (<300ms), took ${elapsedMs.toFixed(1)}ms`);
});
