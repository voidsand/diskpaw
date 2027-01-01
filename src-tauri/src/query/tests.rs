use std::ffi::OsStr;

use super::qlang::{parse, Zone};
use super::*;
use crate::engine::volume::{ColdEntry, F_HIDDEN_META};

fn query(text: &str) -> Query {
    let zone = Zone {
        to_utc: &|t| t,
        to_local: &|t| t,
    };
    parse(text, 1_000_000_000, &zone).unwrap()
}

struct Fixture {
    v: VolumeIndex,
}

impl Fixture {
    fn new() -> Self {
        Self {
            v: VolumeIndex::new(r"C:\".into()),
        }
    }

    fn add(&mut self, parent: u32, name: &str, flags: u8, size: u64, mtime: i64) -> u32 {
        let cold = ColdEntry {
            logical_size: size,
            alloc_size: size.next_multiple_of(4096),
            mtime,
        };
        self.v.push(parent, OsStr::new(name), flags, cold)
    }

    fn file(&mut self, parent: u32, name: &str, size: u64) -> u32 {
        self.add(parent, name, 0, size, 0)
    }

    fn dir(&mut self, parent: u32, name: &str) -> u32 {
        self.add(parent, name, F_DIR, 0, 0)
    }
}

fn run(v: &VolumeIndex, text: &str, options: &Options) -> Vec<u32> {
    let out = search(&[v], &query(text), options);
    out.hits.iter().map(|&h| unpack(h).1).collect()
}

fn found(v: &VolumeIndex, text: &str) -> Vec<u32> {
    let mut ids = run(v, text, &Options::default());
    ids.sort_unstable();
    ids
}

#[test]
fn literal_terms_rank_exact_prefix_substring_pinyin() {
    let mut f = Fixture::new();
    let names = ["my-nd.md", "ND", "nd.txt", "年度", "ndnd-long", "other"];
    let ids: Vec<u32> = names.iter().map(|n| f.file(0, n, 1)).collect();
    f.v.seal();
    let ranked = run(&f.v, "nd", &Options::default());
    assert_eq!(ranked, [ids[1], ids[2], ids[4], ids[0], ids[3]]);
    assert_eq!(found(&f.v, "nd md"), [ids[0]]);
    assert_eq!(found(&f.v, "niandu"), [ids[3]]);
    // Exclusions match literally.
    assert!(found(&f.v, "niandu !nd").contains(&ids[3]));
    assert!(found(&f.v, "").is_empty() && found(&f.v, "absent").is_empty());
}

#[test]
fn filters_and_path_terms() {
    let mut f = Fixture::new();
    let win = f.dir(0, "Windows");
    let sys = f.dir(win, "System32");
    let dll = f.add(sys, "Kernel32.DLL", 0, 5000, 100);
    let log = f.add(win, "setup.log", 0, 0, 1_000_000_000);
    let empty = f.dir(0, "empty-dir");
    let link = f.add(0, "second-name.dll", F_HARDLINK, 5000, 100);
    let meta = f.add(0, "$MFT", F_HIDDEN_META, 9, 0);
    f.v.seal();
    let v = &f.v;
    assert_eq!(found(v, "ext:dll"), [dll, link]);
    let mut from_types = query("ext:dll");
    from_types.type_group = true;
    assert_eq!(search(&[v], &from_types, &Options::default()).hits, [dll]);
    assert_eq!(found(v, "*.dll"), [dll, link]);
    assert_eq!(found(v, "kernel??.dll"), [dll]);
    assert_eq!(found(v, r"windows\system32"), [sys, dll]);
    assert_eq!(found(v, r"path:c:\windows file:"), [dll, log]);
    assert_eq!(found(v, "!path:system32 ext:log"), [log]);
    assert_eq!(found(v, "regex:^kernel\\d+"), [dll]);
    // Filter directories by subtree size.
    assert_eq!(found(v, "size:5000 folder:"), [win, sys]);
    assert_eq!(found(v, "alloc:>4kb file:"), [dll, link]);
    assert_eq!(found(v, "dm:>2000-01-01"), [log]);
    assert_eq!(found(v, "empty:"), [log, empty]);
    assert_eq!(found(v, "hardlink:"), [link]);
    assert!(!found(v, "size:>=0").contains(&meta));
    assert!(found(v, "mft").is_empty());
}

#[test]
fn sorts_folders_by_subtree_size_and_old_mtimes() {
    let mut f = Fixture::new();
    let small = f.dir(0, "d-small");
    f.file(small, "x", 10);
    let big = f.dir(0, "d-big");
    f.file(big, "x", 100_000);
    let old = f.add(0, "d-old", 0, 1, -1000);
    let older = f.add(0, "d-older", 0, 1, -2000);
    f.v.seal();
    let by = |sort| {
        run(
            &f.v,
            "d-",
            &Options {
                sort,
                ..Options::default()
            },
        )
    };
    assert_eq!(by(Sort::Alloc)[0], big);
    assert_eq!(by(Sort::Logical)[..2], [big, small]);
    assert_eq!(by(Sort::Mtime)[2..], [old, older]);
    assert_eq!(by(Sort::Name), [big, old, older, small]);
    let out = search(&[&f.v], &query("d-"), &Options::default());
    // Only count files to avoid adding directory totals twice.
    assert_eq!(out.total_logical, 2);
}

#[test]
fn scope_exclude_and_deletion_keep_totals_exact() {
    let mut f = Fixture::new();
    let a = f.dir(0, "a");
    let modules = f.dir(a, "node_modules");
    let deep = f.file(modules, "item.js", 1);
    let kept = f.file(a, "item.rs", 1);
    let outside = f.file(0, "item.txt", 1);
    f.v.seal();
    let scoped = |v: &VolumeIndex, exclude: &[&str]| {
        let options = Options {
            scope: Some((0, a)),
            exclude: exclude.iter().map(|e| qlang::fold(e)).collect(),
            ..Options::default()
        };
        let mut ids = run(v, "item", &options);
        ids.sort_unstable();
        ids
    };
    assert_eq!(scoped(&f.v, &[]), [deep, kept]);
    assert_eq!(scoped(&f.v, &["Node_Modules"]), [kept]);
    assert_eq!(found(&f.v, "item"), [deep, kept, outside]);
    f.v.delete_entry(modules);
    assert_eq!(found(&f.v, "item"), [kept, outside]);
    assert_eq!(
        search(&[&f.v], &query("item"), &Options::default())
            .hits
            .len(),
        2
    );
}

#[test]
fn fuzzy_fills_in_after_exact_matches() {
    let mut f = Fixture::new();
    let exact = f.file(0, "rdm", 1);
    let fuzzy_hit = f.file(0, "readme.md", 1);
    let inside = f.dir(0, "src");
    let in_src = f.file(inside, "random.rs", 1);
    f.file(0, "mdr", 1);
    f.v.seal();
    let out = search(&[&f.v], &query("rdm"), &Options::default());
    let ids: Vec<u32> = out.hits.iter().map(|&h| unpack(h).1).collect();
    assert_eq!((out.fuzzy_start, ids[0]), (1, exact));
    assert_eq!(ids.len(), 3);
    assert!(ids.contains(&fuzzy_hit) && ids.contains(&in_src));
    // Other filters still apply to fuzzy matches.
    assert_eq!(run(&f.v, r"rdm path:src\", &Options::default()), [in_src]);

    // Skip fuzzy results when there are enough exact matches.
    let mut g = Fixture::new();
    for i in 0..FUZZY_BELOW {
        g.file(0, &format!("rdm{i}"), 1);
    }
    g.file(0, "readme", 1);
    g.v.seal();
    let out = search(&[&g.v], &query("rdm"), &Options::default());
    assert_eq!(
        (out.hits.len(), out.fuzzy_start),
        (FUZZY_BELOW, FUZZY_BELOW)
    );
}

#[test]
fn glob_matching() {
    let m = |p: &str, t: &str| glob_matches(p.as_bytes(), t.as_bytes());
    assert!(m("*.log", "a.log") && m("*.log", ".log") && !m("*.log", "a.logx"));
    assert!(m("a*b*c", "axxbyyc") && !m("a*b*c", "acb"));
    assert!(m("报告?.pdf", "报告二.pdf") && !m("报告?.pdf", "报告.pdf"));
    assert!(m("*", "") && !m("?", ""));
}

#[test]
fn single_and_multi_threaded_results_are_identical() {
    let mut volumes = Vec::new();
    for n in 0..2 {
        let mut f = Fixture::new();
        let mut parent = 0;
        for i in 0..40_000u64 {
            if i % 97 == 0 {
                parent = f.dir(0, &format!("dir{i}"));
            }
            let name = match i % 5 {
                0 => format!("报告{i}-{n}.pdf"),
                _ => format!("file{}-{}", i % 1000, "x".repeat((i % 40) as usize)),
            };
            f.add(parent, &name, 0, i % 777, i as i64);
        }
        f.v.seal();
        volumes.push(f.v);
    }
    let refs: Vec<&VolumeIndex> = volumes.iter().collect();
    let pool = |threads| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap()
    };
    let (one, many) = (pool(1), pool(8));
    for (text, sort) in [
        ("file1", Sort::Relevance),
        ("bg", Sort::Alloc),
        ("size:>700", Sort::Mtime),
        ("*-1.pdf", Sort::Name),
    ] {
        let options = Options {
            sort,
            ..Options::default()
        };
        let q = query(text);
        let a = one.install(|| search(&refs, &q, &options));
        let b = many.install(|| search(&refs, &q, &options));
        assert!(!a.hits.is_empty(), "{text}");
        assert_eq!(a.hits, b.hits, "{text}");
        assert_eq!(a.total_alloc, b.total_alloc);
    }
}

// ---- Benchmark (`cargo test --release --lib bench_m2 -- --ignored --nocapture --test-threads=1`) ----

/// Return median and P95 in milliseconds across repeated runs.
fn measure(volumes: &[&VolumeIndex], text: &str, options: &Options) -> (usize, f64, f64) {
    let q = query(text);
    let mut times = Vec::new();
    let mut hits = 0;
    for _ in 0..30 {
        let start = std::time::Instant::now();
        hits = search(volumes, &q, options).hits.len();
        times.push(start.elapsed().as_secs_f64() * 1e3);
    }
    times.sort_by(f64::total_cmp);
    (hits, times[times.len() / 2], times[times.len() * 95 / 100])
}

fn report(volumes: &[&VolumeIndex], label: &str, options: &Options, terms: &[&str]) {
    for term in terms {
        let (hits, median, p95) = measure(volumes, term, options);
        println!("  {label} {term:?}: {hits} hits, median {median:.1} ms, p95 {p95:.1} ms");
    }
}

/// Synthetic volume with two million entries. `hanzi_percent` sets the share of Chinese names.
fn synthetic(hanzi_percent: u64) -> (VolumeIndex, u32) {
    const HANZI: &[char] = &[
        '年', '度', '报', '告', '重', '庆', '项', '目', '总', '结', '会', '议', '记', '录', '长',
        '行',
    ];
    const WORDS: &[&str] = &[
        "index", "readme", "setup", "config", "module", "test", "data", "image",
    ];
    let mut f = Fixture::new();
    let mut parent = 0;
    let mut scope = 0;
    let mut seed = 0x9E37_79B9u64;
    let mut rand = move |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    for i in 0..2_000_000u64 {
        if i % 8 == 0 {
            parent = f.dir(
                if i % 4000 == 0 { 0 } else { scope.max(parent) },
                &format!("d{i}"),
            );
            if i % 4000 == 0 {
                scope = parent;
            }
            parent = scope;
        }
        let name = if rand(100) < hanzi_percent {
            let text: String = (0..10).map(|_| HANZI[rand(16) as usize]).collect();
            format!("{text}{i}.docx")
        } else {
            format!("{}_{i:07}.dat", WORDS[rand(8) as usize])
        };
        f.file(parent, &name, rand(1 << 20));
    }
    f.v.seal();
    (f.v, scope)
}

#[test]
#[ignore]
fn bench_m2_synthetic() {
    for percent in [0, 20] {
        let (v, scope) = synthetic(percent);
        println!(
            "synthetic entries={} hanzi={percent}% memory={} B/entry",
            v.len(),
            v.memory_bytes() / v.len()
        );
        let global = Options::default();
        report(
            &[&v],
            "global",
            &global,
            &[
                "readme",
                "dat",
                "a",
                "zzzz",
                "ndbg",
                "size:>1000kb",
                "*.docx",
            ],
        );
        let scoped = Options {
            scope: Some((0, scope)),
            ..Options::default()
        };
        report(&[&v], "subtree", &scoped, &["readme", "a"]);
    }
}

#[test]
#[ignore]
fn bench_m2_real() {
    use crate::ingest::{mft::MftScanner, ScanProgress, VolumeScanner};
    let root = std::env::var("DISKPAW_BENCH_ROOT").unwrap_or_else(|_| r"C:\".into());
    let v = MftScanner
        .scan(
            std::path::Path::new(&root),
            &std::sync::atomic::AtomicBool::new(false),
            &ScanProgress::default(),
        )
        .unwrap();
    println!(
        "{root} entries={} memory={} B/entry ({} bytes)",
        v.len(),
        v.memory_bytes() / v.len(),
        v.memory_bytes()
    );
    report(
        &[&v],
        "global",
        &Options::default(),
        &["a", "dll", "readme", "nd", "ext:log size:>1mb", "zzzz-none"],
    );
}
