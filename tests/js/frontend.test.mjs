// Run with node --test tests/js
import assert from 'node:assert/strict';
import test from 'node:test';

import { parentPath } from '../../src/actions.js';
import { highlight, highlightPattern, highlightTerms } from '../../src/highlight.js';
import { latest } from '../../src/ipc.js';
import { esc, joinPath, shortPath } from '../../src/ui.js';
import { hitTest, layout, squarify } from '../../src/views/treemap.js';
import { MAX_HEIGHT, windowFor } from '../../src/vlist.js';

test('HTML escaping still protects special characters after highlighting', () => {
  const nasty = `<script>"x"&'y'</script>`;
  assert.doesNotMatch(esc(nasty), /[<>"']/);
  const html = highlight(nasty, highlightPattern('script x'));
  assert.doesNotMatch(html.replaceAll('<mark>', '').replaceAll('</mark>', ''), /[<>"']/);
});

test('highlight terms ignore exclusions and filters and split at wildcards', () => {
  assert.deepEqual(highlightTerms('report !tmp ext:dll "a b" *.log'), ['report', 'a b', '.log']);
  assert.equal(highlightPattern('ext:dll !x'), null);
  assert.equal(highlight('A.LOG', highlightPattern('a.lo')), '<mark>A.LO</mark>G');
});

test('virtual lists reach both ends and scale oversized scroll ranges', () => {
  const top = windowFor(0, 440, 1000, 44);
  assert.deepEqual([top.first, top.offset, top.height], [0, 0, 44000]);
  const end = windowFor(44000 - 440, 440, 1000, 44);
  assert.equal(end.last, 1000);
  const total = 2_000_000;
  const huge = windowFor(MAX_HEIGHT - 440, 440, total, 44);
  assert.equal(huge.height, MAX_HEIGHT);
  assert.equal(huge.last, total);
  // The final row ends exactly at the viewport bottom.
  const bottom = huge.offset + (total - huge.first) * 44;
  assert.ok(Math.abs(bottom - MAX_HEIGHT) < 1e-3, String(bottom));
});

test('squarify preserves proportions and stays in bounds', () => {
  const sizes = [6, 6, 4, 3, 2, 2, 1];
  const rects = squarify(sizes, 0, 0, 60, 40);
  rects.forEach((r, i) => {
    assert.ok(Math.abs(r.w * r.h - sizes[i] * 100) < 1e-6);
    assert.ok(r.x >= -1e-9 && r.y >= -1e-9 && r.x + r.w <= 60 + 1e-9 && r.y + r.h <= 40 + 1e-9);
    assert.ok(Math.max(r.w / r.h, r.h / r.w) < 3, `narrow rectangle ${r.w}x${r.h}`);
  });
});

test('treemaps draw leaf nodes and hit testing returns leaves', () => {
  const data = { parent: [0, 0, 0, 1, 1], size: [100, 60, 40, 30, 30] };
  const map = layout(data, 100, 100);
  assert.deepEqual([...map.leaves].sort(), [2, 3, 4]);
  for (const i of map.leaves) {
    const r = map.rects[i];
    assert.equal(hitTest(map, r.x + r.w / 2, r.y + r.h / 2), i);
  }
  assert.equal(hitTest(map, -1, 0), -1);
});

test('stale requests are ignored and joined paths preserve the drive root', () => {
  const request = latest();
  const first = request();
  const second = request();
  assert.deepEqual([first(), second()], [false, true]);
  assert.equal(parentPath('C:\\a.txt'), 'C:\\');
  assert.equal(parentPath('C:\\x\\a.txt'), 'C:\\x');
  assert.equal(joinPath('C:\\', 'a'), 'C:\\a');
});

test('shortened paths keep the drive letter and ending', () => {
  assert.equal(shortPath('C:\\a'), 'C:\\a');
  const long = shortPath(`C:\\${'x'.repeat(60)}\\leaf`);
  assert.ok(long.length <= 30 && long.startsWith('C:\\…') && long.endsWith('\\leaf'), long);
  assert.ok([...shortPath(`D:\\${'目录'.repeat(30)}`)].length <= 17);
});
