# Changelog

## v0.1.0

First portable release for Windows x64. Tested on Windows 11. Windows 10 is a target but has not been tested.

- Search indexed files by name, path, extension, size and modification date, with pinyin support.
- Group matching files by parent folder and explore a folder by treemap, file type or largest files.
- Use standard folder traversal or optional elevated NTFS indexing, with live updates where available.
- Switch between English and Simplified Chinese and choose a light, dark or system theme.
- Request a confirmed move to the Windows Recycle Bin for eligible local items.

On one Windows 11 PC (Core Ultra 9 285K, NVMe SSD), indexing took about 3.6 seconds for 1.50 million files as administrator and 18 seconds for 1.55 million with standard access. The first figure sums three-run medians for two volumes. The second sums their first scans. Both exclude UI startup. Results vary by PC and workload.
