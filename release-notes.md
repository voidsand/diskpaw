# DiskPaw v0.1.0 – File search and disk space analysis for Windows

Which folders hold the most video footage? Search `ext:mp4` and choose **By folder** to rank folders by the total size of matching files. Click a folder to explore its treemap, or use the magnifier to search inside it. Small items may be grouped under Other.

This first portable release includes English and Simplified Chinese, pinyin search, name and metadata filters, file-type summaries and a largest-files view.

## Indexing on one Windows 11 PC

On a Core Ultra 9 285K PC with a single NVMe SSD, DiskPaw indexed about **1.50 million files in 3.6 seconds** as administrator and **1.55 million in 18 seconds** with standard access. Your times may vary.

Two NTFS volumes were indexed in sequence. The administrator result adds the median of three scans per volume. The standard result adds the first scan of each volume. Both exclude UI startup. The builds used the same indexing code. Administrator mode read the NTFS file table. Standard mode walked directories, which can skip restricted folders or count hard links more than once. Both the Windows change journal and directory notifications tracked file creation, renames and deletions in testing.

## Get started

1. Download `DiskPaw-v0.1.0-windows-x64.zip` and extract it to a writable folder. Windows x64 and the WebView2 Runtime are required.
2. Double-click `DiskPaw.exe`. Ready fixed drives are indexed by default. For a folder-only start, see [the user guide](https://github.com/voidsand/diskpaw/blob/v0.1.0/docs/USAGE.md#before-first-launch) before launching.
3. Adjust future startup choices in **Indexes** in the sidebar. The index is rebuilt each time you start the app. The default is **Size on disk**. Switch to **File size** to match the demo.

This release was tested on Windows 11 x64. Windows 10, network shares and cloud drives remain untested. The executable is unsigned, so Windows may show **Unknown publisher**.

To check the ZIP before opening it, download the matching `.zip.sha256` file and run `Get-FileHash .\DiskPaw-v0.1.0-windows-x64.zip -Algorithm SHA256` in PowerShell. Compare the two hashes. If they differ, do not run the program. This check alone cannot verify the publisher.

## Before recycling

DiskPaw rechecks file identity before asking Windows to recycle eligible items on local fixed NTFS drives. A folder move includes everything inside it, even files outside the search results or index. If a move is unconfirmed, check both the original location and the Windows Recycle Bin before trying again.
