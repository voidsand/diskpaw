//! Watch a root recursively with `ReadDirectoryChangesW` and double-buffered overlapped I/O.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Instant;

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_NOTIFY_ENUM_DIR, ERROR_OPERATION_ABORTED, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadDirectoryChangesW, FILE_ACTION_MODIFIED, FILE_ACTION_RENAMED_NEW_NAME,
    FILE_ACTION_RENAMED_OLD_NAME, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED,
    FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_ATTRIBUTES, FILE_NOTIFY_CHANGE_DIR_NAME,
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

use super::sync::{Change, Sync};
use super::{Resync, Shared, Tuning, WatchState, BATCH};
use crate::ingest::walk::{cluster_size, verbatim};
use crate::platform::fs_win32::{drive_kind_of, DriveKind};
use crate::platform::wide;

/// Rebuild the volume after this many consecutive overflows during reconciliation.
const MAX_INTERRUPTED: u32 = 3;
/// Treat batches exceeding this event backlog as overflow.
const MAX_PENDING: usize = 100_000;

/// Pending read. Both the buffer and `OVERLAPPED` live on the heap while the kernel holds their pointers.
struct Pending {
    handle: HANDLE,
    event: HANDLE,
    overlapped: Box<OVERLAPPED>,
    /// `u32` ensures record alignment.
    buffers: [Vec<u32>; 2],
    active: usize,
    armed: bool,
}

// SAFETY: Only the owning thread uses the handle and buffer.
unsafe impl Send for Pending {}

enum Completion {
    Nothing,
    /// Buffer index and byte count
    Data(usize, usize),
    Overflow,
    Failed(u32),
}

impl Pending {
    fn open(root: &Path, buffer_bytes: usize) -> Option<Self> {
        let bytes = match buffer_bytes {
            // Network shares cap buffers at 64 KiB.
            0 if drive_kind_of(root) == DriveKind::Network => 64 << 10,
            0 => 1 << 20,
            n => n,
        };
        let path = wide(verbatim(root));
        let handle = unsafe {
            CreateFileW(
                path.as_ptr(),
                FILE_LIST_DIRECTORY,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        let mut this = Self {
            handle,
            event,
            overlapped: Box::new(unsafe { std::mem::zeroed() }),
            buffers: [vec![0; bytes / 4], vec![0; bytes / 4]],
            active: 0,
            armed: false,
        };
        (!event.is_null() && this.arm().is_ok()).then_some(this)
    }

    fn arm(&mut self) -> Result<(), u32> {
        *self.overlapped = unsafe { std::mem::zeroed() };
        self.overlapped.hEvent = self.event;
        let buffer = &mut self.buffers[self.active];
        let ok = unsafe {
            ReadDirectoryChangesW(
                self.handle,
                buffer.as_mut_ptr().cast(),
                (buffer.len() * 4) as u32,
                1,
                FILE_NOTIFY_CHANGE_FILE_NAME
                    | FILE_NOTIFY_CHANGE_DIR_NAME
                    | FILE_NOTIFY_CHANGE_SIZE
                    | FILE_NOTIFY_CHANGE_LAST_WRITE
                    | FILE_NOTIFY_CHANGE_ATTRIBUTES,
                std::ptr::null_mut(),
                &mut *self.overlapped,
                None,
            )
        };
        self.armed = ok != 0;
        if self.armed {
            Ok(())
        } else {
            Err(unsafe { GetLastError() })
        }
    }

    /// Overlapped requests are canceled when the issuing thread exits. On takeover, the watcher
    /// reclaims the scanner's request and submits its own. The kernel retains changes on the handle meanwhile.
    fn adopt(&mut self) -> Completion {
        let mut bytes = 0;
        let ok = unsafe {
            CancelIoEx(self.handle, &*self.overlapped);
            GetOverlappedResult(self.handle, &*self.overlapped, &mut bytes, 1)
        };
        let error = if ok == 0 {
            unsafe { GetLastError() }
        } else {
            0
        };
        self.armed = false;
        let done = self.active;
        self.active ^= 1;
        if let Err(code) = self.arm() {
            return Completion::Failed(code);
        }
        match error {
            ERROR_OPERATION_ABORTED => Completion::Nothing,
            ERROR_NOTIFY_ENUM_DIR => Completion::Overflow,
            0 if bytes == 0 => Completion::Overflow,
            0 => Completion::Data(done, bytes as usize),
            code => Completion::Failed(code),
        }
    }

    /// Wait up to `timeout_ms`. On completion, switch buffers and resubmit immediately.
    fn wait(&mut self, timeout_ms: u32) -> Completion {
        match unsafe { WaitForSingleObject(self.event, timeout_ms) } {
            WAIT_TIMEOUT => return Completion::Nothing,
            WAIT_OBJECT_0 => {}
            _ => return Completion::Failed(unsafe { GetLastError() }),
        }
        let mut bytes = 0;
        let ok = unsafe { GetOverlappedResult(self.handle, &*self.overlapped, &mut bytes, 0) };
        let error = if ok == 0 {
            unsafe { GetLastError() }
        } else {
            0
        };
        self.armed = false;
        if error != 0 && error != ERROR_NOTIFY_ENUM_DIR {
            return Completion::Failed(error);
        }
        let done = self.active;
        self.active ^= 1;
        if let Err(code) = self.arm() {
            return Completion::Failed(code);
        }
        if error != 0 || bytes == 0 {
            Completion::Overflow
        } else {
            Completion::Data(done, bytes as usize)
        }
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        unsafe {
            if self.armed {
                // Wait for the kernel to release the buffer before freeing it.
                CancelIoEx(self.handle, &*self.overlapped);
                let mut bytes = 0;
                GetOverlappedResult(self.handle, &*self.overlapped, &mut bytes, 1);
            }
            if !self.event.is_null() {
                CloseHandle(self.event);
            }
            CloseHandle(self.handle);
        }
    }
}

/// Parse a chain of `FILE_NOTIFY_INFORMATION` records.
fn parse(buffer: &[u32], bytes: usize, out: &mut Vec<Change>) {
    let mut at = 0;
    let mut renamed_from: Option<PathBuf> = None;
    // Three u32 fields: next offset, action and name length in bytes
    while at + 3 <= bytes.min(buffer.len() * 4) / 4 {
        let (next, action, len) = (buffer[at], buffer[at + 1], buffer[at + 2] as usize);
        let words = &buffer[at + 3..];
        if len > words.len() * 4 {
            break;
        }
        let units: Vec<u16> = (0..len / 2)
            .map(|i| (words[i / 2] >> (16 * (i % 2))) as u16)
            .collect();
        let path = PathBuf::from(OsString::from_wide(&units));
        // Pair adjacent old and new names only. Moves across the watch boundary may replace whole subtrees.
        if action != FILE_ACTION_RENAMED_NEW_NAME {
            if let Some(old) = renamed_from.take() {
                out.push(Change::Replace(old));
            }
        }
        match action {
            FILE_ACTION_RENAMED_OLD_NAME => renamed_from = Some(path),
            FILE_ACTION_RENAMED_NEW_NAME => match renamed_from.take() {
                Some(old) => out.push(Change::Rename(old, path)),
                None => out.push(Change::Replace(path)),
            },
            FILE_ACTION_MODIFIED => out.push(Change::Touch(path)),
            _ => out.push(Change::Replace(path)),
        }
        if next == 0 {
            break;
        }
        at += next as usize / 4;
    }
    if let Some(old) = renamed_from {
        out.push(Change::Replace(old));
    }
}

/// A watch already receiving events but not yet processing them.
pub struct Listener {
    pending: Pending,
    root: PathBuf,
    /// Reconcile on startup to recover changes missed before opening.
    pub(super) stale: bool,
}

impl Listener {
    pub fn open(root: &Path, buffer_bytes: usize) -> Option<Self> {
        Some(Self {
            pending: Pending::open(root, buffer_bytes)?,
            root: root.to_owned(),
            stale: false,
        })
    }

    pub(super) fn stale(mut self) -> Self {
        self.stale = true;
        self
    }

    pub(super) fn handle(&self) -> isize {
        self.pending.handle as isize
    }

    pub(super) fn run(mut self, shared: Shared, tuning: Tuning) {
        let sync = Sync {
            volume: &shared.volume,
            root: verbatim(&self.root),
            cluster: cluster_size(&self.root),
            stop: &shared.stop,
        };
        let mut changes = Vec::new();
        let mut since = Instant::now();
        let mut resync = Resync::default();
        let mut interrupted = 0;
        if self.stale {
            resync.overflow(Instant::now());
        }
        let mut adopted = Some(self.pending.adopt());
        while !shared.stopped() {
            let completion = adopted
                .take()
                .unwrap_or_else(|| self.pending.wait(BATCH.as_millis() as u32));
            let now = Instant::now();
            match completion {
                Completion::Nothing => {}
                Completion::Data(buffer, bytes) => {
                    if changes.is_empty() {
                        since = now;
                    }
                    parse(&self.pending.buffers[buffer], bytes, &mut changes);
                    resync.activity(now);
                }
                Completion::Overflow => {
                    shared.set_state(WatchState::Syncing);
                    log::warn!("Watcher buffer overflow for {}", self.root.display());
                    shared.stats.overflows.fetch_add(1, Ordering::Relaxed);
                    resync.overflow(now);
                }
                Completion::Failed(code) => {
                    log::warn!("Watcher stopped for {} code={code}", self.root.display());
                    shared.request_rebuild();
                    return;
                }
            }
            // Drop excessive event detail and reconcile instead.
            if changes.len() > MAX_PENDING {
                shared.set_state(WatchState::Syncing);
                changes.clear();
                resync.overflow(now);
            }
            if !changes.is_empty() && now.duration_since(since) >= BATCH {
                sync.apply(&changes);
                changes.clear();
                shared.compact_if_needed();
            }
            if resync.take_due(now, tuning) {
                log::info!("Starting reconciliation for {}", self.root.display());
                changes.clear();
                let complete = sync.reconcile(0, PathBuf::new()) && !tuning.fail_reconcile;
                shared.stats.reconciles.fetch_add(1, Ordering::Relaxed);
                if shared.stopped() {
                    return;
                }
                // Overflow during reconciliation can leave gaps. Queue another pass.
                let again = match self.pending.wait(0) {
                    Completion::Overflow => {
                        shared.stats.overflows.fetch_add(1, Ordering::Relaxed);
                        true
                    }
                    Completion::Data(buffer, bytes) => {
                        since = Instant::now();
                        parse(&self.pending.buffers[buffer], bytes, &mut changes);
                        false
                    }
                    Completion::Nothing => false,
                    Completion::Failed(code) => {
                        log::warn!(
                            "Watcher stopped after reconciliation for {} code={code}",
                            self.root.display()
                        );
                        shared.request_rebuild();
                        return;
                    }
                };
                // Retry transient read errors with the same quiet period and interval as repeated overflow.
                let again = again || !complete || changes.len() > MAX_PENDING;
                interrupted = if again { interrupted + 1 } else { 0 };
                if interrupted > MAX_INTERRUPTED {
                    log::warn!(
                        "Reconciliation failed, rebuilding the entire volume {}",
                        self.root.display()
                    );
                    shared.request_rebuild();
                    return;
                }
                if again {
                    resync.overflow(Instant::now());
                } else {
                    shared.set_state(WatchState::Directory);
                    shared.compact_if_needed();
                }
            }
        }
    }
}
