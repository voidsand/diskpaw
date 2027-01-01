import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { setImmediate as flush } from 'node:timers/promises';
import test from 'node:test';
import { recycleItems, recycleReport } from '../../src/actions.js';
import { setLanguage, t, translateError } from '../../src/i18n.js';
import { clearToast, confirmDialog, initLayers } from '../../src/ui.js';
import { api, displayedRef } from '../../src/ipc.js';
import { emit, state } from '../../src/state.js';
import { createAnalyzeView } from '../../src/views/analyze.js';
import { createSearchView } from '../../src/views/search.js';

globalThis.fetch = async (url) => ({ ok: true, json: async () => JSON.parse(await readFile(url, 'utf8')) });
await setLanguage('en');

// Drive actual view events and capture their action descriptors. No native actions.
const elements = new Map();
function get(id) {
  if (!elements.has(id)) {
    const events = {};
    elements.set(id, {
      value: '', selectedOptions: [], hidden: true, scrollTop: 0, clientHeight: 300, offsetWidth: 500,
      classList: { toggle() {}, add() {}, remove() {} }, style: { setProperty() {} },
      addEventListener(name, handler) { events[name] = handler; },
      fire(name, target = this, extra = {}) { events[name]({ target, preventDefault() {}, stopImmediatePropagation() {}, ...extra }); },
      focus() {}, lastElementChild: {}, setAttribute() {}, removeAttribute() {}, querySelector: get, contains: () => false,
    });
  }
  return elements.get(id);
}
globalThis.document = { getElementById: get, querySelector: (s) => s === '.modal' ? null : get(s) };
globalThis.window = get('window');
globalThis.matchMedia = () => get('media');
globalThis.getComputedStyle = () => ({ getPropertyValue: () => '8px' });
globalThis.ResizeObserver = globalThis.MutationObserver = class { observe() {} };
globalThis.requestAnimationFrame = globalThis.cancelAnimationFrame = () => {};
state.statuses = ['A', 'B'].map((name, i) => ({
  volId: i + 1, generation: 1, revision: 0, root: 'D:\\' + name, searchable: true,
}));
const [source, other] = state.statuses;
const file = { volId: 1, generation: 1, entryId: 7, name: 'alpha.txt', parentPath: source.root, size: 10 };
const calls = { search: 0, analyze: 0 };
api.search = async () => ({ token: ++calls.search, hits: [file], total: 1 });
api.analyzeDir = async () => {
  calls.analyze++;
  return { items: [file], crumbs: [{ entryId: 0, name: source.root }], size: 10, files: 1 };
};
api.analyzeTreemap = async () => ({ name: [source.root] });
let item;
api.entryOpen = api.entryReveal = (value) => { item = value; };
createSearchView().init();
createAnalyzeView().init();
get('searchInput').value = 'file:';

for (const view of ['search', 'analyze']) {
  test(view + ' keeps pending actions across refresh but enforces context and target checks', async (t) => {
    state.view = view;
    emit('view', view);
    emit('index-changed');
    await flush();
    const list = get(view === 'search' ? 'results' : 'listing');
    const capture = () => {
      item = null;
      list.fire('dblclick', { closest: () => ({ dataset: { i: '0' } }) });
      assert.equal(item.expectedPath, 'D:\\A\\alpha.txt');
      return item;
    };
    const refresh = async (volume) => {
      const before = calls[view];
      volume.revision++;
      emit('index-changed');
      await flush();
      assert.ok(calls[view] > before);
    };
    async function attempt(change, code) {
      const target = capture();
      const original = displayedRef(target);
      const steps = [];
      const backend = { async entryRecycle(entry, request) {
        steps.push(request.action);
        assert.deepEqual(displayedRef(entry), original);
        if (request.action === 'prepare') return { ticket: 23, size: 10 };
        assert.equal(request.ticket, 23);
        if (request.action === 'confirm') {
          assert.equal(request.path, original.expectedPath);
          if (code) throw { code };
          return { indexUpdate: 'auto' };
        }
      } };
      const rows = await recycleItems([target], backend, async () => { await change(); return true; });
      return { steps, row: rows[0], message: recycleReport(rows) };
    }
    for (const volume of [null, other, source]) {
      await t.test(volume?.root ?? 'control', async () => {
        const result = await attempt(() => volume && refresh(volume));
        assert.deepEqual(result.steps, ['prepare', 'confirm']);
        assert.equal(result.row.status, 'moved');
      });
    }
    for (const code of ['pathChanged', 'staleGeneration', 'identityChanged', 'itemGone']) {
      await t.test(code, async () => {
        const result = await attempt(() => refresh(source), code);
        assert.deepEqual(result.steps, ['prepare', 'confirm']);
        assert.equal(result.row.status, 'refused');
        assert.equal(result.message, translateError({ code }));
      });
    }
    await t.test('leaving and returning invalidates an old action', async () => {
      const result = await attempt(() => { emit('view', 'settings'); emit('view', view); });
      assert.deepEqual(result.steps, ['prepare', 'cancel']);
      assert.equal(result.row.error.code, 'contextChanged');
      assert.equal(result.row.status, 'refused');
    });
    if (view === 'search') {
      api.configSave = async () => {};
      for (const id of ['scope', 'kind', 'sort']) {
        await t.test('user changes ' + id, async () => {
          const result = await attempt(() => {
            get(id).value = { scope: '1', kind: 'file', sort: 'name' }[id];
            get(id).fire('change');
          });
          assert.deepEqual(result.steps, ['prepare', 'cancel']);
          assert.equal(result.row.error.code, 'contextChanged');
        });
      }
    }
    await t.test('user edits query or changes folder sort', async () => {
      const result = await attempt(() => {
        if (view === 'search') {
          get('searchInput').value = 'unrelated';
          get('searchInput').fire('input');
        } else get('dirSort').onchange({ target: { value: 'name' } });
      });
      assert.deepEqual(result.steps, ['prepare', 'cancel']);
      assert.equal(result.row.status, 'refused');
      assert.equal(result.message, translateError({ code: 'contextChanged' }));
      // Finish the debounce before releasing the test DOM.
      if (view === 'search') get('kind').fire('change');
      await flush();
    });
  });
}

test('a context change during preview releases its ticket without showing a prompt', async () => {
  let active = true;
  const steps = [];
  const backend = { async entryRecycle(_, request) {
    steps.push(request.action);
    active = false;
    return { ticket: 77, size: 10 };
  } };
  const target = { ...file, expectedPath: 'D:\\A\\alpha.txt', current: () => active };
  const [result] = await recycleItems([target], backend, () => assert.fail('stale prompt'));
  assert.deepEqual(steps, ['prepare', 'cancel']);
  assert.equal(result.status, 'refused');
  assert.equal(result.error.code, 'contextChanged');
});

// Exercise the actual context menus, including canvas hit testing and the confirmation dialog.
test('menu actions stay bound to the displayed object through background refreshes', async (suite) => {
  initLayers();
  const layers = [];
  document.body = { children: layers, append: el => layers.push(el) };
  const canvas = {
    scale() {}, clearRect() {}, beginPath() {}, roundRect() {}, fill() {}, stroke() {}, fillText() {},
    measureText: () => ({ width: 20 }),
  };
  document.createElement = () => Object.assign(get(Symbol()), {
    children: [], append(el) { this.children.push(el); }, remove() { layers.splice(layers.indexOf(this), 1); },
    getBoundingClientRect: () => ({ width: 90, height: 180 }), getContext: () => canvas,
  });
  get('mapPane').clientWidth = 400;
  get('mapBase').getContext = get('mapOverlay').getContext = () => canvas;
  globalThis.requestAnimationFrame = draw => draw();
  const beta = { ...file, name: 'beta.txt', entryId: 8 };
  const pair = [file, beta];
  api.search = async () => ({ token: ++calls.search, hits: pair, total: 2 });
  api.analyzeDir = async () => {
    calls.analyze++;
    return { items: pair, crumbs: [{ entryId: 0, name: source.root }], size: 20, files: 2 };
  };
  api.analyzeTreemap = async () => ({
    name: [source.root, file.name, beta.name], size: [20, 10, 10], entryId: [0, 7, 8], kind: [1, 0, 0], parent: [0, 0, 0],
  });
  api.analyzeLargest = async () => pair;
  state.volumes = [{ root: 'D:\\', driveKind: 'fixed' }];
  let live = 'original';
  const steps = [];
  api.entryMenuIdentity = async () => live;
  globalThis.navigator ??= {};
  navigator.clipboard = { writeText: async () => steps.push('copy') };
  suite.after(() => { delete navigator.clipboard; });
  api.entryPath = async item => {
    check(item, item.menuIdentity, 'path');
    return item.expectedPath;
  };
  function check(item, identity, action) {
    assert.equal(item.expectedPath, 'D:\\A\\alpha.txt');
    assert.equal(item.entryId, 7);
    if (identity === '' && live) throw { code: 'menuRetry' };
    if (identity && identity !== live) throw { code: 'menuReplaced' };
    steps.push(action);
  }
  api.entryOpen = async item => check(item, item.menuIdentity, 'open');
  api.entryReveal = async item => check(item, item.menuIdentity, 'reveal');
  api.entryRecycle = async (item, request) => {
    if (request.action === 'prepare') {
      check(item, request.menuIdentity, 'prepare');
      return { ticket: 23, size: 10 };
    }
    assert.equal(request.ticket, 23);
    steps.push(request.action);
    return { indexUpdate: 'auto' };
  };
  for (const surface of ['search', 'dirs', 'treemap', 'largest']) {
    await suite.test(surface, async () => {
      const view = state.view = surface === 'search' ? 'search' : 'analyze';
      emit('view', view);
      if (surface === 'largest') get('tabs').fire('change', { value: 'largest' });
      const refresh = async volume => {
        const before = calls[view];
        volume.revision++;
        emit('index-changed');
        await flush();
        assert.ok(calls[view] > before);
      };
      await flush();
      await refresh(source);
      const request = (index = 0) => {
        if (surface === 'treemap') {
          get('mapOverlay').oncontextmenu({ offsetX: index ? 320 : 80, offsetY: 50, preventDefault() {} });
        } else {
          get(view === 'search' ? 'results' : 'listing').fire('contextmenu', { closest: () => ({ dataset: { i: String(index) } }) });
        }
      };
      const buttonFor = (menu, action) => menu.children.find(el => el.textContent === t('actions.' + action));
      const click = async (action, volume, replace, reason = 'menuReplaced') => {
        steps.length = 0;
        clearToast();
        request();
        await flush();
        const menu = layers.at(-1);
        assert.equal(menu?.className, 'menu');
        if (replace) live += '-saved';
        await refresh(volume);
        const button = buttonFor(menu, action);
        assert.equal(button.disabled, false);
        const beforeAction = calls[view];
        button.fire('click');
        await flush();
        if (replace) {
          assert.ok(calls[view] > beforeAction);
          assert.deepEqual(steps, []);
          assert.equal(get('toast').textContent, translateError({ code: reason }));
        } else if (action === 'recycle') {
          assert.equal(layers.at(-1)?.className, 'modal');
          await refresh(volume);
          layers.at(-1).fire('click', { closest: () => ({ dataset: { answer: 'yes' } }) });
          await flush();
          assert.deepEqual(steps, ['prepare', 'confirm']);
        } else if (action.startsWith('copy')) assert.deepEqual(steps, ['path', 'copy']);
        else assert.deepEqual(steps, [action]);
        assert.equal(layers.length, 0);
      };
      for (const action of ['open', 'reveal', 'recycle']) {
        await click(action, source, true);
        await click(action, source, false);
        await click(action, other, false);
      }
      const escape = () => window.fire('keydown', window, { key: 'Escape' });
      for (const scenario of ['newer', 'closed', 'confirm', 'failed', 'escape', 'outside', 'view', 'dialog', 'query']) {
        steps.length = 0;
        clearToast();
        let finish;
        api.entryMenuIdentity = item => item.entryId === 7 ? Promise.resolve(live)
          : new Promise((resolve, reject) => {
            finish = () => scenario === 'failed' ? reject({ code: 'itemGone' }) : resolve('beta');
          });
        request(1);
        assert.ok(finish);
        if (scenario === 'dialog') {
          confirmDialog({ title: 'test', lines: [], confirmLabel: 'OK' });
        } else if (scenario === 'query') {
          if (view === 'search') {
            get('searchInput').fire('input');
            get('kind').fire('change');
          } else get('dirSort').onchange({ target: { value: 'name' } });
          await flush();
        } else if (scenario === 'escape') escape();
        else if (scenario === 'outside') window.fire('pointerdown');
        else if (scenario === 'view') {
          emit('view', 'settings');
          emit('view', view);
          await flush();
        } else {
          request();
          await flush();
          assert.equal(layers.at(-1)?.className, 'menu');
          if (scenario === 'closed') escape();
          if (scenario === 'confirm') {
            buttonFor(layers.at(-1), 'recycle').fire('click');
            await flush();
            assert.equal(layers.at(-1)?.className, 'modal');
          }
        }
        const latest = layers.at(-1);
        const before = calls[view];
        finish();
        await flush();
        assert.ok(layers.at(-1) === latest, scenario + ' changed the top layer');
        assert.equal(get('toast').hidden, true);
        assert.equal(calls[view], before);
        if (latest?.className === 'menu') {
          buttonFor(latest, 'open').fire('click');
          await flush();
          assert.deepEqual(steps, ['open']);
        } else if (scenario === 'dialog') escape();
        else if (scenario === 'confirm') {
          latest.fire('click', { closest: () => ({ dataset: { answer: 'yes' } }) });
          await flush();
          assert.deepEqual(steps, ['prepare', 'confirm']);
        }
        assert.equal(layers.length, 0);
      }
      api.entryMenuIdentity = async () => null;
      for (const action of ['open', 'reveal', 'copyPath', 'copyName', 'copyParentPath', 'recycle']) {
        await click(action, source, true, 'menuRetry');
      }
      live = null;
      for (const action of ['open', 'reveal', 'copyPath']) await click(action, other, false);
      live = 'readable';
      api.entryMenuIdentity = async () => live;
    });
  }
  clearToast();
});

test('stale target feedback gives the reason directly in both languages', async () => {
  delete globalThis.document;
  for (const lang of ['en', 'zh']) {
    await setLanguage(lang);
    const confirmed = { status: 'refused', item: { menuIdentity: 'original' }, error: { code: 'identityChanged' } };
    assert.equal(recycleReport([confirmed]), lang === 'zh' ? '文件已被替换，列表已刷新'
      : 'The file was replaced. The list has been refreshed.');
    const error = { code: 'pathChanged' };
    const result = recycleReport([{ path: 'D:\\A\\alpha.txt', status: 'refused', error }]);
    assert.equal(result, translateError(error));
    assert.doesNotMatch(result, /Not allowed|已拒绝|Cancelled|已取消/);
  }
});
