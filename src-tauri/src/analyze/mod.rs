//! Directory views, type totals, large files and search distributions all read `VolumeIndex` directly.
//!
//! Count only primary links in byte and file totals. Secondary hard links remain visible.
//! Combine system files and unattributed space (`overhead_alloc`) into one virtual metadata node at the root.

pub mod treemap;

#[cfg(test)]
mod tests;

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};

use serde::{Deserialize, Serialize};

use crate::engine::volume::{VolumeIndex, F_DEAD, F_DIR, F_HARDLINK, F_HIDDEN_META, F_LINK, NONE};

pub const META_NAME: &str = "[System metadata]";
const TOP_EXTENSIONS: usize = 50;
const TOP_DIRS: usize = 100;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SizeMode {
    #[default]
    Allocated,
    Logical,
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DirSort {
    #[default]
    Size,
    Name,
    Mtime,
    /// Files in this subtree
    Files,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Category {
    Video,
    Image,
    Audio,
    Archive,
    DiskImage,
    Program,
    Document,
    Code,
    Other,
}

pub const CATEGORIES: [Category; 9] = [
    Category::Video,
    Category::Image,
    Category::Audio,
    Category::Archive,
    Category::DiskImage,
    Category::Program,
    Category::Document,
    Category::Code,
    Category::Other,
];

/// Lowercase `ext` without the dot.
pub fn category(ext: &[u8]) -> Category {
    use Category::*;
    match ext {
        b"mp4" | b"mkv" | b"avi" | b"mov" | b"wmv" | b"flv" | b"webm" | b"m4v" | b"mpg"
        | b"mpeg" | b"ts" | b"m2ts" => Video,
        b"jpg" | b"jpeg" | b"png" | b"gif" | b"bmp" | b"webp" | b"tif" | b"tiff" | b"heic"
        | b"avif" | b"svg" | b"ico" | b"psd" | b"raw" | b"cr2" | b"nef" | b"dng" => Image,
        b"mp3" | b"flac" | b"wav" | b"aac" | b"m4a" | b"ogg" | b"opus" | b"wma" | b"ape" => Audio,
        b"zip" | b"7z" | b"rar" | b"tar" | b"gz" | b"bz2" | b"xz" | b"zst" | b"cab" | b"tgz"
        | b"jar" | b"nupkg" => Archive,
        b"iso" | b"img" | b"vhd" | b"vhdx" | b"vmdk" | b"vdi" | b"qcow2" | b"wim" | b"esd" => {
            DiskImage
        }
        b"exe" | b"dll" | b"sys" | b"msi" | b"msp" | b"ocx" | b"drv" | b"efi" | b"so" | b"lib"
        | b"a" | b"pdb" | b"obj" | b"o" | b"rlib" | b"rmeta" => Program,
        b"pdf" | b"doc" | b"docx" | b"xls" | b"xlsx" | b"ppt" | b"pptx" | b"txt" | b"md"
        | b"rtf" | b"odt" | b"ods" | b"odp" | b"csv" | b"epub" => Document,
        b"rs" | b"c" | b"h" | b"cpp" | b"hpp" | b"cs" | b"java" | b"py" | b"js" | b"mjs"
        | b"tsx" | b"jsx" | b"go" | b"php" | b"rb" | b"swift" | b"kt" | b"html" | b"css"
        | b"json" | b"xml" | b"yaml" | b"yml" | b"toml" | b"sh" | b"ps1" | b"bat" | b"sql" => Code,
        _ => Other,
    }
}

/// A leading dot alone does not mark an extension, as in `.gitignore`.
pub fn extension(lower_name: &[u8]) -> &[u8] {
    match memchr::memrchr(b'.', lower_name) {
        Some(dot) if dot > 0 => &lower_name[dot + 1..],
        _ => b"",
    }
}

/// Entry size, including the whole subtree for a directory.
pub fn size_of(v: &VolumeIndex, id: u32, mode: SizeMode) -> u64 {
    let (logical, alloc) = match v.dir_stats(id) {
        Some(s) => (s.subtree_logical, s.subtree_alloc),
        None => (v.cold(id).logical_size, v.cold(id).alloc_size),
    };
    match mode {
        SizeMode::Allocated => alloc,
        SizeMode::Logical => logical,
    }
}

fn is_hidden(v: &VolumeIndex, id: u32) -> bool {
    v.hot(id).flags & F_HIDDEN_META != 0
}

/// Root-only system metadata. Overhead contributes allocated bytes only.
pub fn meta_size(v: &VolumeIndex, dir: u32, mode: SizeMode) -> u64 {
    if dir != 0 {
        return 0;
    }
    let files: u64 = v
        .children(0)
        .filter(|&c| is_hidden(v, c))
        .map(|c| size_of(v, c, mode))
        .sum();
    match mode {
        SizeMode::Allocated => files + v.overhead_alloc,
        SizeMode::Logical => files,
    }
}

/// Displayed directory total, including metadata overhead at the root.
pub fn dir_total(v: &VolumeIndex, dir: u32, mode: SizeMode) -> u64 {
    let own = size_of(v, dir, mode);
    match mode {
        SizeMode::Allocated if dir == 0 => own + v.overhead_alloc,
        _ => own,
    }
}

/// Live descendants excluding metadata and `root` itself.
fn walk(v: &VolumeIndex, root: u32, mut f: impl FnMut(u32)) {
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        for child in v.children(dir) {
            if is_hidden(v, child) {
                continue;
            }
            f(child);
            if v.is_dir(child) {
                stack.push(child);
            }
        }
    }
}

/// Only files other than secondary hard links contribute to size totals.
pub(crate) fn counted_file(v: &VolumeIndex, id: u32) -> bool {
    v.hot(id).flags & (F_DIR | F_HARDLINK | F_DEAD) == 0
}

fn display_name(v: &VolumeIndex, id: u32) -> String {
    if id == 0 {
        v.root.to_string_lossy().into_owned()
    } else {
        v.name(id).to_string_lossy().into_owned()
    }
}

// ---------------- Directory view ----------------

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DirItem {
    /// Virtual nodes have no ID and cannot be acted on.
    pub entry_id: Option<u32>,
    pub name: String,
    pub is_dir: bool,
    pub is_link: bool,
    pub denied: bool,
    /// Secondary hard link, excluded from directory totals
    pub hardlink: bool,
    pub size: u64,
    pub files: u64,
    pub dirs: u32,
    pub mtime: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Crumb {
    pub entry_id: u32,
    pub name: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DirView {
    /// From volume root to current directory
    pub crumbs: Vec<Crumb>,
    pub size: u64,
    /// The root has no parent, so use its own `size`.
    pub parent_size: u64,
    pub files: u64,
    pub dirs: u32,
    pub denied: bool,
    pub item_count: usize,
    pub items: Vec<DirItem>,
}

/// `dir` must be a live directory.
pub fn dir_view(
    v: &VolumeIndex,
    dir: u32,
    mode: SizeMode,
    sort: DirSort,
    offset: usize,
    limit: usize,
) -> DirView {
    // `None` denotes a virtual node.
    let mut rows: Vec<Option<u32>> = v
        .children(dir)
        .filter(|&c| !is_hidden(v, c))
        .map(Some)
        .collect();
    let meta = meta_size(v, dir, mode);
    if meta > 0 {
        rows.push(None);
    }
    // Sort secondary hard links as zero to match their contribution.
    let counted_size = |row: Option<u32>| match row {
        Some(id) if v.hot(id).flags & F_HARDLINK != 0 => 0,
        Some(id) => size_of(v, id, mode),
        None => meta,
    };
    let name = |row: Option<u32>| row.map_or(META_NAME.as_bytes(), |id| v.lower_name(id));
    match sort {
        DirSort::Size => rows.sort_unstable_by_key(|&r| (Reverse(counted_size(r)), r)),
        DirSort::Name => rows.sort_unstable_by(|&a, &b| {
            let is_file = |r: Option<u32>| r.is_none_or(|id| !v.is_dir(id));
            (is_file(a), name(a), a).cmp(&(is_file(b), name(b), b))
        }),
        DirSort::Mtime => {
            rows.sort_unstable_by_key(|&r| (Reverse(r.map_or(i64::MIN, |id| v.cold(id).mtime)), r));
        }
        DirSort::Files => rows.sort_unstable_by_key(|&r| {
            let files = r.map_or(0, |id| v.dir_stats(id).map_or(1, |s| s.subtree_files));
            (Reverse(files), r)
        }),
    }

    let items = rows
        .iter()
        .skip(offset)
        .take(limit)
        .map(|&row| match row {
            Some(id) => {
                let flags = v.hot(id).flags;
                let stats = v.dir_stats(id);
                DirItem {
                    entry_id: Some(id),
                    name: display_name(v, id),
                    is_dir: flags & F_DIR != 0,
                    is_link: flags & F_LINK != 0,
                    denied: stats.is_some_and(|s| s.denied),
                    hardlink: flags & F_HARDLINK != 0,
                    size: size_of(v, id, mode),
                    files: stats.map_or(0, |s| s.subtree_files),
                    dirs: stats.map_or(0, |s| s.subtree_dirs),
                    mtime: v.cold(id).mtime,
                }
            }
            None => DirItem {
                entry_id: None,
                name: META_NAME.into(),
                is_dir: false,
                is_link: false,
                denied: false,
                hardlink: false,
                size: meta,
                files: 0,
                dirs: 0,
                mtime: 0,
            },
        })
        .collect();

    let mut crumbs = Vec::new();
    let mut cur = dir;
    while cur != NONE {
        crumbs.push(Crumb {
            entry_id: cur,
            name: display_name(v, cur),
        });
        cur = v.hot(cur).parent;
    }
    crumbs.reverse();

    let stats = v.dir_stats(dir).copied().unwrap_or_default();
    let size = dir_total(v, dir, mode);
    let parent = v.hot(dir).parent;
    DirView {
        crumbs,
        size,
        parent_size: if parent == NONE {
            size
        } else {
            dir_total(v, parent, mode)
        },
        files: stats.subtree_files,
        dirs: stats.subtree_dirs,
        denied: stats.denied,
        item_count: rows.len(),
        items,
    }
}

// ---------------- Type totals ----------------

#[derive(Debug, Serialize)]
pub struct CategoryStat {
    pub category: Category,
    pub size: u64,
    pub files: u64,
}

#[derive(Debug, Serialize)]
pub struct ExtensionStat {
    /// Empty if there is no extension
    pub ext: String,
    pub category: Category,
    pub size: u64,
    pub files: u64,
}

#[derive(Debug, Serialize)]
pub struct TypeBreakdown {
    /// Excludes system metadata
    pub size: u64,
    pub files: u64,
    /// Largest first, omitting empty categories
    pub categories: Vec<CategoryStat>,
    /// Extensions accounting for the most space
    pub extensions: Vec<ExtensionStat>,
}

pub fn types(v: &VolumeIndex, dir: u32, mode: SizeMode) -> TypeBreakdown {
    let mut by_ext: HashMap<&[u8], (u64, u64)> = HashMap::new();
    walk(v, dir, |id| {
        if counted_file(v, id) {
            let slot = by_ext.entry(extension(v.lower_name(id))).or_default();
            slot.0 += size_of(v, id, mode);
            slot.1 += 1;
        }
    });
    let mut totals = [(0u64, 0u64); CATEGORIES.len()];
    let (mut size, mut files) = (0, 0);
    for (&ext, &(bytes, count)) in &by_ext {
        let slot = &mut totals[category(ext) as usize];
        slot.0 += bytes;
        slot.1 += count;
        size += bytes;
        files += count;
    }
    let mut categories: Vec<CategoryStat> = CATEGORIES
        .iter()
        .zip(totals)
        .filter(|(_, (_, files))| *files > 0)
        .map(|(&category, (size, files))| CategoryStat {
            category,
            size,
            files,
        })
        .collect();
    categories.sort_by_key(|c| (Reverse(c.size), c.category as u8));
    let mut ranked: Vec<(&[u8], (u64, u64))> = by_ext.into_iter().collect();
    ranked.sort_unstable_by_key(|&(ext, (size, files))| (Reverse(size), Reverse(files), ext));
    let extensions = ranked
        .into_iter()
        .take(TOP_EXTENSIONS)
        .map(|(ext, (size, files))| ExtensionStat {
            ext: String::from_utf8_lossy(ext).into_owned(),
            category: category(ext),
            size,
            files,
        })
        .collect();
    TypeBreakdown {
        size,
        files,
        categories,
        extensions,
    }
}

// ---------------- Large files ----------------

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LargeFile {
    pub entry_id: u32,
    pub parent_id: u32,
    pub name: String,
    pub parent_path: String,
    pub size: u64,
    pub mtime: i64,
}

/// Track the largest `limit` files in the subtree with a fixed-size min-heap.
pub fn largest(v: &VolumeIndex, dir: u32, mode: SizeMode, limit: usize) -> Vec<LargeFile> {
    let mut heap: BinaryHeap<Reverse<(u64, Reverse<u32>)>> = BinaryHeap::with_capacity(limit + 1);
    walk(v, dir, |id| {
        if !counted_file(v, id) {
            return;
        }
        heap.push(Reverse((size_of(v, id, mode), Reverse(id))));
        if heap.len() > limit {
            heap.pop();
        }
    });
    heap.into_sorted_vec()
        .into_iter()
        .map(|Reverse((size, Reverse(id)))| LargeFile {
            entry_id: id,
            parent_id: v.hot(id).parent,
            name: display_name(v, id),
            parent_path: v.path_of(v.hot(id).parent).to_string_lossy().into_owned(),
            size,
            mtime: v.cold(id).mtime,
        })
        .collect()
}

// ---------------- Search result distribution ----------------

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DirShare {
    pub vol_id: u64,
    pub generation: u64,
    pub entry_id: u32,
    pub path: String,
    pub size: u64,
    pub files: u64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Distribution {
    pub size: u64,
    pub files: u64,
    /// Parent directories accounting for the most space
    pub dirs: Vec<DirShare>,
    /// Combined totals for unlisted directories
    pub other_size: u64,
    pub other_files: u64,
}

/// Group matching files by parent. Each hit is a `(volume_index, entry_id)` pair.
pub fn distribution(
    volumes: &[&VolumeIndex],
    hits: impl Iterator<Item = (usize, u32)>,
    mode: SizeMode,
) -> Distribution {
    let mut by_dir: HashMap<(usize, u32), (u64, u64)> = HashMap::new();
    for (n, id) in hits {
        let v = volumes[n];
        if !counted_file(v, id) || is_hidden(v, id) {
            continue;
        }
        let slot = by_dir.entry((n, v.hot(id).parent)).or_default();
        slot.0 += size_of(v, id, mode);
        slot.1 += 1;
    }
    let size = by_dir.values().map(|d| d.0).sum();
    let files = by_dir.values().map(|d| d.1).sum();
    let mut ranked: Vec<_> = by_dir.into_iter().collect();
    ranked.sort_unstable_by_key(|&(key, (size, files))| (Reverse(size), Reverse(files), key));
    let rest = ranked.split_off(ranked.len().min(TOP_DIRS));
    Distribution {
        size,
        files,
        other_size: rest.iter().map(|d| d.1 .0).sum(),
        other_files: rest.iter().map(|d| d.1 .1).sum(),
        dirs: ranked
            .into_iter()
            .map(|((n, dir), (size, files))| DirShare {
                vol_id: volumes[n].vol_id,
                generation: volumes[n].generation,
                entry_id: dir,
                path: volumes[n].path_of(dir).to_string_lossy().into_owned(),
                size,
                files,
            })
            .collect(),
    }
}
