# Using DiskPaw · 使用说明

[English home](../README.md) · [中文主页](../README.zh-CN.md) · [Search / 搜索](SEARCH.md)

## Before first launch

DiskPaw targets Windows 10 and 11 x64 with WebView2. This release was tested on Windows 11 x64. Windows 10, real network shares and cloud drives have not been tested. The executable is unsigned.

目标系统为 Windows 10 和 11 x64，需要 WebView2 运行时。本版在 Windows 11 x64 上实测过，尚未在 Windows 10、真实网络共享或云盘上验证。程序未签名。

**Fixed drives start indexing by default.** For a folder-only start in a fresh copy, create `data\diskpaw\config.json` beside the executable (UTF-8 without BOM). Disable each drive letter as below. Then start the app and select **Choose folder**. Unlisted fixed drives use the default. Leave existing settings intact when upgrading.

**默认会自动索引就绪的固定盘。** 如果第一次就只想看一个文件夹，先在新解压目录里建好 `data\diskpaw\config.json`，用无 BOM 的 UTF-8 保存下面的内容。没列出的固定盘会按默认规则启动。升级请保留原配置。

```json
{"autoIndex":{"a:\\":false,"b:\\":false,"c:\\":false,"d:\\":false,"e:\\":false,"f:\\":false,"g:\\":false,"h:\\":false,"i:\\":false,"j:\\":false,"k:\\":false,"l:\\":false,"m:\\":false,"n:\\":false,"o:\\":false,"p:\\":false,"q:\\":false,"r:\\":false,"s:\\":false,"t:\\":false,"u:\\":false,"v:\\":false,"w:\\":false,"x:\\":false,"y:\\":false,"z:\\":false}}
```

## Verify the download

Optional, before opening the ZIP. Download the matching `.zip.sha256` file from the same release and run this command in PowerShell in your download folder.

可选。解压前，从同一发布页下载对应的 `.zip.sha256` 文件，在下载目录打开 PowerShell，运行下面的命令。

```powershell
Get-FileHash .\DiskPaw-v0.1.0-windows-x64.zip -Algorithm SHA256
```

Compare the hash with the one in the checksum file, ignoring letter case. If they differ, do not run the program. A match checks file integrity only. This release is unsigned, so Windows may show **Unknown publisher**.

对照校验文件里的哈希值，大小写不影响结果。如果不一致，请勿运行。校验只能核对文件是否一致，无法确认发布者身份。本版未签名，Windows 可能提示**未知发布者**。

## From search to folder

1. In **Indexes** in the sidebar, review each drive’s **Index on startup** switch. It affects future launches. Choose a folder. In standard mode, you can also drag one into the window. A folder inside an indexed drive is already covered. Use the folder’s context menu to narrow the search. Custom folder indexes last for the session.
2. Press **Ctrl+F**, enter `ext:mp4` and choose **By folder**. Each file contributes to its immediate parent. Up to 100 parents are listed by size, with the rest combined. Folder hits do not add their subtrees. A single search across all locations covers up to 32 ready indexes.
3. Select a folder name to see all indexed items in that folder in **Disk Space**. The default **Size on disk** shows allocated space. The demo uses **File size** for logical lengths. This choice also controls distribution totals. Sorting search results changes row order separately.
4. Select **Back to results** to return. The magnifier on a distribution row scopes the query to that folder and its subfolders. Search exclusions skip directory names during search. They do not prevent indexing or hide items in Disk Space.
5. Check **Indexes** for unread items or missing live updates. Rebuild if the index is out of sync. Removing a folder index keeps its files.

## 从搜索结果看空间

1. 到左侧栏的**索引管理**调整各盘的“启动时索引”，下次启动生效。也可以点“选择文件夹”，标准模式下还能拖入文件夹。单独添加的文件夹只在本次运行期间有效。所在盘已建索引时，直接在结果里右键限定搜索范围即可。
2. 按 **Ctrl+F**，搜 `ext:mp4`，点“按文件夹分布”。只累计命中文件，按直接父目录列出前 100 名，其余合并。跨位置搜索最多覆盖 32 个就绪索引。
3. 点文件夹名查看该文件夹中已索引的全部内容。“空间分析”默认显示“磁盘占用”。切换到演示中的“文件大小”后，分布的统计口径也会跟着变。搜索页的排序单独设置。
4. 点“返回搜索结果”，再用文件夹旁的放大镜在该目录及其子目录里继续搜。排除目录名只影响搜索，不能阻止索引，也不会从空间分析里隐藏文件。
5. 发现结果不全时，先到左侧栏的**索引管理**看是否有无权访问的项、监听异常或失同步提示，必要时重建。移除文件夹索引会保留磁盘上的文件。

## Indexing test

We indexed two NTFS volumes in sequence on one Windows 11 PC with an Intel Core Ultra 9 285K and a single NVMe SSD. The two tests used separate builds with identical indexing code. Times exclude UI startup and vary by PC and workload.

在一台 Windows 11 电脑上（Intel Core Ultra 9 285K），依次索引同一块 NVMe SSD 上的两个 NTFS 分区。两次测试用的程序版本不同，索引引擎代码相同。只计索引耗时，不含界面启动。硬件和后台负载都会影响结果。

| Mode / 权限 | Files / 文件数 | Timing / 计时口径 | Total / 合计 |
| --- | ---: | --- | ---: |
| Administrator / 管理员 | ≈ 1,505,000 | Median of three runs per volume / 每个分区测三次，分别取中位数 | 2.448 + 1.156 = 3.604 s |
| Standard / 普通权限 | ≈ 1,550,000 | First scan of each volume / 各取首次扫描 | 12.824 + 5.611 = 18.435 s |

Administrator mode read the NTFS file table. Standard mode walked directories and could skip restricted folders or count hard links more than once. These differences and background file changes can affect the counts. Both the Windows change journal and directory notifications picked up file creation, renames and deletions. In administrator mode, DiskPaw’s totals included filesystem metadata. The median differences from Windows were about 71 MiB less on one volume (462 GB used) and 4 MiB less on the other (330 GB used).

管理员模式直接读取 NTFS 文件表。普通权限逐层遍历目录，可能跳过无权访问的文件夹，也可能重复统计硬链接。这些差异及后台文件变化都可能影响文件数。Windows 变更日志和目录监听都能跟上本次测试中的新增、改名和删除。管理员模式下，计入文件系统元数据后，两个分区的磁盘占用比 Windows 显示的已用空间（约 462 GB 和 330 GB）分别少约 71 MiB 和 4 MiB，差值取三次中位数。

## Accuracy and file actions · 统计与文件操作

Some NTFS drives have no active Windows change journal (USN). If the USN journal is unavailable, DiskPaw tries to start directory notifications before scanning the NTFS file table. If those are unavailable, the index won’t update live. With directory notifications, changes can make hard-link totals too high or too low. Rebuild the index for a fresh count.

Clicking a linked extension in **By type** searches for the original extension, even when the display marks invisible direction controls.

If the context menu cannot read a file ID, opening, revealing or copying the path checks only the creation time and file or folder type where available, in addition to the index reference and path. A replacement can keep the same creation time. There’s also a brief gap between the final check and Windows opening the path. If prompted, right-click again. [Recycling](RECYCLE.md) requires a verified identity.

有些 NTFS 盘没有启用 Windows 变更日志（USN）。如果 USN 日志不可用，DiskPaw 会在扫描 NTFS 文件表前尝试启动目录监听。如果目录监听也不可用，索引就无法实时更新。使用目录监听时，文件发生变化后，硬链接的统计可能偏大或偏小，重建索引可重新核算。

在“按类型”中点带链接的扩展名，程序会按原始扩展名搜索，即使界面把不可见的方向控制符标了出来。

右键时如果读不到文件 ID，打开、定位或复制路径时，除索引记录和路径外，只核对能读到的创建时间和类型（文件或文件夹）。同名替换的文件可能沿用原创建时间，最后一次核对与 Windows 真正打开文件之间也有短暂间隔。如果提示重试，请重新右键。[移入回收站](RECYCLE.md)仍须核实文件身份。

## Settings and upgrades · 设置与升级

[Settings](assets/settings-en.png) changes language and appearance. If settings recovery pauses indexing, review drive choices and exclusions before confirming resume. A read-only configuration may need write access restored and a restart. Quit the app before upgrading and keep the `data` folder. See [Privacy and permissions](PRIVACY.md).

[设置](assets/settings-zh.png)可切换语言和外观。遇到配置恢复提示，先核对各盘的选择和排除目录，再确认恢复自动索引。配置只读时请检查写权限并重启。升级前退出程序，连同 `data` 一起保留，详见[隐私与权限](PRIVACY.md)。
