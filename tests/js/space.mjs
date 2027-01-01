import assert from 'node:assert/strict';
import test from 'node:test';
import { readFile } from 'node:fs/promises';
import { setLanguage, t } from '../../src/i18n.js';
import { sortExtensions, typeTables } from '../../src/views/space-tables.js';
import { currentLevel, hitTest } from '../../src/views/treemap.js';
import { indexState, needsSync, pollDelay, indexSignature } from '../../src/views/volumes.js';

globalThis.fetch = async (url) => ({ ok: true, json: async () => JSON.parse(await readFile(url, 'utf8')) });

test('treemap and folder list share direct children, excluding zero-sized and nested files', () => {
  const data = { parent: [0, 0, 1, 0, 0, 3], size: [100, 40, 40, 60, 0, 60] };
  const map = currentLevel(data, 400, 300);
  assert.deepEqual(map.leaves, [3, 1]);
  for (const i of map.leaves) {
    const { x, y, w, h } = map.rects[i];
    assert.equal(w * h, 1200 * data.size[i]);
    assert.equal(hitTest(map, x + w / 2, y + h / 2), i);
  }
  assert.deepEqual(currentLevel({ size: [0], parent: [0] }, 1, 1).leaves, []);
});

test('extension sorts are stable across switches without mutating analysis data', () => {
  const rows = [{ ext: 'png', size: 3, files: 1 }, { ext: 'jpg', size: 3, files: 2 }, { ext: 'svg', size: 1, files: 3 }];
  const sorted = (key, descending) => sortExtensions(rows, { key, descending }).map((row) => row.ext);
  assert.deepEqual(sorted('size', true), ['jpg', 'png', 'svg']);
  assert.deepEqual(sorted('files', true), ['svg', 'jpg', 'png']);
  assert.deepEqual(sorted('ext', false), ['jpg', 'png', 'svg']);
  assert.equal(rows[0].ext, 'png');
});

test('extensions that contain list separators stay plain text', async () => {
  await setLanguage('zh');
  const extensions = ['txt', '', 'abc,def', 'a;b', 'a"b'].map((ext) => ({ ext, size: 1, files: 1 }));
  const html = typeTables({ extensions, categories: [], size: 5 }, { key: 'files', descending: false });
  assert.deepEqual(html.match(/data-ext="[^"]*"/g), ['data-ext="txt"']);
  const special = typeTables({ extensions: [{ ext: 'a\u202eb&', size: 1, files: 1 }], categories: [], size: 1 },
    { key: 'files', descending: false });
  assert.match(special, /data-ext="a\u202eb&amp;"/);
  assert.match(special, />\.a⟦U\+202E⟧b&amp;/);
  assert.match(html, /aria-sort="ascending"/);
});

test('scan, failure, and stale watch each offer the right index action', async () => {
  for (const lang of ['en', 'zh', 'en-XA']) {
    await setLanguage(lang, true);
    assert.equal(indexState().action, t('volumes.index'));
    assert.equal(indexState({ scanning: true, generation: 1 }).action, t('common.cancel'));
    assert.equal(indexState({ error: {}, generation: 1 }).action, t('space.retry'));
    assert.equal(indexState({ watch: 'needsResync', generation: 1 }).action, t('volumes.rebuildIndex'));
  }
});

test('resync shortcut persists for stale locations and never starts a second scan', () => {
  for (const watch of ['needsResync', 'broken']) {
    assert.ok(needsSync({ watch }));
    assert.ok(!needsSync({ watch, scanning: true }));
  }
  for (const watch of ['directory', 'usn', 'syncing', 'off']) assert.ok(!needsSync({ watch }));
  assert.ok(!needsSync(null));
});

test('a location without a watcher is still polled, precision and sync changes invalidate the summary', () => {
  const idle = { watch: 'off', generation: 3, hardlinksDeduplicated: false, unread: 0 };
  assert.equal(pollDelay([]), 0);
  assert.ok(pollDelay([idle]) > pollDelay([{ scanning: true }]));
  assert.equal(pollDelay([idle]), pollDelay([{ ...idle, watch: 'usn' }]));
  for (const change of [{ revision: 1 }, { watch: 'syncing' }, { unread: 1 }, { hardlinksDeduplicated: true }, { files: 7 }]) {
    assert.notEqual(indexSignature([idle]), indexSignature([{ ...idle, ...change }]));
  }
  assert.equal(indexSignature([{ scanning: true, files: 1 }]), indexSignature([{ scanning: true, files: 2 }]));
});
