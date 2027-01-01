import assert from 'node:assert/strict';
import test from 'node:test';
import { readFile } from 'node:fs/promises';
import { setImmediate as flush } from 'node:timers/promises';
import { setLanguage } from '../../src/i18n.js';
import { api } from '../../src/ipc.js';
import { emit, state } from '../../src/state.js';
import { createSearchView } from '../../src/views/search.js';

function harness() {
  const elements = new Map();
  function get(id) {
    if (!elements.has(id)) {
      const handlers = {};
      elements.set(id, {
        id, value: '', hidden: true, scrollTop: 0, clientHeight: 300, offsetWidth: 500, selectedOptions: [], style: {},
        setAttribute() {}, removeAttribute() {}, focus() {}, querySelector: get,
        addEventListener(name, fn) { handlers[name] = fn; },
        fire(name, init = {}) { handlers[name]({ target: this, preventDefault() {}, ...init }); },
      });
    }
    return elements.get(id);
  }
  globalThis.document = { getElementById: get, querySelector: (s) => s === '.modal' ? null : get(s) };
  globalThis.window = get('window');
  globalThis.ResizeObserver = class { observe() {} };
  return get;
}

test('keyboard actions cannot migrate to the next generation or fire during debounce', async () => {
  globalThis.fetch = async (url) => ({ ok: true, json: async () => JSON.parse(await readFile(url, 'utf8')) });
  await setLanguage('en');
  const get = harness();
  const input = get('searchInput');
  const key = (key) => window.fire('keydown', { key, target: input, shiftKey: true });
  state.statuses = [{ volId: 3, generation: 1, root: 'D:\\Scope', searchable: true }];
  let hits = [{ volId: 3, generation: 1, entryId: 5, name: 'alpha.txt', parentPath: 'D:\\Scope' }];
  const opened = [];
  api.entryOpen = async (item) => opened.push(item.name);
  let token = 0;
  api.search = async (req) => ({
    token: ++token, total: hits.length, hits,
    selectedIndex: hits.findIndex((h) => ['volId', 'generation', 'entryId'].every((k) => h[k] === req.selected?.[k])),
  });
  createSearchView().init();
  input.value = 'file:';
  emit('index-changed');
  await flush();
  key('ArrowDown');
  key('Enter');
  hits = [{ ...hits[0], entryId: 6, name: 'other.txt' }, hits[0]];
  emit('index-changed');
  await flush();
  key('Enter');
  assert.deepEqual(opened, ['alpha.txt', 'alpha.txt']);

  // If reordering moves the selection to an unloaded page, pass its original reference on the next refresh.
  const search = api.search;
  const selected = [];
  api.search = async (req) => {
    selected.push(req.selected);
    return { token: ++token, total: 320, hits: [hits[0]], selectedIndex: 250 };
  };
  emit('index-changed');
  await flush();
  emit('index-changed');
  await flush();
  assert.deepEqual(selected, Array(2).fill({ volId: 3, generation: 1, entryId: 5 }));
  api.search = search;
  hits = [{ ...hits[0], name: 'beta.txt', generation: 2 }];
  state.statuses[0].generation = 2;
  emit('index-changed');
  await flush();
  key('Enter');
  await flush();
  key('ArrowDown');
  input.value = 'unrelated';
  input.fire('input');
  key('Enter');
  assert.deepEqual(opened, ['alpha.txt', 'alpha.txt']);
  await flush();
  let calls = 0;
  let reject;
  api.searchSlice = () => {
    calls++;
    return new Promise((_, fail) => { reject = fail; });
  };
  api.search = async () => ({ token: ++token, total: 301, hits: Array(100).fill(hits[0]) });
  input.value = 'file:';
  get('kind').fire('change');
  await flush();
  const results = get('results');
  results.scrollTop = 5100;
  results.fire('scroll');
  reject({ code: 'itemGone' });
  await flush();
  assert.equal(get('retryPage').hidden, false);
  (await import('../../src/ui.js')).clearToast();
  get('retryPage').onclick();
  assert.equal(calls, 2);
  get('toast').textContent = 'unchanged';
  get('kind').fire('change');
  reject({ code: 'itemGone' });
  await flush();
  assert.equal(get('toast').textContent, 'unchanged');
  assert.equal(get('retryPage').hidden, true);

  const offsets = [];
  api.searchSlice = async (_, offset) => {
    offsets.push(offset);
    return { hits: Array(100).fill(hits[0]) };
  };
  api.search = async () => ({ token: ++token, total: 5000, hits: Array(100).fill(hits[0]) });
  get('kind').fire('change');
  await flush();
  key('ArrowDown');
  async function scroll(page) {
    results.scrollTop = page * 4000 + 1600;
    results.fire('scroll');
    await flush();
  }
  for (let page = 1; page < 30; page++) await scroll(page);
  key('Enter');
  assert.equal(opened.at(-1), 'beta.txt');
  await scroll(1);
  assert.equal(offsets.filter(offset => offset === 100).length, 2);
  assert.equal(results.scrollTop, 5600);
  results.scrollTop = 0;
  results.fire('scroll');
  assert.match(get('.vrows').innerHTML, /row selected/);
  assert.ok(!offsets.includes(0));

  let finish;
  let runs = 0;
  api.search = () => new Promise((resolve) => {
    runs++;
    finish = () => resolve({ token: ++token, total: hits.length, hits });
  });
  emit('index-changed');
  emit('index-changed');
  emit('index-changed');
  assert.equal(runs, 1);
  finish();
  await flush();
  assert.equal(runs, 2);
  finish();
  await flush();
});
