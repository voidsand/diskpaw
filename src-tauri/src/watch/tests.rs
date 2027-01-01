use std::ffi::OsStr;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use super::sync::{Change, Sync};
use super::usn::{state, sync_files};
use super::*;
use crate::engine::volume::{F_DIR, F_HARDLINK, F_HIDDEN_META};
use crate::engine::{Engine, SearchRequest};
use crate::ingest::mft::build::FileState;
use crate::ingest::walk::{cluster_size, verbatim, WalkScanner};
use crate::ingest::{ScanProgress, VolumeScanner};
use crate::test_util::TempDir;

fn find(engine: &Engine, text: &str) -> Vec<(String, u64)> {
    let request = SearchRequest {
        text: text.into(),
        limit: 100,
        ..SearchRequest::default()
    };
    let response = engine.search(&request).unwrap();
    let mut hits: Vec<_> = response
        .hits
        .into_iter()
        .map(|h| {
            let path = format!("{}\\{}", h.parent_path, h.name);
            (path, h.logical_size)
        })
        .collect();
    hits.sort();
    hits
}

fn eventually(what: &str, mut ok: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(10);
    while !ok() {
        assert!(Instant::now() < until, "Timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Exercise creation, modification, rename, move and deletion via real `ReadDirectoryChangesW` events.
#[test]
fn directory_watch_follows_the_disk() {
    let t = TempDir::new("watch-live");
    std::fs::create_dir(t.path().join("a")).unwrap();
    std::fs::create_dir(t.path().join("b")).unwrap();
    let engine = Arc::new(Engine::default());
    engine.index(t.path().to_owned()).unwrap();
    eventually("scan", || !engine.status()[0].scanning);
    assert_eq!(engine.status()[0].watch, WatchState::Directory);
    let generation = engine.status()[0].generation;
    let size = |text: &str| find(&engine, text).first().map(|h| h.1);

    let file = t.path().join("a").join("note.txt");
    std::fs::write(&file, b"123").unwrap();
    eventually("creation", || size("note") == Some(3));
    std::fs::write(&file, b"1234567").unwrap();
    eventually("modification", || {
        size("note") == Some(7) && size("a folder:") == Some(7)
    });

    let renamed = t.path().join("b").join("Moved.txt");
    std::fs::rename(&file, &renamed).unwrap();
    eventually("move", || {
        size("note").is_none() && size("moved") == Some(7)
    });
    eventually("parent totals", || size("b folder:") == Some(7));

    // Move in an entire subtree.
    let outside = TempDir::new("watch-outside");
    std::fs::create_dir_all(outside.path().join("pack").join("deep")).unwrap();
    std::fs::write(
        outside.path().join("pack").join("deep").join("inner.bin"),
        b"12",
    )
    .unwrap();
    std::fs::rename(outside.path().join("pack"), t.path().join("a").join("pack")).unwrap();
    eventually("move into subtree", || size("inner") == Some(2));

    std::fs::rename(
        t.path().join("a").join("pack"),
        t.path().join("a").join("PACK"),
    )
    .unwrap();
    eventually("case change", || {
        find(&engine, "pack folder:")
            .first()
            .is_some_and(|h| h.0.ends_with("PACK"))
    });
    std::fs::remove_dir_all(t.path().join("a")).unwrap();
    eventually("directory deletion", || find(&engine, "inner").is_empty());
    assert_eq!(engine.status()[0].files, 1);
    assert_eq!(engine.status()[0].generation, generation);
}

fn walk(root: &std::path::Path) -> RwLock<VolumeIndex> {
    let v = WalkScanner
        .scan(root, &AtomicBool::new(false), &ScanProgress::default())
        .unwrap();
    RwLock::new(v)
}

/// Sorted paths and sizes for comparing two indexes.
fn listing(v: &VolumeIndex) -> Vec<(PathBuf, u64, bool)> {
    let mut out: Vec<_> = (1..v.len() as u32)
        .filter(|&id| v.is_live(id))
        .map(|id| (v.path_of(id), v.cold(id).logical_size, v.is_dir(id)))
        .collect();
    out.sort();
    out
}

/// The watch set up by the scan thread survives that thread's exit without losing intervening changes.
#[test]
fn listener_opened_on_a_finished_thread_keeps_working() {
    let t = TempDir::new("watch-handoff");
    let root = t.path().to_owned();
    let listener = std::thread::spawn({
        let root = root.clone();
        move || rdcw::Listener::open(&root, 0).unwrap()
    })
    .join()
    .unwrap();
    let volume = Arc::new(walk(&root));
    std::fs::write(root.join("during-scan"), b"1").unwrap();
    let watcher = Watcher::start(
        Source::Directory(listener),
        volume.clone(),
        Tuning::default(),
        Arc::new(|| panic!("Unexpected rebuild")),
    );
    eventually("changes during scan", || {
        listing(&volume.read().unwrap()).len() == 1
    });
    std::fs::write(root.join("after"), b"1").unwrap();
    eventually("subsequent changes", || {
        listing(&volume.read().unwrap()).len() == 2
    });
    assert_eq!(watcher.state(), WatchState::Directory);
    watcher.stop.store(true, Ordering::Relaxed);
    eventually("thread exit", || {
        watcher.thread.as_ref().unwrap().is_finished()
    });
    assert_eq!(watcher.state(), WatchState::Broken);
}

/// Reconciliation recovers from total event loss. Rename events preserve `entry_id` in place.
#[test]
fn reconcile_matches_a_fresh_scan_and_rename_keeps_id() {
    let t = TempDir::new("watch-reconcile");
    let p = |s: &str| t.path().join(s);
    std::fs::create_dir_all(p("keep")).unwrap();
    std::fs::create_dir_all(p("gone")).unwrap();
    std::fs::write(p("keep\\same.txt"), b"1").unwrap();
    std::fs::write(p("keep\\grow.txt"), b"1").unwrap();
    std::fs::write(p("gone\\x.txt"), b"1").unwrap();
    std::fs::write(p("turns-into-dir"), b"1").unwrap();
    let index = walk(t.path());
    let stop = AtomicBool::new(false);
    let sync = Sync {
        volume: &index,
        root: verbatim(t.path()),
        cluster: cluster_size(t.path()),
        stop: &stop,
    };
    let id_of = |name: &str| {
        let v = index.read().unwrap();
        let ids: Vec<u32> = (1..v.len() as u32)
            .filter(|&id| v.is_live(id) && v.name(id) == OsStr::new(name))
            .collect();
        ids.first().copied()
    };
    let same = id_of("same.txt");
    // Metadata files found by `$MFT` are absent from directory listings.
    let meta = index
        .write()
        .unwrap()
        .insert_entry(0, OsStr::new("$MFT"), F_HIDDEN_META, Default::default())
        .unwrap();

    std::fs::write(p("keep\\grow.txt"), b"12345").unwrap();
    std::fs::remove_dir_all(p("gone")).unwrap();
    std::fs::remove_file(p("turns-into-dir")).unwrap();
    std::fs::create_dir(p("turns-into-dir")).unwrap();
    std::fs::write(p("turns-into-dir\\child"), b"12").unwrap();
    assert!(sync.reconcile(0, PathBuf::new()));
    assert!(index.read().unwrap().is_live(meta));
    index.write().unwrap().delete_entry(meta);
    assert_eq!(
        listing(&index.read().unwrap()),
        listing(&walk(t.path()).read().unwrap())
    );
    assert_eq!(id_of("same.txt"), same);
    assert_eq!(index.read().unwrap().generation, 1);

    std::fs::rename(p("keep"), p("kept")).unwrap();
    sync.apply(&[Change::Rename("keep".into(), "kept".into())]);
    assert_eq!(id_of("same.txt"), same);
    assert_eq!(
        listing(&index.read().unwrap()),
        listing(&walk(t.path()).read().unwrap())
    );

    // Many changes in one directory trigger a full directory comparison.
    let many: Vec<Change> = (0..100)
        .map(|i| {
            std::fs::write(p(&format!("kept\\n{i}")), b"1").unwrap();
            Change::Touch(format!("kept\\n{i}").into())
        })
        .collect();
    sync.apply(&many);
    sync.apply(&many);
    assert_eq!(
        listing(&index.read().unwrap()),
        listing(&walk(t.path()).read().unwrap())
    );
}

#[test]
fn repeated_overflows_reconcile_once() {
    let tuning = Tuning::default();
    let start = Instant::now();
    let at = |secs: u64| start + Duration::from_secs(secs);
    let mut r = Resync::default();
    assert!(!r.take_due(at(100), tuning));
    r.overflow(at(0));
    r.overflow(at(1));
    r.activity(at(2));
    assert!(!r.take_due(at(3), tuning));
    assert!(r.take_due(at(4), tuning));
    assert!(!r.take_due(at(10), tuning) && !r.pending());
    // Only queue the request if less than 30 seconds have elapsed.
    r.overflow(at(5));
    r.overflow(at(20));
    assert!(!r.take_due(at(33), tuning));
    assert!(r.take_due(at(34), tuning));
}

// ---- USN replay with simulated record state, no elevation needed ----

const fn frn(record: u64) -> u64 {
    1 << 48 | record
}
const ROOT: u64 = 5 | 5 << 48;

fn replay(v: &RwLock<VolumeIndex>, disk: &[(u64, FileState)], changed: &[u64]) {
    sync_files(v, changed, |f| {
        Ok::<_, io::Error>(disk.iter().find(|d| d.0 == f).map(|d| d.1.clone()))
    });
}

fn paths(v: &RwLock<VolumeIndex>) -> Vec<String> {
    let v = v.read().unwrap();
    listing(&v)
        .into_iter()
        .map(|(p, size, _)| format!("{}:{size}", p.display()))
        .collect()
}

#[test]
fn older_usn_snapshot_is_queued_instead_of_overwriting_a_newer_commit() {
    let mut empty = VolumeIndex::new(r"X:\".into());
    empty.seal();
    let v = RwLock::new(empty);
    let file = frn(100);
    let retry = sync_files(&v, &[file], |_| {
        assert!(v.try_write().is_ok());
        replay(
            &v,
            &[(file, state(0, 20, &[(ROOT, "current.txt")]))],
            &[file],
        );
        Ok(None)
    });
    assert_eq!(retry, [file]);
    assert_eq!(paths(&v), [r"X:\current.txt:20"]);
}

#[test]
fn replay_converges_in_any_order_and_any_number_of_times() {
    let mut empty = VolumeIndex::new(r"X:\".into());
    empty.seal();
    let v = RwLock::new(empty);
    let dir = frn(100);
    let sub = frn(101);
    let file = frn(102);
    // Child event before its parent
    let disk = vec![
        (dir, state(F_DIR, 0, &[(ROOT, "dir")])),
        (sub, state(F_DIR, 0, &[(dir, "sub")])),
        (file, state(0, 10, &[(sub, "f.txt")])),
    ];
    replay(&v, &disk, &[file, sub, dir]);
    let expected = [r"X:\dir:0", r"X:\dir\sub:0", r"X:\dir\sub\f.txt:10"];
    assert_eq!(paths(&v), expected);
    replay(&v, &disk, &[dir, sub, file, file]);
    assert_eq!(paths(&v), expected);

    // Recover the parent even without an event for it.
    let v2 = {
        let mut e = VolumeIndex::new(r"X:\".into());
        e.seal();
        RwLock::new(e)
    };
    replay(&v2, &disk, &[file]);
    assert_eq!(paths(&v2), expected);

    // Move sub out, then delete dir. Even a deletion delivered first must preserve the moved contents.
    let id = v.read().unwrap().ids_of(file)[0];
    let disk = vec![
        (sub, state(F_DIR, 0, &[(ROOT, "moved")])),
        (file, state(0, 25, &[(sub, "renamed.txt")])),
    ];
    replay(&v, &disk, &[dir, sub, file]);
    assert_eq!(paths(&v), [r"X:\moved:0", r"X:\moved\renamed.txt:25"]);
    assert_eq!(v.read().unwrap().ids_of(file), [id]);
}

#[test]
fn replay_tracks_hard_links() {
    let mut e = VolumeIndex::new(r"X:\".into());
    e.seal();
    let v = RwLock::new(e);
    let file = frn(200);
    let one = vec![(file, state(0, 100, &[(ROOT, "one")]))];
    let two = vec![(file, state(0, 100, &[(ROOT, "one"), (ROOT, "two")]))];
    let other = vec![(file, state(0, 100, &[(ROOT, "two")]))];
    let total = |v: &RwLock<VolumeIndex>| {
        let v = v.read().unwrap();
        let s = v.dir_stats(0).unwrap();
        (s.subtree_logical, s.subtree_files)
    };
    replay(&v, &one, &[file]);
    replay(&v, &two, &[file]);
    replay(&v, &two, &[file]);
    assert_eq!(paths(&v), [r"X:\one:100", r"X:\two:100"]);
    assert_eq!(total(&v), (100, 1));
    {
        let v = v.read().unwrap();
        let ids = v.ids_of(file);
        assert_eq!(v.hot(ids[1]).flags & F_HARDLINK, F_HARDLINK);
    }
    // Removing the primary link promotes the other and counts it.
    replay(&v, &other, &[file]);
    assert_eq!(paths(&v), [r"X:\two:100"]);
    assert_eq!(total(&v), (100, 1));
    replay(&v, &[], &[file]);
    assert!(paths(&v).is_empty());
    assert_eq!(total(&v), (0, 0));
}

/// End-to-end USN test on a real volume. Requires elevation and creates and deletes temporary files.
#[test]
#[ignore]
fn usn_replay_on_real_volume() {
    use crate::ingest::mft::MftScanner;
    let t = TempDir::new("usn-real");
    let letter = crate::ingest::mft::drive_letter(t.path().ancestors().last().unwrap())
        .expect("Expected a drive letter for the temporary directory");
    let root = PathBuf::from(format!("{}:\\", letter as char));
    std::fs::create_dir(t.path().join("before")).unwrap();
    std::fs::write(t.path().join("before").join("old.txt"), b"1").unwrap();
    let cursor = usn::Cursor::capture(letter).unwrap();
    let index = MftScanner
        .scan(&root, &AtomicBool::new(false), &ScanProgress::default())
        .unwrap();
    let volume = Arc::new(RwLock::new(index));
    let watcher = Watcher::start(
        Source::Usn(cursor),
        volume.clone(),
        Tuning::default(),
        Arc::new(|| panic!("Unexpected rebuild")),
    );

    let base = t.path().to_owned();
    let marker = base.file_name().unwrap().to_string_lossy().to_lowercase();
    // Examine entries under this test directory only.
    let snapshot = || {
        let v = volume.read().unwrap();
        let mut out: Vec<(String, u64)> = (1..v.len() as u32)
            .filter(|&id| v.is_live(id))
            .filter_map(|id| {
                let path = v.path_of(id).to_string_lossy().into_owned();
                let at = path.to_lowercase().find(&marker)?;
                let rest = path[at + marker.len()..].to_string();
                Some((rest, v.cold(id).logical_size))
            })
            .filter(|(rest, _)| !rest.is_empty())
            .collect();
        out.sort();
        out
    };
    let expect = |what: &str, want: &[(&str, u64)]| {
        let want: Vec<(String, u64)> = want.iter().map(|&(p, s)| (p.into(), s)).collect();
        let started = Instant::now();
        let until = started + Duration::from_secs(10);
        while snapshot() != want {
            assert!(Instant::now() < until, "{what}: {:?}", snapshot());
            std::thread::sleep(Duration::from_millis(50));
        }
        println!("{what}: {:?}", started.elapsed());
    };

    std::fs::create_dir(base.join("new")).unwrap();
    std::fs::write(base.join("new").join("a.bin"), vec![7u8; 5000]).unwrap();
    expect(
        "creation",
        &[
            (r"\before", 0),
            (r"\before\old.txt", 1),
            (r"\new", 0),
            (r"\new\a.bin", 5000),
        ],
    );
    std::fs::hard_link(
        base.join("new").join("a.bin"),
        base.join("before").join("link"),
    )
    .unwrap();
    std::fs::rename(
        base.join("before").join("old.txt"),
        base.join("new").join("moved.txt"),
    )
    .unwrap();
    expect(
        "hard link and move",
        &[
            (r"\before", 0),
            (r"\before\link", 5000),
            (r"\new", 0),
            (r"\new\a.bin", 5000),
            (r"\new\moved.txt", 1),
        ],
    );
    std::fs::remove_file(base.join("new").join("a.bin")).unwrap();
    std::fs::rename(base.join("new"), base.join("renamed")).unwrap();
    expect(
        "primary link removal and directory rename",
        &[
            (r"\before", 0),
            (r"\before\link", 5000),
            (r"\renamed", 0),
            (r"\renamed\moved.txt", 1),
        ],
    );
    std::fs::remove_dir_all(base.join("before")).unwrap();
    std::fs::remove_dir_all(base.join("renamed")).unwrap();
    expect("deletion", &[]);
    assert_eq!(watcher.state(), WatchState::Usn);
}

/// Measure search latency while watching C: during rapid file creation and deletion. Requires elevation.
#[test]
#[ignore]
fn bench_search_during_writes() {
    use crate::ingest::mft::MftScanner;

    let t = TempDir::new("usn-load");
    let letter = crate::ingest::mft::drive_letter(t.path().ancestors().last().unwrap()).unwrap();
    let cursor = usn::Cursor::capture(letter).unwrap();
    let index = MftScanner
        .scan(
            &PathBuf::from(format!("{}:\\", letter as char)),
            &AtomicBool::new(false),
            &ScanProgress::default(),
        )
        .unwrap();
    let volume = Arc::new(RwLock::new(index));
    let _watcher = Watcher::start(
        Source::Usn(cursor),
        volume.clone(),
        Tuning::default(),
        Arc::new(|| panic!("Unexpected rebuild")),
    );
    std::thread::sleep(Duration::from_secs(2));
    let zone = crate::query::qlang::Zone {
        to_utc: &|t| t,
        to_local: &|t| t,
    };
    let q = crate::query::qlang::parse("dll", 0, &zone).unwrap();
    let measure = |label: &str| {
        let mut times = Vec::new();
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until {
            let start = Instant::now();
            let v = volume.read().unwrap();
            crate::query::search(&[&v], &q, &Default::default());
            drop(v);
            times.push(start.elapsed().as_secs_f64() * 1e3);
            std::thread::sleep(Duration::from_millis(20));
        }
        times.sort_by(f64::total_cmp);
        println!(
            "{label}: n={} median {:.1} ms, p95 {:.1} ms, max {:.1} ms",
            times.len(),
            times[times.len() / 2],
            times[times.len() * 95 / 100],
            times[times.len() - 1]
        );
    };
    measure("idle");
    let stop = AtomicBool::new(false);
    std::thread::scope(|s| {
        let writer = s.spawn(|| {
            let mut written = 0u32;
            while !stop.load(Ordering::Relaxed) {
                let path = t.path().join(format!("load-{written}.tmp"));
                std::fs::write(&path, b"x").unwrap();
                if written >= 2000 {
                    let _ =
                        std::fs::remove_file(t.path().join(format!("load-{}.tmp", written - 2000)));
                }
                written += 1;
            }
            written
        });
        std::thread::sleep(Duration::from_secs(1));
        measure("writing");
        stop.store(true, Ordering::Relaxed);
        println!("files written: {}", writer.join().unwrap());
    });
}

/// Retry unreadable records in the next batch. Report persistent failures without deleting entries.
#[test]
fn unreadable_records_are_retried_then_reported() {
    let mut e = VolumeIndex::new(r"X:\".into());
    e.seal();
    let v = RwLock::new(e);
    let (dir, file) = (frn(100), frn(101));
    let disk = [
        (dir, state(F_DIR, 0, &[(ROOT, "dir")])),
        (file, state(0, 10, &[(ROOT, "f")])),
    ];
    replay(&v, &disk, &[dir, file]);
    let new_dir = frn(102);
    let moved = [
        (new_dir, state(F_DIR, 0, &[(ROOT, "new")])),
        (file, state(0, 10, &[(new_dir, "f")])),
    ];
    let broken = |bad: u64| {
        let moved = moved.clone();
        move |f: u64| {
            if f == bad {
                return Err(io::Error::other("Read failed"));
            }
            Ok(moved.iter().find(|d| d.0 == f).map(|d| d.1.clone()))
        }
    };

    // Preserve the file when its new parent cannot be read. Missing parent data does not prove deletion.
    let mut retry = usn::Retry::default();
    assert!(!retry.process(&v, vec![file], broken(new_dir)));
    assert!(!retry.is_empty());
    assert_eq!(paths(&v), [r"X:\dir:0", r"X:\f:10"]);
    // The second read succeeds.
    assert!(!retry.process(&v, Vec::new(), broken(0)));
    assert!(retry.is_empty());
    assert_eq!(paths(&v), [r"X:\dir:0", r"X:\new:0", r"X:\new\f:10"]);

    // Report failure only after two consecutive failed batches.
    let mut retry = usn::Retry::default();
    assert!(!retry.process(&v, vec![file], broken(file)));
    assert!(retry.process(&v, Vec::new(), broken(file)));
    assert_eq!(paths(&v).len(), 3);
}

/// Open the directory exclusively to detect sharing violations from an active watch handle.
fn exclusively_openable(dir: &std::path::Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        // FILE_FLAG_BACKUP_SEMANTICS
        .custom_flags(0x0200_0000)
        .open(dir)
        .is_ok()
}

/// Close handles on removal requests. If removal fails, resume and replay changes from the pause.
#[test]
fn suspending_releases_the_handle_and_resuming_catches_up() {
    let t = TempDir::new("watch-suspend");
    let root = t.path().to_owned();
    let tuning = Tuning {
        quiet: Duration::from_millis(100),
        ..Tuning::default()
    };
    let rebuild = || Arc::new(|| panic!("Unexpected rebuild"));
    let listener = rdcw::Listener::open(&root, 0).unwrap();
    let volume = Arc::new(walk(&root));
    let watcher = Watcher::start(
        Source::Directory(listener),
        volume.clone(),
        tuning,
        rebuild(),
    );
    std::thread::sleep(Duration::from_millis(300));
    assert!(!exclusively_openable(&root));

    let resume = watcher.suspend();
    assert!(
        exclusively_openable(&root),
        "Expected the handle to be closed"
    );
    std::fs::write(root.join("while-suspended"), b"1").unwrap();

    let source = resume.reopen(&root, tuning);
    let watcher = Watcher::start(source, volume.clone(), tuning, rebuild());
    eventually("catch-up after pause", || {
        listing(&volume.read().unwrap()).len() == 1
    });
    std::fs::write(root.join("after"), b"1").unwrap();
    eventually("changes after resume", || {
        listing(&volume.read().unwrap()).len() == 2
    });
    assert_eq!(watcher.stats().overflows.load(Ordering::Relaxed), 0);
}

const SMALL_BUFFER: usize = 4096;

fn small_buffer(fail_reconcile: bool) -> Tuning {
    Tuning {
        quiet: Duration::from_millis(300),
        interval: Duration::from_millis(500),
        buffer_bytes: SMALL_BUFFER,
        fail_reconcile,
    }
}

fn create_many(dir: &std::path::Path, count: usize) {
    for i in 0..count {
        std::fs::write(dir.join(format!("overflow-test-file-{i:05}.bin")), b"x").unwrap();
    }
}

/// Force real overflow with 4 KiB. Reconciliation matches disk without changing `generation`.
#[test]
fn real_overflow_is_reconciled_in_place() {
    let t = TempDir::new("watch-overflow");
    let root = t.path().to_owned();
    std::fs::create_dir(root.join("sub")).unwrap();
    std::fs::write(root.join("sub").join("old"), b"1").unwrap();
    let listener = rdcw::Listener::open(&root, SMALL_BUFFER).unwrap();
    let volume = Arc::new(walk(&root));
    // Before the watcher starts reading, these changes must exceed the buffer.
    create_many(&root.join("sub"), 3000);
    std::fs::remove_file(root.join("sub").join("old")).unwrap();
    let watcher = Watcher::start(
        Source::Directory(listener),
        volume.clone(),
        small_buffer(false),
        Arc::new(|| panic!("Unexpected rebuild")),
    );
    eventually("reconciliation", || {
        watcher.stats().reconciles.load(Ordering::Relaxed) >= 1
            && watcher.state() == WatchState::Directory
    });
    assert!(watcher.stats().overflows.load(Ordering::Relaxed) >= 1);
    eventually("matching disk state", || {
        listing(&volume.read().unwrap()) == listing(&walk(&root).read().unwrap())
    });
    assert_eq!(listing(&volume.read().unwrap()).len(), 3001);
    assert_eq!(volume.read().unwrap().generation, 1);
}

/// Inject a reconciliation failure after real overflow. The engine rebuilds and increments `generation`.
#[test]
fn failed_reconcile_rebuilds_the_volume() {
    let t = TempDir::new("watch-rebuild");
    let engine = Arc::new(Engine::with_tuning(small_buffer(true)));
    engine.index(t.path().to_owned()).unwrap();
    eventually("scan", || !engine.status()[0].scanning);
    let generation = engine.status()[0].generation.unwrap();
    {
        // Hold a read lock to block watcher writes until the buffer fills.
        let volume = engine.first_volume();
        let _busy = volume.read().unwrap();
        create_many(t.path(), 3000);
    }
    eventually("rebuild", || {
        let s = &engine.status()[0];
        !s.scanning && s.generation > Some(generation)
    });
    let s = &engine.status()[0];
    assert_eq!((s.generation, s.files), (Some(generation + 1), 3000));
    assert_eq!(s.watch, WatchState::Directory);
}

#[test]
fn ordinary_writes_and_directory_timestamps_do_not_rescan_children() {
    for count in [1, 40] {
        let t = TempDir::new("watch-attributes");
        let root = t.path();
        let folder = root.join("folder");
        std::fs::create_dir(&folder).unwrap();
        create_many(root, count);
        let volume = walk(root);
        let sync = Sync {
            volume: &volume,
            root: verbatim(root),
            cluster: cluster_size(root),
            stop: &AtomicBool::new(false),
        };
        // No child notification. Only recursively scanning folder can discover this file.
        std::fs::write(folder.join("sentinel"), b"123").unwrap();
        let mut changes = vec![Change::Touch("folder".into())];
        for i in 0..count {
            let rel = PathBuf::from(format!("overflow-test-file-{i:05}.bin"));
            std::fs::write(root.join(&rel), b"ab").unwrap();
            changes.push(Change::Touch(rel));
        }
        sync.apply(&changes);
        assert_eq!(
            volume.read().unwrap().dir_stats(0).unwrap().subtree_logical,
            count as u64 * 2
        );
        // Deduplication must preserve a replacement between attribute events for the same path.
        changes.push(Change::Replace("folder".into()));
        changes.push(Change::Touch("folder".into()));
        sync.apply(&changes);
        assert_eq!(
            listing(&volume.read().unwrap()),
            listing(&walk(root).read().unwrap())
        );
    }
}
