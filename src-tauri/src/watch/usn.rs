//! USN events identify changed FRNs only. Reconcile each one from its current file record.
//! The order and number of replays of changes during scanning therefore do not affect the outcome.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
#[cfg(test)]
use std::ffi::OsString;
use std::io;
use std::sync::RwLock;
use std::time::Duration;

use super::{Shared, WatchState};
use crate::engine::volume::{VolumeIndex, F_DIR, F_HARDLINK, F_HIDDEN_META};
use crate::ingest::mft::build::FileState;
use crate::ingest::mft::live::{LiveVolume, Position};
use crate::ingest::mft::record::RECORD_MASK;

const ROOT_RECORD: u64 = 5;
const FIRST_USER_RECORD: u64 = 24;
const POLL: Duration = Duration::from_millis(500);
/// Maximum files per batch
const MAX_BATCH: usize = 50_000;
/// Maximum depth for filling in missing parents
const MAX_DEPTH: usize = 256;

/// Journal position captured before scanning.
pub struct Cursor {
    volume: LiveVolume,
    saved: Saved,
}

/// State retained after closing the volume handle.
pub struct Saved {
    letter: u8,
    at: Position,
    retry: Retry,
    /// At least one changed record could not be read
    lost: bool,
}

impl Saved {
    pub fn reopen(self) -> io::Result<Cursor> {
        Ok(Cursor {
            volume: LiveVolume::open(self.letter)?,
            saved: self,
        })
    }
}

impl Cursor {
    pub fn capture(letter: u8) -> io::Result<Self> {
        let volume = LiveVolume::open(letter)?;
        let at = volume.position()?;
        let saved = Saved {
            letter,
            at,
            retry: Retry::default(),
            lost: false,
        };
        Ok(Self { volume, saved })
    }

    pub(super) fn handle(&self) -> isize {
        self.volume.handle()
    }
}

/// Retry unreadable FRNs once in the next batch.
#[derive(Default)]
pub struct Retry(Vec<u64>);

impl Retry {
    /// Include previous failures. Return `true` if any file remains unreadable on retry.
    pub fn process(
        &mut self,
        volume: &RwLock<VolumeIndex>,
        mut frns: Vec<u64>,
        read: impl Fn(u64) -> io::Result<Option<FileState>>,
    ) -> bool {
        let previous: HashSet<u64> = std::mem::take(&mut self.0).into_iter().collect();
        frns.extend(&previous);
        let mut seen = HashSet::new();
        frns.retain(|&f| seen.insert(f));
        let (again, first): (Vec<u64>, Vec<u64>) = sync_files(volume, &frns, read)
            .into_iter()
            .partition(|f| previous.contains(f));
        self.0 = first;
        !again.is_empty()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Parent directory entry in the index.
fn dir_of(v: &VolumeIndex, frn: u64) -> Option<u32> {
    if frn & RECORD_MASK == ROOT_RECORD {
        return Some(0);
    }
    v.ids_of(frn)
        .iter()
        .copied()
        .find(|&id| v.is_live(id) && v.is_dir(id))
}

fn live_ids(v: &VolumeIndex, frn: u64) -> Vec<u32> {
    v.ids_of(frn)
        .iter()
        .copied()
        .filter(|&id| v.is_live(id))
        .collect()
}

/// Align index entries for this FRN with `state`. Return `false` to defer a move if
/// its destination is still in its own subtree. Retry after applying other changes.
fn apply(v: &mut VolumeIndex, frn: u64, state: &FileState) -> bool {
    let mut want: Vec<(u32, &OsStr)> = state
        .links
        .iter()
        .filter_map(|(parent, name)| Some((dir_of(v, *parent)?, name.as_os_str())))
        .collect();
    let mut spare = Vec::new();
    let mut matched = Vec::new();
    for id in live_ids(v, frn) {
        if v.hot(id).flags & F_DIR != state.flags & F_DIR {
            v.delete_entry(id);
            continue;
        }
        let parent = v.hot(id).parent;
        let same = want
            .iter()
            .position(|&(p, n)| p == parent && *v.name_bytes(id) == *n.as_encoded_bytes());
        match same {
            Some(i) => {
                want.swap_remove(i);
                matched.push(id);
            }
            None => spare.push(id),
        }
    }
    let mut done = true;
    // Pair unmatched old and new names to infer renames and moves.
    while let Some(id) = spare.pop() {
        if want.is_empty() {
            v.delete_entry(id);
            continue;
        }
        let parent = v.hot(id).parent;
        let i = want.iter().position(|w| w.0 == parent).unwrap_or(0);
        let (parent, name) = want.swap_remove(i);
        if v.move_or_rename(id, parent, name) {
            matched.push(id);
        } else {
            done = false;
        }
    }
    for id in matched {
        v.update_flags(id, state.flags);
        if *v.cold(id) != state.cold {
            v.update_sizes(id, state.cold);
        }
    }
    for (parent, name) in want {
        let mut flags = state.flags | (v.hot(parent).flags & F_HIDDEN_META);
        if !live_ids(v, frn).is_empty() {
            flags |= F_HARDLINK;
        }
        if let Some(id) = v.insert_entry(parent, name, flags, state.cold) {
            v.add_frn(frn, id);
        }
    }
    if v.ids_of(frn).len() > 1 {
        v.recompute_link_primary(frn);
    }
    done
}

/// Read and apply one batch. Invoke `read` outside all locks to obtain current file state.
pub fn sync_files(
    volume: &RwLock<VolumeIndex>,
    frns: &[u64],
    read: impl Fn(u64) -> io::Result<Option<FileState>>,
) -> Vec<u64> {
    let mut failed = HashSet::new();
    let mut first_error = None;
    let read_index = || volume.read().unwrap_or_else(|e| e.into_inner());
    let updates = read_index().updates.clone();
    let before = *updates.lock().unwrap_or_else(|e| e.into_inner());
    let mut states: HashMap<u64, FileState> = HashMap::new();
    let mut gone = Vec::new();
    let mut seen = HashSet::new();
    let mut queue: Vec<(u64, usize)> = frns.iter().rev().map(|&f| (f, 0)).collect();
    // Read current records and missing parents before locking.
    let mut pending = Vec::new();
    while let Some((frn, depth)) = queue.pop() {
        if frn & RECORD_MASK < FIRST_USER_RECORD || !seen.insert(frn) {
            continue;
        }
        match read(frn) {
            Ok(Some(state)) => {
                if depth < MAX_DEPTH {
                    let index = read_index();
                    for &(parent, _) in &state.links {
                        if dir_of(&index, parent).is_none() {
                            queue.push((parent, depth + 1));
                        }
                    }
                }
                pending.push(frn);
                states.insert(frn, state);
            }
            Ok(None) => gone.push(frn),
            Err(e) => {
                failed.insert(frn);
                first_error.get_or_insert(e);
            }
        }
    }
    // If another commit occurred during I/O, discard stale FRN snapshots and reread via the retry queue.
    let mut version = updates.lock().unwrap_or_else(|e| e.into_inner());
    if *version != before {
        return frns.to_vec();
    }
    *version = version.wrapping_add(1);
    let write = || volume.write().unwrap_or_else(|e| e.into_inner());
    // Leave files with unreadable new parents alone to avoid mistaking moves for removals.
    loop {
        let before = failed.len();
        let index = read_index();
        pending.retain(|&frn| {
            let blocked = states[&frn]
                .links
                .iter()
                .any(|(p, _)| dir_of(&index, *p).is_none() && failed.contains(p));
            if blocked {
                failed.insert(frn);
            }
            !blocked
        });
        if failed.len() == before {
            break;
        }
    }
    // Retry pending parent insertions and blocked moves until no further progress is possible.
    loop {
        let before = pending.len();
        pending.retain(|&frn| {
            let state = &states[&frn];
            let mut v = write();
            let waiting = state
                .links
                .iter()
                .any(|(p, _)| dir_of(&v, *p).is_none() && states.contains_key(p));
            waiting || !apply(&mut v, frn, state)
        });
        if pending.is_empty() || pending.len() == before {
            break;
        }
    }
    for frn in pending {
        apply(&mut write(), frn, &states[&frn]);
    }
    // Delete last so moved descendants have already left their old directories.
    for frn in gone {
        let mut v = write();
        for id in live_ids(&v, frn) {
            v.delete_entry(id);
        }
    }
    if let Some(e) = first_error {
        log::warn!("Failed to read MFT records count={}: {e}", failed.len());
    }
    failed.into_iter().collect()
}

/// Run until stopped. The volume handle is closed on return.
pub(super) fn run(cursor: Cursor, shared: Shared) -> Saved {
    let Cursor { volume, mut saved } = cursor;
    if saved.lost {
        shared.set_state(WatchState::NeedsResync);
    }
    while !shared.stopped() {
        let mut frns = Vec::new();
        let more = loop {
            match volume.read_changes(&mut saved.at, &mut frns) {
                Ok(true) if frns.len() < MAX_BATCH => {}
                Ok(more) => break more,
                Err(e) => {
                    log::warn!("Failed to read USN journal: {e}");
                    shared.request_rebuild();
                    return saved;
                }
            }
        };
        if !frns.is_empty() || !saved.retry.is_empty() {
            let read = |frn| volume.file_state(frn);
            if saved.retry.process(&shared.volume, frns, read) {
                saved.lost = true;
                shared.set_state(WatchState::NeedsResync);
            }
            shared.compact_if_needed();
        }
        if !more {
            std::thread::sleep(POLL);
        }
    }
    saved
}

/// Build current state for tests.
#[cfg(test)]
pub fn state(flags: u8, size: u64, links: &[(u64, &str)]) -> FileState {
    FileState {
        flags,
        cold: crate::engine::volume::ColdEntry {
            logical_size: size,
            alloc_size: size,
            mtime: 0,
        },
        links: links.iter().map(|&(p, n)| (p, OsString::from(n))).collect(),
    }
}
