# Search syntax · 搜索语法

Use **Ctrl+F**. Combine conditions with spaces. Filters use the same English keywords in both languages. Search works on indexed metadata and names, without full-text content search.

按 **Ctrl+F** 开始。多个条件用空格隔开，需同时满足。切换语言后关键字不变。搜索范围是名字和索引中的属性，不搜文件正文。

| Query | Meaning | 说明 |
| --- | --- | --- |
| `report 2025` | Both terms | 名称同时匹配两词 |
| `"north shore" !draft` | Phrase, exclude draft | 保留空格，排除含 draft 的名称 |
| `*.mp?` | Whole-name wildcard, * for any sequence and ? for one | 通配符匹配整个名称 |
| `ndbg` | Pinyin initials, e.g. 年度报告 | 可用全拼或首字母，部分查询还会补充模糊结果 |
| `path:Media !path:Archive` | Include and exclude path text | 包含、排除路径片段。带 `\` 的普通词也匹配路径 |
| `ext:mp4;mov` | Either extension | 扩展名任选其一，逗号也可用 |
| `file:` / `folder:` | Files / folders only | 二选一，`dir:` 也表示目录 |
| `empty:` | Empty items | 空文件或索引中没有子项的目录 |
| `hardlink:` | Hard links when indexed | 需要索引有硬链接信息 |
| `size:>500MiB` | Logical size above 500 MiB | 文件大小超过 500 MiB |
| `alloc:1..2 GiB` | Allocated size, inclusive | 磁盘占用 1 到 2 GiB，含两端 |
| `dm:7d` / `dm:today` / `dm:yesterday` | Modified in the last week / today / yesterday | 最近七天、今天或昨天修改 |
| `dm:2025-03` / `dm:<2025-04-01` | March / before April | 年月或指定日期之前 |
| `regex:^take[0-9]+\.mp4$` | Case-insensitive name regex | 文件名正则，忽略大小写 |

Use `!` on words and `path:`, not on `ext:` or size filters. For an alternative extension use `ext:jpg;png`. There is no general OR operator. Dates use local time. Relative units are `h`, `d`, `w`, `mo` (30 days) and `y` (365 days).

`!` 可排除词和路径，不能放在 `ext:` 或大小条件前。多个扩展名请写进同一个条件，不支持通用的“或”运算。日期按本地时间计算。相对时间可用小时、天、周、月（30 天）和年（365 天）。

## Units · 单位

Unqualified numbers are bytes. Use a decimal point. KiB, MiB, GiB and TiB use powers of 1024, with optional spaces. `1..2 MiB` applies MiB to both ends. Write `1 KiB..2 MiB` for mixed units. Legacy `size:1kb` also means 1024 bytes. In `size:1 kb`, `kb` is a search term. In `size:1..2mb`, the lower bound is still one byte. Use `size:1 "KiB"` to search for the name token `KiB`.

不带单位按字节算，小数用点。IEC 单位可与数字分开。只有右端写 IEC 单位时，左端沿用它。旧写法 `size:1kb` 也是 1024 字节，但 `size:1 kb` 会把 kb 当搜索词，`size:1..2mb` 的下限仍是 1 字节。要搜名称里的单位词可写 `size:1 "KiB"`。

[Back to the guide · 返回使用说明](USAGE.md)
