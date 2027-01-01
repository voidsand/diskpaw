import assert from 'node:assert/strict';
import { test } from 'node:test';
import { resolve } from 'node:path';
import { releasePaths, verifyRelease } from '../../tools/build-release.mjs';

test('release rejects source, profile and custom Cargo paths in narrow and wide strings', () => {
  const paths = releasePaths('work tree', 'C:\\Users\\Test User', 'cache');
  assert.deepEqual(paths, [['C:\\Users\\Test User', '/home/build'], [resolve('cache'), '/cargo'], [resolve('work tree'), '/src']]);
  for (const [path] of paths) {
    for (const encoding of ['utf8', 'utf16le']) {
      assert.throws(() => verifyRelease(Buffer.from('x' + path + '\\file.rs', encoding), paths), /Local build path/);
    }
  }
  assert.throws(() => verifyRelease(Buffer.from('C:/Users/Test User/crate'), paths), /Local build path/);
  verifyRelease(Buffer.from('/src/main.rs /home/build/.cargo /cargo/registry'), paths);
});
