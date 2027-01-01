//! Parser and builder tests. Default tests use synthetic and checked-in records without administrator privileges.

use std::ffi::OsStr;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::build::Builder;
use super::record::{self, frn, Record};
use super::*;
use crate::engine::volume::{
    VolumeIndex, F_CLOUD, F_COMPRESSED, F_DIR, F_HARDLINK, F_HIDDEN_META, F_LINK,
};

const RECORD: usize = 1024;
const CLUSTER: u64 = 4096;

// ---- Synthetic records ----

fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

fn resident(kind: u32, value: &[u8]) -> Vec<u8> {
    let len = (24 + value.len()).next_multiple_of(8);
    let mut a = vec![0u8; len];
    a[..4].copy_from_slice(&kind.to_le_bytes());
    a[4..8].copy_from_slice(&(len as u32).to_le_bytes());
    a[10] = 24;
    a[16..20].copy_from_slice(&(value.len() as u32).to_le_bytes());
    a[20] = 24;
    a[24..24 + value.len()].copy_from_slice(value);
    a
}

fn si(attributes: u32) -> Vec<u8> {
    let mut v = vec![0u8; 48];
    // 100 seconds after 1970-01-01
    v[8..16].copy_from_slice(&(116_444_737_000_000_000u64).to_le_bytes());
    v[32..36].copy_from_slice(&attributes.to_le_bytes());
    resident(record::ATTR_STANDARD_INFORMATION, &v)
}

fn file_name(parent: u64, name: &str) -> Vec<u8> {
    let mut v = vec![0u8; 66];
    v[..8].copy_from_slice(&parent.to_le_bytes());
    v[64] = name.encode_utf16().count() as u8;
    v[65] = 1;
    v.extend(utf16(name));
    resident(record::ATTR_FILE_NAME, &v)
}

/// Single nonresident run using `clusters` clusters.
fn data(size: u64, clusters: u8) -> Vec<u8> {
    let mut a = vec![0u8; 72];
    a[..4].copy_from_slice(&record::ATTR_DATA.to_le_bytes());
    a[4] = 72;
    a[8] = 1;
    a[10] = 64;
    a[32] = 64;
    a[48..56].copy_from_slice(&size.to_le_bytes());
    a[64..68].copy_from_slice(&[0x11, clusters, 5, 0]);
    a
}

/// Fully sparse with logical length but no allocated clusters.
fn sparse_data(size: u64, clusters: u8) -> Vec<u8> {
    let mut a = data(size, 0);
    a[64..68].copy_from_slice(&[0x01, clusters, 0, 0]);
    a
}

fn reparse(tag: u32) -> Vec<u8> {
    resident(record::ATTR_REPARSE_POINT, &tag.to_le_bytes())
}

fn make(sequence: u16, is_dir: bool, base: u64, attrs: &[Vec<u8>]) -> Vec<u8> {
    let mut r = vec![0u8; RECORD];
    r[..4].copy_from_slice(b"FILE");
    r[16..18].copy_from_slice(&sequence.to_le_bytes());
    r[20] = 56;
    r[22] = 1 | if is_dir { 2 } else { 0 };
    r[32..40].copy_from_slice(&base.to_le_bytes());
    let mut at = 56;
    for a in attrs {
        r[at..at + a.len()].copy_from_slice(a);
        at += a.len();
    }
    r[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    r[24..28].copy_from_slice(&((at + 8) as u32).to_le_bytes());
    r
}

const ROOT: u64 = 5 | 5 << 48;

fn builder() -> Builder {
    let mut b = Builder::new(CLUSTER);
    b.add(5, &make(5, true, 0, &[file_name(ROOT, ".")]));
    b
}

fn dir(b: &mut Builder, number: u64, parent: u64, name: &str) -> u64 {
    b.add(number, &make(1, true, 0, &[si(0), file_name(parent, name)]));
    frn(number, 1)
}

fn find(v: &VolumeIndex, name: &str) -> Option<u32> {
    (1..v.len() as u32).find(|&id| v.is_live(id) && v.name(id) == OsStr::new(name))
}

fn finish(b: Builder) -> VolumeIndex {
    b.finish(r"C:\".into())
}

fn hits(v: &VolumeIndex, term: &str) -> usize {
    let zone = crate::query::qlang::Zone {
        to_utc: &|t| t,
        to_local: &|t| t,
    };
    // Quote names containing characters like `$` for literal search.
    let q = crate::query::qlang::parse(&format!("\"{term}\""), 0, &zone).unwrap();
    crate::query::search(&[v], &q, &Default::default())
        .hits
        .len()
}

/// Incremental totals must match a full recomputation.
fn assert_stats_consistent(v: &mut VolumeIndex) {
    let dirs: Vec<u32> = (0..v.len() as u32)
        .filter(|&id| v.is_live(id) && v.is_dir(id))
        .collect();
    let before: Vec<_> = dirs.iter().map(|&d| *v.dir_stats(d).unwrap()).collect();
    v.recompute_all_dir_stats();
    let after: Vec<_> = dirs.iter().map(|&d| *v.dir_stats(d).unwrap()).collect();
    assert_eq!(before, after);
}

#[test]
fn dollar_directories_are_ordinary_and_extend_subtree_is_hidden() {
    let mut b = builder();
    let bin = dir(&mut b, 40, ROOT, "$Recycle.Bin");
    b.add(
        41,
        &make(1, false, 0, &[file_name(bin, "$R1.txt"), data(5000, 2)]),
    );
    b.add(11, &make(11, true, 0, &[si(0), file_name(ROOT, "$Extend")]));
    // Record number above 23, identified as metadata by ancestry
    b.add(
        30,
        &make(
            1,
            false,
            0,
            &[file_name(frn(11, 11), "$UsnJrnl"), data(1 << 40, 3)],
        ),
    );
    b.add(
        0,
        &make(1, false, 0, &[file_name(ROOT, "$MFT"), data(8192, 2)]),
    );
    let v = finish(b);

    assert_eq!(hits(&v, "$recycle"), 1);
    assert_eq!(hits(&v, "$r1.txt"), 1);
    let bin = find(&v, "$Recycle.Bin").unwrap();
    assert_eq!(v.dir_stats(bin).unwrap().subtree_alloc, 2 * CLUSTER);
    for name in ["$Extend", "$UsnJrnl", "$MFT"] {
        let id = find(&v, name).unwrap();
        assert_ne!(v.hot(id).flags & F_HIDDEN_META, 0, "{name}");
        assert_eq!(hits(&v, name), 0, "{name}");
    }
    // Count metadata allocation but ignore the logical size of huge sparse streams.
    let root = v.dir_stats(0).unwrap();
    assert_eq!(root.subtree_alloc, 7 * CLUSTER);
    assert_eq!(root.subtree_logical, 5000 + 5 * CLUSTER);
}

#[test]
fn stale_parent_sequence_is_not_the_same_directory() {
    let mut b = builder();
    let old = frn(50, 1);
    b.add(50, &make(2, true, 0, &[file_name(ROOT, "reused")]));
    b.add(51, &make(1, false, 0, &[file_name(old, "stale.txt")]));
    b.add(
        52,
        &make(1, false, 0, &[file_name(frn(50, 2), "fresh.txt")]),
    );
    let v = finish(b);
    assert_eq!(find(&v, "stale.txt"), None);
    assert!(find(&v, "fresh.txt").is_some());
    assert!(v.ids_of(frn(50, 1)).is_empty());
    assert_eq!(v.ids_of(frn(50, 2)).len(), 1);
}

/// One file with three names across two directories.
fn hardlinked() -> VolumeIndex {
    let mut b = builder();
    let a = dir(&mut b, 40, ROOT, "a");
    let c = dir(&mut b, 41, ROOT, "b");
    b.add(
        60,
        &make(
            3,
            false,
            0,
            &[
                file_name(a, "one"),
                file_name(c, "two"),
                file_name(c, "three"),
                data(10_000, 3),
            ],
        ),
    );
    finish(b)
}

fn links(v: &VolumeIndex) -> Vec<u32> {
    v.ids_of(frn(60, 3)).to_vec()
}

#[test]
fn hardlinks_count_once_and_promote_when_primary_is_deleted() {
    let mut v = hardlinked();
    let ids = links(&v);
    assert_eq!(ids.len(), 3);
    let secondary = |v: &VolumeIndex, id| v.hot(id).flags & F_HARDLINK != 0;
    assert!(!secondary(&v, ids[0]) && secondary(&v, ids[1]) && secondary(&v, ids[2]));
    let totals = |v: &VolumeIndex| {
        let s = v.dir_stats(0).unwrap();
        (s.subtree_files, s.subtree_logical, s.subtree_alloc)
    };
    assert_eq!(totals(&v), (1, 10_000, 3 * CLUSTER));
    assert_eq!(v.cold(ids[2]).logical_size, 10_000);
    assert_eq!(hits(&v, "three"), 1);

    assert!(v.delete_entry(ids[0]));
    assert!(!secondary(&v, ids[1]) && secondary(&v, ids[2]));
    assert_eq!(totals(&v), (1, 10_000, 3 * CLUSTER));
    v.recompute_link_primary(frn(60, 3));
    assert_eq!(totals(&v), (1, 10_000, 3 * CLUSTER));
    assert_stats_consistent(&mut v);

    assert!(v.delete_entry(ids[1]));
    assert!(v.delete_entry(ids[2]));
    assert_eq!(totals(&v), (0, 0, 0));
}

#[test]
fn deleting_the_primary_directory_moves_the_size_to_the_other() {
    let mut v = hardlinked();
    let primary_dir = v.hot(links(&v)[0]).parent;
    let other = v.hot(links(&v)[1]).parent;
    // Name traversal order determines which directory gets the primary link.
    assert_ne!(primary_dir, other);
    assert!(v.delete_entry(primary_dir));
    assert_eq!(v.dir_stats(other).unwrap().subtree_alloc, 3 * CLUSTER);
    assert_eq!(v.dir_stats(0).unwrap().subtree_files, 1);
    assert_stats_consistent(&mut v);
}

#[test]
fn merges_extensions_and_maps_attribute_flags() {
    let mut b = builder();
    // Extensions can precede the base record. Discard those with a mismatched sequence.
    b.add(70, &make(1, false, frn(71, 4), &[data(100, 1)]));
    b.add(72, &make(1, false, frn(71, 3), &[data(999, 9)]));
    b.add(71, &make(4, false, 0, &[file_name(ROOT, "split")]));
    // Cloud placeholders have sparse runs until downloaded. Count allocated clusters across provider tags.
    b.add(
        73,
        &make(
            1,
            false,
            0,
            &[
                si(0x400),
                file_name(ROOT, "online-only"),
                sparse_data(9000, 3),
                reparse(0x9000_001A),
            ],
        ),
    );
    b.add(
        77,
        &make(
            1,
            false,
            0,
            &[
                si(0x400),
                file_name(ROOT, "downloaded"),
                data(9000, 3),
                reparse(0x9000_601A),
            ],
        ),
    );
    // Attributes alone without a cloud tag do not identify a placeholder.
    b.add(
        78,
        &make(
            1,
            false,
            0,
            &[si(0x40_1000), file_name(ROOT, "bits"), data(9000, 3)],
        ),
    );
    b.add(
        74,
        &make(
            1,
            true,
            0,
            &[si(0x400), file_name(ROOT, "junction"), reparse(0xA000_0003)],
        ),
    );
    b.add(
        75,
        &make(
            1,
            false,
            0,
            &[
                si(0x400),
                file_name(ROOT, "wof"),
                data(8000, 1),
                reparse(0x8000_0017),
            ],
        ),
    );
    // Ordinary files with extended attributes are not cloud placeholders.
    b.add(
        76,
        &make(
            1,
            false,
            0,
            &[si(0x4_0000), file_name(ROOT, "ea"), data(9000, 3)],
        ),
    );
    let v = finish(b);
    let get = |n| {
        let id = find(&v, n).unwrap();
        (v.hot(id).flags, *v.cold(id))
    };
    assert_eq!(v.scan_method, crate::engine::volume::ScanMethod::Mft);
    assert_eq!(v.unread, 1);
    let compact = crate::engine::compact::compacted(&v);
    assert_eq!((compact.scan_method, compact.unread), (v.scan_method, 1));
    let (_, split) = get("split");
    assert_eq!((split.logical_size, split.alloc_size), (100, CLUSTER));
    let (flags, c) = get("online-only");
    assert_eq!(
        (flags, c.logical_size, c.alloc_size, c.mtime),
        (F_CLOUD, 9000, 0, 100)
    );
    let (flags, c) = get("downloaded");
    assert_eq!((flags, c.alloc_size), (F_CLOUD, 3 * CLUSTER));
    let (flags, c) = get("bits");
    assert_eq!((flags, c.alloc_size), (0, 3 * CLUSTER));
    let (flags, ea) = get("ea");
    assert_eq!((flags, ea.alloc_size), (0, 3 * CLUSTER));
    assert_eq!(get("junction").0, F_DIR | F_LINK);
    assert_eq!(get("wof").0, F_COMPRESSED);
}

#[test]
fn recognizes_drive_roots_and_boot_sectors() {
    assert_eq!(drive_letter(Path::new(r"C:\")), Some(b'C'));
    assert_eq!(drive_letter(Path::new(r"\\?\D:\")), Some(b'D'));
    assert_eq!(drive_letter(Path::new(r"C:\Users")), None);
    assert_eq!(drive_letter(Path::new(r"\\host\share\")), None);

    let mut boot = vec![0u8; 512];
    boot[3..11].copy_from_slice(b"NTFS    ");
    boot[0x0C] = 2; // 512-byte sectors
    boot[0x0D] = 8;
    boot[0x30] = 4;
    boot[0x40] = 0xF6; // 2^10
    let geo = parse_boot(&boot).unwrap();
    assert_eq!(
        (geo.cluster, geo.record, geo.mft_offset),
        (4096, 1024, 16384)
    );
    boot[3] = b'F';
    assert!(parse_boot(&boot).is_none());
}

// ---- Captured samples ----

#[derive(Serialize, Deserialize)]
struct Expected {
    cluster: u64,
    /// FRNs of the sample directory and its parent
    dir: u64,
    parent: u64,
    /// Record numbers in `records.bin`
    records: Vec<u64>,
    files: Vec<ExpectedFile>,
    /// Record numbers in `meta.bin`
    meta_records: Vec<u64>,
}

#[derive(Serialize, Deserialize, Debug)]
struct ExpectedFile {
    /// Relative to the sample directory
    path: String,
    is_dir: bool,
    link: bool,
    compressed: bool,
    /// Total number of hard-link names
    names: usize,
    logical: u64,
    alloc: u64,
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(r"tests\fixtures\mft")
}

fn load(file: &str, numbers: &[u64], builder: &mut Builder) {
    let bytes = std::fs::read(fixtures().join(file)).unwrap();
    assert_eq!(bytes.len(), numbers.len() * RECORD);
    for (rec, &number) in bytes.chunks(RECORD).zip(numbers) {
        builder.add(number, rec);
    }
}

fn expected() -> Expected {
    let text = std::fs::read_to_string(fixtures().join("expected.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

#[test]
fn real_records_match_what_windows_reports() {
    let exp = expected();
    let mut b = Builder::new(exp.cluster);
    b.add(5, &make(5, true, 0, &[file_name(ROOT, ".")]));
    let parent = exp.parent & record::RECORD_MASK;
    b.add(
        parent,
        &make(
            (exp.parent >> 48) as u16,
            true,
            0,
            &[file_name(ROOT, "temp")],
        ),
    );
    load("records.bin", &exp.records, &mut b);
    let mut v = finish(b);

    let base = v.ids_of(exp.dir)[0];
    for f in &exp.files {
        let mut id = base;
        for part in f.path.split('\\') {
            id = v
                .children(id)
                .find(|&c| v.name(c) == OsStr::new(part))
                .unwrap_or_else(|| panic!("Missing {}", f.path));
        }
        let flags = v.hot(id).flags;
        assert_eq!(flags & F_DIR != 0, f.is_dir, "{f:?}");
        assert_eq!(flags & F_LINK != 0, f.link, "{f:?}");
        assert_eq!(flags & F_COMPRESSED != 0, f.compressed, "{f:?}");
        // Sparse, NTFS-compressed and WOF samples must actually save space.
        if f.compressed {
            assert!(v.cold(id).alloc_size < v.cold(id).logical_size, "{f:?}");
        }
        if !f.is_dir {
            let c = v.cold(id);
            assert_eq!(
                (c.logical_size, c.alloc_size),
                (f.logical, f.alloc),
                "{f:?}"
            );
            let frn = v.linked_frn(id);
            assert_eq!(frn.map_or(1, |frn| v.ids_of(frn).len()), f.names, "{f:?}");
        }
    }
    assert_stats_consistent(&mut v);
}

#[test]
fn real_metafiles_are_hidden() {
    let exp = expected();
    let mut b = builder();
    load("meta.bin", &exp.meta_records, &mut b);
    let v = finish(b);
    for name in ["$MFT", "$BadClus", "$Extend"] {
        let id = find(&v, name).unwrap();
        assert_ne!(v.hot(id).flags & F_HIDDEN_META, 0, "{name}");
    }
    let extend = find(&v, "$Extend").unwrap();
    assert!(v.children(extend).count() > 0);
    assert!(v
        .children(extend)
        .all(|c| v.hot(c).flags & F_HIDDEN_META != 0));
    let bad = find(&v, "$BadClus").unwrap();
    assert_eq!(v.cold(bad).alloc_size, 0);
}

// ---- Administrator privileges required below ----

mod admin {
    use std::fs::{File, OpenOptions};
    use std::io::{Seek, SeekFrom, Write};
    use std::os::windows::io::AsRawHandle;

    use windows_sys::Win32::Storage::FileSystem::{
        GetCompressedFileSizeW, GetDiskFreeSpaceExW, GetFileInformationByHandle,
        BY_HANDLE_FILE_INFORMATION,
    };
    use windows_sys::Win32::System::Ioctl::{
        FSCTL_GET_NTFS_FILE_RECORD, FSCTL_SET_COMPRESSION, FSCTL_SET_EXTERNAL_BACKING,
        FSCTL_SET_SPARSE,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;

    use super::*;
    use crate::platform::wide;
    use crate::test_util::{create_junction, TempDir};

    fn ioctl(file: &File, code: u32, input: &[u8], output: &mut [u8]) -> io::Result<()> {
        let mut returned = 0;
        let ok = unsafe {
            DeviceIoControl(
                file.as_raw_handle() as _,
                code,
                input.as_ptr().cast(),
                input.len() as u32,
                output.as_mut_ptr().cast(),
                output.len() as u32,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn frn_of(path: &Path) -> u64 {
        use std::os::windows::fs::OpenOptionsExt;
        // BACKUP_SEMANTICS | OPEN_REPARSE_POINT
        let file = OpenOptions::new()
            .access_mode(0)
            .custom_flags(0x0220_0000)
            .open(path)
            .unwrap();
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut info) };
        assert_ne!(ok, 0);
        u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow)
    }

    fn on_disk_size(path: &Path) -> u64 {
        let mut high = 0;
        let low = unsafe { GetCompressedFileSizeW(wide(path).as_ptr(), &mut high) };
        u64::from(high) << 32 | u64::from(low)
    }

    /// Fetch the specified record or return `None` if unused.
    fn fetch(volume: &Volume, number: u64) -> Option<Vec<u8>> {
        let mut out = vec![0u8; 12 + RECORD];
        ioctl(
            &volume.file,
            FSCTL_GET_NTFS_FILE_RECORD,
            &number.to_le_bytes(),
            &mut out,
        )
        .ok()?;
        // Windows returns the closest in-use record at or below the requested number.
        let got = u64::from_le_bytes(out[..8].try_into().unwrap()) & record::RECORD_MASK;
        (got == number).then(|| scrub(out.split_off(12)))
    }

    /// Before committing samples, remove potential personal paths from stale bytes beyond the valid length,
    /// extended attributes (which can store source paths) and reparse targets.
    fn scrub(mut rec: Vec<u8>) -> Vec<u8> {
        let u32_at = |r: &[u8], at: usize| u32::from_le_bytes(r[at..at + 4].try_into().unwrap());
        let used = u32_at(&rec, 24) as usize;
        rec[used.min(RECORD)..].fill(0);
        let mut at = usize::from(u16::from_le_bytes([rec[20], rec[21]]));
        while u32_at(&rec, at) != u32::MAX {
            let (kind, len) = (u32_at(&rec, at), u32_at(&rec, at + 4) as usize);
            // The parser only needs the leading reparse tag.
            let keep = match kind {
                record::ATTR_REPARSE_POINT => Some(8),
                // $EA_INFORMATION、$EA、$LOGGED_UTILITY_STREAM
                0xD0 | 0xE0 | 0x100 => Some(0),
                _ => None,
            };
            if let (Some(keep), 0) = (keep, rec[at + 8]) {
                let value = at + usize::from(u16::from_le_bytes([rec[at + 20], rec[at + 21]]));
                let end = value + u32_at(&rec, at + 16) as usize;
                rec[(value + keep).min(end)..end].fill(0);
            }
            at += len;
        }
        rec
    }

    /// Extension record numbers referenced by the base.
    fn extensions(volume: &Volume, number: u64, rec: &[u8]) -> Vec<u64> {
        let mut list = Vec::new();
        for attr in Record::parse(rec).unwrap().attributes() {
            if attr.kind != record::ATTR_ATTRIBUTE_LIST {
                continue;
            }
            list = match attr.body {
                record::Body::Resident(v) => v.to_vec(),
                record::Body::NonResident {
                    data_size, runs, ..
                } => volume
                    .read_stream(&record::decode_runs(runs), 0, data_size as usize)
                    .unwrap(),
            };
        }
        let mut out = Vec::new();
        let mut rest = list.as_slice();
        while rest.len() >= 26 {
            let len = u16::from_le_bytes([rest[4], rest[5]]) as usize;
            let at = u64::from_le_bytes(rest[16..24].try_into().unwrap()) & record::RECORD_MASK;
            if at != number && !out.contains(&at) {
                out.push(at);
            }
            rest = &rest[len.clamp(26, rest.len())..];
        }
        out
    }

    fn write(path: &Path, len: usize) {
        std::fs::write(path, vec![b'x'; len]).unwrap();
    }

    /// Regenerate `tests/fixtures/mft` with `cargo test --lib dump_mft_fixtures -- --ignored`.
    #[test]
    #[ignore]
    fn dump_mft_fixtures() {
        let t = TempDir::new("mft-fixtures");
        let root = t.path();
        let drive = drive_letter(Path::new(&format!(
            r"{}\",
            root.to_str().unwrap().get(..2).unwrap()
        )))
        .unwrap();
        let volume = Volume::open(drive).expect("Requires administrator privileges and NTFS");
        let open = |p: &Path| {
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(p)
                .unwrap()
        };

        write(&root.join("plain.bin"), 10_000);
        write(&root.join("resident.txt"), 100);

        let mut sparse = open(&root.join("sparse.bin"));
        ioctl(&sparse, FSCTL_SET_SPARSE, &[], &mut []).unwrap();
        sparse.seek(SeekFrom::Start(1 << 20)).unwrap();
        sparse.write_all(&[1; 4096]).unwrap();
        drop(sparse);

        let mut packed = open(&root.join("compressed.bin"));
        ioctl(&packed, FSCTL_SET_COMPRESSION, &1u16.to_le_bytes(), &mut []).unwrap();
        packed.write_all(&[b'x'; 256 * 1024]).unwrap();
        drop(packed);

        write(&root.join("wof.bin"), 256 * 1024);
        // Flush before compression only. Opening a WOF file for writing decompresses it.
        open(&root.join("wof.bin")).sync_all().unwrap();
        // WOF_EXTERNAL_INFO {1, FILE} + FILE_PROVIDER_EXTERNAL_INFO {1, XPRESS4K, 0}
        let backing: Vec<u8> = [1u32, 2, 1, 0, 0]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        ioctl(
            &open(&root.join("wof.bin")),
            FSCTL_SET_EXTERNAL_BACKING,
            &backing,
            &mut [],
        )
        .unwrap();

        write(&root.join("ads.txt"), 100);
        write(&root.join("ads.txt:extra"), 5000);

        write(&root.join("link0.bin"), 10_000);
        for i in 1..3 {
            std::fs::hard_link(root.join("link0.bin"), root.join(format!("link{i}.bin"))).unwrap();
        }
        // Enough long names to force an $ATTRIBUTE_LIST
        let many: Vec<String> = (0..30)
            .map(|i| format!("many-{i:02}-{}", "n".repeat(100)))
            .collect();
        write(&root.join(&many[0]), 20_000);
        for name in &many[1..] {
            std::fs::hard_link(root.join(&many[0]), root.join(name)).unwrap();
        }

        std::fs::create_dir_all(root.join("$dollar")).unwrap();
        write(&root.join(r"$dollar\inside.txt"), 6000);
        create_junction(&root.join("junction"), &root.join("$dollar"));

        // NTFS compression occurs on writeback, so flush each file before exporting records.
        for entry in std::fs::read_dir(root).unwrap() {
            let path = entry.unwrap().path();
            if path.is_file() && !path.ends_with("wof.bin") {
                open(&path).sync_all().unwrap();
            }
        }

        let cluster = volume.geo.cluster;
        let round = |n: u64| n.next_multiple_of(cluster);
        let file = |path: &str, logical: u64, alloc: u64, names: usize| ExpectedFile {
            path: path.into(),
            is_dir: false,
            link: false,
            compressed: false,
            names,
            logical,
            alloc,
        };
        let real = |path: &str| on_disk_size(&root.join(path));
        let mut files = vec![
            file("plain.bin", 10_000, round(10_000), 1),
            file("resident.txt", 100, 0, 1),
            ExpectedFile {
                compressed: true,
                ..file("sparse.bin", (1 << 20) + 4096, real("sparse.bin"), 1)
            },
            ExpectedFile {
                compressed: true,
                ..file("compressed.bin", 256 * 1024, real("compressed.bin"), 1)
            },
            ExpectedFile {
                compressed: true,
                ..file("wof.bin", 256 * 1024, real("wof.bin"), 1)
            },
            // Resident default stream and nonresident named stream
            file("ads.txt", 5100, round(5000), 1),
            file(&many[29], 20_000, round(20_000), 30),
            file(r"$dollar\inside.txt", 6000, round(6000), 1),
            ExpectedFile {
                is_dir: true,
                ..file("$dollar", 0, 0, 1)
            },
            ExpectedFile {
                is_dir: true,
                link: true,
                ..file("junction", 0, 0, 1)
            },
        ];
        for f in files.iter().filter(|f| f.compressed) {
            assert!(f.alloc < f.logical, "Sample did not save space: {f:?}");
        }
        for i in 0..3 {
            files.push(file(&format!("link{i}.bin"), 10_000, round(10_000), 3));
        }

        let mut records = Vec::new();
        let mut bytes = Vec::new();
        let paths = files
            .iter()
            .map(|f| root.join(&f.path))
            .chain([root.into()]);
        for path in paths {
            let number = frn_of(&path) & record::RECORD_MASK;
            if records.contains(&number) {
                continue;
            }
            let rec = fetch(&volume, number).expect("Expected an in-use record");
            let mut all = vec![(number, rec)];
            for ext in extensions(&volume, number, &all[0].1) {
                all.push((
                    ext,
                    fetch(&volume, ext).expect("Expected an in-use extension record"),
                ));
            }
            if path.ends_with(&many[29]) {
                assert!(all.len() > 1, "No extension records were generated");
            }
            for (n, rec) in all {
                records.push(n);
                bytes.extend(rec);
            }
        }

        // Metadata files include fixed record numbers and direct children of $Extend.
        let mut meta_records = vec![0u64, 8, 11];
        for number in 24..64 {
            let Some(rec) = fetch(&volume, number) else {
                continue;
            };
            let in_extend = Record::parse(&rec).is_some_and(|r| {
                r.base_frn == 0
                    && r.attributes().any(|a| match a.body {
                        record::Body::Resident(v) if a.kind == record::ATTR_FILE_NAME => {
                            record::file_name(v)
                                .is_some_and(|f| f.parent_frn & record::RECORD_MASK == 11)
                        }
                        _ => false,
                    })
            });
            if in_extend {
                meta_records.push(number);
            }
        }
        let meta: Vec<u8> = meta_records
            .iter()
            .flat_map(|&n| fetch(&volume, n).unwrap())
            .collect();

        let dir = fetch(&volume, frn_of(root) & record::RECORD_MASK).unwrap();
        let parsed = Record::parse(&dir).unwrap();
        let parent = parsed
            .attributes()
            .find_map(|a| match a.body {
                record::Body::Resident(v) if a.kind == record::ATTR_FILE_NAME => {
                    record::file_name(v).map(|f| f.parent_frn)
                }
                _ => None,
            })
            .unwrap();
        let expected = Expected {
            cluster,
            dir: frn(frn_of(root) & record::RECORD_MASK, parsed.sequence),
            parent,
            records,
            files,
            meta_records,
        };
        std::fs::create_dir_all(fixtures()).unwrap();
        std::fs::write(fixtures().join("records.bin"), bytes).unwrap();
        std::fs::write(fixtures().join("meta.bin"), meta).unwrap();
        std::fs::write(
            fixtures().join("expected.json"),
            serde_json::to_string_pretty(&expected).unwrap(),
        )
        .unwrap();
    }

    #[test]
    #[ignore]
    fn bench_real_mft() {
        let root = std::env::var("DISKPAW_BENCH_ROOT").unwrap_or_else(|_| r"C:\".into());
        let start = std::time::Instant::now();
        let v = MftScanner
            .scan(
                Path::new(&root),
                &AtomicBool::new(false),
                &ScanProgress::default(),
            )
            .unwrap();
        let elapsed = start.elapsed();
        let s = v.dir_stats(0).unwrap();
        let (mut total, mut free) = (0, 0);
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                wide(Path::new(&root)).as_ptr(),
                std::ptr::null_mut(),
                &mut total,
                &mut free,
            )
        };
        assert_ne!(ok, 0);
        let used = total - free;
        let counted = s.subtree_alloc + v.overhead_alloc;
        println!(
            "root={root} entries={} files={} dirs={} scan={elapsed:?}",
            v.live_count(),
            s.subtree_files,
            s.subtree_dirs
        );
        println!(
            "logical={} alloc={} overhead={} total={counted} used={used} diff={} ({:.2}%)",
            s.subtree_logical,
            s.subtree_alloc,
            v.overhead_alloc,
            counted as i64 - used as i64,
            (counted as f64 - used as f64) / used as f64 * 100.0
        );
        println!(
            "memory={} MB ({} B/entry)",
            v.memory_bytes() / 1_000_000,
            v.memory_bytes() / v.len()
        );
    }
}
