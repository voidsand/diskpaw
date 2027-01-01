<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/banner-dark.png">
  <img src="docs/assets/banner-light.png" alt="DiskPaw – Windows 文件搜索与磁盘空间分析" width="100%">
</picture>

<p align="center"><strong>搜出文件，一眼看清哪些文件夹最占空间。</strong></p>

<p align="center">
  <a href="https://github.com/voidsand/diskpaw/releases/tag/v0.1.0"><strong>下载 Windows x64 便携版</strong></a> ·
  <a href="docs/USAGE.md">使用说明</a> ·
  <a href="README.md">English</a>
</p>

![搜 ext:mp4，按文件夹看分布，再点进 Coastal Film 看详情](docs/assets/demo-zh.gif)

## 优点

<ul>
  <li><strong>搜完就知道空间花在哪。</strong>搜索结果按文件夹汇总大小，最占空间的排在最前面。点进文件夹就能看树图。</li>
  <li><strong>回收前再核对。</strong>在本地 NTFS 固定盘上，移入回收站前会再核对一次是不是同一个文件。回收失败也不会改成永久删除。</li>
  <li><strong>解压即用。</strong>压缩包约 2.4 MB，免安装，搜索在本机完成。</li>
  <li><strong>中英文界面随时切换。</strong>中文文件名可以用全拼或首字母搜，比如输入 <code>ndbg</code> 就能找到“年度报告”。</li>
  <li><strong>管理员模式约 3.6 秒索引 150 万个文件</strong>，普通权限约 18 秒索引 155 万个。这是<a href="docs/USAGE.md#indexing-test">一台 Windows 11 电脑的实测结果</a>（Core Ultra 9 285K、NVMe SSD），实际用时因电脑而异。</li>
</ul>

## 下载与上手

1. 下载 Windows x64 便携版 ZIP，解压到可写目录。[系统要求和实测范围](docs/USAGE.md#before-first-launch)
2. 双击 `DiskPaw.exe`。默认会索引已就绪的固定盘。如果只想看一个文件夹，请在[首次启动前设置范围](docs/USAGE.md#before-first-launch)。
3. 等索引就绪，搜 `ext:mp4`，点**按文件夹分布**，再点文件夹名看详情。默认显示“磁盘占用”，演示里切换到了“文件大小”。

运行需要 [WebView2](https://developer.microsoft.com/microsoft-edge/webview2/)。本版未签名，Windows 可能提示**未知发布者**。想核对下载的文件，可以在解压前[校验 SHA-256](docs/USAGE.md#verify-the-download)。

## 从搜索结果看空间

**视频主要存在哪儿？** [搜到的 16 个视频](docs/assets/zh.png)一共 7.1 GiB，光是 *Coastal Film* 里的 5 个就占了 3.9 GiB。点进去看树图，配乐和分镜稿也一目了然。

![Coastal Film 文件夹里的 7 个文件，矩形越大，文件越大](docs/assets/space-zh.png)

**除了视频，还有什么？** 切到**按类型**，可以看到 MP4 占这个文件夹的 97%。点扩展名，还能把这类文件单独找出来。

![浅色主题下按类型查看视频、音频和文档的占比](docs/assets/types-zh.png)

## 和同类工具怎么选

最后一列看的是能否把搜到的文件按所在文件夹分组，再按每组总大小排名。“未见说明”仅指下表链接的官方资料。

| 工具 | 适合的场景 | 按所在文件夹汇总排名 |
| --- | --- | --- |
| **DiskPaw** | 搜文件名，找出最占空间的目录，再点进去看树图 | 搜索结果里点**按文件夹分布** |
| [Everything](https://www.voidtools.com/support/everything/searching/) | 按名字或路径搜索，也能用 [ES 命令行](https://www.voidtools.com/support/everything/command_line_interface/) | 未见说明 |
| [WizTree](https://diskanalyzer.com/guide) | 筛选目录树、导出 CSV | 可导出不含子目录的大小，未见上述排名说明 |
| [WinDirStat](https://github.com/windirstat/windirstat/wiki/Search-Filters-and-Duplicates) | 看搜索结果总大小、查重复文件 | 可看当前结果总大小，未见上述排名说明 |
| [SquirrelDisk](https://github.com/adileo/squirreldisk) | 在 Windows、macOS 或 Linux 上看旭日图 | 未见说明 |

DiskPaw 只支持 Windows，每次启动都要重建索引，暂不支持命令行搜索、导出 CSV 或查重。

## 搜索语法速查

| 输入 | 找什么 |
| --- | --- |
| `ext:mp4;mov size:>500MiB` | 大于 500 MiB 的 MP4 或 MOV |
| `"north shore" !draft` | 名字里有完整短语，排除带 draft 的项 |
| `path:Studio dm:7d` | 路径含 Studio、最近 7 天改过的项 |
| `file: alloc:1..2 GiB` | 磁盘占用在 1 到 2 GiB 之间的文件 |

[更多语法和单位规则](docs/SEARCH.md)

## 常见问题

**怎么设置启动时要索引的盘？** 打开左侧栏的**索引管理**，逐个调整“启动时索引”。

**必须用管理员权限吗？** 不用。普通遍历可能跳过无权访问的目录，也可能重复计算硬链接。管理员模式下索引整个 NTFS 盘时可以读取文件表。

**把文件夹移到回收站，只会移走搜到的文件吗？** 不会。移走的是整个文件夹，包括没被索引的内容。操作前请看[回收保护与限制](docs/RECYCLE.md)。

## 隐私说明

搜索在本机完成。日志和诊断报告可能含有路径。WebView2、云盘和外部应用都可能联网。[隐私与权限](docs/PRIVACY.md)

## 未来计划

这些是想探索的方向，暂时没有上线承诺或时间表。欢迎来 [Issues](https://github.com/voidsand/diskpaw/issues) 提建议，或给已有提案投票。

- 保存索引，让下次启动更快
- 上架 WinGet 和 Scoop
- 导出 CSV
- 支持更多界面语言
- 查找重复文件（视需求而定）

## 从源码构建

在 Windows x64 上安装 Node.js 24 或更高版本（含 npm）、Rust 稳定版（MSVC）、带 Windows SDK 的 Visual Studio C++ 构建工具和 WebView2。在仓库根目录运行以下命令。

```powershell
npm run build
```

生成的程序在 `src-tauri/target/release/DiskPaw.exe`。需要便携包和校验文件时，直接运行 `./tools/package.ps1`，脚本会自动构建。

## 参与贡献

[贡献指南](CONTRIBUTING.md) · [新增界面语言](docs/I18N.md) · [私下报告安全问题](SECURITY.md)

## 许可证

[MIT](LICENSE) © DiskPaw contributors。第三方依赖各自保留原许可证。
