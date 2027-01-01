//! Confirm with a single-use backend ticket. The menu can veto a preview but only the backend pins the target.
use super::{read, stale_generation, Engine, EntryRef, ScanMethod, VolumeIndex};
use crate::error::AppError;
use crate::platform::shell::{self, Identity, Location, Pinned, RecycleOps};
use crate::watch::WatchState;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const VALID_FOR: Duration = Duration::from_secs(300);
const MAX_PENDING: usize = 64;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "camelCase")]
pub enum Request {
    Prepare {
        path: String,
        #[serde(rename = "menuIdentity")]
        menu_identity: Option<String>,
    },
    Confirm {
        path: String,
        ticket: u64,
    },
    Cancel {
        ticket: u64,
    },
}

#[derive(Serialize, Debug)]
#[serde(untagged)]
pub enum Reply {
    Preview {
        ticket: u64,
        directory: bool,
        files: u64,
        size: u64,
    },
    Moved {
        #[serde(rename = "indexUpdate")]
        index_update: IndexUpdate,
    },
    Cancelled,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum IndexUpdate {
    Auto,
    Syncing,
    Rebuild,
}

#[derive(Default)]
pub(super) struct Tickets {
    entries: BTreeMap<u64, Pending>,
    running: bool,
    closed: bool,
    submitted: std::collections::BTreeSet<(u64, u64)>,
}

// At most one expiry thread per engine. Hold no files, locks or engine references while waiting.
fn schedule_cleanup(table: &Arc<Mutex<Tickets>>, state: &mut Tickets) -> Result<(), AppError> {
    if state.running {
        return Ok(());
    }
    let weak = Arc::downgrade(table);
    std::thread::Builder::new()
        .name("recycle-expiry".into())
        .spawn(move || loop {
            let delay = {
                let Some(table) = weak.upgrade() else {
                    return;
                };
                let mut state = table.lock().unwrap_or_else(|e| e.into_inner());
                let now = Instant::now();
                state.entries.retain(|_, p| p.deadline > now);
                let Some(next) = state.entries.values().map(|p| p.deadline).min() else {
                    state.running = false;
                    return;
                };
                next.saturating_duration_since(now)
            };
            std::thread::sleep(delay);
        })
        .map_err(|e| AppError::detail("shellThreadExited", e))?;
    state.running = true;
    Ok(())
}

struct Active<'a> {
    engine: &'a Engine,
    id: (u64, u64),
}
impl Drop for Active<'_> {
    fn drop(&mut self) {
        let mut table = self
            .engine
            .pending_recycles
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if table.submitted.remove(&self.id) && table.submitted.is_empty() {
            self.engine.recycle_finished.notify_all();
        }
        self.engine
            .active_recycles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
    }
}

struct Pending {
    deadline: Instant,
    item: EntryRef,
    path: String,
    pinned: Pinned,
}

fn matches_index(v: &VolumeIndex, item: EntryRef, identity: Identity) -> bool {
    let id = item.entry_id;
    v.vol_id == item.vol_id
        && v.generation == item.generation
        && v.is_live(id)
        && v.is_dir(id) == identity.directory
        && (v.scan_method != ScanMethod::Mft
            || (v.volume_serial == Some(identity.volume) && v.ids_of(identity.frn).contains(&id)))
}

impl Engine {
    // Recycling only reports whether the watcher can take over. The original watcher maintains the published index.
    fn index_update(&self, vol_id: u64) -> IndexUpdate {
        let mut targets = self.lock();
        let Some(t) = targets.values_mut().find(|t| t.vol_id == vol_id) else {
            return IndexUpdate::Rebuild;
        };
        if let Some(volume) = &t.volume {
            let v = read(volume);
            match t.watch_state(&v) {
                WatchState::Directory | WatchState::Usn => return IndexUpdate::Auto,
                WatchState::Syncing => return IndexUpdate::Syncing,
                _ => {}
            }
        }
        t.needs_resync = true;
        IndexUpdate::Rebuild
    }

    /// Close submissions. On true, wait in the background for pending operations to finish verification.
    pub fn close_recycles(&self) -> bool {
        let mut table = self
            .pending_recycles
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        table.closed = true;
        table.entries.clear();
        !table.submitted.is_empty()
    }

    pub fn wait_recycles(&self) {
        let table = self
            .pending_recycles
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        drop(
            self.recycle_finished
                .wait_while(table, |t| !t.submitted.is_empty())
                .unwrap_or_else(|e| e.into_inner()),
        );
    }

    fn submission(&self, id: (u64, u64)) -> shell::Submit {
        let tickets = self.pending_recycles.clone();
        Box::new(move || {
            let mut table = tickets.lock().unwrap_or_else(|e| e.into_inner());
            if table.closed {
                return Err(AppError::new("recycleExpired"));
            }
            table.submitted.insert(id);
            Ok(())
        })
    }

    fn claim(&self, identity: Identity, path: &Path) -> Result<Active<'_>, AppError> {
        let mut active = self
            .active_recycles
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let id = (identity.volume, identity.frn);
        // Pinning verified canonical paths. Compare components to avoid treating shared sibling prefixes as ancestry.
        if active.contains_key(&id)
            || active
                .values()
                .any(|p| path.starts_with(p) || p.starts_with(path))
        {
            return Err(AppError::new("recycleConflict"));
        }
        active.insert(id, path.to_owned());
        Ok(Active { engine: self, id })
    }

    pub fn recycle(&self, item: EntryRef, request: Request) -> Result<Reply, AppError> {
        self.recycle_with(item, request, &shell::WindowsRecycle)
    }

    fn recycle_with(
        &self,
        item: EntryRef,
        request: Request,
        ops: &impl RecycleOps,
    ) -> Result<Reply, AppError> {
        let pending = || {
            self.pending_recycles
                .lock()
                .unwrap_or_else(|e| e.into_inner())
        };
        let expired = || AppError::new("recycleExpired");
        if let Request::Prepare {
            path,
            menu_identity,
        } = request
        {
            let target = self.check_recycle(item, &path)?;
            let pinned = ops.inspect(&target)?;
            pinned.identity.check_menu(menu_identity.as_deref())?;
            let (files, size) = self.validate_snapshot(item, &path, &pinned)?;
            let mut tickets = pending();
            if tickets.closed {
                return Err(expired());
            }
            schedule_cleanup(&self.pending_recycles, &mut tickets)?;
            let tickets = &mut tickets.entries;
            tickets.retain(|_, p| p.deadline > Instant::now());
            if tickets.len() >= MAX_PENDING {
                return Err(AppError::new("recycleBusy"));
            }
            let ticket = self.next_recycle.fetch_add(1, Ordering::Relaxed) + 1;
            let directory = pinned.identity.directory;
            tickets.insert(
                ticket,
                Pending {
                    deadline: Instant::now() + VALID_FOR,
                    item,
                    path,
                    pinned,
                },
            );
            return Ok(Reply::Preview {
                ticket,
                directory,
                files,
                size,
            });
        }
        let (ticket, path) = match request {
            Request::Cancel { ticket } => {
                pending().entries.remove(&ticket);
                return Ok(Reply::Cancelled);
            }
            Request::Confirm { ticket, path } => (ticket, path),
            Request::Prepare { .. } => unreachable!(),
        };
        // Consume the ticket before execution. Every failure requires a fresh preview and confirmation.
        let saved = pending().entries.remove(&ticket).ok_or_else(expired)?;
        if saved.item != item || saved.path != path || Instant::now() >= saved.deadline {
            return Err(expired());
        }
        let active = self.claim(saved.pinned.identity, Path::new(&path))?;
        let target = self.check_recycle(item, &path)?;
        let live = ops.inspect(&target)?;
        if live.identity != saved.pinned.identity {
            return Err(AppError::new("identityChanged"));
        }
        self.validate_snapshot(item, &path, &live)?;
        log::info!("Recycle requested for {}", target.display());
        if pending().closed {
            return Err(expired());
        }
        let result = ops.perform(&target, live.identity, self.submission(active.id));
        if result.as_ref().is_err_and(|e| e.code == "recycleExpired") {
            return Err(expired());
        }
        // Check disk even on failure or missing callbacks. A missing source alone cannot prove the destination.
        let mut location = ops.location(&target, &saved.pinned);
        if location == Location::Unknown {
            // Recheck disk once for external renames or transient access failures. Never retry the Shell operation.
            location = ops.location(&target, &saved.pinned);
        }
        match (location, result) {
            (Location::Recycled, Ok(())) => Ok(Reply::Moved {
                index_update: self.index_update(item.vol_id),
            }),
            (Location::Original, Err(error)) => Err(error),
            (location, result) => {
                let mut error = if location == Location::Recycled {
                    AppError::with(
                        "recycleMovedWarning",
                        serde_json::json!({"indexUpdate":self.index_update(item.vol_id)}),
                    )
                } else {
                    AppError::new("recycleUnverified")
                };
                if let Err(cause) = result {
                    if cause.code == "recycleAborted" {
                        error.params["stopQueue"] = true.into();
                    }
                    error.detail = Some(cause.to_string());
                }
                log::warn!("Recycle result {location:?} {error} {}", target.display());
                Err(error)
            }
        }
    }

    fn validate_snapshot(
        &self,
        item: EntryRef,
        path: &str,
        pinned: &Pinned,
    ) -> Result<(u64, u64), AppError> {
        for volume in self.volumes() {
            let v = read(&volume);
            if v.vol_id != item.vol_id {
                continue;
            }
            if v.generation != item.generation {
                return Err(stale_generation());
            }
            if !matches_index(&v, item, pinned.identity)
                || v.path_of(item.entry_id).to_str() != Some(path)
            {
                return Err(AppError::new("identityChanged"));
            }
            if pinned.identity.directory {
                let stats = v
                    .dir_stats(item.entry_id)
                    .ok_or_else(|| AppError::new("identityUnavailable"))?;
                return Ok((stats.subtree_files, stats.subtree_logical));
            }
            return Ok((1, pinned.size));
        }
        Err(stale_generation())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TempDir;
    use std::cell::Cell;

    #[derive(Default)]
    struct Mock {
        destination: Option<std::path::PathBuf>,
        alter: Option<fn(&mut Identity)>,
        missing: bool,
        failure: Option<AppError>,
        location: Location,
        calls: Cell<u32>,
        checks: Cell<u32>,
    }

    impl RecycleOps for Mock {
        fn inspect(&self, path: &Path) -> Result<Pinned, AppError> {
            if self.missing {
                return Err(AppError::new("itemGone"));
            }
            let mut pinned = shell::pin(path)?;
            if let Some(alter) = self.alter {
                alter(&mut pinned.identity)
            }
            Ok(pinned)
        }

        fn perform(&self, path: &Path, _: Identity, submit: shell::Submit) -> Result<(), AppError> {
            submit()?;
            if self.location == Location::Recycled {
                std::fs::rename(
                    path,
                    self.destination
                        .clone()
                        .unwrap_or_else(|| path.with_extension("moved")),
                )
                .unwrap();
            }
            self.calls.set(self.calls.get() + 1);
            self.failure.clone().map_or(Ok(()), Err)
        }

        fn location(&self, _: &Path, _: &Pinned) -> Location {
            self.checks.set(self.checks.get() + 1);
            self.location
        }
    }

    fn fixture(name: &str) -> (TempDir, Arc<Engine>, EntryRef, EntryRef) {
        let tmp = TempDir::new(name);
        std::fs::write(tmp.path().join("test.txt"), b"temporary").unwrap();
        std::fs::create_dir(tmp.path().join("folder")).unwrap();
        std::fs::write(tmp.path().join("folder").join("child.txt"), b"temporary").unwrap();
        let engine = Arc::new(Engine::default());
        engine.index(tmp.path().to_owned()).unwrap();
        for _ in 0..500 {
            if engine.status()[0].generation.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let volume = engine.first_volume();
        let v = read(&volume);
        let entry = |name: &str| EntryRef {
            vol_id: v.vol_id,
            generation: v.generation,
            entry_id: v.children(0).find(|&id| v.name(id) == name).unwrap(),
        };
        (tmp, engine, entry("test.txt"), entry("folder"))
    }

    fn stop_watch(engine: &Engine) {
        let watcher = engine.lock().values_mut().next().unwrap().watcher.take();
        if let Some(w) = watcher {
            w.suspend();
        }
    }

    fn prepare(engine: &Engine, item: EntryRef) -> Request {
        let path = engine
            .entry_path(item.vol_id, item.generation, item.entry_id)
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        let Reply::Preview {
            ticket,
            directory,
            size,
            ..
        } = engine
            .recycle_with(
                item,
                Request::Prepare {
                    path: path.clone(),
                    menu_identity: None,
                },
                &Mock::default(),
            )
            .unwrap()
        else {
            panic!("expected preview")
        };
        if !directory {
            assert_eq!(size, 9);
        }
        Request::Confirm { ticket, path }
    }

    #[test]
    fn menu_replacement() {
        let (tmp, engine, item, _) = fixture("menu-replace");
        let outside = TempDir::new("menu-outside");
        let path = tmp.path().join("test.txt");
        let expected = path.to_str().unwrap();
        let before = shell::menu_identity(&path).unwrap();
        stop_watch(&engine);
        let refresh = || {
            assert!(
                listener(&engine.first_volume(), tmp.path(), &Default::default())
                    .reconcile(0, Default::default())
            )
        };
        let preview = |key: &str| {
            engine.recycle_with(
                item,
                Request::Prepare {
                    path: expected.to_owned(),
                    menu_identity: Some(key.to_owned()),
                },
                &Mock::default(),
            )
        };
        std::fs::write(tmp.path().join("other.txt"), b"another").unwrap();
        refresh();
        assert_eq!(
            engine.action_path(item, expected, Some(&before)).unwrap(),
            path
        );
        let Reply::Preview { ticket, .. } = preview(&before).unwrap() else {
            panic!()
        };
        std::fs::rename(&path, outside.path().join("old.txt")).unwrap();
        std::fs::write(&path, b"different").unwrap();
        refresh();
        let after = shell::menu_identity(&path).unwrap();
        assert_ne!(before, after);
        assert_eq!(
            engine
                .action_path(item, expected, Some(&before))
                .unwrap_err()
                .code,
            "menuReplaced"
        );
        assert_eq!(preview(&before).unwrap_err().code, "menuReplaced");
        // The initial ID read fails. A same-name replacement occurs before a successful second read.
        assert_eq!(
            engine
                .action_path(item, expected, Some(""))
                .unwrap_err()
                .code,
            "menuRetry"
        );
        assert_eq!(preview("").unwrap_err().code, "menuRetry");
        // Issue tickets normally for actions outside the menu.
        let Request::Confirm { ticket: extra, .. } = prepare(&engine, item) else {
            panic!()
        };
        engine
            .recycle(item, Request::Cancel { ticket: extra })
            .unwrap();
        let confirm = Request::Confirm {
            ticket,
            path: expected.to_owned(),
        };
        assert_eq!(
            engine
                .recycle_with(item, confirm, &Mock::default())
                .unwrap_err()
                .code,
            "identityChanged"
        );
        assert_eq!(engine.action_path(item, expected, None).unwrap(), path);
        assert_eq!(
            engine.action_path(item, expected, Some(&after)).unwrap(),
            path
        );
        let Reply::Preview { ticket, size, .. } = preview(&after).unwrap() else {
            panic!()
        };
        assert_eq!(size, 9);
        engine.recycle(item, Request::Cancel { ticket }).unwrap();
    }

    #[test]
    fn valid_tickets_still_check_path_and_generation_after_refresh() {
        let (_tmp, engine, file, _) = fixture("recycle-refresh");
        stop_watch(&engine);
        let renamed = prepare(&engine, file);
        let rebuilt = prepare(&engine, file);
        let ops = Mock::default();
        let volume = engine.first_volume();
        assert!(volume.write().unwrap().move_or_rename(
            file.entry_id,
            0,
            std::ffi::OsStr::new("renamed.txt")
        ));
        assert_eq!(
            engine.recycle_with(file, renamed, &ops).unwrap_err().code,
            "pathChanged"
        );
        volume.write().unwrap().generation += 1;
        assert_eq!(
            engine.recycle_with(file, rebuilt, &ops).unwrap_err().code,
            "staleGeneration"
        );
        assert_eq!(ops.calls.get(), 0);
    }

    #[test]
    fn refuses_replaced_objects_before_calling_shell() {
        let (_tmp, engine, file, folder) = fixture("recycle-ids");
        for (item, ops, code) in [
            (
                file,
                Mock {
                    alter: Some(|id| id.frn += 1),
                    ..Default::default()
                },
                "identityChanged",
            ),
            (
                file,
                Mock {
                    alter: Some(|id| id.volume += 1),
                    ..Default::default()
                },
                "identityChanged",
            ),
            (
                folder,
                Mock {
                    alter: Some(|id| id.directory = false),
                    ..Default::default()
                },
                "identityChanged",
            ),
            (
                file,
                Mock {
                    missing: true,
                    ..Default::default()
                },
                "itemGone",
            ),
        ] {
            let pending = prepare(&engine, item);
            assert_eq!(
                engine.recycle_with(item, pending, &ops).unwrap_err().code,
                code
            );
            assert_eq!(ops.calls.get(), 0);
            assert!(read(&engine.first_volume()).is_live(item.entry_id));
        }
    }

    #[test]
    fn cancellation_consumes_ticket_and_mismatched_path_cannot_be_replayed() {
        let (_tmp, engine, item, _) = fixture("recycle-cancel");
        let ops = Mock::default();
        let Request::Confirm { ticket, path } = prepare(&engine, item) else {
            unreachable!()
        };
        engine
            .recycle_with(item, Request::Cancel { ticket }, &ops)
            .unwrap();
        assert_eq!(
            engine
                .recycle_with(item, Request::Confirm { ticket, path }, &ops)
                .unwrap_err()
                .code,
            "recycleExpired"
        );
        let Request::Confirm { ticket, path } = prepare(&engine, item) else {
            unreachable!()
        };
        assert_eq!(
            engine
                .recycle_with(
                    item,
                    Request::Confirm {
                        ticket,
                        path: format!("{path}x")
                    },
                    &ops
                )
                .unwrap_err()
                .code,
            "recycleExpired"
        );
        assert_eq!(
            engine
                .recycle_with(item, Request::Confirm { ticket, path }, &ops)
                .unwrap_err()
                .code,
            "recycleExpired"
        );
        assert_eq!(ops.calls.get(), 0);
    }

    #[test]
    fn cancellation_quota_and_unknown_never_imply_success() {
        let (_tmp, engine, item, _) = fixture("recycle-receipts");
        for code in [
            Some("recycleAborted"),
            Some("recycleQuota"),
            Some("recycleFailed"),
            Some("recycleUnverified"),
            None,
        ] {
            let ops = Mock {
                failure: code.map(AppError::new),
                ..Default::default()
            };
            let result = engine.recycle_with(item, prepare(&engine, item), &ops);
            assert_eq!(
                result.unwrap_err().code,
                code.unwrap_or("recycleUnverified")
            );
            assert_eq!((ops.calls.get(), ops.checks.get()), (1, 1));
            assert!(read(&engine.first_volume()).is_live(item.entry_id));
        }
    }

    #[test]
    fn offline_results_require_rebuild_and_never_mutate_the_index() {
        let (_tmp, engine, file, folder) = fixture("recycle-partial");
        stop_watch(&engine);
        let ok = Mock {
            location: Location::Recycled,
            ..Default::default()
        };
        let failure = Mock {
            failure: Some(AppError::new("recycleFailed")),
            ..Default::default()
        };
        let a = prepare(&engine, file);
        let b = prepare(&engine, folder);
        let reply = engine.recycle_with(file, a, &ok).unwrap();
        assert_eq!(
            serde_json::to_value(reply).unwrap(),
            serde_json::json!({"indexUpdate":"rebuild"})
        );
        assert_eq!(engine.status()[0].watch, WatchState::NeedsResync);
        assert!(!engine.status()[0].scanning);
        assert!(engine.recycle_with(folder, b, &failure).is_err());
        let volume = engine.first_volume();
        assert!(read(&volume).is_live(file.entry_id));
        assert!(read(&volume).is_live(folder.entry_id));
        let inconclusive = Mock {
            location: Location::Recycled,
            failure: Some(AppError::new("recycleUnverified")),
            ..Default::default()
        };
        let warning = engine
            .recycle_with(folder, prepare(&engine, folder), &inconclusive)
            .unwrap_err();
        assert_eq!(warning.code, "recycleMovedWarning");
        assert_eq!(warning.params["indexUpdate"], "rebuild");
        assert!(read(&volume).is_live(folder.entry_id));
    }

    #[test]
    fn overlapping_operations_are_exclusive_until_disk_check_finishes() {
        use std::sync::mpsc::{channel, Receiver, Sender};
        struct Held(Sender<()>, Receiver<()>);
        impl RecycleOps for Held {
            fn perform(
                &self,
                _: &Path,
                _: Identity,
                submit: shell::Submit,
            ) -> Result<(), AppError> {
                submit()?;
                Ok(())
            }
            fn location(&self, _: &Path, _: &Pinned) -> Location {
                self.0.send(()).unwrap();
                self.1.recv_timeout(Duration::from_secs(5)).unwrap();
                Location::Original
            }
        }
        let (tmp, e, file, folder) = fixture("exclusive");
        let volume = e.first_volume();
        let child = EntryRef {
            entry_id: read(&volume).children(folder.entry_id).next().unwrap(),
            ..folder
        };
        let id = shell::pin(&tmp.path().join("test.txt")).unwrap().identity;
        {
            let _held = e.claim(id, &tmp.path().join("test.txt")).unwrap();
            assert!(e.claim(id, &tmp.path().join("another-link")).is_err());
        }
        for (a, b, other_item) in [
            (file, file, folder),
            (folder, child, file),
            (child, folder, file),
        ] {
            let first = prepare(&e, a);
            let second = prepare(&e, b);
            let (entered, wait) = channel();
            let (release, exit) = channel();
            let other = e.clone();
            let thread =
                std::thread::spawn(move || other.recycle_with(a, first, &Held(entered, exit)));
            wait.recv_timeout(Duration::from_secs(5)).unwrap();
            let ops = Mock::default();
            let result = e.recycle_with(b, second, &ops);
            // Unrelated directories can preview and confirm independently. Never hold the index lock across Shell calls.
            let unrelated = e.recycle_with(other_item, prepare(&e, other_item), &Mock::default());
            release.send(()).unwrap();
            assert_eq!(
                thread.join().unwrap().unwrap_err().code,
                "recycleUnverified"
            );
            assert_eq!(result.unwrap_err().code, "recycleConflict");
            assert_eq!(ops.calls.get(), 0);
            assert_eq!(unrelated.unwrap_err().code, "recycleUnverified");
            assert!(e.active_recycles.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn cancellation_after_external_rename_is_unknown_and_stops_queue() {
        struct Renamed(Cell<u32>);
        impl RecycleOps for Renamed {
            fn perform(
                &self,
                p: &Path,
                _: Identity,
                submit: shell::Submit,
            ) -> Result<(), AppError> {
                submit()?;
                std::fs::rename(p, p.with_file_name("elsewhere.txt")).unwrap();
                Err(AppError::new("recycleAborted"))
            }
            fn location(&self, p: &Path, original: &Pinned) -> Location {
                self.0.set(self.0.get() + 1);
                shell::WindowsRecycle.location(p, original)
            }
        }
        let (_tmp, e, file, _) = fixture("renamed");
        let ops = Renamed(Cell::new(0));
        let err = e.recycle_with(file, prepare(&e, file), &ops).unwrap_err();
        assert_eq!(err.code, "recycleUnverified");
        assert_eq!(err.params["stopQueue"], true);
        assert!(err.detail.unwrap().contains("recycleAborted"));
        assert_eq!(ops.0.get(), 2);
    }

    #[test]
    fn timeout_and_window_destruction_release_pending_handles() {
        let (tmp, e, file, _) = fixture("expiry");
        let table = &e.pending_recycles;
        {
            let path = tmp.path().join("test.txt");
            let mut state = table.lock().unwrap();
            state.entries.insert(
                0,
                Pending {
                    deadline: Instant::now() + Duration::from_millis(30),
                    item: file,
                    path: path.to_str().unwrap().into(),
                    pinned: shell::pin(&path).unwrap(),
                },
            );
            schedule_cleanup(table, &mut state).unwrap();
        }
        for _ in 0..200 {
            if table.lock().unwrap().entries.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(table.lock().unwrap().entries.is_empty());
        let req = prepare(&e, file);
        e.close_recycles();
        assert!(table.lock().unwrap().entries.is_empty());
        assert_eq!(
            e.recycle_with(file, req, &Mock::default())
                .unwrap_err()
                .code,
            "recycleExpired"
        );
    }

    #[test]
    fn closing_during_inspect_or_shell_preparation_blocks_submission() {
        struct Close<'a>(&'a Engine, bool);
        impl RecycleOps for Close<'_> {
            fn inspect(&self, path: &Path) -> Result<Pinned, AppError> {
                if self.1 {
                    assert!(!self.0.close_recycles());
                }
                shell::pin(path)
            }
            fn perform(
                &self,
                _: &Path,
                _: Identity,
                submit: shell::Submit,
            ) -> Result<(), AppError> {
                assert!(!self.1);
                assert!(!self.0.close_recycles());
                submit()?;
                panic!("submitted after close")
            }
            fn location(&self, _: &Path, _: &Pinned) -> Location {
                panic!("nothing submitted")
            }
        }
        for during_inspect in [true, false] {
            let (_tmp, e, item, _) = fixture("close-before-submit");
            let err = e
                .recycle_with(item, prepare(&e, item), &Close(&e, during_inspect))
                .unwrap_err();
            assert_eq!(err.code, "recycleExpired");
        }
    }

    #[test]
    fn closing_waits_for_submitted_disk_check() {
        use std::sync::mpsc::{channel, Receiver, Sender};
        struct Paused(Sender<()>, Receiver<()>);
        impl RecycleOps for Paused {
            fn perform(
                &self,
                _: &Path,
                _: Identity,
                submit: shell::Submit,
            ) -> Result<(), AppError> {
                submit()
            }
            fn location(&self, _: &Path, _: &Pinned) -> Location {
                self.0.send(()).unwrap();
                self.1.recv_timeout(Duration::from_secs(5)).unwrap();
                Location::Original
            }
        }
        let (_tmp, e, item, _) = fixture("close-after-submit");
        let req = prepare(&e, item);
        let (tx, rx) = channel();
        let (release, wait) = channel();
        let other = e.clone();
        let worker = std::thread::spawn(move || other.recycle_with(item, req, &Paused(tx, wait)));
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(e.close_recycles());
        let (done, finished) = channel();
        let other = e.clone();
        let waiter = std::thread::spawn(move || {
            other.wait_recycles();
            done.send(()).unwrap();
        });
        assert!(finished.recv_timeout(Duration::from_millis(30)).is_err());
        release.send(()).unwrap();
        finished.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(
            worker.join().unwrap().unwrap_err().code,
            "recycleUnverified"
        );
        waiter.join().unwrap();
        assert!(!e.close_recycles());
    }

    #[test]
    fn reconciled_replacement_survives_old_recycle_result() {
        struct Replace<'a>(&'a Engine, EntryRef);
        impl RecycleOps for Replace<'_> {
            fn perform(
                &self,
                path: &Path,
                _: Identity,
                submit: shell::Submit,
            ) -> Result<(), AppError> {
                submit()?;
                std::fs::rename(path, path.with_file_name("elsewhere.txt")).unwrap();
                Ok(())
            }
            fn location(&self, path: &Path, original: &Pinned) -> Location {
                assert!(!path.exists());
                let snapshot = Location::Recycled;
                std::fs::write(path, [1; 20]).unwrap();
                assert_ne!(original.identity, shell::pin(path).unwrap().identity);
                let volume = self.0.first_volume();
                let root = path.parent().unwrap();
                assert!(
                    listener(&volume, root, &Default::default()).reconcile(0, Default::default())
                );
                let v = read(&volume);
                assert!(v.is_live(self.1.entry_id));
                assert_eq!(v.cold(self.1.entry_id).logical_size, 20);
                snapshot
            }
        }
        let (_tmp, e, file, _) = fixture("replacement");
        stop_watch(&e);
        e.recycle_with(file, prepare(&e, file), &Replace(&e, file))
            .unwrap();
        let volume = e.first_volume();
        assert!(
            read(&volume).is_live(file.entry_id),
            "new entry deleted by old result"
        );
        let result = e
            .search(&super::super::SearchRequest {
                text: "test.txt".into(),
                limit: 10,
                ..Default::default()
            })
            .unwrap();
        assert_eq!((result.total, result.total_logical), (1, 20));
        assert_eq!(read(&volume).dir_stats(0).unwrap().subtree_logical, 38);
    }

    #[test]
    fn mft_requires_volume_and_full_frn() {
        let (_tmp, engine, file, _) = fixture("recycle-mft");
        let volume = engine.first_volume();
        let mut v = volume.write().unwrap();
        let id = Identity {
            volume: 42,
            frn: (7 << 48) | 88,
            directory: false,
        };
        v.scan_method = ScanMethod::Mft;
        v.set_frns(vec![(id.frn, file.entry_id)]);
        assert!(!matches_index(&v, file, id));
        v.volume_serial = Some(id.volume);
        assert!(matches_index(&v, file, id));
        assert!(!matches_index(
            &v,
            file,
            Identity {
                frn: (8 << 48) | 88,
                ..id
            }
        ));
        assert!(!matches_index(&v, file, Identity { volume: 99, ..id }));
    }

    fn listener<'a>(
        volume: &'a super::super::Volume,
        root: &Path,
        stop: &'a std::sync::atomic::AtomicBool,
    ) -> crate::watch::sync::Sync<'a> {
        use crate::ingest::walk::{cluster_size, verbatim};
        crate::watch::sync::Sync {
            volume,
            root: verbatim(root),
            cluster: cluster_size(root),
            stop,
        }
    }

    #[test]
    fn delayed_rename_rechecks_both_reused_folder_names() {
        use crate::watch::sync::Change::{Rename, Touch};
        for live in [false, true] {
            let (tmp, e, _, folder) = fixture("rename-race");
            if !live {
                stop_watch(&e);
            }
            let outside = TempDir::new("rename-dest");
            let p = tmp.path().join("folder");
            let reply = e
                .recycle_with(
                    folder,
                    prepare(&e, folder),
                    &Mock {
                        location: Location::Recycled,
                        destination: Some(outside.path().join("original")),
                        ..Default::default()
                    },
                )
                .unwrap();
            assert_eq!(
                serde_json::to_value(reply).unwrap()["indexUpdate"],
                if live { "auto" } else { "rebuild" }
            );
            std::fs::create_dir(&p).unwrap();
            std::fs::write(p.join("interim.txt"), [0; 11]).unwrap();
            std::fs::rename(&p, tmp.path().join("other")).unwrap();
            std::fs::create_dir(&p).unwrap();
            std::fs::write(p.join("new.txt"), [0; 21]).unwrap();
            let v = e.first_volume();
            if live {
                for _ in 0..300 {
                    if read(&v).dir_stats(0).unwrap().subtree_logical == 41 {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            } else {
                listener(&v, tmp.path(), &Default::default()).apply(&[
                    Touch("folder".into()),
                    Touch(r"folder\interim.txt".into()),
                    Rename("folder".into(), "other".into()),
                    Touch("folder".into()),
                    Touch(r"folder\new.txt".into()),
                ]);
            }
            let index = read(&v);
            for (dir, name) in [("other", "interim.txt"), ("folder", "new.txt")] {
                let d = index.find_child(0, dir.as_ref()).unwrap();
                assert_eq!(
                    index.children(d).map(|i| index.name(i)).collect::<Vec<_>>(),
                    [name]
                );
            }
            assert_eq!(index.dir_stats(0).unwrap().subtree_logical, 41);
        }
    }

    #[test]
    fn stale_child_event_stops_at_replacement_junction() {
        use crate::watch::sync::Change::Touch;
        let (tmp, e, _, _) = fixture("junction-race");
        stop_watch(&e);
        let outside = TempDir::new("junction-dest");
        let p = tmp.path().join("folder");
        std::fs::rename(p.join("child.txt"), outside.path().join("original")).unwrap();
        std::fs::rename(&p, tmp.path().join("old")).unwrap();
        std::fs::write(outside.path().join("child.txt"), [0; 731]).unwrap();
        crate::test_util::create_junction(&p, outside.path());
        let v = e.first_volume();
        listener(&v, tmp.path(), &Default::default()).apply(&[Touch(r"folder\child.txt".into())]);
        let index = read(&v);
        assert_eq!(index.dir_stats(0).unwrap().subtree_logical, 9);
        let d = index.find_child(0, "folder".as_ref()).unwrap();
        assert_ne!(index.hot(d).flags & super::super::F_LINK, 0);
    }

    #[test]
    fn mft_path_refresh_invalidates_hardlink_precision() {
        use crate::watch::sync::Change::Touch;
        let (tmp, e, file, _) = fixture("mft-links");
        stop_watch(&e);
        let original = tmp.path().join("test.txt");
        let second = tmp.path().join("second.txt");
        std::fs::hard_link(&original, &second).unwrap();
        let v = e.first_volume();
        let stop = Default::default();
        let sync = listener(&v, tmp.path(), &stop);
        sync.apply(&[Touch("second.txt".into())]);
        let old = shell::pin(&second).unwrap();
        {
            let mut index = v.write().unwrap();
            let id = index.find_child(0, "second.txt".as_ref()).unwrap();
            index.scan_method = ScanMethod::Mft;
            index.set_frns(vec![
                (old.identity.frn, file.entry_id),
                (old.identity.frn, id),
            ]);
            index.recompute_link_primary(old.identity.frn);
            assert_eq!(index.dir_stats(0).unwrap().subtree_logical, 18);
        }
        assert!(e.status()[0].hardlinks_deduplicated);
        let outside = TempDir::new("links-dest");
        std::fs::rename(&second, outside.path().join("original")).unwrap();
        std::fs::write(&second, [0; 37]).unwrap();
        assert_ne!(shell::pin(&second).unwrap().identity, old.identity);
        sync.apply(&[Touch("second.txt".into())]);
        let s = &e.status()[0];
        assert!(!s.hardlinks_deduplicated);
        assert_eq!(s.watch, WatchState::NeedsResync);
        assert_eq!(e.index_update(file.vol_id), IndexUpdate::Rebuild);
    }

    #[test]
    fn inbound_folder_replaces_old_children_in_one_batch() {
        let (tmp, e, file, _) = fixture("watch-inbound");
        let outside = TempDir::new("watch-inbound-other");
        let alt = outside.path().join("alt");
        std::fs::create_dir(&alt).unwrap();
        std::fs::write(alt.join("replacement.txt"), [1; 8192]).unwrap();
        let folder = tmp.path().join("folder");
        std::fs::rename(&folder, outside.path().join("original")).unwrap();
        std::fs::rename(alt, folder).unwrap();
        assert_eq!(e.index_update(file.vol_id), IndexUpdate::Auto);
        std::fs::write(tmp.path().join("proof.txt"), b"x").unwrap();
        let volume = e.first_volume();
        for _ in 0..300 {
            if read(&volume).dir_stats(0).unwrap().subtree_logical == 8202 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let v = read(&volume);
        assert!(v.find_child(0, "proof.txt".as_ref()).is_some());
        assert_eq!(v.dir_stats(0).unwrap().subtree_logical, 8202);
        let dir = v.find_child(0, "folder".as_ref()).unwrap();
        assert!(v.find_child(dir, "child.txt".as_ref()).is_none());
        assert!(v.find_child(dir, "replacement.txt".as_ref()).is_some());
    }

    #[test]
    fn overflow_reports_syncing_until_reconciled() {
        use crate::watch::{rdcw::Listener, Source};
        let (tmp, e, file, _) = fixture("watch-overflow-status");
        stop_watch(&e);
        let listener = Listener::open(tmp.path(), 4096).unwrap();
        for i in 0..500 {
            std::fs::write(tmp.path().join(format!("overflow-{i}.txt")), b"x").unwrap();
        }
        let volume = e.first_volume();
        e.watch(
            e.lock().values_mut().next().unwrap(),
            Source::Directory(listener),
            volume.clone(),
        );
        for _ in 0..300 {
            if e.status()[0].watch == WatchState::Syncing {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(e.status()[0].watch, WatchState::Syncing);
        assert_eq!(
            serde_json::to_value(e.index_update(file.vol_id)).unwrap(),
            "syncing"
        );
        for _ in 0..600 {
            if e.status()[0].watch == WatchState::Directory {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(e.index_update(file.vol_id), IndexUpdate::Auto);
        assert_eq!(read(&volume).dir_stats(0).unwrap().subtree_files, 502);
        assert_eq!(e.status()[0].generation, Some(file.generation));
    }
}
