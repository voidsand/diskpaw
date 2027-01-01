import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { currentLanguage, formatter, resolveLanguage, setLanguage, t, translateError } from '../../src/i18n.js';
import { fmtBytes, fmtPercent, fmtTime } from '../../src/ui.js';
import { displayName } from '../../src/views/analyze.js';

const fetchPack = async (url) => ({ ok: true, json: async () => JSON.parse(await readFile(url, 'utf8')) });
globalThis.fetch = fetchPack;

test('BCP 47 lookup and unknown tags', () => {
  const registry = ['zh', 'zh-Hant', 'zh-Hant-TW'].map((code) => ({ code }));
  assert.equal(resolveLanguage('auto', 'zh-hant-tw-u-nu-latn', registry), 'zh-Hant-TW');
  assert.equal(resolveLanguage('auto', 'zh-Hant-HK', registry), 'zh-Hant');
  assert.equal(resolveLanguage('auto', 'zh-Hans-CN', registry), 'zh');
  for (const tag of ['zhx', 'xx_YY', 'fr-CA']) assert.equal(resolveLanguage('auto', tag, registry), 'en');
});

test('failed change keeps active language, missing English still allows Chinese', async () => {
  globalThis.fetch = async (url) => url.pathname.endsWith('en.json')
    ? { ok: true, json: () => JSON.parse('{') } : fetchPack(url);
  await setLanguage('zh');
  await assert.rejects(setLanguage('en'));
  assert.equal(currentLanguage(), 'zh');
  assert.equal(t('common.cancel'), '取消');
  globalThis.fetch = async () => ({ ok: false });
  const cold = await import('../../src/i18n.js?cold');
  await assert.rejects(cold.setLanguage('en'));
  assert.match(cold.t('nav.languageFailed'), /language pack/);
  globalThis.fetch = fetchPack;
});

test('last selection wins even when earlier response arrives late', async () => {
  let release;
  globalThis.fetch = (url) => new Promise((resolve) => { release = () => resolve(fetchPack(url)); });
  const slow = setLanguage('en');
  globalThis.fetch = fetchPack;
  await setLanguage('zh');
  release();
  assert.equal(await slow, null);
  assert.equal(currentLanguage(), 'zh');
});

test('plural rules, localized numbers, dates, units and reuse', async () => {
  await setLanguage('en');
  assert.deepEqual([0, 1, 1234].map((count) => t('common.filesCount', { count })), ['0 files', '1 file', '1,234 files']);
  assert.equal(fmtBytes(1024), '1.0 KiB');
  assert.equal(fmtPercent(1, 4), '25.0%');
  assert.equal(formatter(Intl.NumberFormat), formatter(Intl.NumberFormat));
  await setLanguage('zh');
  assert.equal(t('common.filesCount', { count: 1 }), '1 个文件');
  assert.equal(fmtTime(12345), new Intl.DateTimeFormat('zh', { dateStyle: 'short', timeStyle: 'short' }).format(12345000));
});

test('virtual types and structured errors preserve real names and paths', async () => {
  await setLanguage('en');
  const name = '[系统元数据]';
  assert.equal(displayName(name, 0), name);
  assert.equal(displayName(name, 1), name);
  assert.equal(displayName(name, 3), '[System metadata]');
  assert.equal(displayName('', 2), 'Other');
  assert.equal(translateError({ code: 'readDirectory', params: { code: 5 }, detail: '拒绝访问' }), 'Cannot read this folder (error 5)');
  assert.ok(translateError({ code: 'alreadyIndexed', params: { path: name } }).endsWith(name));
  assert.equal(translateError('无法读取该目录'), 'Operation failed');
});

test('pseudo locale is opt-in and preserves interpolated data', async () => {
  await setLanguage('en-XA');
  assert.equal(currentLanguage(), 'en');
  await setLanguage('en-XA', true);
  assert.match(t('volumes.volumeName', { label: 'Demo', root: 'X:' }), /^⟦.*Demo.*X:.*⟧$/);
  assert.match(t('common.cancel'), /[áé]/);
});

test('scope and precision follow published indexes, including mixed scans and search limits', async () => {
  const { accuracy, scopeLabel, precisionSummary } = await import('../../src/accuracy.js');
  await setLanguage('en');
  const walk = { generation: 1, searchable: true, scanMethod: 'walk', hardlinksDeduplicated: false, unread: 1 };
  const mft = { ...walk, scanMethod: 'mft', hardlinksDeduplicated: true, unread: 0 };
  assert.equal(scopeLabel([walk, { scanning: true }]), 'All indexed locations (1)');
  assert.equal(scopeLabel([walk, { ...mft, searchable: false }]), 'First 1 of 2 locations');
  assert.match(accuracy({ ...mft, hardlinksDeduplicated: false }), /too high or too low/);
  assert.match(accuracy(walk), /too high or too low · 1 unreadable folder$/);
  assert.match(accuracy(mft), /once · 0 records skipped$/);
  assert.equal(precisionSummary([mft]), '');
  assert.equal(precisionSummary([walk, mft]), 'Partly estimated totals');
  assert.equal(precisionSummary([{ ...mft, unread: 2 }]), 'Estimated totals');
});

test('invalid catalogs never replace a working locale, even when English itself is incomplete', async (ctx) => {
  ctx.after(() => { globalThis.fetch = fetchPack; });
  await setLanguage('zh');
  for (const mutate of [
    (pack) => delete pack.common.cancel,
    (pack) => pack.nav = [],
    (pack) => delete pack.common.filesCount.one,
    (pack) => pack.common.filesCount.other = '{wrong} files',
    (pack) => pack.common.cancel = '  ',
    (pack) => pack.common.cancel = { other: 'Cancel' },
    (pack) => pack.actions.fileDetail = '{size} {size}',
  ]) {
    globalThis.fetch = async (url) => {
      const pack = await (await fetchPack(url)).json();
      if (url.pathname.endsWith('en.json')) mutate(pack);
      return { ok: true, json: () => pack };
    };
    await assert.rejects(setLanguage('en'));
    assert.equal(currentLanguage(), 'zh');
    assert.equal(t('common.cancel'), '取消');
  }
  const cold = await import('../../src/i18n.js?brokenEn');
  await assert.rejects(cold.setLanguage('en'));
  assert.match(cold.t('nav.languageFailed'), /language pack/);
  await cold.setLanguage('zh');
  assert.equal(cold.t('common.cancel'), '取消');
});

test('failed persistence keeps the setting in memory and explains its lifetime', async () => {
  const { api } = await import('../../src/ipc.js');
  const { state, on, saveConfig } = await import('../../src/state.js');
  await setLanguage('zh');
  let message;
  on('toast', (text) => { message = text; });
  api.configSave = async () => { throw { code: 'saveSettingsFailed' }; };
  await saveConfig({ language: 'zh' });
  assert.equal(state.config.language, 'zh');
  assert.match(message, /仅本次生效/);
});

test('reversed size ranges suggest units on both bounds in the active language', async () => {
  const error = { code: 'reversedSizeRange', params: { key: 'size' } };
  await setLanguage('en');
  assert.match(translateError(error), /size.*Check both units.*1 KiB\.\.2 KiB/);
  await setLanguage('zh');
  assert.match(translateError(error), /size.*核对两端的单位.*1 KiB\.\.2 KiB/);
});
