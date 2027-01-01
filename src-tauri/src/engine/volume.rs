//! In-memory volume index with hot and cold columns, a bidirectional LCRS tree and live `DirStats`.
//!
//! Invariants:
//! - Entry 0 is the volume root. Each `entry_id` is stable within its `generation`.
//! - Store each lowercase name once in `lower_buf` followed by a NUL. Restore case using
//!   `case_bits`, keeping names with non-ASCII capitals in `exact` when the bitmap cannot restore them.
//! - On removal or rename, overwrite old bytes with `0xFF`, which cannot occur in valid names.
//!   Preserve delimiters so counting them still maps offsets to entries.
//! - Only [`VolumeIndex::contribution`] computes directory totals. It skips secondary hard links.

use std::borrow::Cow;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

use super::pinyin;

pub const NONE: u32 = u32::MAX;
/// Byte used to erase obsolete names
const BLANK: u8 = 0xFF;

pub const F_DIR: u8 = 1 << 0;
pub const F_PY: u8 = 1 << 1;
pub const F_DEAD: u8 = 1 << 2;
pub const F_HARDLINK: u8 = 1 << 3;
pub const F_CLOUD: u8 = 1 << 4;
pub const F_COMPRESSED: u8 = 1 << 5;
pub const F_HIDDEN_META: u8 = 1 << 6;
pub const F_LINK: u8 = 1 << 7;

/// Block size for reverse lookup in the base region
const BLOCK: usize = 4096;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct HotEntry {
    pub name_off: u32,
    pub name_len: u16,
    pub flags: u8,
    _pad: u8,
    pub parent: u32,
    /// Index into `dir_stats` for directories, `NONE` for files
    pub dir_slot: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct TreeLink {
    pub first_child: u32,
    pub next_sibling: u32,
    pub prev_sibling: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct ColdEntry {
    pub logical_size: u64,
    pub alloc_size: u64,
    /// Unix seconds, possibly negative
    pub mtime: i64,
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct DirStats {
    pub subtree_logical: u64,
    pub subtree_alloc: u64,
    pub subtree_files: u64,
    pub subtree_dirs: u32,
    pub own_files: u32,
    pub own_dirs: u32,
    pub denied: bool,
}

/// Contribution of an entry and its subtree to ancestor totals.
#[derive(Clone, Copy, Default)]
struct Contribution {
    logical: u64,
    alloc: u64,
    files: u64,
    dirs: u32,
    own_files: u32,
    own_dirs: u32,
}

/// Base lookup position. Entry `id` contains offset `off`.
/// Defaults to the buffer start (entry 0).
#[derive(Clone, Copy, Default)]
pub struct NameCursor {
    id: u32,
    off: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ScanMethod {
    Walk,
    Mft,
}

pub struct VolumeIndex {
    /// Order watcher and compaction writes independently of the index lock used by searches.
    pub(crate) updates: std::sync::Arc<std::sync::Mutex<u64>>,
    /// Lives alongside the published index. Still describes the previous generation if a rebuild fails.
    pub scan_method: ScanMethod,
    /// Path notifications cannot verify a replaced subtree or confirm the original FRN after MFT fallback.
    pub(crate) identity_uncertain: bool,
    pub volume_serial: Option<u64>,
    /// Unreadable directories or malformed MFT records skipped during the initial scan.
    pub unread: u64,
    pub vol_id: u64,
    pub generation: u64,
    /// Full path to the volume root or selected folder
    pub root: PathBuf,
    hot: Vec<HotEntry>,
    tree: Vec<TreeLink>,
    cold: Vec<ColdEntry>,
    dir_stats: Vec<DirStats>,
    lower_buf: Vec<u8>,
    /// One bit per `lower_buf` byte indicating an original ASCII capital
    case_bits: Vec<u64>,
    /// Original names that the bitmap cannot reconstruct
    exact: HashMap<u32, Box<[u8]>>,
    /// Buffer length at `seal`, separating the base region from later appends
    base_len: usize,
    /// Slot i stores the first base entry `(entry_id, name_off)` starting at or after `i * BLOCK`.
    blocks: Vec<(u32, u32)>,
    /// Appended `(name_off, entry_id)` pairs in increasing offset order
    append_map: Vec<(u32, u32)>,
    sealed: bool,
    dead: u32,
    /// Bytes overwritten in `lower_buf` to erase old names
    blank_bytes: usize,
    /// FRNs inserted after `seal`, each mapped to its complete entry list
    frn_overlay: HashMap<u64, Vec<u32>>,
    /// Space outside file entries, such as directory indexes and attribute lists. `$MFT` only.
    pub overhead_alloc: u64,
    /// Two columns sorted by `(FRN, entry_id)`. `$MFT` only.
    frns: Vec<u64>,
    frn_ids: Vec<u32>,
    /// Map entries with multiple names to FRNs for promotion when the primary link is deleted.
    linked: HashMap<u32, u64>,
}

/// Preserve byte length when lowercasing. Copy invalid bytes and characters whose UTF-8 length would change.
pub fn fold_into(name: &[u8], out: &mut Vec<u8>) {
    let mut utf8 = [0u8; 4];
    for chunk in name.utf8_chunks() {
        for c in chunk.valid().chars() {
            if c.is_ascii() {
                out.push(c.to_ascii_lowercase() as u8);
                continue;
            }
            let mut lower = c.to_lowercase();
            let folded = match (lower.next(), lower.next()) {
                (Some(l), None) if l.len_utf8() == c.len_utf8() => l,
                _ => c,
            };
            out.extend_from_slice(folded.encode_utf8(&mut utf8).as_bytes());
        }
        out.extend_from_slice(chunk.invalid());
    }
}

impl VolumeIndex {
    pub fn new(root: PathBuf) -> Self {
        let mut this = Self {
            updates: Default::default(),
            vol_id: 0,
            generation: 1,
            root,
            hot: Vec::new(),
            tree: Vec::new(),
            cold: Vec::new(),
            dir_stats: Vec::new(),
            lower_buf: Vec::new(),
            case_bits: Vec::new(),
            exact: HashMap::new(),
            base_len: 0,
            blocks: Vec::new(),
            append_map: Vec::new(),
            sealed: false,
            dead: 0,
            blank_bytes: 0,
            frn_overlay: HashMap::new(),
            overhead_alloc: 0,
            scan_method: ScanMethod::Walk,
            identity_uncertain: false,
            volume_serial: None,
            unread: 0,
            frns: Vec::new(),
            frn_ids: Vec::new(),
            linked: HashMap::new(),
        };
        this.append_entry(NONE, OsStr::new(""), F_DIR, ColdEntry::default());
        this
    }

    // ---- Read access ----

    pub fn len(&self) -> usize {
        self.hot.len()
    }

    pub fn is_empty(&self) -> bool {
        self.hot.len() <= 1
    }

    pub fn live_count(&self) -> usize {
        self.hot.len() - self.dead as usize - 1
    }

    pub fn hot(&self, id: u32) -> &HotEntry {
        &self.hot[id as usize]
    }

    pub fn cold(&self, id: u32) -> &ColdEntry {
        &self.cold[id as usize]
    }

    pub fn is_live(&self, id: u32) -> bool {
        self.hot
            .get(id as usize)
            .is_some_and(|h| h.flags & F_DEAD == 0)
    }

    pub fn is_dir(&self, id: u32) -> bool {
        self.hot[id as usize].flags & F_DIR != 0
    }

    pub fn dir_stats(&self, id: u32) -> Option<&DirStats> {
        self.dir_stats.get(self.hot[id as usize].dir_slot as usize)
    }

    pub fn set_denied(&mut self, id: u32) {
        let slot = self.hot[id as usize].dir_slot as usize;
        if let Some(stats) = self.dir_stats.get_mut(slot) {
            stats.denied = true;
        }
    }

    /// Lowercase name as stored in `lower_buf`, empty for a deleted entry.
    pub fn lower_name(&self, id: u32) -> &[u8] {
        let h = &self.hot[id as usize];
        if h.flags & F_DEAD != 0 {
            return &[];
        }
        &self.lower_buf[h.name_off as usize..h.name_off as usize + h.name_len as usize]
    }

    /// Original name (WTF-8 on Windows, possibly with unpaired surrogates), empty for a deleted entry.
    pub fn name_bytes(&self, id: u32) -> Cow<'_, [u8]> {
        let lower = self.lower_name(id);
        if let Some(exact) = self.exact.get(&id) {
            return Cow::Borrowed(exact);
        }
        let start = self.hot[id as usize].name_off as usize;
        let upper = |i: usize| self.case_bits[(start + i) / 64] >> ((start + i) % 64) & 1 != 0;
        if !(0..lower.len()).any(upper) {
            return Cow::Borrowed(lower);
        }
        Cow::Owned(
            lower
                .iter()
                .enumerate()
                .map(|(i, &b)| if upper(i) { b.to_ascii_uppercase() } else { b })
                .collect(),
        )
    }

    pub fn name(&self, id: u32) -> OsString {
        // SAFETY: These bytes exactly match `as_encoded_bytes` of the OsStr originally stored.
        unsafe { OsString::from_encoded_bytes_unchecked(self.name_bytes(id).into_owned()) }
    }

    pub fn path_of(&self, id: u32) -> PathBuf {
        let mut chain = Vec::new();
        let mut cur = id;
        while cur != 0 && cur != NONE {
            chain.push(cur);
            cur = self.hot[cur as usize].parent;
        }
        let mut path = OsString::from(&self.root);
        for &e in chain.iter().rev() {
            if !path.as_encoded_bytes().ends_with(b"\\") {
                path.push("\\");
            }
            path.push(self.name(e));
        }
        path.into()
    }

    pub fn children(&self, id: u32) -> impl Iterator<Item = u32> + '_ {
        let mut next = self.tree[id as usize].first_child;
        std::iter::from_fn(move || {
            (next != NONE).then(|| {
                let current = next;
                next = self.tree[current as usize].next_sibling;
                current
            })
        })
    }

    pub fn lower_buf(&self) -> &[u8] {
        &self.lower_buf
    }

    /// Find the name containing `pos` without checking for removal or rename.
    ///
    /// Count base delimiters forward from `cursor`. Increasing offsets require at most one buffer pass.
    /// Jump to the block table entry when skipping whole blocks or moving `pos` backwards.
    pub fn locate(&self, cursor: &mut NameCursor, pos: usize) -> Option<u32> {
        if pos >= self.base_len {
            let i = self
                .append_map
                .partition_point(|&(off, _)| off as usize <= pos);
            return Some(self.append_map.get(i.checked_sub(1)?)?.1);
        }
        let mut block = pos / BLOCK;
        // A long name spanning blocks can put this block's first entry after pos.
        while self
            .blocks
            .get(block)
            .is_none_or(|&(_, off)| off as usize > pos)
        {
            block = block.checked_sub(1)?;
        }
        let (first, off) = self.blocks[block];
        if pos < cursor.off || (off as usize) > cursor.off {
            *cursor = NameCursor {
                id: first,
                off: off as usize,
            };
        }
        cursor.id += memchr::memchr_iter(0, &self.lower_buf[cursor.off..pos]).count() as u32;
        cursor.off = pos;
        Some(cursor.id)
    }

    /// The entry is still visible and its current name contains `pos`.
    pub fn accepts(&self, id: u32, pos: usize) -> bool {
        let h = &self.hot[id as usize];
        let start = h.name_off as usize;
        h.flags & (F_DEAD | F_HIDDEN_META) == 0
            && (start..start + h.name_len as usize).contains(&pos)
    }

    /// Find the live entry owning an offset in `lower_buf`.
    pub fn entry_at_from(&self, cursor: &mut NameCursor, pos: usize) -> Option<u32> {
        self.locate(cursor, pos).filter(|&id| self.accepts(id, pos))
    }

    /// For individual lookups. Reuse a cursor for batches in increasing offset order.
    pub fn entry_at(&self, pos: usize) -> Option<u32> {
        self.entry_at_from(&mut NameCursor::default(), pos)
    }

    /// Estimate heap space used by the index.
    pub fn memory_bytes(&self) -> usize {
        fn bytes<T>(v: &Vec<T>) -> usize {
            v.capacity() * std::mem::size_of::<T>()
        }
        bytes(&self.hot)
            + bytes(&self.tree)
            + bytes(&self.cold)
            + bytes(&self.dir_stats)
            + bytes(&self.lower_buf)
            + bytes(&self.case_bits)
            + self.exact.values().map(|n| n.len() + 24).sum::<usize>()
            + bytes(&self.blocks)
            + bytes(&self.append_map)
            + bytes(&self.frns)
            + bytes(&self.frn_ids)
            // Hash table: 16 bytes per key-value pair plus one control byte
            + self.linked.capacity() * 17
            + self.frn_overlay.capacity() * 33
            + self.frn_overlay.values().map(|v| v.capacity() * 4).sum::<usize>()
    }

    // ---- Hard links ----

    /// Register every FRN. Entries sharing an FRN are hard links.
    pub fn set_frns(&mut self, mut pairs: Vec<(u64, u32)>) {
        pairs.sort_unstable();
        self.linked = pairs
            .chunk_by(|a, b| a.0 == b.0)
            .filter(|group| group.len() > 1)
            .flatten()
            .map(|&(frn, id)| (id, frn))
            .collect();
        (self.frns, self.frn_ids) = pairs.into_iter().unzip();
    }

    /// All entries for this FRN, including deleted ones, ordered by increasing `entry_id`.
    pub fn ids_of(&self, frn: u64) -> &[u32] {
        if let Some(ids) = self.frn_overlay.get(&frn) {
            return ids;
        }
        let from = self.frns.partition_point(|&f| f < frn);
        let to = self.frns.partition_point(|&f| f <= frn);
        &self.frn_ids[from..to]
    }

    /// Register the FRN of a newly inserted entry.
    pub fn add_frn(&mut self, frn: u64, id: u32) {
        let mut ids = self.ids_of(frn).to_vec();
        ids.push(id);
        ids.sort_unstable();
        if ids.len() > 1 {
            self.linked.extend(ids.iter().map(|&id| (id, frn)));
        }
        self.frn_overlay.insert(frn, ids);
    }

    /// All live `(FRN, entry_id)` pairs.
    pub fn frn_pairs(&self) -> Vec<(u64, u32)> {
        let base = self
            .frns
            .iter()
            .zip(&self.frn_ids)
            .filter(|(frn, _)| !self.frn_overlay.contains_key(frn))
            .map(|(&frn, &id)| (frn, id));
        let added = self
            .frn_overlay
            .iter()
            .flat_map(|(&frn, ids)| ids.iter().map(move |&id| (frn, id)));
        base.chain(added)
            .filter(|&(_, id)| self.is_live(id))
            .collect()
    }

    /// Whether any FRN was recorded, indicating an `$MFT` scan.
    pub fn has_frns(&self) -> bool {
        !self.frns.is_empty() || !self.frn_overlay.is_empty()
    }

    /// Return the FRN if the entry has multiple names.
    pub fn linked_frn(&self, id: u32) -> Option<u64> {
        self.linked.get(&id).copied()
    }

    /// Promote the lowest live `entry_id` for this file and adjust ancestor totals. Idempotent.
    pub fn recompute_link_primary(&mut self, frn: u64) {
        let ids = self.ids_of(frn).to_vec();
        let primary = ids.iter().copied().find(|&id| self.is_live(id));
        for id in ids {
            if !self.is_live(id) {
                continue;
            }
            let secondary = Some(id) != primary;
            if (self.hot[id as usize].flags & F_HARDLINK != 0) == secondary {
                continue;
            }
            self.propagate(id, false);
            self.hot[id as usize].flags ^= F_HARDLINK;
            self.propagate(id, true);
        }
    }

    // ---- Construction ----

    /// Append a name and return its offset, length and whether it contains Han characters.
    fn append_name(&mut self, id: u32, name: &OsStr) -> (u32, u16, bool) {
        let bytes = name.as_encoded_bytes();
        let off = self.lower_buf.len();
        fold_into(bytes, &mut self.lower_buf);
        self.case_bits
            .resize((off + bytes.len() + 1).div_ceil(64), 0);
        let mut exact = false;
        for (i, (&original, &lower)) in bytes.iter().zip(&self.lower_buf[off..]).enumerate() {
            if original == lower {
                continue;
            }
            if original == lower.to_ascii_uppercase() {
                self.case_bits[(off + i) / 64] |= 1 << ((off + i) % 64);
            } else {
                exact = true;
            }
        }
        if exact {
            self.exact.insert(id, bytes.into());
        } else {
            self.exact.remove(&id);
        }
        let hanzi = pinyin::has_hanzi(&self.lower_buf[off..]);
        self.lower_buf.push(0);
        (off as u32, bytes.len() as u16, hanzi)
    }

    fn append_entry(&mut self, parent: u32, name: &OsStr, flags: u8, cold: ColdEntry) -> u32 {
        let id = self.hot.len() as u32;
        let (name_off, name_len, hanzi) = self.append_name(id, name);
        let flags = if hanzi { flags | F_PY } else { flags };
        let dir_slot = if flags & F_DIR != 0 {
            self.dir_stats.push(DirStats::default());
            self.dir_stats.len() as u32 - 1
        } else {
            NONE
        };
        self.hot.push(HotEntry {
            name_off,
            name_len,
            flags,
            _pad: 0,
            parent: NONE,
            dir_slot,
        });
        self.tree.push(TreeLink {
            first_child: NONE,
            next_sibling: NONE,
            prev_sibling: NONE,
        });
        self.cold.push(cold);
        if parent != NONE {
            self.link(id, parent);
        }
        id
    }

    /// Append without updating totals during bulk construction. Call [`seal`](Self::seal) afterwards.
    pub fn push(&mut self, parent: u32, name: &OsStr, flags: u8, cold: ColdEntry) -> u32 {
        debug_assert!(!self.sealed);
        self.append_entry(parent, name, flags, cold)
    }

    /// Finish the bulk build by indexing reverse lookups and computing all `DirStats` bottom up.
    pub fn seal(&mut self) {
        self.base_len = self.lower_buf.len();
        self.blocks.clear();
        for (id, h) in self.hot.iter().enumerate() {
            while self.blocks.len() * BLOCK <= h.name_off as usize {
                self.blocks.push((id as u32, h.name_off));
            }
        }
        self.sealed = true;
        self.recompute_all_dir_stats();
        self.hot.shrink_to_fit();
        self.tree.shrink_to_fit();
        self.cold.shrink_to_fit();
        self.dir_stats.shrink_to_fit();
        self.lower_buf.shrink_to_fit();
        self.case_bits.shrink_to_fit();
        self.exact.shrink_to_fit();
        self.blocks.shrink_to_fit();
    }

    /// Recompute iteratively in postorder without assuming parent and child IDs are ordered.
    pub fn recompute_all_dir_stats(&mut self) {
        for stats in &mut self.dir_stats {
            *stats = DirStats {
                denied: stats.denied,
                ..DirStats::default()
            };
        }
        let mut order = Vec::with_capacity(self.hot.len());
        let mut stack = vec![0u32];
        while let Some(id) = stack.pop() {
            order.push(id);
            stack.extend(self.children(id));
        }
        for &id in order.iter().skip(1).rev() {
            let c = self.contribution(id);
            let parent = self.hot[id as usize].parent;
            self.add_to(parent, c, true);
        }
    }

    // ---- Aggregation ----

    fn contribution(&self, id: u32) -> Contribution {
        let h = &self.hot[id as usize];
        if h.flags & F_DIR != 0 {
            let s = &self.dir_stats[h.dir_slot as usize];
            Contribution {
                logical: s.subtree_logical,
                alloc: s.subtree_alloc,
                files: s.subtree_files,
                dirs: s.subtree_dirs + 1,
                own_files: 0,
                own_dirs: 1,
            }
        } else if h.flags & F_HARDLINK != 0 {
            Contribution::default()
        } else {
            let c = &self.cold[id as usize];
            Contribution {
                logical: c.logical_size,
                alloc: c.alloc_size,
                files: 1,
                dirs: 0,
                own_files: 1,
                own_dirs: 0,
            }
        }
    }

    fn add_to(&mut self, dir: u32, c: Contribution, direct: bool) {
        let stats = &mut self.dir_stats[self.hot[dir as usize].dir_slot as usize];
        stats.subtree_logical += c.logical;
        stats.subtree_alloc += c.alloc;
        stats.subtree_files += c.files;
        stats.subtree_dirs += c.dirs;
        if direct {
            stats.own_files += c.own_files;
            stats.own_dirs += c.own_dirs;
        }
    }

    fn subtract_from(&mut self, dir: u32, c: Contribution, direct: bool) {
        let stats = &mut self.dir_stats[self.hot[dir as usize].dir_slot as usize];
        stats.subtree_logical -= c.logical;
        stats.subtree_alloc -= c.alloc;
        stats.subtree_files -= c.files;
        stats.subtree_dirs -= c.dirs;
        if direct {
            stats.own_files -= c.own_files;
            stats.own_dirs -= c.own_dirs;
        }
    }

    /// Apply the delta to all ancestors.
    fn propagate(&mut self, id: u32, add: bool) {
        let c = self.contribution(id);
        let mut dir = self.hot[id as usize].parent;
        let mut direct = true;
        while dir != NONE {
            if add {
                self.add_to(dir, c, direct);
            } else {
                self.subtract_from(dir, c, direct);
            }
            direct = false;
            dir = self.hot[dir as usize].parent;
        }
    }

    // ---- Tree links ----

    fn link(&mut self, id: u32, parent: u32) {
        let first = self.tree[parent as usize].first_child;
        self.tree[id as usize].next_sibling = first;
        self.tree[id as usize].prev_sibling = NONE;
        if first != NONE {
            self.tree[first as usize].prev_sibling = id;
        }
        self.tree[parent as usize].first_child = id;
        self.hot[id as usize].parent = parent;
    }

    fn unlink(&mut self, id: u32) {
        let TreeLink {
            next_sibling: next,
            prev_sibling: prev,
            ..
        } = self.tree[id as usize];
        if prev != NONE {
            self.tree[prev as usize].next_sibling = next;
        } else {
            let parent = self.hot[id as usize].parent;
            self.tree[parent as usize].first_child = next;
        }
        if next != NONE {
            self.tree[next as usize].prev_sibling = prev;
        }
    }

    // ---- Incremental API after `seal` ----

    /// Only live directories that are not links can take children.
    fn accepts_children(&self, id: u32) -> bool {
        self.is_live(id) && self.hot[id as usize].flags & (F_DIR | F_LINK) == F_DIR
    }

    pub fn insert_entry(
        &mut self,
        parent: u32,
        name: &OsStr,
        flags: u8,
        cold: ColdEntry,
    ) -> Option<u32> {
        debug_assert!(self.sealed);
        if !self.accepts_children(parent) {
            return None;
        }
        let id = self.append_entry(parent, name, flags, cold);
        self.append_map.push((self.hot[id as usize].name_off, id));
        self.propagate(id, true);
        Some(id)
    }

    fn blank_name(&mut self, id: u32) {
        let h = &self.hot[id as usize];
        let start = h.name_off as usize;
        self.blank_bytes += h.name_len as usize;
        self.lower_buf[start..start + h.name_len as usize].fill(BLANK);
    }

    /// Number of tombstones.
    pub fn dead_count(&self) -> usize {
        self.dead as usize
    }

    /// Buffer bytes occupied by obsolete names.
    pub fn blank_bytes(&self) -> usize {
        self.blank_bytes
    }

    /// Prefer an exact child name, then try a case-insensitive match.
    pub fn find_child(&self, parent: u32, name: &OsStr) -> Option<u32> {
        let bytes = name.as_encoded_bytes();
        let mut folded = Vec::with_capacity(bytes.len());
        fold_into(bytes, &mut folded);
        let mut loose = None;
        for child in self.children(parent) {
            if self.lower_name(child) == folded.as_slice() {
                if *self.name_bytes(child) == *bytes {
                    return Some(child);
                }
                loose = Some(child);
            }
        }
        loose
    }

    /// Remove an entry and mark its entire subtree deleted. Never remove the root.
    pub fn delete_entry(&mut self, id: u32) -> bool {
        if id == 0 || !self.is_live(id) {
            return false;
        }
        self.propagate(id, false);
        self.unlink(id);
        let mut stack = vec![id];
        let mut orphaned = Vec::new();
        while let Some(e) = stack.pop() {
            stack.extend(self.children(e));
            self.blank_name(e);
            self.exact.remove(&e);
            self.hot[e as usize].flags |= F_DEAD;
            self.dead += 1;
            orphaned.extend(self.linked.get(&e).copied());
        }
        // Promote a surviving link outside the subtree.
        for frn in orphaned {
            self.recompute_link_primary(frn);
        }
        true
    }

    /// Rename or move without changing `entry_id`. Reject moves into the entry's own subtree.
    pub fn move_or_rename(&mut self, id: u32, new_parent: u32, new_name: &OsStr) -> bool {
        if id == 0 || !self.is_live(id) || !self.accepts_children(new_parent) {
            return false;
        }
        let mut cur = new_parent;
        while cur != NONE {
            if cur == id {
                return false;
            }
            cur = self.hot[cur as usize].parent;
        }
        self.propagate(id, false);
        self.unlink(id);
        if *self.name_bytes(id) != *new_name.as_encoded_bytes() {
            self.blank_name(id);
            let (off, len, hanzi) = self.append_name(id, new_name);
            let h = &mut self.hot[id as usize];
            h.name_off = off;
            h.name_len = len;
            h.flags = if hanzi {
                h.flags | F_PY
            } else {
                h.flags & !F_PY
            };
            self.append_map.push((off, id));
        }
        self.link(id, new_parent);
        self.propagate(id, true);
        true
    }

    /// Update flags that do not affect totals (link, cloud placeholder, compression).
    pub fn update_flags(&mut self, id: u32, flags: u8) {
        const MUTABLE: u8 = F_LINK | F_CLOUD | F_COMPRESSED;
        let h = &mut self.hot[id as usize];
        h.flags = h.flags & !MUTABLE | flags & MUTABLE;
    }

    /// Update file sizes and times. For directories update time only.
    pub fn update_sizes(&mut self, id: u32, cold: ColdEntry) -> bool {
        if !self.is_live(id) {
            return false;
        }
        if self.is_dir(id) {
            self.cold[id as usize].mtime = cold.mtime;
        } else {
            self.propagate(id, false);
            self.cold[id as usize] = cold;
            self.propagate(id, true);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn size(n: u64) -> ColdEntry {
        ColdEntry {
            logical_size: n,
            alloc_size: n.next_multiple_of(4096),
            mtime: 0,
        }
    }

    fn push(v: &mut VolumeIndex, parent: u32, name: &str, flags: u8, n: u64) -> u32 {
        v.push(parent, OsStr::new(name), flags, size(n))
    }

    fn snapshot(v: &VolumeIndex) -> Vec<Option<DirStats>> {
        (0..v.len() as u32)
            .map(|id| v.is_live(id).then(|| v.dir_stats(id).copied()).flatten())
            .collect()
    }

    fn assert_matches_recompute(v: &mut VolumeIndex) {
        let incremental = snapshot(v);
        v.recompute_all_dir_stats();
        assert_eq!(incremental, snapshot(v));
    }

    /// Find entries by name using the same `lower_buf` reverse lookup as search.
    fn find(v: &VolumeIndex, needle: &str) -> Vec<u32> {
        let mut ids: Vec<u32> = memchr::memmem::find_iter(v.lower_buf(), needle.as_bytes())
            .filter_map(|pos| v.entry_at(pos))
            .collect();
        ids.dedup();
        ids
    }

    #[test]
    fn layout_matches_budget() {
        assert_eq!(std::mem::size_of::<HotEntry>(), 16);
        assert_eq!(std::mem::size_of::<TreeLink>(), 12);
        assert_eq!(std::mem::size_of::<ColdEntry>(), 24);
        assert_eq!(std::mem::size_of::<DirStats>(), 40);
    }

    #[test]
    fn builds_stats_and_paths() {
        let mut v = VolumeIndex::new(r"C:\".into());
        let docs = push(&mut v, 0, "Docs", F_DIR, 0);
        let sub = push(&mut v, docs, "子目录", F_DIR, 0);
        let file = push(&mut v, sub, "A.TXT", 0, 10);
        push(&mut v, docs, "b.bin", 0, 5000);
        push(&mut v, docs, "link2", F_HARDLINK, 999);
        v.seal();
        let s = *v.dir_stats(0).unwrap();
        assert_eq!(
            (s.subtree_logical, s.subtree_alloc, s.subtree_files),
            (5010, 4096 + 8192, 2)
        );
        assert_eq!((s.subtree_dirs, s.own_dirs, s.own_files), (2, 1, 0));
        assert_eq!(v.dir_stats(docs).unwrap().own_files, 1);
        assert_eq!(v.path_of(file), PathBuf::from(r"C:\Docs\子目录\A.TXT"));
        assert_eq!(v.path_of(0), PathBuf::from(r"C:\"));
        assert_eq!(find(&v, "a.txt"), [file]);
    }

    #[test]
    fn delete_cascades_and_clears_names() {
        let mut v = VolumeIndex::new(r"C:\".into());
        let dir = push(&mut v, 0, "gone", F_DIR, 0);
        let inner = push(&mut v, dir, "gone-inner", F_DIR, 0);
        let file = push(&mut v, inner, "gone.log", 0, 100);
        let keep = push(&mut v, 0, "keep.log", 0, 1);
        v.seal();
        assert!(v.delete_entry(dir));
        assert!(!v.delete_entry(dir) && !v.delete_entry(0));
        assert!(!v.is_live(inner) && !v.is_live(file));
        assert_eq!(find(&v, "gone"), Vec::<u32>::new());
        assert_eq!(find(&v, ".log"), [keep]);
        assert_eq!(v.live_count(), 1);
        assert_eq!(v.dir_stats(0).unwrap().subtree_logical, 1);
        assert_matches_recompute(&mut v);
    }

    #[test]
    fn rename_and_move_keep_id_and_lookup() {
        let mut v = VolumeIndex::new(r"C:\".into());
        let a = push(&mut v, 0, "a", F_DIR, 0);
        let b = push(&mut v, 0, "b", F_DIR, 0);
        let file = push(&mut v, a, "Original.dat", 0, 7);
        let other = push(&mut v, a, "other.dat", 0, 3);
        v.seal();
        assert!(v.move_or_rename(file, b, OsStr::new("Renamed.dat")));
        assert_eq!(v.path_of(file), PathBuf::from(r"C:\b\Renamed.dat"));
        assert_eq!(find(&v, "original"), Vec::<u32>::new());
        assert_eq!(find(&v, "renamed"), [file]);
        // Renaming leaves lookups for other base entries intact.
        assert_eq!(find(&v, "other"), [other]);
        assert_eq!(v.dir_stats(a).unwrap().subtree_logical, 3);
        assert_eq!(v.dir_stats(b).unwrap().subtree_logical, 7);
        assert!(!v.move_or_rename(a, a, OsStr::new("a")));
        assert_matches_recompute(&mut v);
    }

    /// Reusing a cursor matches fresh block lookups across jumps, backtracking and appended names.
    #[test]
    fn cursor_matches_fresh_lookup() {
        let mut v = VolumeIndex::new(r"C:\".into());
        for i in 0..4000 {
            push(&mut v, 0, &format!("{i}-{}", "y".repeat(i * 7 % 250)), 0, 1);
        }
        v.seal();
        v.delete_entry(5);
        v.move_or_rename(9, 0, OsStr::new("renamed"));
        v.insert_entry(0, OsStr::new("appended"), 0, size(1));
        let end = v.lower_buf().len();
        let ascending = (0..end).step_by(3);
        let sparse = (0..end).step_by(9001);
        let backwards = (0..end).rev().step_by(77);
        let mut cursor = NameCursor::default();
        for pos in ascending.chain(sparse).chain(backwards) {
            assert_eq!(v.entry_at_from(&mut cursor, pos), v.entry_at(pos), "{pos}");
        }
    }

    #[test]
    fn reverse_lookup_across_blocks() {
        let mut v = VolumeIndex::new(r"C:\".into());
        let ids: Vec<u32> = (0..3000)
            .map(|i| {
                push(
                    &mut v,
                    0,
                    &format!("file-{i:05}-{}", "x".repeat(i % 200)),
                    0,
                    1,
                )
            })
            .collect();
        v.seal();
        v.delete_entry(ids[10]);
        for (i, &id) in ids.iter().enumerate() {
            let expected = if i == 10 { vec![] } else { vec![id] };
            assert_eq!(find(&v, &format!("file-{i:05}-")), expected, "{i}");
        }
    }

    /// After random inserts, deletes, updates and moves, incremental totals match a full recomputation.
    #[test]
    fn randomized_mutations_match_recompute() {
        let mut v = VolumeIndex::new(r"C:\".into());
        v.seal();
        let mut seed = 0x2545_F491u64;
        let mut rand = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        for step in 0..4000 {
            let id = rand(v.len()) as u32;
            // Pick only live parent directories so most inserts and moves succeed.
            let dirs: Vec<u32> = (0..v.len() as u32)
                .filter(|&e| v.accepts_children(e))
                .collect();
            let target = dirs[rand(dirs.len())];
            let name = format!("n{step}");
            match rand(10) {
                0..=4 => {
                    let flags = [0, 0, F_DIR, F_HARDLINK][rand(4)];
                    v.insert_entry(target, OsStr::new(&name), flags, size(rand(9999) as u64));
                }
                5 => {
                    v.delete_entry(id);
                }
                6 | 7 => {
                    v.move_or_rename(id, target, OsStr::new(&name));
                }
                _ => {
                    v.update_sizes(id, size(rand(9999) as u64));
                }
            }
            if step % 500 == 499 {
                assert_matches_recompute(&mut v);
            }
        }
        assert!(v.live_count() > 100);
        for id in 1..v.len() as u32 {
            if v.is_live(id) {
                let name = String::from_utf8(v.lower_name(id).to_vec()).unwrap();
                assert!(find(&v, &name).contains(&id), "{name}");
            }
        }
    }

    #[test]
    fn original_names_survive_the_lowercase_storage() {
        use std::os::windows::ffi::OsStringExt;
        let lone_surrogate = OsString::from_wide(&[0x41, 0xD800, 0x62]);
        let names: Vec<OsString> = [
            "README.MD",
            "MiXeD Case.Txt",
            "ÄÖÜ-Straße",
            "İstanbul",
            "中文ABC",
            "ǅ",
        ]
        .iter()
        .map(OsString::from)
        .chain([lone_surrogate])
        .collect();
        let mut v = VolumeIndex::new(r"C:\".into());
        let ids: Vec<u32> = names.iter().map(|n| v.push(0, n, 0, size(1))).collect();
        v.seal();
        for (name, &id) in names.iter().zip(&ids) {
            assert_eq!(&v.name(id), name);
        }
        assert!(v.move_or_rename(ids[2], 0, OsStr::new("plain")));
        assert_eq!(v.name(ids[2]), OsStr::new("plain"));
        assert!(v.move_or_rename(ids[1], 0, OsStr::new("Ünïcode-UP")));
        assert_eq!(v.name(ids[1]), OsStr::new("Ünïcode-UP"));
        assert!(v.delete_entry(ids[0]));
        assert!(v.name(ids[0]).is_empty());
        assert_eq!(v.hot(ids[4]).flags & F_PY, F_PY);
        assert_eq!(v.hot(ids[0]).flags & F_PY, 0);
    }

    #[test]
    fn fold_keeps_length() {
        for name in ["ABC.Txt", "ÄÖÜ İ Σ 中文", "ǅ"] {
            let mut out = Vec::new();
            fold_into(name.as_bytes(), &mut out);
            assert_eq!(out.len(), name.len(), "{name}");
        }
        let mut out = Vec::new();
        fold_into("ÄBC".as_bytes(), &mut out);
        assert_eq!(out, "äbc".as_bytes());
    }
}
