//! Per-volume indexes support parallel scans, rebuilds, removal and cross-volume search.

pub mod compact;
pub mod pinyin;
pub mod recycle;
pub mod volume;

use crate::error::AppError;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, RwLock, RwLockReadGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::analyze::{self, Distribution, SizeMode};
use crate::ingest::mft::{drive_letter, MftScanner};
use crate::ingest::walk::WalkScanner;
use crate::ingest::{ScanError, ScanProgress, VolumeScanner};
use crate::platform::device::{self, DeviceEvent, Notification};
use crate::platform::fs_win32::final_path;
use crate::platform::shell;
use crate::platform::system;
use crate::query::{self, qlang, Options, Sort};
use crate::watch::{rdcw, usn, Resume, Source, Tuning, WatchState, Watcher};
use volume::{ScanMethod, VolumeIndex, F_DIR, F_LINK};

/// A session hit reserves five bits for the volume number.
const MAX_VOLUMES: usize = 32;
const RECOVER_INTERVAL: Duration = Duration::from_secs(300);

fn stale_generation() -> AppError {
    AppError::new("staleGeneration")
}

type Volume = Arc<RwLock<VolumeIndex>>;

/// State of one indexing target (volume root or folder).
struct Target {
    /// Assigned on insertion, stable across rebuilds and never reused
    vol_id: u64,
    /// Root path for scanning and display
    root: PathBuf,
    /// Canonical path for deduplication and coverage checks. Mapped drives may differ from `root`.
    canonical: PathBuf,
    /// `None` until the first scan finishes
    volume: Option<Volume>,
    scan: Option<Arc<Scan>>,
    error: Option<AppError>,
    elapsed_ms: u64,
    completed_at: Option<u64>,
    /// Live watcher, stopped when the target is removed or rebuilt
    watcher: Option<Watcher>,
    needs_resync: bool,
    /// Last rebuild caused by watcher failure
    recovered: Option<Instant>,
    /// Device removal notifications on the watch handle
    notification: Option<Notification>,
    /// Watcher paused for a device removal request
    suspended: Option<Resume>,
}

impl Target {
    fn watch_state(&self, v: &VolumeIndex) -> WatchState {
        if self.needs_resync || v.identity_uncertain {
            WatchState::NeedsResync
        } else {
            self.watcher
                .as_ref()
                .map_or(WatchState::Off, Watcher::state)
        }
    }
}

struct Scan {
    cancel: AtomicBool,
    progress: ScanProgress,
    started: Instant,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexStatus {
    pub root: String,
    pub vol_id: u64,
    pub generation: Option<u64>,
    /// Watch commits within one generation. Matches can change without a rebuild.
    pub revision: u64,
    pub scanning: bool,
    pub scan_method: Option<ScanMethod>,
    pub hardlinks_deduplicated: bool,
    pub unread: u64,
    pub searchable: bool,
    pub files: u64,
    pub dirs: u64,
    pub alloc_bytes: u64,
    pub elapsed_ms: u64,
    /// Unix seconds of the last successful publication. Failure and cancellation leave it intact.
    pub completed_at: Option<u64>,
    pub error: Option<AppError>,
    pub watch: WatchState,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    pub vol_id: u64,
    pub generation: u64,
    pub entry_id: u32,
    /// Parent ID within the same volume and generation
    pub parent_id: u32,
    pub name: String,
    pub parent_path: String,
    pub mtime: i64,
    pub is_dir: bool,
    pub is_link: bool,
    pub denied: bool,
    pub logical_size: u64,
    pub alloc_size: u64,
    /// Files in the directory subtree
    pub files: u64,
    /// Additional fuzzy match
    pub fuzzy: bool,
    /// Deleted after session creation. Keep its slot to preserve scroll offsets.
    pub deleted: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    #[default]
    All,
    File,
    Folder,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EntryRef {
    pub vol_id: u64,
    pub generation: u64,
    pub entry_id: u32,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SearchRequest {
    pub text: String,
    pub kind: Kind,
    pub sort: Sort,
    /// Search only descendants of this directory.
    pub scope: Option<EntryRef>,
    /// Excluded directory names
    pub exclude: Vec<String>,
    /// For comparison only. Never use as a filesystem target.
    pub scope_path: Option<String>,
    pub type_group: bool,
    pub selected: Option<EntryRef>,
    pub offset: usize,
    pub limit: usize,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResponse {
    pub token: u64,
    pub total: usize,
    pub selected_index: Option<usize>,
    pub fuzzy_total: usize,
    pub total_logical: u64,
    pub total_alloc: u64,
    pub elapsed_us: u64,
    pub hits: Vec<SearchHit>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SliceResponse {
    /// A new query or a rebuilt or removed volume invalidated the session. Query again.
    pub stale_session: bool,
    pub hits: Vec<SearchHit>,
}

/// Full results of the last query, four bytes per hit.
struct Session {
    token: u64,
    /// `(vol_id, generation)` indexed by the volume number in each hit
    volumes: Vec<(u64, u64)>,
    hits: Vec<u32>,
    fuzzy_start: usize,
}

#[derive(Default)]
pub struct Engine {
    pending_recycles: Arc<Mutex<recycle::Tickets>>,
    active_recycles: Mutex<BTreeMap<(u64, u64), PathBuf>>,
    recycle_finished: std::sync::Condvar,
    next_recycle: AtomicU64,
    next_vol_id: AtomicU64,
    next_token: AtomicU64,
    /// Device notification window. Skip registration if unset.
    window: OnceLock<isize>,
    tuning: Tuning,
    targets: Mutex<BTreeMap<String, Target>>,
    session: Mutex<Option<Session>>,
}

fn key_of(root: &Path) -> String {
    root.to_string_lossy().to_lowercase()
}

/// Check whether `inner` is at or below `outer` by whole path components, ignoring case.
fn covers(outer: &Path, inner: &Path) -> bool {
    let key = |p: &Path| {
        let mut s = key_of(p);
        if !s.ends_with('\\') {
            s.push('\\');
        }
        s
    };
    key(inner).starts_with(&key(outer))
}

/// Return the scan root and canonical path. Scan drive roots as given to match the volume list.
fn resolve(path: &Path) -> Result<(PathBuf, PathBuf), AppError> {
    let absolute = std::path::absolute(path).map_err(|e| AppError::detail("invalidPath", e))?;
    // If missing or disconnected, fall back to the absolute path and let the scan report errors.
    let canonical = final_path(&absolute).unwrap_or_else(|| absolute.clone());
    let is_drive_root = absolute.parent().is_none();
    let root = if is_drive_root {
        absolute
    } else {
        canonical.clone()
    };
    Ok((root, canonical))
}

/// Try `$MFT` for drive roots. Fall back to traversal without access or on non-NTFS volumes.
/// Establish the watch before scanning to replay changes made during the scan.
fn scan_root(root: &Path, scan: &Scan, tuning: Tuning) -> Result<(VolumeIndex, Source), ScanError> {
    let listen =
        || rdcw::Listener::open(root, tuning.buffer_bytes).map_or(Source::Off, Source::Directory);
    if let Some(letter) = drive_letter(root) {
        let source = match usn::Cursor::capture(letter) {
            Ok(cursor) => Source::Usn(cursor),
            Err(e) => {
                log::info!("USN journal unavailable for {}: {e}", root.display());
                listen()
            }
        };
        let serial = shell::volume_serial(root);
        match MftScanner.scan(root, &scan.cancel, &scan.progress) {
            Err(ScanError::Root(e)) => {
                log::info!(
                    "{e}. Falling back to directory traversal for {}",
                    root.display()
                );
                scan.progress.reset();
            }
            done => {
                return done.map(|mut index| {
                    // If the drive letter changed volumes mid-scan, do not trust these FRNs for recycling.
                    index.volume_serial = serial.filter(|_| serial == shell::volume_serial(root));
                    (index, source)
                });
            }
        }
    }
    let source = listen();
    let index = WalkScanner.scan(root, &scan.cancel, &scan.progress)?;
    Ok((index, source))
}

fn read(volume: &Volume) -> RwLockReadGuard<'_, VolumeIndex> {
    volume.read().unwrap_or_else(|e| e.into_inner())
}

fn cancel_scan(target: &Target) {
    if let Some(scan) = &target.scan {
        scan.cancel.store(true, Ordering::Relaxed);
    }
}

impl Engine {
    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, Target>> {
        self.targets.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Start or rebuild an index unless already scanning. Reject paths covered by another target.
    /// Remove targets covered by the new one to avoid duplicate search results.
    pub fn index(self: &Arc<Self>, path: PathBuf) -> Result<(), AppError> {
        self.start(&path, false)
    }

    /// Reject covered folders, including alternate spellings of the same directory.
    pub fn add_folder(self: &Arc<Self>, path: PathBuf) -> Result<(), AppError> {
        self.start(&path, true)
    }

    fn start(self: &Arc<Self>, path: &Path, new_only: bool) -> Result<(), AppError> {
        let (root, canonical) = resolve(path)?;
        let (key, root, scan) = {
            let mut targets = self.lock();
            // Reuse the existing row key on rebuild.
            let key = targets
                .iter()
                .find(|(_, t)| key_of(&t.root) == key_of(&root))
                .map_or_else(|| key_of(&canonical), |(k, _)| k.clone());
            let outer = targets
                .iter()
                .find(|(k, t)| (new_only || **k != key) && covers(&t.canonical, &canonical));
            if let Some((_, outer)) = outer {
                return Err(AppError::with(
                    "alreadyIndexed",
                    serde_json::json!({"path": outer.root.to_string_lossy()}),
                ));
            }
            targets.retain(|k, t| {
                let inside = *k != key && covers(&canonical, &t.canonical);
                if inside {
                    cancel_scan(t);
                }
                !inside
            });
            let target = targets.entry(key.clone()).or_insert_with(|| Target {
                vol_id: self.next_vol_id.fetch_add(1, Ordering::Relaxed) + 1,
                root,
                canonical,
                volume: None,
                scan: None,
                error: None,
                elapsed_ms: 0,
                completed_at: None,
                watcher: None,
                needs_resync: false,
                recovered: None,
                notification: None,
                suspended: None,
            });
            if target.scan.is_some() {
                return Ok(());
            }
            let scan = Arc::new(Scan {
                cancel: AtomicBool::new(false),
                progress: ScanProgress::default(),
                started: Instant::now(),
            });
            target.scan = Some(scan.clone());
            target.error = None;
            (key, target.root.clone(), scan)
        };
        let engine = self.clone();
        std::thread::spawn(move || {
            log::info!("Scan started for {}", root.display());
            let result = scan_root(&root, &scan, engine.tuning);
            engine.finish(&key, &scan, result);
        });
        Ok(())
    }

    fn finish(
        self: &Arc<Self>,
        key: &str,
        scan: &Arc<Scan>,
        result: Result<(VolumeIndex, Source), ScanError>,
    ) {
        let mut targets = self.lock();
        // The target may have been removed or recreated during the scan.
        let Some(target) = targets
            .get_mut(key)
            .filter(|t| t.scan.as_ref().is_some_and(|s| Arc::ptr_eq(s, scan)))
        else {
            return;
        };
        target.scan = None;
        target.elapsed_ms = scan.started.elapsed().as_millis() as u64;
        match result {
            Ok((mut index, source)) => {
                log::info!(
                    "Scan completed for {} entries={} ms={}",
                    target.root.display(),
                    index.live_count(),
                    target.elapsed_ms
                );
                index.vol_id = target.vol_id;
                target.needs_resync = false;
                // Advance the generation on rebuild.
                if let Some(old) = &target.volume {
                    index.generation = read(old).generation + 1;
                }
                let volume = Arc::new(RwLock::new(index));
                target.suspended = None;
                self.watch(target, source, volume.clone());
                target.volume = Some(volume);
                target.completed_at = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .ok()
                    .map(|d| d.as_secs());
            }
            Err(ScanError::Cancelled) => {
                log::info!("Scan canceled for {}", target.root.display());
                if target.volume.is_none() {
                    targets.remove(key);
                }
            }
            Err(ScanError::Root(e)) => {
                log::warn!("Scan failed for {}: {e}", target.root.display());
                target.error = Some(e);
            }
        }
    }

    #[cfg(test)]
    pub fn with_tuning(tuning: Tuning) -> Self {
        Self {
            tuning,
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub fn first_volume(&self) -> Arc<RwLock<VolumeIndex>> {
        self.volumes().remove(0)
    }

    /// Send device notifications to this window.
    pub fn set_device_window(&self, hwnd: isize) {
        let _ = self.window.set(hwnd);
    }

    fn watch(self: &Arc<Self>, target: &mut Target, source: Source, volume: Volume) {
        target.notification = self
            .window
            .get()
            .zip(source.handle())
            .and_then(|(&window, handle)| device::register(window, handle));
        if target.notification.is_some() {
            log::info!(
                "Registered for device removal notifications for {}",
                target.root.display()
            );
        }
        let (engine, vol_id) = (Arc::downgrade(self), target.vol_id);
        let rebuild = Arc::new(move || {
            if let Some(engine) = engine.upgrade() {
                engine.recover(vol_id);
            }
        });
        target.watcher = Some(Watcher::start(source, volume, self.tuning, rebuild));
    }

    /// Handle a notification on the window thread. Finish closing handles before returning.
    pub fn device_event(self: &Arc<Self>, event: DeviceEvent, notification: isize) {
        let registered = |t: &Target| {
            t.notification
                .as_ref()
                .is_some_and(|n| n.id() == notification)
        };
        log::info!("Device notification {event:?}");
        match event {
            DeviceEvent::QueryRemove => {
                // Release the target table lock before joining the watcher. It may request a rebuild.
                let taken = self
                    .lock()
                    .values_mut()
                    .find(|t| registered(t))
                    .and_then(|t| Some((t.vol_id, t.watcher.take()?)));
                let Some((vol_id, watcher)) = taken else {
                    return;
                };
                log::info!("Device removal requested, stopping watcher for vol={vol_id}");
                let resume = watcher.suspend();
                if let Some(t) = self.lock().values_mut().find(|t| t.vol_id == vol_id) {
                    t.suspended = Some(resume);
                }
            }
            DeviceEvent::RemoveFailed => {
                let mut targets = self.lock();
                let Some(target) = targets.values_mut().find(|t| registered(t)) else {
                    return;
                };
                let (Some(resume), Some(volume)) = (target.suspended.take(), target.volume.clone())
                else {
                    return;
                };
                log::info!(
                    "Device removal failed, resuming watcher for {}",
                    target.root.display()
                );
                let source = resume.reopen(&target.root, self.tuning);
                self.watch(target, source, volume);
            }
            DeviceEvent::Removed => self.remove_where(registered),
        }
    }

    /// Rebuild the volume on watcher failure only if the target still exists. Never re-add a removed drive.
    /// Stop retrying rapid failures and leave the watcher interrupted.
    fn recover(self: &Arc<Self>, vol_id: u64) {
        let root = {
            let mut targets = self.lock();
            let Some(target) = targets.values_mut().find(|t| t.vol_id == vol_id) else {
                return;
            };
            if target
                .recovered
                .is_some_and(|at| at.elapsed() < RECOVER_INTERVAL)
            {
                log::warn!(
                    "Watcher failed repeatedly, disabling automatic rebuilds for {}",
                    target.root.display()
                );
                return;
            }
            target.recovered = Some(Instant::now());
            target.root.clone()
        };
        if let Err(e) = self.index(root.clone()) {
            log::warn!("Rebuild failed for {}: {e}", root.display());
        }
    }

    /// Cancel all scans when `root` is `None`.
    pub fn cancel(&self, root: Option<&str>) {
        let key = root.map(str::to_lowercase);
        for t in self.lock().values() {
            if key.as_ref().is_none_or(|key| *key == key_of(&t.root)) {
                cancel_scan(t);
            }
        }
    }

    fn remove_where(&self, gone: impl Fn(&Target) -> bool) {
        self.lock().retain(|_, t| {
            let remove = gone(t);
            if remove {
                cancel_scan(t);
            }
            !remove
        });
    }

    /// Remove a target even if scanning or failed.
    pub fn remove(&self, vol_id: u64) {
        self.remove_where(|t| t.vol_id == vol_id);
    }

    /// On unplug, remove every target under that drive letter.
    pub fn remove_drive(&self, drive_root: &str) {
        self.remove_where(|t| covers(Path::new(drive_root), &t.root));
    }

    pub fn status(&self) -> Vec<IndexStatus> {
        // Match the BTreeMap order and session capacity used by search.
        let mut indexed = 0;
        self.lock()
            .values()
            .map(|t| {
                let mut s = IndexStatus {
                    root: t.root.to_string_lossy().into_owned(),
                    vol_id: t.vol_id,
                    generation: None,
                    revision: 0,
                    scanning: t.scan.is_some(),
                    scan_method: None,
                    hardlinks_deduplicated: false,
                    unread: 0,
                    searchable: false,
                    files: 0,
                    dirs: 0,
                    alloc_bytes: 0,
                    elapsed_ms: t.elapsed_ms,
                    completed_at: t.completed_at,
                    error: t.error.clone(),
                    watch: WatchState::Off,
                };
                if let Some(volume) = &t.volume {
                    // Writers lock the commit counter before the index. Release the read lock after cloning to avoid inversion.
                    let updates = read(volume).updates.clone();
                    let revision = updates.lock().unwrap_or_else(|e| e.into_inner());
                    let v = read(volume);
                    s.revision = *revision;
                    let stats = v.dir_stats(0).copied().unwrap_or_default();
                    s.generation = Some(v.generation);
                    s.scan_method = Some(v.scan_method);
                    s.watch = t.watch_state(&v);
                    s.hardlinks_deduplicated =
                        v.scan_method == ScanMethod::Mft && s.watch != WatchState::NeedsResync;
                    s.unread = v.unread;
                    s.searchable = indexed < MAX_VOLUMES;
                    indexed += 1;
                    s.files = stats.subtree_files;
                    s.dirs = u64::from(stats.subtree_dirs);
                    s.alloc_bytes = stats.subtree_alloc;
                }
                if let Some(scan) = &t.scan {
                    s.files = scan.progress.files.load(Ordering::Relaxed);
                    s.dirs = scan.progress.dirs.load(Ordering::Relaxed);
                    s.alloc_bytes = scan.progress.bytes.load(Ordering::Relaxed);
                    s.elapsed_ms = scan.started.elapsed().as_millis() as u64;
                }
                s
            })
            .collect()
    }

    fn volumes(&self) -> Vec<Volume> {
        self.lock()
            .values()
            .filter_map(|t| t.volume.clone())
            .collect()
    }

    fn session(&self) -> MutexGuard<'_, Option<Session>> {
        self.session.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Run the query, save its session and return the first page. Syntax errors carry a code and arguments.
    pub fn search(&self, request: &SearchRequest) -> Result<SearchResponse, AppError> {
        let started = Instant::now();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let zone = qlang::Zone {
            to_utc: &system::local_to_utc,
            to_local: &system::utc_to_local,
        };
        let mut q = qlang::parse(&request.text, now, &zone)?;
        let kind = match request.kind {
            Kind::All => None,
            Kind::File => Some(false),
            Kind::Folder => Some(true),
        };
        // A toolbar type conflicting with file: or folder: matches nothing.
        let conflict = matches!((q.dir, kind), (Some(a), Some(b)) if a != b);
        q.dir = q.dir.or(kind);

        // An explicit scope uses one slot. The 32-location limit applies only across locations.
        let volumes: Vec<_> = self
            .lock()
            .values()
            .filter(|t| request.scope.is_none_or(|r| r.vol_id == t.vol_id))
            .filter_map(|t| t.volume.clone())
            .take(MAX_VOLUMES)
            .collect();
        // Hold the read lock through evaluation and row lookup to keep entry_id valid.
        let guards: Vec<_> = volumes.iter().map(read).collect();
        let refs: Vec<&VolumeIndex> = guards.iter().map(|g| &**g).collect();
        let scope = match request.scope {
            None => None,
            Some(r) => {
                let Some(v) = refs.first() else {
                    return Err(AppError::new("scopeUnavailable"));
                };
                if v.generation != r.generation {
                    return Err(stale_generation());
                }
                if !v.is_live(r.entry_id) || !v.is_dir(r.entry_id) {
                    return Err(AppError::new("scopeUnavailable"));
                }
                if let Some(path) = &request.scope_path {
                    verify_path(v.path_of(r.entry_id), path)?;
                }
                Some((0, r.entry_id))
            }
        };
        q.type_group = request.type_group && scope.is_some() && q.exts.len() == 1;
        let options = Options {
            sort: request.sort,
            scope,
            exclude: if q.type_group {
                Vec::new()
            } else {
                request.exclude.iter().map(|e| qlang::fold(e)).collect()
            },
        };
        let out = if conflict {
            query::Outcome::default()
        } else {
            query::search(&refs, &q, &options)
        };
        let session = Session {
            token: self.next_token.fetch_add(1, Ordering::Relaxed) + 1,
            volumes: refs.iter().map(|v| (v.vol_id, v.generation)).collect(),
            hits: out.hits,
            fuzzy_start: out.fuzzy_start,
        };
        let selected_index = request.selected.and_then(|entry| {
            let slot = session
                .volumes
                .iter()
                .position(|&key| key == (entry.vol_id, entry.generation))?;
            session
                .hits
                .iter()
                .position(|&h| query::unpack(h) == (slot, entry.entry_id))
        });
        let response = SearchResponse {
            selected_index,
            token: session.token,
            total: session.hits.len(),
            fuzzy_total: session.hits.len() - session.fuzzy_start,
            total_logical: out.total_logical,
            total_alloc: out.total_alloc,
            hits: rows(&session, &refs, request.offset, request.limit),
            elapsed_us: started.elapsed().as_micros() as u64,
        };
        *self.session() = Some(session);
        Ok(response)
    }

    /// Fetch a slice of session results.
    pub fn slice(&self, token: u64, offset: usize, limit: usize) -> SliceResponse {
        let stale = || SliceResponse {
            stale_session: true,
            hits: Vec::new(),
        };
        // Acquire volumes before locking the session, as in `search`.
        let volumes = self.volumes();
        let guards: Vec<_> = volumes.iter().map(read).collect();
        let session = self.session();
        let Some(session) = session.as_ref().filter(|s| s.token == token) else {
            return stale();
        };
        match session_volumes(session, &guards) {
            Some(refs) => SliceResponse {
                stale_session: false,
                hits: rows(session, &refs, offset, limit),
            },
            None => stale(),
        }
    }

    /// Space used by current matches grouped by parent directory.
    pub fn distribution(&self, token: u64, mode: SizeMode) -> Result<Distribution, AppError> {
        let volumes = self.volumes();
        let guards: Vec<_> = volumes.iter().map(read).collect();
        let session = self.session();
        let session = session
            .as_ref()
            .filter(|s| s.token == token)
            .ok_or_else(stale_generation)?;
        let refs = session_volumes(session, &guards).ok_or_else(stale_generation)?;
        let hits = session.hits.iter().map(|&h| query::unpack(h));
        Ok(analyze::distribution(&refs, hits, mode))
    }

    /// Validate the three-part reference to a live directory and analyze under a read lock.
    pub fn with_dir<T>(
        &self,
        dir: EntryRef,
        f: impl FnOnce(&VolumeIndex, u32) -> T,
    ) -> Result<T, AppError> {
        for volume in self.volumes() {
            let v = read(&volume);
            if v.vol_id != dir.vol_id {
                continue;
            }
            if v.generation != dir.generation {
                break;
            }
            if !v.is_live(dir.entry_id) || !v.is_dir(dir.entry_id) {
                return Err(AppError::new("folderGone"));
            }
            return Ok(f(&v, dir.entry_id));
        }
        Err(stale_generation())
    }

    /// Resolve a backend-issued triple to a full path. Reject stale generations and deleted entries.
    pub fn entry_path(
        &self,
        vol_id: u64,
        generation: u64,
        entry_id: u32,
    ) -> Result<PathBuf, AppError> {
        for volume in self.volumes() {
            let v = read(&volume);
            if v.vol_id != vol_id {
                continue;
            }
            if v.generation != generation {
                break;
            }
            if !v.is_live(entry_id) {
                return Err(AppError::new("itemGone"));
            }
            return Ok(v.path_of(entry_id));
        }
        Err(stale_generation())
    }
}

impl Engine {
    /// Compare the caller's displayed path exactly. Always use the indexed path for the action.
    pub fn displayed_path(&self, item: EntryRef, expected: &str) -> Result<PathBuf, AppError> {
        let path = self.entry_path(item.vol_id, item.generation, item.entry_id)?;
        verify_path(path, expected)
    }

    pub fn action_path(
        &self,
        item: EntryRef,
        expected: &str,
        menu_identity: Option<&str>,
    ) -> Result<PathBuf, AppError> {
        let path = self.displayed_path(item, expected)?;
        if let Some(key) = menu_identity {
            shell::verify_menu(key, shell::menu_identity(&path))?;
        }
        Ok(path)
    }

    fn check_recycle(&self, item: EntryRef, expected: &str) -> Result<PathBuf, AppError> {
        if item.entry_id == 0 {
            return Err(AppError::new("cannotDeleteRoot"));
        }
        let path = self.displayed_path(item, expected)?;
        // The Shell strips trailing dots and spaces and may resolve a different file.
        let ambiguous = path.components().any(|c| {
            matches!(c, std::path::Component::Normal(name)
                if name.as_encoded_bytes().ends_with(b".") || name.as_encoded_bytes().ends_with(b" "))
        });
        if ambiguous {
            return Err(AppError::new("trailingDotSpace"));
        }
        Ok(path)
    }
}

pub(crate) fn verify_path(path: PathBuf, expected: &str) -> Result<PathBuf, AppError> {
    if path.to_str() != Some(expected) {
        return Err(AppError::new("pathChanged"));
    }
    Ok(path)
}

/// Return volumes in session order if they still exist at the same generation.
fn session_volumes<'a>(
    session: &Session,
    guards: &'a [RwLockReadGuard<'_, VolumeIndex>],
) -> Option<Vec<&'a VolumeIndex>> {
    session
        .volumes
        .iter()
        .map(|&(id, generation)| {
            guards
                .iter()
                .map(|g| &**g)
                .find(|v| v.vol_id == id && v.generation == generation)
        })
        .collect()
}

fn rows(
    session: &Session,
    volumes: &[&VolumeIndex],
    offset: usize,
    limit: usize,
) -> Vec<SearchHit> {
    let from = offset.min(session.hits.len());
    let to = from.saturating_add(limit).min(session.hits.len());
    (from..to)
        .map(|i| {
            let (n, id) = query::unpack(session.hits[i]);
            SearchHit {
                fuzzy: i >= session.fuzzy_start,
                ..hit(volumes[n], id)
            }
        })
        .collect()
}

fn hit(v: &VolumeIndex, id: u32) -> SearchHit {
    let base = SearchHit {
        vol_id: v.vol_id,
        generation: v.generation,
        entry_id: id,
        ..SearchHit::default()
    };
    if !v.is_live(id) {
        return SearchHit {
            deleted: true,
            ..base
        };
    }
    let h = v.hot(id);
    let cold = v.cold(id);
    let stats = v.dir_stats(id);
    SearchHit {
        parent_id: h.parent,
        mtime: cold.mtime,
        name: v.name(id).to_string_lossy().into_owned(),
        parent_path: v.path_of(h.parent).to_string_lossy().into_owned(),
        is_dir: h.flags & F_DIR != 0,
        is_link: h.flags & F_LINK != 0,
        denied: stats.is_some_and(|s| s.denied),
        logical_size: stats.map_or(cold.logical_size, |s| s.subtree_logical),
        alloc_size: stats.map_or(cold.alloc_size, |s| s.subtree_alloc),
        files: stats.map_or(0, |s| s.subtree_files),
        ..base
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TempDir;

    fn wait(engine: &Engine) {
        for _ in 0..500 {
            if engine.status().iter().all(|s| !s.scanning) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("Scan timed out");
    }

    fn find(engine: &Engine, text: &str) -> SearchResponse {
        let request = SearchRequest {
            text: text.into(),
            limit: 10,
            ..SearchRequest::default()
        };
        engine.search(&request).unwrap()
    }

    #[test]
    fn regression_rename_invalidates_the_displayed_path() {
        let t = TempDir::new("revision-rename");
        let old = t.path().join("alpha.txt");
        let new = t.path().join("beta.txt");
        std::fs::write(&old, b"same").unwrap();
        let engine = Arc::new(Engine::default());
        engine.index(t.path().to_owned()).unwrap();
        wait(&engine);
        let before = serde_json::to_value(engine.status()).unwrap();
        let hit = find(&engine, "alpha").hits.remove(0);
        std::fs::rename(&old, &new).unwrap();
        for _ in 0..250 {
            if find(&engine, "beta").total == 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(find(&engine, "alpha").total, 0);
        assert_eq!(
            engine
                .entry_path(hit.vol_id, hit.generation, hit.entry_id)
                .unwrap(),
            new
        );
        let after = serde_json::to_value(engine.status()).unwrap();
        let entry = EntryRef {
            vol_id: hit.vol_id,
            generation: hit.generation,
            entry_id: hit.entry_id,
        };
        assert_eq!(
            engine
                .displayed_path(entry, old.to_str().unwrap())
                .unwrap_err()
                .code,
            "pathChanged"
        );
        assert_eq!(
            engine
                .check_recycle(entry, old.to_str().unwrap())
                .unwrap_err()
                .code,
            "pathChanged"
        );
        assert_eq!(
            engine.displayed_path(entry, new.to_str().unwrap()).unwrap(),
            new
        );
        let mut req = SearchRequest {
            selected: Some(entry),
            text: "file:".into(),
            ..Default::default()
        };
        assert_eq!(engine.search(&req).unwrap().selected_index, Some(0));
        req.selected.as_mut().unwrap().generation += 1;
        assert_eq!(engine.search(&req).unwrap().selected_index, None);
        assert_ne!(
            before[0]["revision"], after[0]["revision"],
            "{before} -> {after}"
        );
    }

    #[test]
    fn regression_extension_matches_type_group() {
        let t = TempDir::new("extension");
        for name in [".env", "a.env", ".example.ENV", "b.", "LICENSE"] {
            std::fs::write(t.path().join(name), b"1").unwrap();
        }
        std::fs::create_dir(t.path().join("nested")).unwrap();
        std::fs::write(t.path().join("nested").join("config.env"), b"1").unwrap();
        let engine = Arc::new(Engine::default());
        engine.index(t.path().to_owned()).unwrap();
        wait(&engine);
        let hits = find(&engine, "ext:env");
        let list = engine.volumes();
        let index = read(&list[0]);
        let groups = analyze::types(&index, 0, SizeMode::Allocated);
        let group = groups.extensions.iter().find(|r| r.ext == "env").unwrap();
        assert_eq!(hits.total as u64, group.files);
        let req = SearchRequest {
            text: "ext:env".into(),
            type_group: true,
            scope: Some(EntryRef {
                vol_id: index.vol_id,
                generation: index.generation,
                entry_id: 0,
            }),
            exclude: vec!["nested".into()],
            ..Default::default()
        };
        drop(index);
        assert_eq!(engine.search(&req).unwrap().total as u64, group.files);
        assert!(hits.hits.iter().all(|h| h.name != ".env"));
    }

    /// Preflight recycling against roots, generations, expected paths and names the Shell rewrites.
    #[test]
    fn recycle_checks_reject_before_touching_the_disk() {
        let t = TempDir::new("engine-recycle");
        std::fs::write(t.path().join("a.txt"), b"x").unwrap();
        // Creating names ending in a dot requires the extended-length path prefix.
        let verbatim = crate::ingest::walk::verbatim(t.path());
        std::fs::write(verbatim.join("a.txt."), b"y").unwrap();
        let engine = Arc::new(Engine::default());
        engine.index(t.path().to_owned()).unwrap();
        wait(&engine);
        let hits = find(&engine, "a.txt").hits;
        let item = |name: &str| {
            let h = hits.iter().find(|h| h.name == name).unwrap();
            let r = EntryRef {
                vol_id: h.vol_id,
                generation: h.generation,
                entry_id: h.entry_id,
            };
            (r, format!(r"{}\{name}", h.parent_path))
        };
        let (plain, path) = item("a.txt");
        assert!(engine.check_recycle(plain, &path).is_ok());
        assert!(engine.check_recycle(plain, "C:\\other").is_err());
        let stale = EntryRef {
            generation: plain.generation + 1,
            ..plain
        };
        assert_eq!(engine.check_recycle(stale, &path), Err(stale_generation()));
        let root = EntryRef {
            entry_id: 0,
            ..plain
        };
        assert!(engine.check_recycle(root, &path).is_err());
        let (dotted, path) = item("a.txt.");
        assert!(engine.check_recycle(dotted, &path).is_err());
        std::fs::remove_file(verbatim.join("a.txt.")).unwrap();
    }

    /// Paging preserves deleted slots. A volume rebuild or new query invalidates the session.
    #[test]
    fn slices_keep_deleted_slots_and_report_stale_sessions() {
        let t = TempDir::new("engine-slice");
        for name in ["row-a", "row-bb", "row-ccc"] {
            std::fs::write(t.path().join(name), b"x").unwrap();
        }
        let engine = Arc::new(Engine::default());
        engine.index(t.path().to_owned()).unwrap();
        wait(&engine);
        let first = find(&engine, "row");
        assert_eq!((first.total, first.total_logical), (3, 3));
        let page = engine.slice(first.token, 1, 5);
        assert!(!page.stale_session);
        let names: Vec<&str> = page.hits.iter().map(|h| h.name.as_str()).collect();
        assert_eq!(names, ["row-bb", "row-ccc"]);
        assert!(engine.slice(first.token, 9, 5).hits.is_empty());

        let victim = page.hits[0].entry_id;
        assert!(engine.volumes()[0].write().unwrap().delete_entry(victim));
        let after = engine.slice(first.token, 0, 5).hits;
        assert_eq!(after.len(), 3);
        assert_eq!(
            after.iter().map(|h| h.deleted).collect::<Vec<_>>(),
            [false, true, false]
        );
        assert_eq!(find(&engine, "row").total, 2);
        assert!(engine.slice(first.token, 0, 5).stale_session);

        let current = find(&engine, "row");
        engine.index(t.path().to_owned()).unwrap();
        wait(&engine);
        assert!(engine.slice(current.token, 0, 5).stale_session);
    }

    #[test]
    fn analysis_rejects_stale_references() {
        let t = TempDir::new("engine-analyze");
        std::fs::create_dir(t.path().join("sub")).unwrap();
        std::fs::write(t.path().join("sub").join("data.bin"), b"123").unwrap();
        let engine = Arc::new(Engine::default());
        engine.index(t.path().to_owned()).unwrap();
        wait(&engine);
        let res = find(&engine, "data");
        let hit = &find(&engine, "sub folder:").hits[0];
        let dir = EntryRef {
            vol_id: hit.vol_id,
            generation: hit.generation,
            entry_id: hit.entry_id,
        };
        let name = |v: &VolumeIndex, id| v.name(id).to_string_lossy().into_owned();
        assert_eq!(engine.with_dir(dir, name).unwrap(), "sub");
        let old = EntryRef {
            generation: dir.generation + 1,
            ..dir
        };
        assert_eq!(engine.with_dir(old, name).unwrap_err(), stale_generation());
        let file = EntryRef {
            entry_id: res.hits[0].entry_id,
            ..dir
        };
        assert!(engine.with_dir(file, name).is_err());

        // A later query superseded the session for `res`.
        assert_eq!(
            engine
                .distribution(res.token, SizeMode::Logical)
                .unwrap_err(),
            stale_generation()
        );
        let current = find(&engine, "data");
        let d = engine
            .distribution(current.token, SizeMode::Logical)
            .unwrap();
        assert_eq!((d.size, d.files, d.dirs.len()), (3, 1, 1));
    }

    #[test]
    fn explicit_scope_beyond_session_limit_keeps_folder_and_paging() {
        let t = TempDir::new("explicit-scope");
        let engine = Arc::new(Engine::default());
        for i in 0..=MAX_VOLUMES {
            let root = t.path().join(format!("p{i:02}"));
            std::fs::create_dir_all(root.join("sub")).unwrap();
            std::fs::write(root.join("sub").join(format!("item{i:02}.abc")), [0; 1536]).unwrap();
            engine.index(root).unwrap();
            wait(&engine);
        }
        assert_eq!(find(&engine, "ext:abc").total, MAX_VOLUMES);
        let status = engine.status().pop().unwrap();
        assert!(!status.searchable);
        let root = EntryRef {
            vol_id: status.vol_id,
            generation: status.generation.unwrap(),
            entry_id: 0,
        };
        let mut req = SearchRequest {
            text: "ext:abc".into(),
            scope: Some(root),
            limit: 1,
            ..Default::default()
        };
        let response = engine.search(&req).unwrap();
        assert_eq!(response.total, 1);
        assert_eq!(response.hits[0].name, "item32.abc");
        assert_eq!(
            engine.slice(response.token, 0, 1).hits[0].vol_id,
            root.vol_id
        );
        assert_eq!(
            engine
                .distribution(response.token, SizeMode::Logical)
                .unwrap()
                .size,
            1536
        );
        req.scope = Some(EntryRef {
            entry_id: response.hits[0].parent_id,
            ..root
        });
        assert_eq!(engine.search(&req).unwrap().hits[0].name, "item32.abc");
        engine.remove(root.vol_id);
        assert_eq!(engine.search(&req).unwrap_err().code, "scopeUnavailable");
    }

    #[test]
    fn scope_and_kind_restrict_results() {
        let t = TempDir::new("engine-scope");
        std::fs::create_dir(t.path().join("item-dir")).unwrap();
        std::fs::write(t.path().join("item-dir").join("item-inside"), b"x").unwrap();
        std::fs::write(t.path().join("item-outside"), b"x").unwrap();
        let engine = Arc::new(Engine::default());
        engine.index(t.path().to_owned()).unwrap();
        wait(&engine);
        let folder = find(&engine, "item-dir folder:").hits.remove(0);
        let mut request = SearchRequest {
            text: "item".into(),
            limit: 10,
            scope: Some(EntryRef {
                vol_id: folder.vol_id,
                generation: folder.generation,
                entry_id: folder.entry_id,
            }),
            ..SearchRequest::default()
        };
        assert_eq!(engine.search(&request).unwrap().hits[0].name, "item-inside");
        request.scope.as_mut().unwrap().generation += 1;
        assert_eq!(engine.search(&request).unwrap_err(), stale_generation());
        request.scope = None;
        request.kind = Kind::Folder;
        assert_eq!(engine.search(&request).unwrap().total, 1);
        request.text = "item file:".into();
        assert_eq!(engine.search(&request).unwrap().total, 0);
        request.text = "size:abc".into();
        assert_eq!(
            engine.search(&request).unwrap_err().code,
            "invalidSizeValue"
        );
    }

    #[test]
    fn failed_rebuild_keeps_published_time() {
        let t = TempDir::new("published");
        let engine = Arc::new(Engine::default());
        engine.index(t.path().to_owned()).unwrap();
        wait(&engine);
        let published = engine.status()[0].completed_at.unwrap();
        assert!(published > 0);
        let scan = Arc::new(Scan {
            cancel: AtomicBool::new(false),
            progress: ScanProgress::default(),
            started: Instant::now(),
        });
        let key = {
            let mut targets = engine.lock();
            let (key, target) = targets.iter_mut().next().unwrap();
            target.scan = Some(scan.clone());
            key.clone()
        };
        engine.finish(
            &key,
            &scan,
            Err(ScanError::Root(AppError::new("invalidFolder"))),
        );
        let status = &engine.status()[0];
        assert!(status.error.is_some());
        assert_eq!(status.completed_at, Some(published));
    }

    #[test]
    fn index_search_rebuild_and_stale_generation() {
        let t = TempDir::new("engine");
        std::fs::create_dir(t.path().join("sub")).unwrap();
        std::fs::write(t.path().join("sub").join("needle.txt"), b"12345").unwrap();
        let engine = Arc::new(Engine::default());
        engine.index(t.path().to_owned()).unwrap();
        wait(&engine);

        let status = &engine.status()[0];
        assert_eq!(status.scan_method, Some(ScanMethod::Walk));
        assert!(status.searchable && !status.hardlinks_deduplicated);
        assert_eq!(status.unread, 0);
        let res = find(&engine, "NEEDLE");
        assert_eq!(res.total, 1);
        let h = &res.hits[0];
        assert_eq!((h.logical_size, h.is_dir), (5, false));
        let path = engine
            .entry_path(h.vol_id, h.generation, h.entry_id)
            .unwrap();
        assert_eq!(path, t.path().join("sub").join("needle.txt"));
        let dir = &find(&engine, "sub").hits[0];
        assert_eq!((dir.logical_size, dir.files, dir.is_dir), (5, 1, true));

        // The subdirectory is already covered.
        assert!(engine.index(t.path().join("sub")).is_err());

        // Rebuild keeps vol_id, increments generation and invalidates old references.
        engine.index(t.path().to_owned()).unwrap();
        wait(&engine);
        let again = &find(&engine, "needle").hits[0];
        assert_eq!(
            (again.vol_id, again.generation),
            (h.vol_id, h.generation + 1)
        );
        assert_eq!(
            engine.entry_path(h.vol_id, h.generation, h.entry_id),
            Err(stale_generation())
        );
        assert_eq!(engine.entry_path(999, 1, 0), Err(stale_generation()));

        engine.remove(h.vol_id);
        assert!(engine.status().is_empty());
        // Re-adding a removed target assigns a new vol_id.
        engine.add_folder(t.path().to_owned()).unwrap();
        assert!(engine.status()[0].vol_id > h.vol_id);
        engine.remove(engine.status()[0].vol_id);
        assert_eq!(find(&engine, "needle").total, 0);
    }

    fn short_path(path: &Path) -> PathBuf {
        use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
        let wpath = crate::platform::wide(path);
        let mut buf = vec![0u16; 1024];
        let len = unsafe { GetShortPathNameW(wpath.as_ptr(), buf.as_mut_ptr(), 1024) };
        assert!(len > 0 && len < 1024);
        crate::platform::from_wide(&buf).into()
    }

    #[test]
    fn short_folder_alias_uses_long_paths_for_search_and_actions() {
        use recycle::{Reply, Request};

        let parent = TempDir::new("short-parent");
        let short = short_path(parent.path());
        if short.file_name() == parent.path().file_name() {
            eprintln!("Skipping short path regression: this volume did not provide an 8.3 alias");
            return;
        }
        // Simulate a short TEMP without changing the environment of concurrent tests.
        let root = TempDir::new_in(&short, "nested");
        assert_eq!(root.path().parent(), Some(parent.path()));
        let file = root.path().join("needle.txt");
        std::fs::write(&file, b"temporary").unwrap();
        let engine = Arc::new(Engine::default());
        engine
            .add_folder(short.join(root.path().file_name().unwrap()))
            .unwrap();
        wait(&engine);

        let hit = &find(&engine, "needle").hits[0];
        let displayed = format!(r"{}\{}", hit.parent_path, hit.name);
        assert_eq!(displayed, file.to_str().unwrap());
        let item = EntryRef {
            vol_id: hit.vol_id,
            generation: hit.generation,
            entry_id: hit.entry_id,
        };
        let key = shell::menu_identity(&file).unwrap();
        assert_eq!(
            engine.action_path(item, &displayed, Some(&key)).unwrap(),
            file
        );

        // Pin the indexed file for preview, then cancel without submitting a Shell operation.
        let request = Request::Prepare {
            path: displayed,
            menu_identity: Some(key),
        };
        let Reply::Preview { ticket, .. } = engine.recycle(item, request).unwrap() else {
            panic!("expected preview");
        };
        engine.recycle(item, Request::Cancel { ticket }).unwrap();
    }

    #[test]
    fn same_directory_by_another_name_is_already_included() {
        let t = TempDir::new("engine-alias");
        let real = t.path().join("a long directory name");
        std::fs::create_dir_all(real.join("sub")).unwrap();
        let junction = t.path().join("junction");
        crate::test_util::create_junction(&junction, &real);
        let engine = Arc::new(Engine::default());
        engine.add_folder(real.clone()).unwrap();
        wait(&engine);

        let mut aliases = vec![
            junction.clone(),
            junction.join("sub"),
            PathBuf::from(format!("{}\\", real.display())),
            PathBuf::from(real.to_string_lossy().to_uppercase()),
        ];
        let short = short_path(&real);
        if short == real {
            println!("Skipping short name test because 8.3 names are disabled on this volume");
        } else {
            aliases.push(short);
        }
        for alias in aliases {
            let err = engine.add_folder(alias.clone()).unwrap_err();
            assert!(err.code == "alreadyIndexed", "{}: {err}", alias.display());
        }
        assert_eq!(engine.status().len(), 1);

        // In reverse order, adding via a junction first records the canonical path.
        engine.remove(engine.status()[0].vol_id);
        engine.add_folder(junction).unwrap();
        wait(&engine);
        assert!(engine.add_folder(real.clone()).is_err());
        let root = PathBuf::from(&engine.status()[0].root);
        assert_eq!(root, final_path(&real).unwrap());
    }

    #[test]
    fn parent_target_replaces_child_target() {
        let t = TempDir::new("engine-cover");
        let sub = t.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        let engine = Arc::new(Engine::default());
        engine.index(sub).unwrap();
        engine.index(t.path().to_owned()).unwrap();
        wait(&engine);
        assert_eq!(engine.status().len(), 1);
        assert!(covers(Path::new(r"C:\"), Path::new(r"c:\Users")));
        assert!(!covers(Path::new(r"C:\ab"), Path::new(r"C:\abc")));
    }
}
