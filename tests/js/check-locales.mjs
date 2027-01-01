import test from 'node:test';
import assert from 'node:assert/strict';
import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { spawnSync } from 'node:child_process';
import { LANGUAGES } from '../../src/i18n.js';

test('locale checker rejects invalid catalogs, unproven keys and untranslated UI', (ctx) => {
  const root = dirname(fileURLToPath(new URL('../../package.json', import.meta.url)));
  const cwd = mkdtempSync(join(tmpdir(), 'diskpaw-locale-'));
  ctx.after(() => rmSync(cwd, { recursive: true, force: true }));
  for (const path of ['package.json', 'src', 'src-tauri/src', 'tools']) {
    cpSync(join(root, path), join(cwd, path), { recursive: true });
  }
  const check = () => spawnSync(process.execPath, ['tools/check-locales.mjs'], { cwd, encoding: 'utf8' });
  const initial = check();
  assert.equal(initial.status, 0, initial.stderr);
  // A new locale only needs a catalog and one registry entry.
  const registry = join(cwd, 'src/i18n.js');
  const registered = new Set(LANGUAGES.map(({ code }) => code.toLowerCase()));
  let id = 0;
  while (registered.has(`en-x-test${id}`)) id++;
  const code = `en-x-test${id}`;
  const originalRegistry = readFileSync(registry, 'utf8');
  writeFileSync(registry, originalRegistry.replace(/export const LANGUAGES\s*=\s*\[/,
    `$&\n  { code: '${code}', label: 'Test' },`));
  const sample = JSON.parse(readFileSync(join(cwd, 'src/locales/en.json'), 'utf8'));
  sample.common.cancel = 'Test cancel';
  writeFileSync(join(cwd, `src/locales/${code}.json`), JSON.stringify(sample));
  const added = check();
  assert.equal(added.status, 0, added.stderr);
  assert.ok(added.stdout.split(' · ')[0].split(', ').includes(code));
  const file = join(cwd, 'src/views/search.js');
  const original = readFileSync(file, 'utf8');
  const misses = [];
  for (const probe of [
    "function checkHole(suffix){const title='search.'+suffix;return t(title)} checkHole('notDefined');",
    "t(flag ? 'typo.missing' : 'common.cancel')",
    "summary.textContent='⚠ Error'",
    "const msg='Oops'; summary.textContent=msg",
    "t('search.xMissing')",
    "t('search.'+kind)",
    "summary.textContent='Error'",
    "toast('失败')",
    "summary.textContent=msg ?? 'Waiting'",
    "summary.textContent=msg || 'Waiting'",
    "toast(flag && 'Error')",
    "const fallback='Unavailable'; toast(flag && (msg ?? fallback))",
    "summary.textContent=flag ? 'Ready' : 'Waiting'",
    "summary.textContent=flag ? t('common.cancel') : 'Waiting'",
    "summary.textContent=flag ? 'Ready' : t('common.cancel')",
    "toast('⚠ ' + 'Error')",
    "const suffix='Error'; toast('⚠ ' + suffix)",
    "const msg=flag ? ('⚠ ' + 'Error') : t('common.cancel'); summary.textContent=msg",
  ]) {
    writeFileSync(file, original + '\n' + probe);
    if (check().status !== 1) misses.push(probe);
  }
  writeFileSync(file, original);
  const pack = join(cwd, 'src/locales/zh.json');
  const json = readFileSync(pack, 'utf8');
  for (const mutate of [
    (p) => delete p.common.cancel,
    (p) => p.common.moreX = 'extra',
    (p) => p.actions.fileDetail = '{oops}',
  ]) {
    const p = JSON.parse(json);
    mutate(p);
    writeFileSync(pack, JSON.stringify(p));
    if (check().status !== 1) misses.push(String(mutate));
  }
  assert.deepEqual(misses, []);
});
