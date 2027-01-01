//! Reconcile with current disk state. Events only identify where to look for changes.
//! Reading current values converges even with duplicate, reordered or missing intermediate events.
//!
//! One watcher commits per volume in order. Read disk unlocked and lock only for in-memory updates to one directory.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::RwLock;

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND};

use crate::engine::volume::{fold_into, VolumeIndex, F_DIR, F_HIDDEN_META, F_LINK};
use crate::ingest::walk::{list_dir, stat_item, Item};

/// Above this per-directory threshold, comparing the whole directory costs less than individual lookups.
const BULK: usize = 32;

pub struct Sync<'a> {
    pub volume: &'a RwLock<VolumeIndex>,
    /// Extended-length watch root
    pub root: PathBuf,
    pub cluster: u64,
    pub stop: &'a AtomicBool,
}

/// One change relative to the watch root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Touch(PathBuf),
    /// On creation, removal or unpaired rename, a different subtree may occupy the old path.
    Replace(PathBuf),
    Rename(PathBuf, PathBuf),
}

fn components(rel: &Path) -> Vec<&OsStr> {
    rel.components()
        .filter_map(|c| match c {
            Component::Normal(name) => Some(name),
            _ => None,
        })
        .collect()
}

/// Resolve each component in the index only.
fn lookup(v: &VolumeIndex, names: &[&OsStr]) -> Option<u32> {
    names
        .iter()
        .try_fold(0, |dir, name| v.find_child(dir, name))
}

/// Refresh an existing entry from disk. Return `false` if its type changed.
fn refresh(v: &mut VolumeIndex, id: u32, parent: u32, item: &Item) -> bool {
    let kind = |flags: u8| flags & (F_DIR | F_LINK);
    if kind(v.hot(id).flags) != kind(item.flags) {
        return false;
    }
    if *v.name_bytes(id) != *item.name.as_encoded_bytes() {
        v.move_or_rename(id, parent, &item.name);
    }
    v.update_flags(id, item.flags);
    if *v.cold(id) != item.cold {
        v.update_sizes(id, item.cold);
    }
    true
}

impl Sync<'_> {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, VolumeIndex> {
        self.volume.write().unwrap_or_else(|e| e.into_inner())
    }

    // Even a failed lookup can leave the old FRN suspect. Set the flag only on the first loss of certainty.
    fn path_update(&self) {
        let v = self.read();
        if v.scan_method == crate::engine::volume::ScanMethod::Mft && !v.identity_uncertain {
            let updates = v.updates.clone();
            drop(v);
            let _order = updates.lock().unwrap_or_else(|e| e.into_inner());
            self.write().identity_uncertain = true;
        }
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, VolumeIndex> {
        self.volume.read().unwrap_or_else(|e| e.into_inner())
    }

    /// Reconcile the subtree at `dir` (relative path `rel`) and report whether every read succeeded.
    pub fn reconcile(&self, dir: u32, rel: PathBuf) -> bool {
        self.path_update();
        let updates = self.read().updates.clone();
        let mut stack = vec![(dir, rel)];
        let mut complete = true;
        while let Some((dir, rel)) = stack.pop() {
            if self.stopped() {
                return false;
            }
            let before = *updates.lock().unwrap_or_else(|e| e.into_inner());
            {
                let v = self.read();
                if !v.is_live(dir)
                    || !v.is_dir(dir)
                    || v.hot(dir).flags & F_LINK != 0
                    || (dir != 0 && v.path_of(dir).as_os_str() != v.root.join(&rel).as_os_str())
                {
                    continue;
                }
            }
            if !self.can_list(&rel) {
                continue;
            }
            let listing = list_dir(&self.root.join(&rel), self.cluster, self.stop);
            if self.stopped() {
                return false;
            }
            let mut version = updates.lock().unwrap_or_else(|e| e.into_inner());
            if *version != before {
                stack.push((dir, rel));
                continue;
            }
            *version = version.wrapping_add(1);
            match listing {
                Ok(items) => {
                    for (child, name) in self.apply_listing(dir, items) {
                        stack.push((child, rel.join(name)));
                    }
                }
                Err(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) if dir != 0 => {
                    self.write().delete_entry(dir);
                }
                Err(code) => {
                    log::debug!("Directory read failed during reconciliation code={code}");
                    let mut v = self.write();
                    v.set_denied(dir);
                    v.identity_uncertain |= dir != 0;
                    complete &= dir != 0;
                }
            }
        }
        complete
    }

    /// Return subdirectories still to visit.
    fn apply_listing(&self, dir: u32, items: Vec<Item>) -> Vec<(u32, OsString)> {
        let mut v = self.write();
        if !v.is_live(dir) {
            return Vec::new();
        }
        let mut existing: HashMap<Vec<u8>, Vec<u32>> = HashMap::new();
        // Directory listings omit system metadata found via `$MFT`. Do not treat it as deleted.
        for child in v.children(dir) {
            if v.hot(child).flags & F_HIDDEN_META != 0 {
                continue;
            }
            existing
                .entry(v.lower_name(child).to_vec())
                .or_default()
                .push(child);
        }
        let mut subdirs = Vec::new();
        let mut folded = Vec::new();
        for item in items {
            folded.clear();
            fold_into(item.name.as_encoded_bytes(), &mut folded);
            // Case-sensitive directories can hold names differing only in case.
            let matched = existing.get_mut(&folded).and_then(|ids| {
                let exact = ids
                    .iter()
                    .position(|&id| *v.name_bytes(id) == *item.name.as_encoded_bytes());
                (!ids.is_empty()).then(|| ids.swap_remove(exact.unwrap_or(0)))
            });
            let id = match matched {
                Some(id) if refresh(&mut v, id, dir, &item) => Some(id),
                other => {
                    if let Some(id) = other {
                        v.delete_entry(id);
                    }
                    v.insert_entry(dir, &item.name, item.flags, item.cold)
                }
            };
            if let Some(id) = id {
                if item.flags & (F_DIR | F_LINK) == F_DIR {
                    subdirs.push((id, item.name));
                }
            } else {
                v.identity_uncertain = true;
            }
        }
        for id in existing.into_values().flatten() {
            v.delete_entry(id);
        }
        subdirs
    }

    // A queued event may outlive a directory replaced by a junction. Read current attributes at each level.
    // Stop at missing entries, non-directories or name surrogates and sync only that level. Do not follow the cached path.
    fn boundary(&self, rel: &Path) -> Result<Option<PathBuf>, u32> {
        let mut prefix = PathBuf::new();
        for name in components(rel) {
            let item = stat_item(&self.root.join(&prefix), name, self.cluster)?;
            prefix.push(name);
            if !item.is_some_and(|i| i.flags & (F_DIR | F_LINK) == F_DIR) {
                return Ok(Some(prefix));
            }
        }
        Ok(None)
    }

    fn can_list(&self, rel: &Path) -> bool {
        match self.boundary(rel) {
            Ok(None) => true,
            Ok(Some(path)) => {
                self.touch(&path, false);
                false
            }
            Err(_) => {
                self.write().identity_uncertain = true;
                false
            }
        }
    }

    fn touch(&self, rel: &Path, deep: bool) {
        let updates = self.read().updates.clone();
        while !self.stopped() {
            let before = *updates.lock().unwrap_or_else(|e| e.into_inner());
            let Ok(boundary) = self.boundary(rel.parent().unwrap_or(Path::new(""))) else {
                if deep {
                    self.write().identity_uncertain = true;
                }
                return;
            };
            let names = components(boundary.as_deref().unwrap_or(rel));
            let Some((dir, prefix, name, found)) = self.target(&names) else {
                return;
            };
            let Ok(item) = stat_item(&self.root.join(&prefix), name, self.cluster) else {
                if deep {
                    self.write().identity_uncertain = true;
                }
                return;
            };
            let mut version = updates.lock().unwrap_or_else(|e| e.into_inner());
            if *version != before {
                continue;
            }
            *version = version.wrapping_add(1);
            // In case-sensitive directories, a missing name must not delete a sibling differing only in case.
            let found = found.filter(|&id| {
                let v = self.read();
                v.name_bytes(id) == name.as_encoded_bytes() || item.is_some()
            });
            let Some(item) = item else {
                if let Some(id) = found {
                    self.write().delete_entry(id);
                }
                return;
            };
            let is_tree = item.flags & (F_DIR | F_LINK) == F_DIR;
            let next = {
                let mut v = self.write();
                match found {
                    Some(id) if refresh(&mut v, id, dir, &item) => deep.then_some(id),
                    other => {
                        if let Some(id) = other {
                            v.delete_entry(id);
                        }
                        let Some(id) = v.insert_entry(dir, &item.name, item.flags, item.cold)
                        else {
                            v.identity_uncertain = true;
                            return;
                        };
                        Some(id)
                    }
                }
            };
            drop(version);
            // Even a directory with unchanged name and type may be a replacement. Check its subtree.
            if let Some(id) = next.filter(|_| is_tree) {
                self.reconcile(id, prefix.join(&item.name));
            }
            return;
        }
    }

    // Locate the item to read. Rescan from the first missing ancestor and never descend through links.
    fn target<'a>(&self, names: &[&'a OsStr]) -> Option<(u32, PathBuf, &'a OsStr, Option<u32>)> {
        let v = self.read();
        let mut dir = 0;
        let mut prefix = PathBuf::new();
        for (depth, &name) in names.iter().enumerate() {
            let found = v.find_child(dir, name);
            if let Some(id) = found.filter(|&id| {
                depth + 1 < names.len() && v.hot(id).flags & (F_DIR | F_LINK) == F_DIR
            }) {
                dir = id;
                prefix.push(name);
            } else {
                return Some((dir, prefix, name, found));
            }
        }
        None
    }

    /// Rename or move in place to retain `entry_id`, then reconcile both paths with disk.
    fn rename(&self, from: &Path, to: &Path) {
        let (from, to_names) = (components(from), components(to));
        let Some((name, parent_names)) = to_names.split_last() else {
            return;
        };
        let updates = self.read().updates.clone();
        let mut version = updates.lock().unwrap_or_else(|e| e.into_inner());
        *version = version.wrapping_add(1);
        let mut v = self.write();
        let (Some(id), Some(parent)) = (lookup(&v, &from), lookup(&v, parent_names)) else {
            return;
        };
        // Replacement removes the previous destination. A case-only rename finds the entry itself.
        if let Some(target) = v.find_child(parent, name).filter(|&t| t != id) {
            v.delete_entry(target);
        }
        v.move_or_rename(id, parent, name);
    }

    pub fn apply(&self, changes: &[Change]) {
        if changes.is_empty() {
            return;
        }
        self.path_update();
        let mut touched = Vec::new();
        let mut deep = HashSet::new();
        for change in changes {
            match change {
                Change::Touch(path) => touched.push(path.as_path()),
                Change::Replace(path) => {
                    deep.insert(path.as_path());
                    touched.push(path);
                }
                Change::Rename(from, to) => {
                    self.rename(from, to);
                    // A delayed rename may have moved a reused ID. Verify both endpoint subtrees.
                    deep.extend([from.as_path(), to.as_path()]);
                    touched.push(from);
                    touched.push(to);
                }
            }
        }
        let mut seen = HashSet::new();
        let mut by_dir: HashMap<&Path, Vec<&Path>> = HashMap::new();
        let mut order = Vec::new();
        for path in touched {
            if seen.insert(path) {
                let parent = path.parent().unwrap_or(Path::new(""));
                let group = by_dir.entry(parent).or_default();
                if group.is_empty() {
                    order.push(parent);
                }
                group.push(path);
            }
        }
        // Process shallow paths first. Scanning a new directory makes its nested events no-ops.
        order.sort_by_key(|p| components(p).len());
        for parent in order {
            if self.stopped() {
                return;
            }
            let group = &by_dir[parent];
            let dir = (group.len() > BULK)
                .then(|| lookup(&self.read(), &components(parent)))
                .flatten();
            match dir {
                Some(dir) => self.relist(dir, parent, &deep),
                None => {
                    for path in group {
                        self.touch(path, deep.contains(path));
                    }
                }
            }
        }
    }

    /// Compare one level and fully scan new or potentially replaced subdirectories.
    fn relist(&self, dir: u32, rel: &Path, deep: &HashSet<&Path>) {
        let updates = self.read().updates.clone();
        let before = *updates.lock().unwrap_or_else(|e| e.into_inner());
        if !self.can_list(rel) {
            return;
        }
        let Ok(items) = list_dir(&self.root.join(rel), self.cluster, self.stop) else {
            if !self.reconcile(dir, rel.to_owned()) && !self.stopped() {
                self.write().identity_uncertain = true;
            }
            return;
        };
        if self.stopped() {
            return;
        }
        let mut version = updates.lock().unwrap_or_else(|e| e.into_inner());
        if *version != before || lookup(&self.read(), &components(rel)) != Some(dir) {
            drop(version);
            if !self.reconcile(dir, rel.to_owned()) && !self.stopped() {
                self.write().identity_uncertain = true;
            }
            return;
        }
        *version = version.wrapping_add(1);
        let initial_len = self.read().len() as u32;
        let children = self.apply_listing(dir, items);
        drop(version);
        for (child, name) in children {
            let path = rel.join(name);
            if child >= initial_len || deep.contains(path.as_path()) {
                self.reconcile(child, path);
            }
        }
    }
}
