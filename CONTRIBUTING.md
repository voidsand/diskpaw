# Contributing to DiskPaw

We use AI to help write and review code, and we test changes before each release.

Start with a reproducible example. For search changes, give a small directory tree, a query and the expected matches and byte totals. For translation work, follow the [language guide](docs/I18N.md). Use [private reporting](SECURITY.md) for security problems.

## Local checks

Use Windows x64, stable Rust MSVC with rustfmt and Clippy, Visual Studio C++ Build Tools with a Windows SDK, WebView2 and Node.js 24 or later. The UI is plain ES modules in `src`. Rust commands and platform integration live in `src-tauri/src`.

```powershell
cargo fmt --manifest-path src-tauri/Cargo.toml --all -- --check
cargo clippy --manifest-path src-tauri/Cargo.toml --locked --all-targets -- -D warnings
cargo test --manifest-path src-tauri/Cargo.toml --locked --no-fail-fast
node --test tests/js/*.mjs
node tools/check-locales.mjs
./tools/package.ps1
```

For the executable alone, run `npm run build` at the repository root. This uses the Cargo lockfile, enables the production protocol, remaps build paths and checks the EXE for the original paths. Leave `CARGO_BUILD_TARGET` and `TAURI_CONFIG` unset. A direct Cargo release build can retain local paths and is for local testing only.

The packaging script runs that same build once, adds third-party notices and writes the portable ZIP and SHA-256 file to `dist`. Both Windows workflows use this script. Use a fresh extraction and [disable drive indexing before launch](docs/USAGE.md#before-first-launch) for a folder-only test. Keep development settings outside directories that you clean. The default test run excludes real-drive benchmarks, privileged fixtures and a live recycling test. Do not enable ignored tests as a group.

Keep pull requests focused. Add regression tests and document visible changes. Include only synthetic screenshots, sample names and redacted diagnostics. New dependencies need a license review and an entry in the generated notices. Contributions are under the [MIT license](LICENSE).
