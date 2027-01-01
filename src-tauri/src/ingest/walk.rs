//! Standard or non-NTFS traversal using `FindFirstFileExW` and Rayon work stealing.

use crate::error::AppError;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use windows_sys::Win32::Foundation::{
    GetLastError, ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_FILES, ERROR_PATH_NOT_FOUND,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW,
    GetCompressedFileSizeW, GetDiskFreeSpaceW, GetVolumePathNameW, FILE_ATTRIBUTE_COMPRESSED,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_ATTRIBUTE_SPARSE_FILE, FIND_FIRST_EX_LARGE_FETCH, INVALID_FILE_SIZE, WIN32_FIND_DATAW,
};

use super::{ScanError, ScanProgress, VolumeScanner};
use crate::engine::volume::{ColdEntry, VolumeIndex, F_CLOUD, F_COMPRESSED, F_DIR, F_LINK};
use crate::platform::{from_wide, wide};

const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
/// 100 ns ticks between 1601-01-01 and 1970-01-01
const EPOCH_DIFF: i64 = 116_444_736_000_000_000;
/// Check cancellation after this many entries.
const CANCEL_EVERY: usize = 256;

/// Never descend into name-surrogate reparse points such as junctions and symlinks.
pub fn is_name_surrogate(tag: u32) -> bool {
    tag & 0x2000_0000 != 0
}

/// Derive entry flags from find attributes and the reparse tag.
pub fn classify(attributes: u32, reparse_tag: u32) -> u8 {
    let mut flags = 0;
    if attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
        flags |= F_DIR;
    }
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 && is_name_surrogate(reparse_tag) {
        flags |= F_LINK;
    }
    let cloud = FILE_ATTRIBUTE_OFFLINE
        | FILE_ATTRIBUTE_RECALL_ON_OPEN
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
    if flags & F_DIR == 0 && attributes & cloud != 0 {
        flags |= F_CLOUD;
    }
    if attributes & (FILE_ATTRIBUTE_COMPRESSED | FILE_ATTRIBUTE_SPARSE_FILE) != 0 {
        flags |= F_COMPRESSED;
    }
    flags
}

fn unix_seconds(high: u32, low: u32) -> i64 {
    let ticks = (i64::from(high) << 32) | i64::from(low);
    (ticks - EPOCH_DIFF).div_euclid(10_000_000)
}

/// Extended-length path to bypass MAX_PATH. Input must be absolute.
pub(crate) fn verbatim(path: &Path) -> PathBuf {
    let raw = path.as_os_str().as_encoded_bytes();
    if raw.starts_with(br"\\?\") {
        return path.to_owned();
    }
    let mut out = OsString::from(r"\\?\");
    if raw.starts_with(br"\\") {
        // UNC：\\server\share -> \\?\UNC\server\share
        out.push("UNC");
        let w = wide(path);
        out.push(from_wide(&w[1..]));
    } else {
        out.push(path);
    }
    out.into()
}

pub(crate) fn cluster_size(root: &Path) -> u64 {
    let wroot = wide(root);
    let mut volume = vec![0u16; wroot.len() + 1];
    let (mut sectors, mut bytes, mut free, mut total) = (0, 0, 0, 0);
    let ok = unsafe {
        GetVolumePathNameW(wroot.as_ptr(), volume.as_mut_ptr(), volume.len() as u32) != 0
            && GetDiskFreeSpaceW(
                volume.as_ptr(),
                &mut sectors,
                &mut bytes,
                &mut free,
                &mut total,
            ) != 0
    };
    match u64::from(sectors) * u64::from(bytes) {
        n if ok && n.is_power_of_two() => n,
        _ => 4096,
    }
}

fn compressed_size(path: &Path) -> Option<u64> {
    let wpath = wide(path);
    let mut high = 0;
    let low = unsafe { GetCompressedFileSizeW(wpath.as_ptr(), &mut high) };
    if low == INVALID_FILE_SIZE && unsafe { GetLastError() } != 0 {
        return None;
    }
    Some((u64::from(high) << 32) | u64::from(low))
}

pub(crate) struct Item {
    pub name: OsString,
    pub flags: u8,
    pub cold: ColdEntry,
}

fn item_from(dir: &Path, name: OsString, data: &WIN32_FIND_DATAW, cluster: u64) -> Item {
    let mut flags = classify(data.dwFileAttributes, data.dwReserved0);
    let mut cold = ColdEntry {
        mtime: unix_seconds(
            data.ftLastWriteTime.dwHighDateTime,
            data.ftLastWriteTime.dwLowDateTime,
        ),
        ..ColdEntry::default()
    };
    if flags & F_DIR != 0 {
        flags &= !F_COMPRESSED;
    } else {
        cold.logical_size = (u64::from(data.nFileSizeHigh) << 32) | u64::from(data.nFileSizeLow);
        if flags & F_CLOUD == 0 {
            let exact = (flags & F_COMPRESSED != 0)
                .then(|| compressed_size(&dir.join(&name)))
                .flatten();
            cold.alloc_size = exact.unwrap_or(cold.logical_size).next_multiple_of(cluster);
        }
    }
    Item { name, flags, cold }
}

/// Query one entry under an extended-length `dir`. `Ok(None)` means absent.
pub(crate) fn stat_item(
    dir: &Path,
    name: &std::ffi::OsStr,
    cluster: u64,
) -> Result<Option<Item>, u32> {
    let path = wide(dir.join(name));
    let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
    let handle = unsafe {
        FindFirstFileExW(
            path.as_ptr(),
            FindExInfoBasic,
            (&raw mut data).cast(),
            FindExSearchNameMatch,
            std::ptr::null(),
            0,
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return match unsafe { GetLastError() } {
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(None),
            code => Err(code),
        };
    }
    unsafe { FindClose(handle) };
    // On-disk spelling may differ in case.
    let actual = from_wide(&data.cFileName);
    Ok(Some(item_from(dir, actual, &data, cluster)))
}

/// Enumerate one extended-length `dir`. `Err` carries a Win32 error code.
pub(crate) fn list_dir(dir: &Path, cluster: u64, cancel: &AtomicBool) -> Result<Vec<Item>, u32> {
    let pattern = wide(dir.join("*"));
    let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
    let handle = unsafe {
        FindFirstFileExW(
            pattern.as_ptr(),
            FindExInfoBasic,
            (&raw mut data).cast(),
            FindExSearchNameMatch,
            std::ptr::null(),
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return match unsafe { GetLastError() } {
            // An empty volume root has no dot entry.
            ERROR_FILE_NOT_FOUND => Ok(Vec::new()),
            code => Err(code),
        };
    }
    let mut items = Vec::new();
    let mut seen = 0usize;
    let result = loop {
        let name = from_wide(&data.cFileName);
        if name != "." && name != ".." {
            items.push(item_from(dir, name, &data, cluster));
        }
        seen += 1;
        if seen.is_multiple_of(CANCEL_EVERY) && cancel.load(Ordering::Relaxed) {
            break Ok(items);
        }
        if unsafe { FindNextFileW(handle, &mut data) } == 0 {
            break match unsafe { GetLastError() } {
                ERROR_NO_MORE_FILES => Ok(items),
                code => Err(code),
            };
        }
    };
    unsafe { FindClose(handle) };
    result
}

struct Walk<'a> {
    index: Mutex<VolumeIndex>,
    cluster: u64,
    cancel: &'a AtomicBool,
    progress: &'a ScanProgress,
}

impl Walk<'_> {
    fn index(&self) -> std::sync::MutexGuard<'_, VolumeIndex> {
        self.index.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Index one directory's children and return subdirectories to visit.
    fn absorb(&self, parent: u32, dir: &Path, items: Vec<Item>) -> Vec<(u32, PathBuf)> {
        let mut children = Vec::new();
        let (mut files, mut dirs, mut bytes) = (0, 0, 0);
        let mut index = self.index();
        for item in items {
            let id = index.push(parent, &item.name, item.flags, item.cold);
            if item.flags & F_DIR == 0 {
                files += 1;
                bytes += item.cold.alloc_size;
            } else {
                dirs += 1;
                if item.flags & F_LINK == 0 {
                    children.push((id, dir.join(&item.name)));
                }
            }
        }
        drop(index);
        self.progress.add(files, dirs, bytes);
        children
    }

    fn visit<'s>(&'s self, scope: &rayon::Scope<'s>, id: u32, dir: PathBuf) {
        if self.cancel.load(Ordering::Relaxed) {
            return;
        }
        match list_dir(&dir, self.cluster, self.cancel) {
            Ok(items) => {
                for (child, path) in self.absorb(id, &dir, items) {
                    scope.spawn(move |scope| self.visit(scope, child, path));
                }
            }
            Err(code) => {
                log::debug!("Directory read failed code={code}");
                let mut index = self.index();
                index.set_denied(id);
                index.unread += 1;
            }
        }
    }
}

pub struct WalkScanner;

impl VolumeScanner for WalkScanner {
    fn scan(
        &self,
        root: &Path,
        cancel: &AtomicBool,
        progress: &ScanProgress,
    ) -> Result<VolumeIndex, ScanError> {
        let start = verbatim(root);
        let cluster = cluster_size(root);
        let items = list_dir(&start, cluster, cancel).map_err(|code| {
            ScanError::Root(AppError::with(
                "readDirectory",
                serde_json::json!({"code":code}),
            ))
        })?;
        let walk = Walk {
            index: Mutex::new(VolumeIndex::new(root.to_owned())),
            cluster,
            cancel,
            progress,
        };
        let top = walk.absorb(0, &start, items);
        // Traversal mostly waits for I/O. Cap the pool at 16 threads.
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get().min(16));
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .map_err(|e| ScanError::Root(AppError::detail("backgroundTask", e)))?;
        pool.scope(|scope| {
            for (id, dir) in top {
                let walk = &walk;
                scope.spawn(move |scope| walk.visit(scope, id, dir));
            }
        });
        if cancel.load(Ordering::Relaxed) {
            return Err(ScanError::Cancelled);
        }
        let mut index = walk.index.into_inner().unwrap_or_else(|e| e.into_inner());
        index.seal();
        Ok(index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TempDir;
    use std::ffi::OsStr;

    fn scan(root: &Path) -> VolumeIndex {
        WalkScanner
            .scan(root, &AtomicBool::new(false), &ScanProgress::default())
            .unwrap()
    }

    fn child(v: &VolumeIndex, parent: u32, name: &str) -> u32 {
        v.children(parent)
            .find(|&c| v.name(c) == OsStr::new(name))
            .unwrap_or_else(|| panic!("Missing {name}"))
    }

    #[test]
    fn scans_tree_with_sizes() {
        let t = TempDir::new("walk-basic");
        let sub = t.path().join("子 目录");
        std::fs::create_dir(&sub).unwrap();
        std::fs::write(sub.join("a.bin"), vec![1u8; 10_000]).unwrap();
        std::fs::write(t.path().join("empty.txt"), b"").unwrap();
        let v = scan(t.path());
        let s = v.dir_stats(0).unwrap();
        assert_eq!(
            (s.subtree_files, s.subtree_dirs, s.subtree_logical),
            (2, 1, 10_000)
        );
        assert!(s.subtree_alloc >= 10_000);
        let file = child(&v, child(&v, 0, "子 目录"), "a.bin");
        assert_eq!(v.path_of(file), sub.join("a.bin"));
        assert!(v.cold(file).mtime > 1_600_000_000);
    }

    #[test]
    fn junction_is_listed_but_not_entered() {
        let t = TempDir::new("walk-junction");
        let target = t.path().join("target");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("inside.txt"), b"x").unwrap();
        let link = t.path().join("junction");
        crate::test_util::create_junction(&link, &target);
        assert!(
            link.join("inside.txt").exists(),
            "Junction should be accessible"
        );
        let v = scan(t.path());
        let j = child(&v, 0, "junction");
        assert_eq!(v.hot(j).flags & (F_DIR | F_LINK), F_DIR | F_LINK);
        assert_eq!(v.children(j).count(), 0);
        assert_eq!(v.dir_stats(0).unwrap().subtree_files, 1);
    }

    #[test]
    fn only_name_surrogates_are_links() {
        let dir = FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT;
        // MOUNT_POINT、SYMLINK
        assert_eq!(classify(dir, 0xA000_0003), F_DIR | F_LINK);
        assert_eq!(classify(dir, 0xA000_000C), F_DIR | F_LINK);
        // Still traverse OneDrive cloud directories, WOF and deduplicated entries.
        for tag in [0x9000_001A, 0x9000_601A, 0x8000_0017, 0x8000_0013] {
            assert_eq!(classify(dir, tag), F_DIR, "{tag:#x}");
        }
        assert_eq!(classify(FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, 0), F_CLOUD);
    }

    #[test]
    fn very_deep_tree() {
        const DEPTH: usize = 2100;
        let t = TempDir::new("walk-deep");
        let mut dirs = vec![verbatim(t.path())];
        for _ in 0..DEPTH {
            let next = dirs.last().unwrap().join("d");
            std::fs::create_dir(&next).unwrap();
            dirs.push(next);
        }
        let leaf = dirs.last().unwrap().join("leaf.txt");
        std::fs::write(&leaf, b"deep").unwrap();
        let v = scan(t.path());
        let s = v.dir_stats(0).unwrap();
        assert_eq!((s.subtree_dirs as usize, s.subtree_logical), (DEPTH, 4));
        // Delete bottom up without relying on recursive removal.
        std::fs::remove_file(&leaf).unwrap();
        for dir in dirs.iter().skip(1).rev() {
            std::fs::remove_dir(dir).unwrap();
        }
    }

    #[test]
    fn cancel_and_missing_root() {
        let t = TempDir::new("walk-cancel");
        let progress = ScanProgress::default();
        let cancelled = WalkScanner.scan(t.path(), &AtomicBool::new(true), &progress);
        assert!(matches!(cancelled, Err(ScanError::Cancelled)));
        let missing = WalkScanner.scan(&t.path().join("nope"), &AtomicBool::new(false), &progress);
        let Err(ScanError::Root(error)) = missing else {
            panic!("expected a read error")
        };
        let json = serde_json::to_value(error).unwrap();
        assert_eq!(json["code"], "readDirectory");
        assert!(json["params"]["code"].is_number());
        assert!(json.get("detail").is_none());
    }

    #[test]
    #[ignore = "Disk benchmark using DISKPAW_BENCH_ROOT (default C:\\). Use --release and --nocapture"]
    fn bench_real_disk() {
        let root = std::env::var("DISKPAW_BENCH_ROOT").unwrap_or_else(|_| r"C:\".into());
        let start = std::time::Instant::now();
        let mut v = scan(Path::new(&root));
        let elapsed = start.elapsed();
        let s = *v.dir_stats(0).unwrap();
        println!(
            "root={root} entries={} files={} dirs={} scan={elapsed:?}",
            v.live_count(),
            s.subtree_files,
            s.subtree_dirs
        );
        println!(
            "logical={} alloc={} memory={} MB ({} B/entry)",
            s.subtree_logical,
            s.subtree_alloc,
            v.memory_bytes() / 1_000_000,
            v.memory_bytes() / v.len()
        );
        let t = std::time::Instant::now();
        v.recompute_all_dir_stats();
        println!("recompute={:?}", t.elapsed());
        for term in ["dll", "readme", "a", "zzzz-none"] {
            let t = std::time::Instant::now();
            let zone = crate::query::qlang::Zone {
                to_utc: &|t| t,
                to_local: &|t| t,
            };
            let q = crate::query::qlang::parse(term, 0, &zone).unwrap();
            let found = crate::query::search(&[&v], &q, &Default::default())
                .hits
                .len();
            println!("search {term:?}: {found} hits in {:?}", t.elapsed());
        }
    }
}
