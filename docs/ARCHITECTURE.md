# DiskPaw architecture

DiskPaw 0.1.0 is a Windows desktop application. Rust owns the index, query sessions and file operations. A Tauri 2 WebView2 window renders the results with native JavaScript modules. Search and disk analysis read the same in-memory indexes.

## Following a search into a folder

1. [File Search](../src/views/search.js) sends the query, scope, exclusions and sort order through [the IPC wrapper](../src/ipc.js). The [parser](../src-tauri/src/query/qlang.rs) produces predicates for the [query engine](../src-tauri/src/query/mod.rs). See [Search syntax](SEARCH.md) for user-facing examples.
2. The [engine](../src-tauri/src/engine/mod.rs) retains the hit list and issues a session token. Cross-location searches cover at most 32 indexes. A scoped query can address a particular index. The initial response and subsequent slices return at most 500 hits each. The [virtual list](../src/vlist.js) renders a window of rows. The UI requests 100 rows per page, prefetches within 24 rows of a boundary and keeps a 12-page cache, prioritizing visible and selected rows. A search from the type table retains the original extension through filter changes and canceled IME composition.
3. **By folder** requests `search_distribution` with the token and current size mode. The [aggregator](../src-tauri/src/analyze/mod.rs) walks the session hits, including those outside the visible page. It groups eligible files by immediate parent, sums bytes and counts files. Folder hits do not contribute a subtree. The largest 100 parent groups are listed separately and the remainder is combined.
4. The folder button opens [Disk Space](../src/views/analyze.js) with a directory reference. That view includes the whole indexed subtree, so its total can exceed the matching-file total. The adjacent magnifier scopes a search instead. Rust supplies directory pages, type totals, largest files and [treemap geometry](../src-tauri/src/analyze/treemap.rs). The [canvas renderer](../src/views/treemap.js) draws the map.

## Index lifetime and accuracy

- Each indexed root has a [VolumeIndex](../src-tauri/src/engine/volume.rs) with entry metadata, tree links, name buffers and directory statistics. Indexes are rebuilt in memory. The app does not save an index database between sessions.
- Whole-drive indexing can read the [NTFS master file table](../src-tauri/src/ingest/mft/mod.rs) with sufficient privileges. If the volume cannot be opened for this scan, the engine can fall back to [directory traversal](../src-tauri/src/ingest/walk.rs). Individually added folders use traversal. A traversal can miss restricted directories and count hard links more than once.
- File size and allocated size are distinct measures. The selected mode controls the distribution and analysis views. The interface shows the scan method, hard-link handling and unread counts. Search exclusions restrict matches, not the underlying index.
- The engine establishes the change source before scanning. Depending on availability it uses the [USN journal](../src-tauri/src/watch/usn.rs), [directory notifications](../src-tauri/src/watch/rdcw.rs) or no live source. The [watch layer](../src-tauri/src/watch/mod.rs) can reconcile changes or mark a location out of sync. When a volume has no active USN journal, the engine tries directory notifications. With that fallback, changes can affect hard-link totals in either direction. Rebuild to refresh the counts.
- A volume ID, generation and entry ID identify an indexed item. Searches and directory requests validate their references. A stale search or changed generation requires a refresh. A path displayed by the UI alone does not authorize an entry operation.

## Windows integration and local state

[Startup](../src-tauri/src/startup.rs) resolves settings, checks for WebView2 and installs the single-instance handler. The [configuration loader](../src-tauri/src/config.rs) checks existing portable and local settings before choosing a new location. It can pause automatic indexing when settings need recovery. Settings and diagnostic logs can outlive the in-memory index. See [Privacy and permissions](PRIVACY.md).

[Commands](../src-tauri/src/commands.rs) bridge the WebView and Rust. File actions resolve the target against the live index and validate the expected path. Without a readable file ID, menu actions can compare only creation time and item type when available. Opening and revealing use paths, so the item may change after the final check. [Recycling](../src-tauri/src/engine/recycle.rs) also requires an eligible file identity and a single-use confirmation. The [Windows Shell adapter](../src-tauri/src/platform/shell.rs) requests recycling and checks the pre-delete flags. A verified result requires the expected callback sequence and an identity match at the destination on the same drive. The destination user SID must match the process user when available. Otherwise Windows must validate its canonical representation. The result can remain unconfirmed. See [Recycle Bin limits](RECYCLE.md).

## Building

[The Tauri configuration](../src-tauri/tauri.conf.json) embeds the `src` directory with no frontend bundler or development server. Run `npm run build` for the [release build](../tools/build-release.mjs), which enables `tauri/custom-protocol`, remaps local build paths and checks the executable. The [packaging script](../tools/package.ps1) calls this same build and adds third-party license notices. See [Contributing](../CONTRIBUTING.md) for checks.
