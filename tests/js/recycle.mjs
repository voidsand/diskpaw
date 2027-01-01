import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { setLanguage } from '../../src/i18n.js';
import { recycleItems, recycleReport } from '../../src/actions.js';

globalThis.fetch = async (url) => ({ ok: true, json: async () => JSON.parse(await readFile(url, 'utf8')) });
const items = [{ name: 'a&b.txt' }, { name: 'folder' }];
function backend(errors = {}) {
  const calls = [];
  return {
    calls,
    entryPath: async ({ name }) => 'C:\\Demo\\' + name,
    async entryRecycle(item, request) {
      calls.push([item.name, request.action]);
      if (request.action === 'prepare') {
        return { ticket: calls.length, directory: item === items[1], size: 1024, files: 1 };
      }
      if (request.action === 'confirm' && errors[item.name]) throw { code: errors[item.name], params: { indexUpdate: 'rebuild' } };
      return { indexUpdate: 'auto' };
    },
  };
}

test('confirmation contains count, total, destination and original names, cancel releases tickets', async () => {
  await setLanguage('en');
  const api = backend();
  const rows = await recycleItems(items, api, async ({ title, lines, paths }) => {
    assert.match(title, /Recycle Bin/);
    assert.match(lines[0], /2 items.*2.0 KiB/);
    assert.deepEqual(paths, ['C:\\Demo\\a&b.txt', 'C:\\Demo\\folder']);
    assert.ok(paths.every((path) => !lines.join(' ').includes(path)));
    assert.match(lines[2], /1 file,/);
    assert.match(lines[3], /unindexed/);
    return false;
  });
  assert.deepEqual(api.calls.map(([, action]) => action), ['prepare', 'prepare', 'cancel', 'cancel']);
  assert.ok(rows.every((row) => row.status === 'cancelled'));
});

test('per-item results distinguish partial success, failure, refusal and unverified moves', async () => {
  await setLanguage('en');
  const rows = await recycleItems(items, backend({ folder: 'recycleQuota' }), async () => true);
  assert.deepEqual(rows.map((r) => r.status), ['moved', 'refused']);
  assert.deepEqual(rows.map((r) => r.indexUpdate), ['auto', null]);
  assert.match(recycleReport(rows), /Recycle Bin.*Updating the index.*list/);
  assert.match(recycleReport(rows), /Partly completed.*1 of 2 moved.*a&b.txt.*Moved.*folder.*Not allowed/);
  for (const [code, status] of [['identityChanged', 'refused'], ['recycleFailed', 'failed'], ['recycleUnverified', 'unknown'], ['recycleMovedWarning', 'warning']]) {
    const [row] = await recycleItems([items[1]], backend({ folder: code }), async () => true);
    assert.equal(row.status, status);
    assert.equal(row.indexUpdate, status === 'warning' ? 'rebuild' : null);
    if (status === 'warning') assert.match(recycleReport([row]), /Recycle Bin.*Rebuild the index/);
    assert.doesNotMatch(recycleReport([row]), /Moved to Recycle Bin/);
  }
  await setLanguage('zh');
  assert.match(recycleReport(rows), /部分完成.*已移入回收站.*索引更新中.*已拒绝/);
  const offline = backend();
  const invoke = offline.entryRecycle.bind(offline);
  offline.entryRecycle = (item, req) => req.action === 'confirm' ? { indexUpdate: 'rebuild' } : invoke(item, req);
  assert.match(recycleReport(await recycleItems(items, offline, async () => true)), /已移入回收站.*重建索引/);
});

test('shell cancellation stops remaining operations and complete success identifies every item', async () => {
  await setLanguage('en');
  const api = backend({ 'a&b.txt': 'recycleAborted' });
  const rows = await recycleItems(items, api, async () => true);
  assert.equal(api.calls.filter(([, action]) => action === 'confirm').length, 1);
  assert.ok(rows.every((row) => row.status === 'cancelled'));
  const ok = await recycleItems(items, backend(), async () => true);
  assert.equal(recycleReport(ok).match(/Moved to Recycle Bin/g).length, 2);
});

test('failed folder lookup never presents a zero count for confirmation', async () => {
  await setLanguage('en');
  const api = backend();
  api.entryRecycle = async () => { throw { code: 'identityUnavailable' }; };
  const rows = await recycleItems([items[1]], api, () => assert.fail('unexpected prompt'));
  assert.equal(rows[0].status, 'refused');
  assert.equal(rows[0].error.code, 'identityUnavailable');
});

test('unverified cancellation keeps its warning and stops the rest of the queue', async () => {
  await setLanguage('en');
  const api = backend();
  const run = api.entryRecycle.bind(api);
  let confirms = 0;
  api.entryRecycle = async (item, request) => {
    if (request.action !== 'confirm') return run(item, request);
    confirms++;
    throw { code: 'recycleUnverified', params: { stopQueue: true } };
  };
  const rows = await recycleItems(items, api, async () => true);
  assert.deepEqual(rows.map((row) => row.status), ['unknown', 'cancelled']);
  assert.equal(confirms, 1);
  assert.match(recycleReport(rows), /Check the original location/);
});

test('confirmation paths preserve spaces, bidi markers and long names in order', async () => {
  const names = ['a b', 'a  b', '\u202e<&' + 'x'.repeat(1900)];
  await recycleItems(names.map((name) => ({ name })), backend(), async ({ paths, lines }) => {
    assert.deepEqual(paths, names.map((name) => 'C:\\Demo\\' + name));
    assert.ok(lines.every((line) => !line.includes('C:\\Demo\\')));
    return false;
  });
});

test('syncing reports temporary uncertainty without requesting a rebuild', async () => {
  const api = backend();
  const invoke = api.entryRecycle.bind(api);
  api.entryRecycle = (item, req) => req.action === 'confirm' ? { indexUpdate: 'syncing' } : invoke(item, req);
  await setLanguage('zh');
  const rows = await recycleItems([items[0]], api, async () => true);
  assert.equal(rows[0].indexUpdate, 'syncing');
  assert.match(recycleReport(rows), /已移入回收站 · 正在重新核对文件变化，完成前列表可能不准。$/);
  await setLanguage('en');
  assert.match(recycleReport(rows), /Moved to Recycle Bin · Rechecking file changes.*inaccurate/);
});

test('future update modes make no promises and missing confirmations never count as moved', async () => {
  const verified = { path: 'a', status: 'moved', indexUpdate: 'future' };
  const unconfirmed = { path: 'b', status: 'moved', indexUpdate: null };
  await setLanguage('en');
  assert.equal(recycleReport([verified]), 'a · Moved to Recycle Bin · The list may be inaccurate.');
  assert.equal(recycleReport([unconfirmed]), 'b · Unconfirmed');
  assert.match(recycleReport([verified, unconfirmed]), /1 of 2 moved.*b · Unconfirmed/);
  await setLanguage('zh');
  assert.equal(recycleReport([verified]), 'a · 已移入回收站 · 列表可能不准。');
  assert.equal(recycleReport([unconfirmed]), 'b · 结果未确认');
  assert.equal(recycleReport([{ ...verified, status: 'unknown' }]), 'a · 结果未确认');
});
