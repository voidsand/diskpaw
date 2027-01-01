<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/banner-dark.png">
  <img src="docs/assets/banner-light.png" alt="DiskPaw – File search and disk space analysis for Windows" width="100%">
</picture>

<p align="center"><strong>Find files and see which folders use the most space.</strong></p>

<p align="center">
  <a href="https://github.com/voidsand/diskpaw/releases/tag/v0.1.0"><strong>Download for Windows x64</strong></a> ·
  <a href="docs/USAGE.md">User guide</a> ·
  <a href="README.zh-CN.md">简体中文</a>
</p>

![Search ext:mp4, rank folders by matching file size, then explore Coastal Film](docs/assets/demo-en.gif)

## Why DiskPaw?

<ul>
  <li><strong>See where your matches take up space.</strong> Rank folders by the combined size of the matching files, then click a folder to see its treemap.</li>
  <li><strong>Recycle with a second check.</strong> For eligible files on local NTFS drives, DiskPaw rechecks the file’s identity before requesting a move to the Recycle Bin. It won’t retry as a permanent deletion.</li>
  <li><strong>No installation.</strong> Unzip the 2.4 MB download and run DiskPaw. Searches run on your PC.</li>
  <li><strong>English and Simplified Chinese.</strong> Find Chinese filenames using pinyin or initials. Try <code>ndbg</code> for 年度报告.</li>
  <li><strong>Indexing took about 3.6 seconds for 1.50 million files as administrator</strong> and 18 seconds for 1.55 million with standard access. We <a href="docs/USAGE.md#indexing-test">tested on one Windows 11 PC</a> (Core Ultra 9 285K, NVMe SSD). Your times may vary.</li>
</ul>

## Download and first run

1. Download the Windows x64 ZIP and extract it to a writable folder. [System requirements and test coverage](docs/USAGE.md#before-first-launch)
2. Double-click `DiskPaw.exe`. Ready fixed drives are indexed by default. To start with just one folder, [set the scope before launching](docs/USAGE.md#before-first-launch).
3. Once the index is ready, search `ext:mp4`, choose **By folder** and click a folder. The default is **Size on disk**. Switch to **File size** to match the demo.

Requires [WebView2](https://developer.microsoft.com/microsoft-edge/webview2/). Windows may show **Unknown publisher** because this build is unsigned. You can [check the ZIP’s SHA-256](docs/USAGE.md#verify-the-download) before opening it.

## From results to disk space

**Which folder holds the most video footage?** Five of the 16 [matching files](docs/assets/en.png) are in *Coastal Film*. They account for 3.9 GiB of 7.1 GiB. Click through to see the whole folder, including the soundtrack and storyboard.

![Treemap of all seven files in Coastal Film, with larger files drawn as larger rectangles](docs/assets/space-en.png)

**What else is in there?** Switch to **By type**. MP4 files account for 97% of the folder’s file size. Click an extension to search for that type.

![Dark theme showing the video, audio and document shares in Coastal Film](docs/assets/types-en.png)

## Which tool fits?

Can you rank folders by the total size of the matching files directly inside them? “Not documented” refers to the linked pages.

| Tool | A good fit for | Ranked folder totals |
| --- | --- | --- |
| **DiskPaw** | Going from a filename query to a folder treemap | **By folder** in search results |
| [Everything](https://www.voidtools.com/support/everything/searching/) | Searching by name or path, including via the [ES command line](https://www.voidtools.com/support/everything/command_line_interface/) | Not documented |
| [WizTree](https://diskanalyzer.com/guide) | Filtering a directory tree and exporting CSV | Can export sizes excluding subfolders. Ranking not documented. |
| [WinDirStat](https://github.com/windirstat/windirstat/wiki/Search-Filters-and-Duplicates) | Checking result totals or finding duplicates | Shows totals for displayed results. Ranking not documented. |
| [SquirrelDisk](https://github.com/adileo/squirreldisk) | Exploring a sunburst on Windows, macOS or Linux | Not documented |

DiskPaw is Windows-only and rebuilds its index at launch. It has no search CLI, CSV export or duplicate finder.

## Search cheat sheet

| Query | Finds |
| --- | --- |
| `ext:mp4;mov size:>500MiB` | MP4 or MOV files over 500 MiB |
| `"north shore" !draft` | A phrase, excluding names containing draft |
| `path:Studio dm:7d` | Items modified in the last seven days with Studio in the path |
| `file: alloc:1..2 GiB` | Files using 1–2 GiB on disk |

[More search syntax and units](docs/SEARCH.md)

## FAQ

**How do I change which drives start indexing?** Open **Indexes** in the sidebar. Change **Index on startup** for each drive.

**Do I need administrator rights?** No. Standard scans can skip restricted folders and count hard links more than once. Administrator mode can read the NTFS file table for whole drives.

**Does recycling a folder affect only the matches?** No. It moves the entire folder, including unindexed items. [Recycle Bin limits](docs/RECYCLE.md)

## Privacy

Search runs locally. Logs and diagnostics can contain paths. WebView2, cloud storage and external applications may use the network. [Privacy and permissions](docs/PRIVACY.md)

## Future plans

We’re exploring these ideas. There are no commitments or target dates. [Suggest an idea or vote on an existing issue](https://github.com/voidsand/diskpaw/issues).

- Save indexes for faster startup
- Publish on WinGet and Scoop
- Export results to CSV
- Add more interface languages
- Find duplicate files if there’s enough interest

## Build from source

On Windows x64, install Node.js 24 or later with npm, stable Rust (MSVC), Visual Studio C++ Build Tools with a Windows SDK, and WebView2. Run the following command from the repository root.

```powershell
npm run build
```

This produces `src-tauri/target/release/DiskPaw.exe`. For a portable ZIP and checksum, run `./tools/package.ps1` instead. It includes the build step.

## Contribute

[Contributing](CONTRIBUTING.md) · [Add a language](docs/I18N.md) · [Report a security issue](SECURITY.md)

## License

[MIT](LICENSE) © DiskPaw contributors. Dependencies retain their own licenses.
