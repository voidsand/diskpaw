//! Compact live entries in memory when tombstones and stale names accumulate. No disk reads.

use std::collections::{HashSet, VecDeque};

use super::volume::VolumeIndex;

const MAX_DEAD: usize = 100_000;
/// Minimum tombstone count for the ratio threshold on small volumes
const MIN_DEAD: usize = 1000;
const MIN_BLANK: usize = 64 * 1024;

pub fn needed(v: &VolumeIndex) -> bool {
    let dead = v.dead_count();
    dead > MAX_DEAD
        || (dead >= MIN_DEAD && dead * 5 > v.len())
        || (v.blank_bytes() >= MIN_BLANK && v.blank_bytes() * 10 > v.lower_buf().len() * 3)
}

/// Return a new index at `generation + 1` and reassign every `entry_id`.
pub fn compacted(old: &VolumeIndex) -> VolumeIndex {
    let mut new = VolumeIndex::new(old.root.clone());
    new.updates = old.updates.clone();
    new.vol_id = old.vol_id;
    new.generation = old.generation + 1;
    new.overhead_alloc = old.overhead_alloc;
    new.scan_method = old.scan_method;
    new.identity_uncertain = old.identity_uncertain;
    new.volume_serial = old.volume_serial;
    new.unread = old.unread;
    let mut ids = vec![u32::MAX; old.len()];
    ids[0] = 0;
    let mut denied = Vec::new();
    let mut queue = VecDeque::from([0u32]);
    while let Some(dir) = queue.pop_front() {
        if old.dir_stats(dir).is_some_and(|s| s.denied) {
            denied.push(ids[dir as usize]);
        }
        for child in old.children(dir) {
            let flags = old.hot(child).flags;
            ids[child as usize] =
                new.push(ids[dir as usize], &old.name(child), flags, *old.cold(child));
            if old.is_dir(child) {
                queue.push_back(child);
            }
        }
    }
    for id in denied {
        new.set_denied(id);
    }
    new.seal();
    if old.has_frns() {
        let pairs: Vec<(u64, u32)> = old
            .frn_pairs()
            .into_iter()
            .map(|(frn, id)| (frn, ids[id as usize]))
            .collect();
        let frns: HashSet<u64> = pairs.iter().map(|p| p.0).collect();
        new.set_frns(pairs);
        // After renumbering, select the primary link by the new lowest ID.
        for frn in frns {
            if new.ids_of(frn).len() > 1 {
                new.recompute_link_primary(frn);
            }
        }
    }
    new
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;
    use crate::engine::volume::{ColdEntry, F_DIR, F_HARDLINK};

    #[test]
    fn keeps_live_entries_stats_and_links() {
        let cold = ColdEntry {
            logical_size: 10,
            alloc_size: 4096,
            mtime: 1,
        };
        let mut v = VolumeIndex::new(r"C:\".into());
        v.seal();
        let dir = v.insert_entry(0, OsStr::new("Dir"), F_DIR, cold).unwrap();
        for i in 0..2000 {
            let id = v
                .insert_entry(dir, OsStr::new(&format!("Gone{i}")), 0, cold)
                .unwrap();
            v.delete_entry(id);
        }
        let a = v.insert_entry(dir, OsStr::new("A.txt"), 0, cold).unwrap();
        v.add_frn(77, a);
        let b = v
            .insert_entry(0, OsStr::new("B.txt"), F_HARDLINK, cold)
            .unwrap();
        v.add_frn(77, b);
        assert!(needed(&v));
        let new = compacted(&v);
        assert!(!needed(&new));
        assert_eq!((new.generation, new.live_count()), (v.generation + 1, 3));
        assert_eq!(new.dir_stats(0).unwrap().subtree_files, 1);
        assert_eq!(new.dir_stats(0).unwrap().subtree_logical, 10);
        let ids = new.ids_of(77);
        assert_eq!(ids.len(), 2);
        // The lowest ID is primary.
        assert_eq!(new.hot(ids[0]).flags & F_HARDLINK, 0);
        assert_ne!(new.hot(ids[1]).flags & F_HARDLINK, 0);
        let names: Vec<String> = ids
            .iter()
            .map(|&id| new.path_of(id).to_string_lossy().into_owned())
            .collect();
        assert!(names.contains(&r"C:\Dir\A.txt".to_string()), "{names:?}");
    }
}
