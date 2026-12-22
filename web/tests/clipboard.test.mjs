import test from 'node:test';
import assert from 'node:assert/strict';
import { domToMarkdown, extractFormattedPaste } from '../src/lib/clipboard.ts';
import { inlineToPlainText, parseMarkdown } from '../src/lib/markdown.ts';

// Minimal mock DOM node builders so clipboard HTML->Markdown conversion is unit-tested under Node.
function textNode(value) {
  return { nodeType: 3, nodeValue: value, firstChild: null, nextSibling: null };
}

function el(tag, attrs = {}, children = []) {
  const node = {
    nodeType: 1,
    tagName: tag.toUpperCase(),
    attrs,
    children,
    firstChild: null,
    nextSibling: null,
    getAttribute(name) {
      return attrs[name] ?? null;
    },
    hasAttribute(name) {
      return Object.prototype.hasOwnProperty.call(attrs, name);
    },
    get textContent() {
      return children.map((c) => (c.nodeType === 3 ? c.nodeValue : c.textContent)).join('');
    },
    querySelector(sel) {
      const target = sel.toUpperCase();
      for (const c of children) {
        if (c.nodeType === 1) {
          if (c.tagName === target) return c;
          const nested = c.querySelector(sel);
          if (nested) return nested;
        }
      }
      return null;
    },
    querySelectorAll(sel) {
      const target = sel.toUpperCase();
      const hits = [];
      const walk = (n) => {
        for (const c of n.children || []) {
          if (c.nodeType === 1) {
            if (c.tagName === target) hits.push(c);
            walk(c);
          }
        }
      };
      walk(node);
      return hits;
    },
  };
  for (let i = 0; i < children.length; i++) {
    children[i].nextSibling = children[i + 1] ?? null;
  }
  node.firstChild = children[0] ?? null;
  return node;
}

test('domToMarkdown converts rich HTML headings, emphasis, lists, links, quotes, and code blocks', () => {
  const root = el('body', {}, [
    el('h2', {}, [textNode('Summary')]),
    el('p', {}, [
      textNode('Check '),
      el('strong', {}, [textNode('bold')]),
      textNode(', '),
      el('em', {}, [textNode('italic')]),
      textNode(', '),
      el('del', {}, [textNode('old')]),
      textNode(', '),
      el('code', {}, [textNode('npm test')]),
      textNode(', and '),
      el('a', { href: 'https://example.com/docs' }, [textNode('the docs')]),
    ]),
    el('ul', {}, [
      el('li', {}, [
        textNode('Item 1'),
        el('ul', {}, [el('li', {}, [textNode('Sub-item')])]),
      ]),
      el('li', {}, [el('input', { type: 'checkbox', checked: '' }), textNode('Done task')]),
    ]),
    el('blockquote', {}, [el('p', {}, [textNode('Quoted line')])]),
    el('div', {}, [
      el('button', {}, [textNode('Copy code')]),
      el('pre', {}, [el('code', { class: 'language-rust' }, [textNode('fn main() {}\n')])]),
    ]),
  ]);

  const md = domToMarkdown(root);
  assert.equal(
    md,
    [
      '## Summary',
      '',
      'Check **bold**, *italic*, ~~old~~, `npm test`, and [the docs](https://example.com/docs)',
      '',
      '- Item 1',
      '  - Sub-item',
      '- [x] Done task',
      '',
      '> Quoted line',
      '',
      '```rust',
      'fn main() {}',
      '```',
    ].join('\n')
  );
});

test('domToMarkdown ignores Google Docs normal-weight <b> wrapper and drops unsafe links', () => {
  const root = el('body', {}, [
    el('b', { style: 'font-weight:normal;' }, [
      el('p', {}, [
        textNode('Plain '),
        el('span', { style: 'font-weight:700;' }, [textNode('actually bold')]),
        textNode(' '),
        el('a', { href: 'javascript:alert(1)' }, [textNode('click')]),
      ]),
    ]),
  ]);

  assert.equal(domToMarkdown(root), 'Plain **actually bold** click');
});

test('domToMarkdown preserves whitespace/blank lines inside code blocks and wraps paren URLs', () => {
  const pyCode = 's = """\nline with trailing spaces   \n\n\n$& kept\n"""';
  const root = el('body', {}, [
    el('pre', {}, [el('code', { class: 'language-python' }, [textNode(pyCode)])]),
    el('p', {}, [
      textNode('Notes: '),
      el('a', { href: 'https://example.com/Q4)notes' }, [textNode('Q4 notes')]),
    ]),
  ]);

  const md = domToMarkdown(root);
  assert.ok(md.includes('line with trailing spaces   \n\n\n$& kept'), `code whitespace mutated: ${JSON.stringify(md)}`);
  assert.ok(md.includes('[Q4 notes](<https://example.com/Q4)notes>)'), `expected angle-bracketed link: ${md}`);
});

test('domToMarkdown preserves blockquote prefix across all lines of a quoted code block', () => {
  const root = el('body', {}, [
    el('blockquote', {}, [
      el('pre', {}, [el('code', { class: 'language-js' }, [textNode('const a = 1;\n\nconst b = 2;')])]),
    ]),
    el('p', {}, [textNode('Following paragraph')]),
  ]);

  const md = domToMarkdown(root);
  assert.equal(
    md,
    [
      '> ```js',
      '> const a = 1;',
      '>',
      '> const b = 2;',
      '> ```',
      '',
      'Following paragraph',
    ].join('\n')
  );
});

test('domToMarkdown preserves <br> and block line breaks inside pasted <pre> code blocks', () => {
  const root = el('body', {}, [
    el('pre', {}, [
      el('code', { class: 'language-ts' }, [
        textNode('const a = 1;'),
        el('br'),
        textNode('const b = 2;'),
      ]),
    ]),
  ]);

  assert.equal(domToMarkdown(root), '```ts\nconst a = 1;\nconst b = 2;\n```');
});

test('domToMarkdown preserves bold-inside-italic and document order around nested lists', () => {
  const emStrong = el('body', {}, [
    el('p', {}, [el('em', {}, [el('strong', {}, [textNode('both')])])]),
  ]);
  assert.equal(domToMarkdown(emStrong), '***both***');

  const nestedOrder = el('body', {}, [
    el('ul', {}, [
      el('li', {}, [
        el('p', {}, [textNode('Before')]),
        el('ul', {}, [el('li', {}, [textNode('Nested')])]),
        el('p', {}, [textNode('After')]),
      ]),
    ]),
  ]);
  assert.equal(domToMarkdown(nestedOrder), '- Before\n  - Nested\n  After');
});

test('domToMarkdown preserves <pre> boundaries inside list items and escapes text backslashes', () => {
  const listWithCode = el('body', {}, [
    el('ul', {}, [
      el('li', {}, [
        el('p', {}, [textNode('Run this:')]),
        el('pre', {}, [el('code', { class: 'language-sh' }, [textNode('echo hi')])]),
      ]),
      el('li', {}, [textNode('Done')]),
    ]),
  ]);
  const md = domToMarkdown(listWithCode);
  const blocks = parseMarkdown(md);
  assert.deepEqual(
    blocks.map((b) => b.type),
    ['list', 'code_block', 'list']
  );

  const backslashHtml = el('body', {}, [
    el('p', {}, [
      el('strong', {}, [textNode('C:\\Users\\_archive')]),
      textNode(' and '),
      el('strong', {}, [textNode('trailing\\')]),
    ]),
  ]);
  const bsMd = domToMarkdown(backslashHtml);
  const bsBlocks = parseMarkdown(bsMd);
  assert.equal(bsBlocks.length, 1);
  assert.equal(bsBlocks[0].type, 'paragraph');
  assert.equal(inlineToPlainText(bsBlocks[0].inlines), 'C:\\Users\\_archive and trailing\\');
  assert.equal(bsBlocks[0].inlines[0].type, 'bold');
  assert.equal(bsBlocks[0].inlines[2].type, 'bold');

  const paddedCode = el('body', {}, [el('p', {}, [el('code', {}, [textNode(' foo ')])])]);
  const codeBlocks = parseMarkdown(domToMarkdown(paddedCode));
  assert.deepEqual(codeBlocks, [
    { type: 'paragraph', inlines: [{ type: 'code', text: ' foo ' }] },
  ]);

  const listCode = el('body', {}, [
    el('ul', {}, [el('li', {}, [el('code', {}, [textNode('a  b')])])]),
  ]);
  const listCodeBlocks = parseMarkdown(domToMarkdown(listCode));
  assert.deepEqual(listCodeBlocks, [
    { type: 'list', ordered: false, start: 1, items: [{ inlines: [{ type: 'code', text: 'a  b' }] }] },
  ]);

  const adjacentEmStrong = el('body', {}, [
    el('p', {}, [el('em', {}, [textNode('foo')]), el('strong', {}, [textNode('bar')])]),
  ]);
  assert.deepEqual(parseMarkdown(domToMarkdown(adjacentEmStrong)), [
    {
      type: 'paragraph',
      inlines: [
        { type: 'italic', children: [{ type: 'text', text: 'foo' }] },
        { type: 'bold', children: [{ type: 'text', text: 'bar' }] },
      ],
    },
  ]);

  const adjacentSame = el('body', {}, [
    el('p', {}, [
      el('em', {}, [textNode('foo')]),
      el('em', {}, [textNode('bar')]),
      textNode(' '),
      el('strong', {}, [textNode('a')]),
      el('strong', {}, [textNode('b')]),
    ]),
  ]);
  assert.deepEqual(parseMarkdown(domToMarkdown(adjacentSame)), [
    {
      type: 'paragraph',
      inlines: [
        { type: 'italic', children: [{ type: 'text', text: 'foobar' }] },
        { type: 'text', text: ' ' },
        { type: 'bold', children: [{ type: 'text', text: 'ab' }] },
      ],
    },
  ]);

  const literalPunct = el('body', {}, [
    el('p', {}, [
      el('em', {}, [textNode('2*3')]),
      textNode(' and '),
      el('strong', {}, [textNode('foo_bar')]),
      textNode(' and https://en.wikipedia.org/wiki/Rust_(programming_language)'),
    ]),
  ]);
  const lpMd = domToMarkdown(literalPunct);
  assert.ok(lpMd.includes('**foo_bar**'), `expected readable snake_case: ${lpMd}`);
  assert.ok(
    lpMd.includes('https://en.wikipedia.org/wiki/Rust_(programming_language)'),
    `expected unescaped URL: ${lpMd}`
  );
  const lpBlocks = parseMarkdown(lpMd);
  assert.equal(lpBlocks.length, 1);
  assert.equal(lpBlocks[0].type, 'paragraph');
  assert.deepEqual(lpBlocks[0].inlines[0], {
    type: 'italic',
    children: [{ type: 'text', text: '2*3' }],
  });

  const adjacentCode = el('body', {}, [
    el('p', {}, [el('code', {}, [textNode('a')]), el('code', {}, [textNode('b')])]),
  ]);
  assert.deepEqual(parseMarkdown(domToMarkdown(adjacentCode)), [
    { type: 'paragraph', inlines: [{ type: 'code', text: 'ab' }] },
  ]);

  const bareUrlBold = el('body', {}, [
    el('p', {}, [el('strong', {}, [textNode('example.com/_report_.pdf')])]),
  ]);
  assert.deepEqual(parseMarkdown(domToMarkdown(bareUrlBold)), [
    {
      type: 'paragraph',
      inlines: [
        {
          type: 'bold',
          children: [
            {
              type: 'link',
              href: 'https://example.com/_report_.pdf',
              children: [{ type: 'text', text: 'example.com/_report_.pdf' }],
            },
          ],
        },
      ],
    },
  ]);

  const boldBothEnds = el('body', {}, [
    el('p', {}, [
      el('strong', {}, [
        el('em', {}, [textNode('first')]),
        textNode(' middle '),
        el('em', {}, [textNode('last')]),
      ]),
    ]),
  ]);
  assert.deepEqual(parseMarkdown(domToMarkdown(boldBothEnds)), [
    {
      type: 'paragraph',
      inlines: [
        {
          type: 'bold',
          children: [
            { type: 'italic', children: [{ type: 'text', text: 'first' }] },
            { type: 'text', text: ' middle ' },
            { type: 'italic', children: [{ type: 'text', text: 'last' }] },
          ],
        },
      ],
    },
  ]);

  const escapedBeforeEm = el('body', {}, [
    el('p', {}, [
      textNode('2*'),
      el('em', {}, [textNode('3')]),
      textNode(' '),
      el('strong', {}, [textNode('now')]),
    ]),
  ]);
  assert.deepEqual(parseMarkdown(domToMarkdown(escapedBeforeEm)), [
    {
      type: 'paragraph',
      inlines: [
        { type: 'text', text: '2*' },
        { type: 'italic', children: [{ type: 'text', text: '3' }] },
        { type: 'text', text: ' ' },
        { type: 'bold', children: [{ type: 'text', text: 'now' }] },
      ],
    },
  ]);

  const italicUrlWithStar = el('body', {}, [
    el('p', {}, [el('em', {}, [textNode('https://example.com/a*b')])]),
  ]);
  assert.deepEqual(parseMarkdown(domToMarkdown(italicUrlWithStar)), [
    {
      type: 'paragraph',
      inlines: [
        {
          type: 'italic',
          children: [
            {
              type: 'link',
              href: 'https://example.com/a*b',
              children: [{ type: 'text', text: 'https://example.com/a*b' }],
            },
          ],
        },
      ],
    },
  ]);

  const nestedSameBold = el('body', {}, [
    el('p', {}, [
      el('strong', {}, [
        el('strong', {}, [textNode('first')]),
        textNode(' middle '),
        el('strong', {}, [textNode('last')]),
      ]),
    ]),
  ]);
  assert.equal(domToMarkdown(nestedSameBold), '**first middle last**');
  assert.deepEqual(parseMarkdown(domToMarkdown(nestedSameBold)), [
    {
      type: 'paragraph',
      inlines: [{ type: 'bold', children: [{ type: 'text', text: 'first middle last' }] }],
    },
  ]);

  const mixedNested1 = el('body', {}, [
    el('p', {}, [
      el('strong', {}, [textNode('one'), el('em', {}, [textNode('two')])]),
      el('em', {}, [el('strong', {}, [textNode('three')]), textNode('four')]),
    ]),
  ]);
  assert.deepEqual(parseMarkdown(domToMarkdown(mixedNested1)), [
    {
      type: 'paragraph',
      inlines: [
        {
          type: 'bold',
          children: [
            { type: 'text', text: 'one' },
            { type: 'italic', children: [{ type: 'text', text: 'two' }] },
          ],
        },
        {
          type: 'italic',
          children: [
            { type: 'bold', children: [{ type: 'text', text: 'three' }] },
            { type: 'text', text: 'four' },
          ],
        },
      ],
    },
  ]);

  const mixedNested2 = el('body', {}, [
    el('p', {}, [
      el('em', {}, [textNode('one'), el('strong', {}, [textNode('two')])]),
      el('strong', {}, [el('em', {}, [textNode('three')]), textNode('four')]),
    ]),
  ]);
  assert.deepEqual(parseMarkdown(domToMarkdown(mixedNested2)), [
    {
      type: 'paragraph',
      inlines: [
        {
          type: 'italic',
          children: [
            { type: 'text', text: 'one' },
            { type: 'bold', children: [{ type: 'text', text: 'two' }] },
          ],
        },
        {
          type: 'bold',
          children: [
            { type: 'italic', children: [{ type: 'text', text: 'three' }] },
            { type: 'text', text: 'four' },
          ],
        },
      ],
    },
  ]);

  const boldCodeItalic = el('body', {}, [
    el('p', {}, [
      el('strong', {}, [
        textNode('start '),
        el('code', {}, [textNode('*')]),
        el('em', {}, [textNode('end')]),
      ]),
    ]),
  ]);
  assert.deepEqual(parseMarkdown(domToMarkdown(boldCodeItalic)), [
    {
      type: 'paragraph',
      inlines: [
        {
          type: 'bold',
          children: [
            { type: 'text', text: 'start ' },
            { type: 'code', text: '*' },
            { type: 'italic', children: [{ type: 'text', text: 'end' }] },
          ],
        },
      ],
    },
  ]);

  // Linear-time check on 40,000 repeated opening brackets inside rich HTML
  const start = performance.now();
  const manyBrackets = el('body', {}, [el('strong', {}, [textNode('['.repeat(40_000))])]);
  const bracketMd = domToMarkdown(manyBrackets);
  const elapsedMs = performance.now() - start;
  assert.ok(bracketMd.startsWith('**['), 'expected bold wrapper');
  assert.ok(elapsedMs < 250, `expected linear-time bracket escaping (<250ms), took ${elapsedMs.toFixed(1)}ms`);
});

test('extractFormattedPaste keeps raw markdown text/plain untouched and skips code-editor wrappers', () => {
  const dummyTree = () => el('body', {}, [el('strong', {}, [textNode('hi')])]);

  // Plain text already contains markdown -> return null so native plain paste wins
  assert.equal(extractFormattedPaste('<strong>hi</strong>', '**hi**', dummyTree), null);

  // Code editor monospace wrapper with no semantic tags -> return null
  assert.equal(
    extractFormattedPaste(
      '<div style="font-family: Menlo, monospace;"><span>const x = 1;</span></div>',
      'const x = 1;',
      dummyTree
    ),
    null
  );

  // Rich HTML whose plain text lost formatting -> returns converted markdown
  assert.equal(extractFormattedPaste('<strong>hi</strong>', 'hi', dummyTree), '**hi**');
});
