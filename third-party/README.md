# Portable notices

The package includes DiskPaw's MIT license followed by component references and unmodified notice texts. Run `node tools/notices.mjs notices.txt sources.json` after building to reproduce the notices and a per-file SHA-256 inventory from the locked Windows dependency graph. The generator runs offline. It includes build dependencies conservatively.

## Microsoft.Web.WebView2 1.0.3800.47

The MSVC build of `webview2-com-sys 0.39.1` statically links the x64 loader. Its Rust wrapper has separate MIT terms. The two texts in `Microsoft.Web.WebView2/1.0.3800.47/` come from the root of the [official NuGet package](https://api.nuget.org/v3-flatcontainer/microsoft.web.webview2/1.0.3800.47/microsoft.web.webview2.1.0.3800.47.nupkg). The library below matches the crate's `x64/WebView2LoaderStatic.lib` byte for byte.

| File | SHA-256 |
| --- | --- |
| NuGet package | `56c9f26bdd07916a2d1949fb58a5c7e434dfa1173577dca879206050c4e718db` |
| build/native/x64/WebView2LoaderStatic.lib | `89c6b872783b8f6c3cedbff618adb42082d455c615453ae10cfc753f1e8f25d8` |
| LICENSE.txt | `0af8f1b807512aae39c2ac1aa4d0cae65cabecb6fd554b8439a5162a0d6eca55` |
| NOTICE.txt | `106423785c5b7eba0a8e61d1837f2132e9c828e20ad530f565d981c1df60dd90` |

## Other sources

- `webview2-rs.txt` comes from [the wrapper repository](https://github.com/wravery/webview2-rs/blob/edc2caf886175ccaebe86078c9cfe1ae2a187328/LICENSE). `pinyin-data.txt` credits the [pronunciation dataset](https://github.com/mozillazg/pinyin-data/blob/master/LICENSE).
- The generator reads `regex-syntax 0.8.12/src/unicode_tables/LICENSE-UNICODE` directly from the locked crate for its Unicode tables. It also retains `tracing-core 0.1.37/src/spin/LICENSE`, even though this target uses the standard library.
- `alloc-stdlib` shares the BSD text from `alloc-no-stdlib`. For `selectors` the generator uses the standard MPL 2.0 text included with `nucleo-matcher`.

When changing dependencies, review nested notices and any fixed sources, compare the loader with the new SDK, then update the files, versions and hashes together. An unreviewed nested notice, changed pinned dependency or mismatched text stops packaging.
