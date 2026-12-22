import test from 'node:test';
import assert from 'node:assert/strict';
import {
  MAX_ATTACHMENTS,
  MAX_TOTAL_UPLOAD_BYTES,
  extractDroppedFiles,
  formatFileSize,
  isFileDrag,
  isPreviewableImage,
  stagedFileKind,
  validateIncomingFiles,
} from '../src/lib/files.ts';

function fakeFile(name, size, type = 'application/octet-stream') {
  return { name, size, type };
}

test('isFileDrag detects only OS file drags and ignores text drags', () => {
  assert.equal(isFileDrag({ types: ['Files'] }), true);
  assert.equal(isFileDrag({ types: ['text/plain', 'Files'] }), true);
  assert.equal(isFileDrag({ types: ['text/plain', 'text/html'] }), false);
  assert.equal(isFileDrag(null), false);
});

test('extractDroppedFiles filters directories and keeps files', () => {
  const img = fakeFile('photo.jpg', 1024, 'image/jpeg');
  const doc = fakeFile('spec.pdf', 2048, 'application/pdf');
  const res = extractDroppedFiles({
    items: [
      {
        kind: 'file',
        getAsFile: () => img,
        webkitGetAsEntry: () => ({ isDirectory: false, isFile: true }),
      },
      {
        kind: 'file',
        getAsFile: () => fakeFile('folder', 0),
        webkitGetAsEntry: () => ({ isDirectory: true, isFile: false }),
      },
      {
        kind: 'string',
        getAsFile: () => null,
      },
      {
        kind: 'file',
        getAsFile: () => doc,
      },
    ],
  });

  assert.deepEqual(res.files, [img, doc]);
  assert.equal(res.skippedDirectories, 1);
});

test('extractDroppedFiles falls back to dataTransfer.files when items is absent', () => {
  const f = fakeFile('clip.mp4', 5000, 'video/mp4');
  const res = extractDroppedFiles({ files: [f] });
  assert.deepEqual(res.files, [f]);
  assert.equal(res.skippedDirectories, 0);
});

test('validateIncomingFiles enforces empty check, 10-file limit, and 55 MiB total limit', () => {
  const existing = [fakeFile('a.png', 10 * 1024 * 1024, 'image/png')];
  const incoming = [
    fakeFile('empty.txt', 0, 'text/plain'),
    fakeFile('ok.jpg', 20 * 1024 * 1024, 'image/jpeg'),
    fakeFile('too-big.bin', 30 * 1024 * 1024),
  ];

  const res = validateIncomingFiles(existing, incoming);
  assert.equal(res.added.length, 1);
  assert.equal(res.added[0].name, 'ok.jpg');
  assert.deepEqual(res.warnings, [
    'Skipped 1 empty file',
    'Total attachment size exceeds 55 MB limit',
  ]);

  const many = Array.from({ length: 12 }, (_, i) => fakeFile(`f${i}.txt`, 100, 'text/plain'));
  const capRes = validateIncomingFiles([], many);
  assert.equal(capRes.added.length, MAX_ATTACHMENTS);
  assert.deepEqual(capRes.warnings, [`Max ${MAX_ATTACHMENTS} attachments per message`]);

  const exactLimit = validateIncomingFiles([], [fakeFile('exact.bin', MAX_TOTAL_UPLOAD_BYTES)]);
  assert.equal(exactLimit.added.length, 1);
  assert.deepEqual(exactLimit.warnings, []);
});

test('image allowlist excludes SVG and classifies media types cleanly', () => {
  assert.equal(isPreviewableImage(fakeFile('a.png', 10, 'image/png')), true);
  assert.equal(isPreviewableImage(fakeFile('a.webp', 10, 'image/webp; charset=utf-8')), true);
  assert.equal(isPreviewableImage(fakeFile('xss.svg', 10, 'image/svg+xml')), false);
  assert.equal(stagedFileKind(fakeFile('v.mp4', 10, 'video/mp4')), 'video');
  assert.equal(stagedFileKind(fakeFile('a.ogg', 10, 'audio/ogg; codecs=opus')), 'audio');
  assert.equal(stagedFileKind(fakeFile('doc.pdf', 10, 'application/pdf')), 'file');
  assert.equal(formatFileSize(512), '512 B');
  assert.equal(formatFileSize(2048), '2.0 KB');
  assert.equal(formatFileSize(3 * 1024 * 1024), '3.0 MB');
});
