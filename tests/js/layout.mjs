import assert from 'node:assert/strict';
import test from 'node:test';
import { restorePosition, searchPosition, themeChoice, visibleFilters } from '../../src/layout.js';
import { confirmationBody } from '../../src/ui.js';

test('filter priority is stable across widths and translation lengths', () => {
  assert.equal(visibleFilters(500, [180, 92, 156], 8), 3);
  assert.equal(visibleFilters(500, [280, 100, 190], 8), 2);
  assert.equal(visibleFilters(280, [260, 100, 80], 8), 1);
  assert.equal(visibleFilters(267, [260, 100, 80], 8), 0);
  assert.equal(visibleFilters(268, [260, 100, 80], 8), 1);
});

test('automatic theme clears native override, explicit modes ignore OS changes', () => {
  for (const dark of [true, false]) {
    for (const mode of ['auto', undefined, 'unsupported']) {
      assert.deepEqual(themeChoice(mode, dark), { native: null, page: dark ? 'dark' : 'light' });
    }
    for (const mode of ['dark', 'light']) {
      assert.deepEqual(themeChoice(mode, dark), { native: mode, page: mode });
    }
  }
});

test('return restores both offsets and resolves a replaced action by full path', () => {
  const focus = [];
  const button = (path, action) => ({
    dataset: { action },
    closest: () => ({ dataset: { path } }),
    focus: (options) => focus.push([path, action, options]),
  });
  const list = { scrollTop: 1834, focus: () => focus.push('list') };
  const panel = { scrollTop: 54 };
  const snapshot = searchPosition(list, panel, button('E:\\Docs', 'analyze'));
  list.scrollTop = panel.scrollTop = 0;
  panel.querySelectorAll = () => [
    button('D:\\Docs', 'analyze'), button('E:\\Docs', 'search'), button('E:\\Docs', 'analyze'),
  ];
  restorePosition(snapshot, list, panel);
  assert.deepEqual([list.scrollTop, panel.scrollTop], [1834, 54]);
  assert.deepEqual(focus, [['E:\\Docs', 'analyze', { preventScroll: true }]]);
  panel.querySelectorAll = () => [];
  restorePosition(snapshot, list, panel);
  assert.equal(focus.at(-1), 'list');
});

test('confirmation isolates each literal path from translated details and warning', () => {
  const paths = ['D:\\a b', 'D:\\a  b', 'D:\\\u202eabc&', 'D:\\' + 'x'.repeat(1897)];
  const html = confirmationBody(['total', '1', '2', '3', '4', '<warning>'], paths);
  assert.equal(html.match(/<bdi /g).length, 4);
  paths.forEach((path, i) => assert.ok(html.includes(
    '<bdi dir="ltr">' + path.replace('\u202e', '⟦U+202E⟧').replace('&', '&amp;') + '</bdi>' + (i + 1))));
  assert.ok(html.endsWith('<p>&lt;warning&gt;</p>'));
});
