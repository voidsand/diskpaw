# Moving items to the Recycle Bin · 回收保护与限制

**A folder action includes its entire contents**, even hidden, unindexed or filtered-out items. Review the full path, actual extension and contents in Explorer. Counts and sizes are index estimates. A search filter does not limit a folder operation.

1. Choose **Move to Recycle Bin** from the context menu. Cancel if anything looks unfamiliar. The backend checks the index reference, expected path and file identity. A confirmation is single-use, expires after five minutes and is rechecked before submission.
2. Only eligible items on local fixed NTFS drives can pass identity verification. Index roots, network and removable drives, Recycle Bin contents, reparse-point targets and ambiguous paths are refused. A changed or replaced entry can require a fresh selection.
3. DiskPaw requests recycling through Windows `IFileOperation`. Its pre-delete callback aborts if Windows does not signal recycling. There is no permanent-delete retry. Windows settings, quotas and access rights can prevent the move.
4. DiskPaw checks the Windows completion report, the destination in the same drive’s Recycle Bin and the item’s identity. Creation time and item type alone cannot authorize a move. A directory scan cannot identify a replacement that happened before the first identity check. A rename can also race the Windows operation.
5. Closing the window waits for a submitted operation to return. If the result is partial or unconfirmed, check both the original location and the Recycle Bin before retrying. Restore there if available. There is no in-app undo or guarantee of recovery. Rebuild an out-of-sync index before relying on its totals.

## 操作前后

**移走文件夹会连里面的所有内容一起移走**，包括搜索没命中、没有索引或隐藏的项目。请先到资源管理器核对完整路径、真实扩展名和内容，别只看确认框里的数量和大小。

右键选择移入回收站后还需确认。程序检查索引引用、路径和文件身份，确认只用一次，五分钟后过期，提交前还会复核。文件被替换或移动后请重新选择。

仅限能核实身份的本地固定 NTFS 盘项目。索引根、移动盘、网络盘、回收站内的项目、重解析点和有歧义的路径会被拒绝。Windows 未标记可回收时，程序会在删除前中止，不会改走永久删除。回收站设置、配额和权限都可能让操作失败。

仅凭创建时间和类型不能执行回收。普通目录遍历无法识别首次核对身份之前的同名替换。核对后到 Windows 实际移动之间，文件也可能被改名。

程序还会核对 Windows 返回的操作结果、同一盘上的回收站目标和文件身份。关闭窗口时会等待已提交的操作返回。遇到部分完成、警告或状态不明，请先核对原位置和系统回收站，避免重复操作。恢复请用 Windows 回收站。应用内无法撤销，也不能保证一定能恢复。若提示索引失同步，请先重建。
