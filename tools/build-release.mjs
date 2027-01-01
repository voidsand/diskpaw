import { spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const root = fileURLToPath(new URL('../', import.meta.url));
const target = join(root, 'src-tauri', 'target');

// Match portable packaging path remaps. A custom Cargo cache can live outside the home directory.
export function releasePaths(repo, home, cargoHome) {
  const paths = [[home, '/home/build']];
  if (cargoHome) paths.push([resolve(cargoHome), '/cargo']);
  paths.push([resolve(repo), '/src']);
  return paths;
}

export function verifyRelease(bytes, paths) {
  for (const [prefix] of paths) {
    for (const path of [prefix, prefix.replaceAll('\\', '/')]) {
      if (bytes.includes(Buffer.from(path)) || bytes.includes(Buffer.from(path, 'utf16le'))) {
        throw new Error('Local build path in DiskPaw.exe. Do not distribute this file.');
      }
    }
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  if (process.env.CARGO_BUILD_TARGET || process.env.TAURI_CONFIG) {
    throw new Error('Unset CARGO_BUILD_TARGET and TAURI_CONFIG before building a release.');
  }
  const paths = releasePaths(root, homedir(), process.env.CARGO_HOME);
  const env = {
    ...process.env,
    CARGO_TARGET_DIR: target,
    CARGO_ENCODED_RUSTFLAGS: paths.map(([from, to]) => '--remap-path-prefix=' + from + '=' + to).join('\x1f'),
  };
  const build = spawnSync('cargo', ['build', '--release', '--locked', '--manifest-path',
    'src-tauri/Cargo.toml', '--features', 'tauri/custom-protocol'], { cwd: root, env, stdio: 'inherit' });
  if (build.error) throw build.error;
  if (build.status !== 0) process.exit(build.status ?? 1);
  const exe = join(target, 'release', 'DiskPaw.exe');
  verifyRelease(readFileSync(exe), paths);
  console.log('Verified ' + exe);
}
