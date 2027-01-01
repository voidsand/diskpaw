import assert from 'node:assert/strict';
import test, { afterEach } from 'node:test';
import { api } from '../../src/ipc.js';
import { state } from '../../src/state.js';
import { createVolumesView } from '../../src/views/volumes.js';

afterEach(() => { delete globalThis.document; });

test('a recovered settings file initializes volumes without starting a scan', async () => {
  const list = { addEventListener() {}, querySelectorAll: () => [], children: [] };
  globalThis.document = { getElementById: () => list, activeElement: { closest: () => null } };
  api.volumesList = async () => [{ root: 'C:\\', ready: true, driveKind: 'fixed', autoIndex: true }];
  api.indexProgress = async () => [];
  const calls = [];
  api.indexStart = async (targets) => calls.push(targets);
  for (const backup of ['config.invalid-1.json.bak', null]) {
    state.info = { configRecovery: { backup } };
    await createVolumesView().autoIndex();
    assert.equal(state.volumes.length, 1);
    assert.equal(calls.length, 0);
  }
  state.info = { configRecovery: null };
  state.config.autoIndex = { 'c:\\': false };
  await createVolumesView().autoIndex();
  assert.equal(calls.length, 0);
  state.config.autoIndex = {};
  await createVolumesView().autoIndex();
  assert.deepEqual(calls, [['C:\\']]);
});

test('only successful confirmation resumes indexing on the next launch', async () => {
  const { readFile } = await import('node:fs/promises');
  const { setLanguage } = await import('../../src/i18n.js');
  globalThis.fetch = async url => ({ ok: true, json: async () => JSON.parse(await readFile(url, 'utf8')) });
  await setLanguage('en');
  const elements = new Map();
  const handlers = {};
  const element = (id) => {
    if (!elements.has(id)) elements.set(id, {
      addEventListener: (event, handler) => { handlers[event] = handler; },
      querySelectorAll: () => [], children: [],
    });
    return elements.get(id);
  };
  globalThis.document = { getElementById: element, activeElement: { closest: () => null } };
  state.info = { configRecovery: null };
  state.config.autoIndex = {};
  state.config.autoIndexPaused = true;
  const calls = [];
  api.volumesList = async () => [{ root: 'C:\\', ready: true, driveKind: 'fixed', autoIndex: true }];
  api.indexProgress = async () => [];
  api.indexStart = async targets => calls.push(targets);
  const saves = [];
  api.configSave = async (cfg, resume) => { saves.push([cfg.autoIndexPaused, resume]); };
  const view = createVolumesView();
  await view.autoIndex();
  assert.deepEqual(calls, []);
  assert.equal(element('indexPause').hidden, false);
  assert.ok(element('resumeDrives').textContent.includes('C:\\'));
  const closest = () => ({ dataset: { root: 'C:\\' } });
  handlers.change({ target: { matches: () => true, closest, checked: false } });
  assert.ok(!element('resumeDrives').textContent.includes('C:\\'));
  const { saveConfig, on } = await import('../../src/state.js');
  await saveConfig({ language: 'en' });
  assert.deepEqual(saves, [[true, false], [true, false]]);
  await handlers.click({ target: { closest: () => ({ dataset: { action: 'index' }, closest }) } });
  assert.deepEqual(calls, [['C:\\']]); // manual indexing still works
  calls.length = 0;
  document.querySelector = () => null;
  on('toast', (await import('../../src/ui.js')).toast);
  api.configSave = async () => { throw { code: 'saveSettingsFailed' }; };
  await element('resumeIndex').onclick();
  assert.equal(element('toast').hidden, false);
  assert.equal(state.config.autoIndexPaused, true);
  assert.equal(element('indexPause').hidden, false);
  api.configSave = async (cfg, resume) => { saves.push([cfg.autoIndexPaused, resume]); };
  await Promise.all([element('resumeIndex').onclick(), saveConfig({ theme: 'dark' })]);
  assert.deepEqual(saves.slice(-2), [[false, true], [false, false]]);
  assert.equal(element('indexPause').hidden, true);
  assert.equal(element('toast').hidden, true);
  assert.equal(state.config.autoIndexPaused, false);
  assert.deepEqual(calls, []);
});
