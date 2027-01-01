use std::ffi::OsStr;

use super::treemap::{build, KIND_META, KIND_OTHER};
use super::*;
use crate::engine::volume::ColdEntry;

fn add(v: &mut VolumeIndex, parent: u32, name: &str, flags: u8, logical: u64, alloc: u64) -> u32 {
    let cold = ColdEntry {
        logical_size: logical,
        alloc_size: alloc,
        mtime: logical as i64,
    };
    v.push(parent, OsStr::new(name), flags, cold)
}

struct Sample {
    v: VolumeIndex,
    media: u32,
    movie: u32,
    photo: u32,
    link: u32,
}

/// Root entries: media/{movie.mp4, sub/photo.JPG}, notes.txt, another movie link and a metadata file
fn sample() -> Sample {
    let mut v = VolumeIndex::new(r"C:\".into());
    let media = add(&mut v, 0, "media", F_DIR, 0, 0);
    let movie = add(&mut v, media, "movie.mp4", 0, 1000, 4096);
    let sub = add(&mut v, media, "sub", F_DIR, 0, 0);
    let photo = add(&mut v, sub, "photo.JPG", 0, 3000, 2000);
    add(&mut v, 0, "notes.txt", 0, 10, 100);
    let link = add(&mut v, 0, "movie-link.mp4", F_HARDLINK, 1000, 4096);
    add(&mut v, 0, "$MFT", F_HIDDEN_META, 500, 500);
    v.overhead_alloc = 300;
    v.seal();
    Sample {
        v,
        media,
        movie,
        photo,
        link,
    }
}

fn names(view: &DirView) -> Vec<&str> {
    view.items.iter().map(|i| i.name.as_str()).collect()
}

#[test]
fn root_view_adds_up_in_both_size_modes() {
    let s = sample();
    let alloc = dir_view(&s.v, 0, SizeMode::Allocated, DirSort::Size, 0, 100);
    assert_eq!(
        names(&alloc),
        ["media", META_NAME, "notes.txt", "movie-link.mp4"]
    );
    assert_eq!(alloc.size, 4096 + 2000 + 100 + 500 + 300);
    let counted: u64 = alloc
        .items
        .iter()
        .filter(|i| !i.hardlink)
        .map(|i| i.size)
        .sum();
    assert_eq!(counted, alloc.size);
    assert_eq!(alloc.items[1].entry_id, None);

    let logical = dir_view(&s.v, 0, SizeMode::Logical, DirSort::Size, 0, 100);
    assert_eq!(names(&logical)[0], "media");
    // Overhead contributes allocated bytes only.
    assert_eq!(logical.size, 1000 + 3000 + 10 + 500);
    assert_eq!(logical.files, 4);
}

#[test]
fn view_pages_sorts_and_reports_breadcrumbs() {
    let s = sample();
    let full = dir_view(&s.v, 0, SizeMode::Allocated, DirSort::Name, 0, 100);
    assert_eq!(
        names(&full),
        ["media", META_NAME, "movie-link.mp4", "notes.txt"]
    );
    let page = dir_view(&s.v, 0, SizeMode::Allocated, DirSort::Name, 2, 1);
    assert_eq!((names(&page), page.item_count), (vec!["movie-link.mp4"], 4));
    assert!(dir_view(&s.v, 0, SizeMode::Allocated, DirSort::Name, 9, 5)
        .items
        .is_empty());

    let media = dir_view(&s.v, s.media, SizeMode::Logical, DirSort::Size, 0, 10);
    assert_eq!(names(&media), ["sub", "movie.mp4"]);
    assert_eq!((media.size, media.parent_size), (4000, 4510));
    let crumbs: Vec<&str> = media.crumbs.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(crumbs, [r"C:\", "media"]);
    let newest = dir_view(&s.v, s.media, SizeMode::Logical, DirSort::Mtime, 0, 10);
    assert_eq!(names(&newest), ["movie.mp4", "sub"]);
}

#[test]
fn types_and_largest_count_each_file_once() {
    let s = sample();
    let t = types(&s.v, 0, SizeMode::Allocated);
    assert_eq!((t.size, t.files), (4096 + 2000 + 100, 3));
    let kinds: Vec<_> = t.categories.iter().map(|c| (c.category, c.files)).collect();
    assert_eq!(
        kinds,
        [
            (Category::Video, 1),
            (Category::Image, 1),
            (Category::Document, 1)
        ]
    );
    assert_eq!(t.extensions[0].ext, "mp4");

    let top = |mode, limit| -> Vec<u32> {
        largest(&s.v, 0, mode, limit)
            .iter()
            .map(|f| f.entry_id)
            .collect()
    };
    assert_eq!(top(SizeMode::Allocated, 2), [s.movie, s.photo]);
    assert_eq!(top(SizeMode::Logical, 2), [s.photo, s.movie]);
    assert!(!top(SizeMode::Allocated, 10).contains(&s.link));
    assert!(top(SizeMode::Allocated, 0).is_empty());

    assert_eq!(extension(b".gitignore"), b"");
    assert_eq!(extension(b"a.tar.gz"), b"gz");
}

#[test]
fn heap_matches_full_sort() {
    let mut v = VolumeIndex::new(r"C:\".into());
    let mut dir = 0;
    for i in 0..3000u64 {
        if i % 100 == 0 {
            dir = add(&mut v, 0, &format!("d{i}"), F_DIR, 0, 0);
        }
        let size = i.wrapping_mul(2_654_435_761) % 1000;
        add(&mut v, dir, &format!("f{i}"), 0, size, size);
    }
    v.seal();
    let mut expected: Vec<(Reverse<u64>, u32)> = (1..v.len() as u32)
        .filter(|&id| !v.is_dir(id))
        .map(|id| (Reverse(v.cold(id).alloc_size), id))
        .collect();
    expected.sort_unstable();
    let got: Vec<u32> = largest(&v, 0, SizeMode::Allocated, 50)
        .iter()
        .map(|f| f.entry_id)
        .collect();
    let expected: Vec<u32> = expected.iter().take(50).map(|e| e.1).collect();
    assert_eq!(got, expected);
}

/// Each expanded node's area equals the sum of its children's areas.
fn assert_areas_add_up(data: &treemap::TreemapData) {
    let mut sums = vec![0u64; data.len()];
    for i in 1..data.len() {
        assert!((data.parent[i] as usize) < i);
        sums[data.parent[i] as usize] += data.size[i];
    }
    for (i, &sum) in sums.iter().enumerate() {
        assert!(
            sum == 0 || sum == data.size[i],
            "Node {i}: {sum} != {}",
            data.size[i]
        );
    }
}

#[test]
fn treemap_areas_add_up_and_respect_the_budget() {
    let s = sample();
    let data = build(&s.v, 0, SizeMode::Allocated, 100);
    assert_areas_add_up(&data);
    assert_eq!(data.size[0], 4096 + 2000 + 100 + 500 + 300);
    assert!(data.kind.contains(&KIND_META));
    assert!(!data
        .name
        .iter()
        .any(|n| n == "movie-link.mp4" || n == "$MFT"));

    let small = build(&s.v, 0, SizeMode::Allocated, 4);
    assert!(small.len() <= 4 && small.kind.contains(&KIND_OTHER));
    assert_areas_add_up(&small);

    let mut v = VolumeIndex::new(r"C:\".into());
    let mut deep = 0;
    for level in 0..16 {
        deep = add(&mut v, deep, &format!("l{level}"), F_DIR, 0, 0);
        add(&mut v, deep, "f.bin", 0, 100, 100);
    }
    for i in 0..5000 {
        add(&mut v, 0, &format!("tiny{i}"), 0, 1, 1);
    }
    v.seal();
    let data = build(&v, 0, SizeMode::Logical, 3000);
    assert_areas_add_up(&data);
    // Cap depth and group small files.
    assert!(data.name.iter().any(|n| n == "l11") && !data.name.iter().any(|n| n == "l12"));
    assert!(data.len() < 40);
}

#[test]
fn distribution_groups_hits_by_parent() {
    let s = sample();
    let hits = [s.movie, s.photo, s.link, s.media].map(|id| (0, id));
    let d = distribution(&[&s.v], hits.into_iter(), SizeMode::Allocated);
    assert_eq!((d.size, d.files), (6096, 2));
    assert_eq!(d.dirs[0].entry_id, s.media);
    assert_eq!((d.dirs.len(), d.other_files), (2, 0));
}

// ---- Benchmark (`cargo test --release --lib bench_m3 -- --ignored --nocapture`, requires admin) ----

#[test]
#[ignore]
fn bench_m3_real() {
    use crate::ingest::{mft::MftScanner, ScanProgress, VolumeScanner};
    let root = std::env::var("DISKPAW_BENCH_ROOT").unwrap_or_else(|_| r"C:\".into());
    let v = MftScanner
        .scan(
            std::path::Path::new(&root),
            &std::sync::atomic::AtomicBool::new(false),
            &ScanProgress::default(),
        )
        .unwrap();
    fn timed<T>(label: &str, f: impl Fn() -> T) -> T {
        let mut times = Vec::new();
        let mut result = None;
        for _ in 0..10 {
            let start = std::time::Instant::now();
            result = Some(f());
            times.push(start.elapsed().as_secs_f64() * 1e3);
        }
        times.sort_by(f64::total_cmp);
        println!(
            "  {label}: median {:.1} ms, max {:.1} ms",
            times[5], times[9]
        );
        result.unwrap()
    }
    let mode = SizeMode::Allocated;
    println!("{root} entries={}", v.len());
    let view = timed("dir", || dir_view(&v, 0, mode, DirSort::Size, 0, 200));
    timed("types", || types(&v, 0, mode));
    timed("largest", || largest(&v, 0, mode, 100));
    let map = timed("treemap", || build(&v, 0, mode, treemap::DEFAULT_NODES));
    let json = serde_json::to_vec(&map).unwrap().len();
    println!("  treemap nodes={} json={} KB", map.len(), json / 1024);
    assert_areas_add_up(&map);

    let sum: u64 = view
        .items
        .iter()
        .filter(|i| !i.hardlink)
        .map(|i| i.size)
        .sum();
    assert_eq!(sum, view.size);
    let meta = view
        .items
        .iter()
        .find(|i| i.entry_id.is_none())
        .map_or(0, |i| i.size);
    let used = crate::platform::fs_win32::list_volumes()
        .into_iter()
        .find(|info| info.root.eq_ignore_ascii_case(&root))
        .map_or(0, |info| info.used_bytes);
    println!(
        "  items sum={sum} meta={meta} used={used} diff={:.2}%",
        (sum as f64 - used as f64) / used as f64 * 100.0
    );
}
