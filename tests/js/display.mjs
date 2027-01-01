import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import test from 'node:test';
import { recyclePrompt, recycleReport } from '../../src/actions.js';
import { setLanguage, t } from '../../src/i18n.js';
import { displayedRef } from '../../src/ipc.js';
import { confirmationBody, confirmDialog, fileNameHtml, rawAttr, toast, visibleText } from '../../src/ui.js';

globalThis.fetch = async (url) => ({ ok: true, json: async () => JSON.parse(await readFile(url, 'utf8')) });

const name = 'abc\u202egpj.exe.mp4';
const path = 'D:\\مجلد  שלום\\' + name;

test('mark direction controls in every output while keeping the actual name for operations', async () => {
  const controls = '\u061c\u200e\u200f\u202a\u202b\u202c\u202d\u202e\u2066\u2067\u2068\u2069';
  assert.equal(visibleText(controls).match(/⟦U\+[0-9A-F]{4}⟧/g).length, controls.length);
  assert.equal(visibleText(path), 'D:\\مجلد  שלום\\abc⟦U+202E⟧gpj.exe.mp4');
  assert.equal(rawAttr(path), path);
  assert.equal(displayedRef({ expectedPath: path }).expectedPath, path);
  assert.match(fileNameHtml(name, false), /abc⟦U\+202E⟧gpj\.exe<\/bdi><span>\.mp4<\/span>/);
  for (const language of ['zh', 'en']) {
    await setLanguage(language);
    const prompt = recyclePrompt([path, 'D:\\.env', 'D:\\folder.jpg'].map((path, i) => ({
      path, preview: { directory: i === 2, files: 1, size: 123 },
    })));
    assert.deepEqual(prompt.extensions, ['.mp4', '', null]);
    assert.equal(prompt.paths[0], path);
    const html = confirmationBody(prompt.lines, prompt.paths, prompt.extensions);
    assert.ok(html.includes(visibleText(path)));
    assert.doesNotMatch(html, /\p{Bidi_Control}/u);
    assert.equal(html.split(t('actions.realExtension')).length, 3);
    assert.match(html, /<bdi dir="ltr">\.mp4<\/bdi>/);
    assert.ok(html.includes(t('analyze.noExtension')));
  }
});

test('cancel is brief, new dialogs clear the prior toast and suppress later overlays', async (ctx) => {
  await setLanguage('en');
  const feedback = recycleReport([{ path: path.repeat(60), status: 'cancelled' }]);
  assert.equal(feedback, t('actions.recycleCancelled'));
  const notice = {};
  let modal, click, focused;
  globalThis.document = {
    getElementById: () => notice,
    querySelector: () => modal,
    body: { children: [], append(el) { modal = el; } },
    createElement: () => ({
      contains: () => false,
      addEventListener(type, fn) { if (type === 'click') click = fn; },
      querySelector: (selector) => ({ focus() { focused = selector; } }),
      remove() { modal = null; },
    }),
  };
  ctx.after(() => { delete globalThis.document; });
  toast(feedback);
  assert.equal(notice.hidden, false);
  const dialog = confirmDialog({ title: 'Test', lines: ['Test'], confirmLabel: 'OK' });
  assert.equal(focused, '[data-answer="no"]');
  assert.equal(notice.hidden, true);
  assert.equal(notice.textContent, '');
  toast(path);
  assert.equal(notice.hidden, true);
  click({ target: { closest: () => ({ dataset: { answer: 'no' } }) } });
  assert.equal(await dialog, false);
});
