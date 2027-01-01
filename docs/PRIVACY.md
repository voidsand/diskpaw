# Privacy and permissions · 隐私与权限

## What is indexed

The index holds names, paths and metadata in memory. Ready fixed drives are selected by default. [Limit startup indexing](USAGE.md#before-first-launch) before starting a fresh copy. Search exclusions are filters, not privacy boundaries.

Standard mode walks directories using your permissions. It may skip inaccessible items, estimate allocation or count hard links more than once. Administrator mode is optional. Whole-drive NTFS indexing can use the Master File Table and USN change journal, exposing metadata beyond ordinary folder access. A failed volume open can fall back to traversal. Folder scans use traversal. Directory notifications can provide live updates where available. No indexing service is installed.

## Where data goes

- Existing portable settings take precedence, then local settings. An existing read-only configuration stays in place.
- On a fresh install the preferred location is `data\diskpaw\` beside the executable, otherwise `%LOCALAPPDATA%\io.github.voidsand.diskpaw\`. Settings, recovery copies, rotating logs and separate WebView2 profiles for standard and administrator mode can remain there after exit. Protect the entire folder, including on USB drives.
- **Export diagnostics** saves a text report in `logs` and attempts to reveal it in Explorer. It includes app, Windows and WebView2 versions, elevation state, data path, drive details and up to 200 recent warnings and errors. Logs can contain paths, including recycling requests. Redact before sharing.

## Network access

The app loads packaged translations locally. Its source contains no telemetry, remote search, automatic updater or diagnostic upload. If WebView2 is missing, accepting the prompt opens Microsoft’s download page. WebView2 and Windows may contact their own services. Accessing network or cloud locations and opening files in other applications can also initiate connections. This is a source review, not a guarantee of zero network traffic.

## 中文说明

索引把文件名、路径和属性保存在内存中。默认索引就绪的固定盘，可在[首次启动前调整](USAGE.md#before-first-launch)。排除搜索结果并不会阻止建立索引。

标准模式按当前用户权限遍历目录，可能漏掉无权访问的内容，磁盘占用可能是估算值，硬链接也可能重复计数。以管理员身份重启后，索引整个 NTFS 卷时可读取主文件表和 USN 变更日志，也可能看到普通权限下不可见的文件信息。卷访问失败时可能退回目录遍历。单独索引文件夹走目录遍历，并在可用时通过目录通知跟踪变化。程序不安装索引服务。

程序先找便携配置，再找本地配置。已有配置只读时仍使用原位置。首次使用优先写入程序旁的 `data\diskpaw\`，不可写时回退到 `%LOCALAPPDATA%\io.github.voidsand.diskpaw\`。配置、损坏备份、轮转日志以及分开的普通和管理员 WebView2 数据都可能留在本机或移动盘上。

“导出诊断”把文本报告写入 `logs` 并尝试在资源管理器中定位，内容包括各组件版本、是否提权、数据目录、磁盘信息和最近最多 200 条警告或错误。日志可能含回收操作的完整路径，分享前请脱敏。

从源码看，语言包随程序加载，未发现遥测、远程搜索、自动更新或自动上传报告的逻辑。缺少 WebView2 时，接受提示会打开微软下载页。系统、WebView2、网络目录、云文件及外部应用仍可能联网，未做抓包验证。
