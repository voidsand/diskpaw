import test from 'node:test';
import assert from 'node:assert/strict';
import { setImmediate, setTimeout as wait } from 'node:timers/promises';
import { api } from '../../src/ipc.js';
import { state, emit } from '../../src/state.js';
import { createSearchView } from '../../src/views/search.js';

test('type and context-menu searches preserve explicit scopes beyond 32, including after errors', async (t) => {
  const elements = new Map();
  function get(id) {
    if (!elements.has(id)) elements.set(id, {
      hidden: true, value: '', selectedOptions: [{ title: 'p32' }],
      addEventListener(name, handler) { this[name] = handler; }, focus() {}, querySelector: get,
    });
    return elements.get(id);
  }
  globalThis.document = { getElementById: get, querySelector: get };
  globalThis.window = { addEventListener() {} };
  globalThis.ResizeObserver = class { observe() {} };
  state.statuses = Array.from({ length: 33 }, (_, i) => ({
    volId: i + 1, generation: 1, searchable: i < 32, root: 'p' + i,
  }));
  const requests = [];
  api.search = async (req) => {
    requests.push(req);
    throw { code: 'staleGeneration' };
  };
  createSearchView().init();
  assert.match(get('scope').innerHTML, /value="33"/);
  const root = { volId: 33, generation: 1, entryId: 0 };
  const folder = { ...root, entryId: 1 };
  emit('search-ext', { ref: root, label: 'p32', text: 'ext:a\u202ebc' });
  await setImmediate();
  assert.equal(requests[0].text, 'ext:a\u202ebc');
  assert.equal(get('searchInput').value, 'ext:a⟦U+202E⟧bc');
  assert.equal(requests[0].typeGroup, true);
  assert.equal(get('scope').value, 'custom');
  emit('index-changed', new Set([1]));
  await setImmediate();
  assert.equal(requests.length, 1);
  emit('search-in', { ref: folder, label: 'p32/sub' });
  await setImmediate();
  get('scope').value = '33';
  emit('index-changed', new Set([2]));
  await setImmediate();
  assert.equal(requests.length, 2);
  emit('index-changed', new Set([33]));
  await setImmediate();
  state.statuses.pop();
  emit('index-changed');
  await setImmediate();
  assert.equal(get('scope').value, '33');
  assert.deepEqual(requests.map((req) => req.scope), [root, folder, root]);
  get('scope').value = '';
  emit('index-changed', new Set([2]));
  await setImmediate();
  assert.equal(requests.at(-1).scope, null);
  // Changing scope from a directory menu or globally must preserve the raw extension instead of searching for literal display markers.
  assert.ok(requests.every(req => req.text === 'ext:a\u202ebc'));
  const input = get('searchInput');
  const scope = get('scope');
  const kind = get('kind');
  emit('search-ext', { ref: root, label: 'p32', text: 'ext:a\u202ebc' });
  await setImmediate();
  for (const [el, value] of [[kind, 'all'], [kind, 'file'], [scope, ''], [scope, 'custom']]) {
    el.value = value;
    el.change();
    await setImmediate();
    assert.equal(requests.at(-1).text, 'ext:a\u202ebc');
    assert.equal(input.value, 'ext:a⟦U+202E⟧bc');
  }
  emit('exclude-changed');
  await setImmediate();
  assert.equal(requests.at(-1).typeGroup, false);
  assert.equal(requests.at(-1).text, 'ext:a\u202ebc');
  input.value += ' ';
  input.input({});
  input.value = input.value.trim();
  input.input({});
  kind.change();
  await setImmediate();
  assert.equal(requests.at(-1).text, 'ext:a⟦U+202E⟧bc');

  const raw = 'ext:a\u202eb';
  const shown = 'ext:a⟦U+202E⟧b';
  api.search = async req => {
    requests.push(req);
    return { token: 1, total: 0, hits: [] };
  };
  async function begin() {
    emit('search-ext', { ref: root, label: 'p32', text: raw });
    await setImmediate();
    requests.length = 0;
    input.compositionstart();
    input.value = shown + 'ni';
    input.input({ isComposing: true });
    assert.equal(get('table').inert, true);
  }
  const queries = () => requests.map(req => [req.text, req.typeGroup]);

  await t.test('cancel IME without changing the raw query or type group', async () => {
    await begin();
    input.value = shown;
    input.input({ isComposing: true });
    input.compositionend();
    await wait(180);
    assert.deepEqual(queries(), [[raw, true]]);
  });

  await t.test('commit IME only once with the final value in either event order', async () => {
    for (const [endFirst, isComposing] of [[true, false], [true, true], [false, true]]) {
      await begin();
      if (endFirst && !isComposing) input.compositionend();
      input.value = shown + '文';
      // Trailing composition input repeats the final text. The next test covers changed text after composition.
      if (endFirst && isComposing) input.compositionend();
      input.input({ isComposing });
      if (!endFirst) input.compositionend();
      await wait(180);
      assert.deepEqual(queries(), [[shown + '文', false]]);
      input.compositionstart();
      assert.equal(get('table').inert, true);
      input.compositionend();
    }
  });

  async function restartWithoutStart() {
    await begin();
    input.value = shown;
    input.input({ isComposing: true });
    input.compositionend();
    input.value = shown + 'hao';
    input.input({ isComposing: true });
    await wait(180);
    assert.deepEqual(queries(), []);
    assert.equal(get('table').inert, true);
  }

  await t.test('cancel two IME sessions when the second start is missing', async () => {
    await restartWithoutStart();
    input.value = shown;
    input.input({ isComposing: true });
    input.compositionend();
    await wait(180);
    assert.deepEqual(queries(), [[raw, true]]);
    assert.equal(get('table').inert, false);
  });

  await t.test('commit the second IME session without a start event', async () => {
    await restartWithoutStart();
    input.value = shown + '好';
    input.input({ isComposing: true });
    input.compositionend();
    await wait(180);
    assert.deepEqual(queries(), [[shown + '好', false]]);
    assert.equal(get('table').inert, false);
  });

  await t.test('a same-value trailing composing input leaves the final query scheduled', async () => {
    await begin();
    input.value = shown;
    input.compositionend();
    input.input({ isComposing: true });
    await wait(180);
    assert.deepEqual(queries(), [[raw, true]]);
    assert.equal(get('table').inert, false);
  });

  await t.test('direct runs and refreshes never search provisional IME text', async () => {
    await begin();
    scope.change();
    kind.change();
    emit('index-changed');
    await wait(180);
    assert.deepEqual(queries(), []);
    input.value = shown;
    input.compositionend();
    await wait(180);
    assert.deepEqual(queries(), [[raw, true]]);
  });

  await t.test('blur, changing view and clear recover even without compositionend', async () => {
    for (const finish of [() => input.blur(), () => emit('view', 'settings')]) {
      await begin();
      finish();
      await wait(180);
      assert.deepEqual(queries(), [[raw, true]]);
      emit('view', 'search');
    }
    await begin();
    get('clearQuery').onclick();
    emit('index-changed');
    await setImmediate();
    assert.equal(input.value, '');
    assert.deepEqual(queries().at(-1), ['', false]);
    assert.equal(get('table').inert, false);
  });
});
