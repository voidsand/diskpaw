//! Live updates use the USN journal for `$MFT` volumes and `ReadDirectoryChangesW` otherwise.

pub mod rdcw;
pub mod sync;
pub mod usn;

#[cfg(test)]
mod tests;

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::engine::compact;
use crate::engine::volume::VolumeIndex;

/// Event coalescing window
const BATCH: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
#[repr(u8)]
pub enum WatchState {
    /// Unsupported or failed to start
    Off,
    Usn,
    Directory,
    /// Buffer overflow. Reconcile once activity subsides.
    Syncing,
    /// Watch interrupted. The index no longer updates.
    Broken,
    /// Unreadable changes may leave the index incomplete.
    NeedsResync,
}

/// When to reconcile after overflow.
#[derive(Debug, Clone, Copy)]
pub struct Tuning {
    /// Required quiet period
    pub quiet: Duration,
    /// Minimum interval between reconciliations for one watch root
    pub interval: Duration,
    /// Directory watch buffer bytes. Zero selects the drive-type default.
    pub buffer_bytes: usize,
    /// Inject reconciliation failure for tests only.
    pub fail_reconcile: bool,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            quiet: Duration::from_secs(2),
            interval: Duration::from_secs(30),
            buffer_bytes: 0,
            fail_reconcile: false,
        }
    }
}

/// Merge multiple overflows into one pending reconciliation.
#[derive(Default)]
pub struct Resync {
    /// Track the latest event or overflow while pending.
    dirty: Option<Instant>,
    last_run: Option<Instant>,
}

impl Resync {
    pub fn overflow(&mut self, now: Instant) {
        self.dirty = Some(now);
    }

    /// An event means the burst is still in progress.
    pub fn activity(&mut self, now: Instant) {
        if let Some(at) = &mut self.dirty {
            *at = now;
        }
    }

    #[cfg(test)]
    pub fn pending(&self) -> bool {
        self.dirty.is_some()
    }

    /// Clear the pending request and return `true` when due.
    pub fn take_due(&mut self, now: Instant, tuning: Tuning) -> bool {
        let quiet = self
            .dirty
            .is_some_and(|at| now.duration_since(at) >= tuning.quiet);
        let spaced = self
            .last_run
            .is_none_or(|at| now.duration_since(at) >= tuning.interval);
        if quiet && spaced {
            self.dirty = None;
            self.last_run = Some(now);
            true
        } else {
            false
        }
    }
}

/// State shared by the watcher and engine.
#[derive(Clone)]
pub struct Shared {
    pub volume: Arc<RwLock<VolumeIndex>>,
    pub stop: Arc<AtomicBool>,
    state: Arc<AtomicU8>,
    /// Request a volume rebuild when incremental repair is impossible.
    pub rebuild: Arc<dyn Fn() + Send + Sync>,
    pub stats: Arc<Stats>,
}

/// Overflow and reconciliation counts.
#[derive(Debug, Default)]
pub struct Stats {
    pub overflows: AtomicU32,
    pub reconciles: AtomicU32,
}

impl Shared {
    pub fn set_state(&self, state: WatchState) {
        self.state.store(state as u8, Ordering::Relaxed);
    }

    /// Request a full rebuild unless stopping, for example during device removal.
    pub fn request_rebuild(&self) {
        if !self.stopped() {
            self.set_state(WatchState::Broken);
            (self.rebuild)();
        }
    }

    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Only this volume's watcher may replace a tombstone-heavy index with a compact one and increment `generation`.
    pub fn compact_if_needed(&self) {
        // Exclude intervening writes between taking the snapshot and swapping in the compact index.
        let updates = self
            .volume
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .updates
            .clone();
        let mut version = updates.lock().unwrap_or_else(|e| e.into_inner());
        let compacted = {
            let v = self.volume.read().unwrap_or_else(|e| e.into_inner());
            if !compact::needed(&v) {
                return;
            }
            log::info!(
                "Compacting index {} dead={}",
                v.root.display(),
                v.dead_count()
            );
            compact::compacted(&v)
        };
        *version = version.wrapping_add(1);
        *self.volume.write().unwrap_or_else(|e| e.into_inner()) = compacted;
    }
}

/// Begin watching before scanning to capture changes during the scan.
pub enum Source {
    Usn(usn::Cursor),
    Directory(rdcw::Listener),
    Off,
}

impl Source {
    /// Watch handle for device removal registration.
    pub fn handle(&self) -> Option<isize> {
        match self {
            Source::Usn(cursor) => Some(cursor.handle()),
            Source::Directory(listener) => Some(listener.handle()),
            Source::Off => None,
        }
    }
}

/// Information needed to reopen a closed watch handle.
pub enum Resume {
    Usn(usn::Saved),
    Directory,
    Off,
}

impl Resume {
    /// Resume USN reads at the saved position. Reconcile missed directory notifications after reopening.
    pub fn reopen(self, root: &Path, tuning: Tuning) -> Source {
        match self {
            Resume::Usn(saved) => match saved.reopen() {
                Ok(cursor) => Source::Usn(cursor),
                Err(e) => {
                    log::warn!(
                        "Failed to resume USN monitoring for {}: {e}",
                        root.display()
                    );
                    Source::Off
                }
            },
            Resume::Directory => rdcw::Listener::open(root, tuning.buffer_bytes)
                .map_or(Source::Off, |l| Source::Directory(l.stale())),
            Resume::Off => Source::Off,
        }
    }
}

/// Active watch. Stops on drop.
pub struct Watcher {
    stop: Arc<AtomicBool>,
    state: Arc<AtomicU8>,
    stats: Arc<Stats>,
    thread: Option<JoinHandle<Resume>>,
}

impl Watcher {
    pub fn start(
        source: Source,
        volume: Arc<RwLock<VolumeIndex>>,
        tuning: Tuning,
        rebuild: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let shared = Shared {
            volume,
            stop: Arc::default(),
            state: Arc::default(),
            rebuild,
            stats: Arc::default(),
        };
        let mut watcher = Self {
            stop: shared.stop.clone(),
            state: shared.state.clone(),
            stats: shared.stats.clone(),
            thread: None,
        };
        watcher.thread = match source {
            Source::Usn(cursor) => {
                shared.set_state(WatchState::Usn);
                Some(std::thread::spawn(move || {
                    Resume::Usn(usn::run(cursor, shared))
                }))
            }
            Source::Directory(listener) => {
                shared.set_state(if listener.stale {
                    WatchState::Syncing
                } else {
                    WatchState::Directory
                });
                Some(std::thread::spawn(move || {
                    listener.run(shared, tuning);
                    Resume::Directory
                }))
            }
            Source::Off => None,
        };
        watcher
    }

    pub fn state(&self) -> WatchState {
        use WatchState::*;
        if self.thread.as_ref().is_some_and(JoinHandle::is_finished) {
            return Broken;
        }
        let all = [Off, Usn, Directory, Syncing, Broken, NeedsResync];
        all[usize::from(self.state.load(Ordering::Relaxed))]
    }

    pub fn stats(&self) -> &Stats {
        &self.stats
    }

    /// Stop and join the watcher so all its handles are closed before returning.
    pub fn suspend(mut self) -> Resume {
        self.stop.store(true, Ordering::Relaxed);
        self.thread
            .take()
            .and_then(|t| t.join().ok())
            .unwrap_or(Resume::Off)
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}
