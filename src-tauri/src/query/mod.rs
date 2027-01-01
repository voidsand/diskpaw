//! Choose an execution path by query shape, evaluate with Rayon and sort all matches together.
//!
//! - Scope or exclusions: walk and prune the LCRS subtree.
//! - Literal name term: scan `lower_buf` in chunks with `memmem` and separately check `F_PY` entries for pinyin.
//! - Otherwise visit every entry.
//!
//! Only the index and query determine results, regardless of thread count.

pub mod qlang;

#[cfg(test)]
mod tests;

use std::collections::HashSet;

use memchr::{memchr, memmem};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use rayon::prelude::*;

use crate::engine::pinyin;
use crate::engine::volume::{
    NameCursor, VolumeIndex, F_DEAD, F_DIR, F_HARDLINK, F_HIDDEN_META, F_PY, NONE,
};
use qlang::{Query, Term};

/// Add fuzzy matches below this exact hit count.
const FUZZY_BELOW: usize = 20;
const FUZZY_LIMIT: usize = 200;
/// Pack `entry_id` into the low bits and the volume number into the high bits.
const ID_BITS: u32 = 27;
const ID_CHUNK: u32 = 8192;
const NAME_CHUNK: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Sort {
    #[default]
    Relevance,
    Alloc,
    Logical,
    Mtime,
    Name,
}

#[derive(Default)]
pub struct Options {
    pub sort: Sort,
    /// `(volume number, directory)` restricts search to descendants.
    pub scope: Option<(usize, u32)>,
    /// Prune entire subtrees by lowercase directory name.
    pub exclude: Vec<Vec<u8>>,
}

#[derive(Default)]
pub struct Outcome {
    /// Sorted hit references, see [`unpack`]
    pub hits: Vec<u32>,
    /// Fuzzy results start at this index.
    pub fuzzy_start: usize,
    /// Total size of matching files excluding secondary hard links
    pub total_logical: u64,
    pub total_alloc: u64,
}

fn pack(volume: usize, id: u32) -> u32 {
    (volume as u32) << ID_BITS | id
}

/// `(volume number, entry_id)`
pub fn unpack(hit: u32) -> (usize, u32) {
    ((hit >> ID_BITS) as usize, hit & ((1 << ID_BITS) - 1))
}

/// Use subtree totals for directories and individual sizes for files.
fn sizes(v: &VolumeIndex, id: u32) -> (u64, u64) {
    match v.dir_stats(id) {
        Some(s) => (s.subtree_logical, s.subtree_alloc),
        None => (v.cold(id).logical_size, v.cold(id).alloc_size),
    }
}

/// `?` matches one character and `*` matches any length.
fn glob_matches(pattern: &[u8], text: &[u8]) -> bool {
    let char_len = |at: usize| {
        1 + text[at + 1..]
            .iter()
            .take_while(|&&b| b & 0xC0 == 0x80)
            .count()
    };
    let (mut p, mut t) = (0, 0);
    let mut star = None;
    while t < text.len() {
        match pattern.get(p) {
            Some(b'*') => {
                star = Some((p, t));
                p += 1;
            }
            Some(b'?') => {
                p += 1;
                t += char_len(t);
            }
            Some(&b) if b == text[t] => {
                p += 1;
                t += 1;
            }
            _ => {
                // Backtrack to the last star and consume one more byte.
                let Some((sp, st)) = star else {
                    return false;
                };
                star = Some((sp, st + 1));
                (p, t) = (sp + 1, st + 1);
            }
        }
    }
    pattern[p..].iter().all(|&b| b == b'*')
}

/// Relevance: 0 exact, 1 prefix, 2 substring or wildcard, 3 pinyin.
fn name_tier(term: &Term, name: &[u8], has_hanzi: bool) -> Option<u8> {
    match term {
        Term::Glob(pattern) => glob_matches(pattern, name).then_some(2),
        Term::Literal { bytes, pinyin } => match memmem::find(name, bytes) {
            Some(0) if bytes.len() == name.len() => Some(0),
            Some(0) => Some(1),
            Some(_) => Some(2),
            None => (*pinyin && has_hanzi && pinyin::matches(name, bytes)).then_some(3),
        },
    }
}

/// Write the lowercase full path into `out`.
fn lower_path(v: &VolumeIndex, id: u32, chain: &mut Vec<u32>, out: &mut Vec<u8>) {
    chain.clear();
    let mut cur = id;
    while cur != 0 && cur != NONE {
        chain.push(cur);
        cur = v.hot(cur).parent;
    }
    out.clear();
    crate::engine::volume::fold_into(v.root.as_os_str().as_encoded_bytes(), out);
    for &e in chain.iter().rev() {
        if !out.ends_with(b"\\") {
            out.push(b'\\');
        }
        out.extend_from_slice(v.lower_name(e));
    }
}

/// Reusable per-thread buffer.
#[derive(Default)]
struct Scratch {
    chain: Vec<u32>,
    path: Vec<u8>,
}

/// Check all conditions and return the relevance tier.
fn evaluate(v: &VolumeIndex, id: u32, q: &Query, scratch: &mut Scratch) -> Option<u8> {
    let h = v.hot(id);
    if id == 0 || h.flags & (F_DEAD | F_HIDDEN_META) != 0 {
        return None;
    }
    let is_dir = h.flags & F_DIR != 0;
    if q.dir.is_some_and(|d| d != is_dir) {
        return None;
    }
    let name = v.lower_name(id);
    let mut tier = 0;
    for term in &q.name {
        tier = tier.max(name_tier(term, name, h.flags & F_PY != 0)?);
    }
    // Never use pinyin for exclusions or `!x` could unexpectedly exclude Chinese names.
    let excluded = q
        .not_name
        .iter()
        .any(|t| name_tier(t, name, false).is_some());
    if excluded {
        return None;
    }
    if !q.exts.is_empty() {
        let ext = crate::analyze::extension(name);
        if is_dir
            || !q.exts.iter().any(|e| e == ext)
            || (q.type_group && !crate::analyze::counted_file(v, id))
        {
            return None;
        }
    }
    if !q.regex.iter().all(|re| re.is_match(name)) {
        return None;
    }
    let outside = |value: u64, range: Option<(u64, u64)>| {
        range.is_some_and(|(lo, hi)| value < lo || value > hi)
    };
    // Touch cold data only when a filter needs it.
    if q.size.is_some() || q.alloc.is_some() {
        let (logical, alloc) = sizes(v, id);
        if outside(logical, q.size) || outside(alloc, q.alloc) {
            return None;
        }
    }
    if let Some((lo, hi)) = q.mtime {
        let mtime = v.cold(id).mtime;
        if mtime < lo || mtime > hi {
            return None;
        }
    }
    // Check actual children. Secondary links are missing from `own_files`, so totals cannot determine emptiness.
    if q.empty {
        let occupied = if is_dir {
            v.children(id).next().is_some()
        } else {
            v.cold(id).logical_size != 0
        };
        if occupied {
            return None;
        }
    }
    if q.hardlink && h.flags & F_HARDLINK == 0 && v.linked_frn(id).is_none() {
        return None;
    }
    if !q.path.is_empty() || !q.not_path.is_empty() {
        lower_path(v, id, &mut scratch.chain, &mut scratch.path);
        let path = scratch.path.as_slice();
        let found = |term: &Term| match term {
            Term::Literal { bytes, .. } => memmem::find(path, bytes).is_some(),
            Term::Glob(pattern) => {
                let mut anywhere = vec![b'*'];
                anywhere.extend_from_slice(pattern);
                anywhere.push(b'*');
                glob_matches(&anywhere, path)
            }
        };
        if !q.path.iter().all(found) || q.not_path.iter().any(found) {
            return None;
        }
    }
    Some(tier)
}

/// Report only the first `needle` offset per name, then resume at the terminating NUL.
/// Do this even for rejected offsets. Deleted and renamed strings have already been overwritten.
pub(crate) fn for_each_name_hit(lower: &[u8], needle: &[u8], mut f: impl FnMut(usize)) {
    let finder = memmem::Finder::new(needle);
    let mut from = 0;
    while let Some(found) = finder.find(&lower[from..]) {
        let pos = from + found;
        f(pos);
        let Some(end) = memchr(0, &lower[pos..]) else {
            break;
        };
        from = pos + end;
    }
}

/// Find names containing `needle` by scanning chunks in parallel, splitting only at name boundaries.
fn literal_candidates(v: &VolumeIndex, needle: &[u8]) -> Vec<u32> {
    let lower = v.lower_buf();
    let mut bounds = vec![0];
    let mut at = NAME_CHUNK;
    while at < lower.len() {
        let end = memchr(0, &lower[at..]).map_or(lower.len(), |n| at + n + 1);
        bounds.push(end);
        at = end + NAME_CHUNK;
    }
    bounds.push(lower.len());
    bounds
        .par_windows(2)
        .flat_map_iter(|w| {
            let mut found = Vec::new();
            let mut cursor = NameCursor::default();
            for_each_name_hit(&lower[w[0]..w[1]], needle, |pos| {
                if let Some(id) = v.entry_at_from(&mut cursor, w[0] + pos) {
                    found.push(id);
                }
            });
            found
        })
        .collect()
}

/// Candidate range.
enum Candidates {
    All,
    Some(Vec<u32>),
}

fn subtree(v: &VolumeIndex, root: u32, exclude: &[Vec<u8>]) -> Vec<u32> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        for child in v.children(dir) {
            if v.hot(child).flags & F_HIDDEN_META != 0 {
                continue;
            }
            let is_dir = v.is_dir(child);
            if is_dir && exclude.iter().any(|e| e == v.lower_name(child)) {
                continue;
            }
            out.push(child);
            if is_dir {
                stack.push(child);
            }
        }
    }
    out
}

/// Return `None` when the whole volume is outside the scope.
fn scoped(v: &VolumeIndex, volume: usize, options: &Options) -> Option<Candidates> {
    match options.scope {
        Some((n, _)) if n != volume => None,
        Some((_, dir)) => Some(Candidates::Some(subtree(v, dir, &options.exclude))),
        None if !options.exclude.is_empty() => {
            Some(Candidates::Some(subtree(v, 0, &options.exclude)))
        }
        None => Some(Candidates::All),
    }
}

fn prefiltered(v: &VolumeIndex, volume: usize, q: &Query, options: &Options) -> Option<Candidates> {
    let base = scoped(v, volume, options)?;
    let longest = q.name.iter().max_by_key(|t| t.literal().len());
    let (Candidates::All, Some(term)) = (&base, longest) else {
        return Some(base);
    };
    let needle = term.literal();
    if needle.is_empty() {
        return Some(base);
    }
    let mut ids = literal_candidates(v, needle);
    if matches!(term, Term::Literal { pinyin: true, .. }) {
        // Literal hits were collected above.
        let extra: Vec<u32> = (1..v.len() as u32)
            .into_par_iter()
            .filter(|&id| v.hot(id).flags & (F_PY | F_DEAD) == F_PY)
            .filter(|&id| memmem::find(v.lower_name(id), needle).is_none())
            .collect();
        ids.extend(extra);
    }
    Some(Candidates::Some(ids))
}

/// Evaluate in parallel, retaining entries where `keep` returns `Some`.
fn collect<T: Send>(
    v: &VolumeIndex,
    candidates: &Candidates,
    keep: impl Fn(u32, &mut Scratch) -> Option<T> + Sync,
) -> Vec<T> {
    let run = |ids: &mut dyn Iterator<Item = u32>| {
        let mut scratch = Scratch::default();
        ids.filter_map(|id| keep(id, &mut scratch))
            .collect::<Vec<T>>()
    };
    match candidates {
        Candidates::All => {
            let len = v.len() as u32;
            (0..len.div_ceil(ID_CHUNK))
                .into_par_iter()
                .flat_map_iter(|c| run(&mut (c * ID_CHUNK..len.min((c + 1) * ID_CHUNK))))
                .collect()
        }
        Candidates::Some(ids) => ids
            .par_chunks(ID_CHUNK as usize)
            .flat_map_iter(|chunk| run(&mut chunk.iter().copied()))
            .collect(),
    }
}

/// Smaller keys sort first.
fn sort_key(v: &VolumeIndex, id: u32, sort: Sort, tier: u8) -> u64 {
    match sort {
        Sort::Relevance => u64::from(tier) << 16 | u64::from(v.hot(id).name_len),
        Sort::Alloc => !sizes(v, id).1,
        Sort::Logical => !sizes(v, id).0,
        // Preserve ordering when converting to unsigned so pre-1970 times remain distinct.
        Sort::Mtime => !((v.cold(id).mtime ^ i64::MIN) as u64),
        Sort::Name => 0,
    }
}

fn subsequence(needle: &[u8], name: &[u8]) -> bool {
    let mut rest = name.iter();
    needle.iter().all(|n| rest.any(|c| c == n))
}

/// For a single ASCII name term, add subsequence matches ranked by score.
fn fuzzy(volumes: &[&VolumeIndex], q: &Query, options: &Options, exact: &[u32]) -> Vec<u32> {
    let [Term::Literal { bytes: needle, .. }] = q.name.as_slice() else {
        return Vec::new();
    };
    if needle.len() < 2 || !needle.is_ascii() {
        return Vec::new();
    }
    let exact: HashSet<u32> = exact.iter().copied().collect();
    // Remove only the name term and retain all other filters.
    let rest = Query {
        name: Vec::new(),
        ..q.clone()
    };
    let mut scored = Vec::new();
    for (n, &v) in volumes.iter().enumerate() {
        let Some(candidates) = scoped(v, n, options) else {
            continue;
        };
        let found = collect(v, &candidates, |id, scratch| {
            let name = v.lower_name(id);
            if !name.is_ascii() || !subsequence(needle, name) || exact.contains(&pack(n, id)) {
                return None;
            }
            evaluate(v, id, &rest, scratch)?;
            Some(id)
        });
        scored.extend(found.into_iter().map(|id| (n, id)));
    }
    let mut matcher = Matcher::new(Config::DEFAULT);
    let needle = String::from_utf8_lossy(needle);
    let (mut a, mut b) = (Vec::new(), Vec::new());
    let mut ranked: Vec<(u32, u32)> = scored
        .into_iter()
        .filter_map(|(n, id)| {
            let name = String::from_utf8_lossy(volumes[n].lower_name(id));
            let score = matcher
                .fuzzy_match(Utf32Str::new(&name, &mut a), Utf32Str::new(&needle, &mut b))?;
            Some((u32::MAX - u32::from(score), pack(n, id)))
        })
        .collect();
    ranked.sort_unstable();
    ranked.truncate(FUZZY_LIMIT);
    ranked.into_iter().map(|r| r.1).collect()
}

/// Map each volume's hits through `item` to produce sortable elements.
fn matches<T: Send>(
    volumes: &[&VolumeIndex],
    q: &Query,
    options: &Options,
    item: impl Fn(&VolumeIndex, u32, u32, u8) -> T + Sync,
) -> Vec<T> {
    let mut found = Vec::new();
    for (n, &v) in volumes.iter().enumerate() {
        let Some(candidates) = prefiltered(v, n, q, options) else {
            continue;
        };
        found.par_extend(
            collect(v, &candidates, |id, scratch| {
                let tier = evaluate(v, id, q, scratch)?;
                Some(item(v, id, pack(n, id), tier))
            })
            .into_par_iter(),
        );
    }
    found
}

/// Query up to 32 `volumes`.
pub fn search(volumes: &[&VolumeIndex], q: &Query, options: &Options) -> Outcome {
    let mut out = Outcome::default();
    if q.is_empty() && options.scope.is_none() {
        return out;
    }
    debug_assert!(volumes.len() <= 1 << (32 - ID_BITS));
    out.hits = if options.sort == Sort::Relevance {
        // Pack the small key and hit reference into one u64 to halve tuple storage and speed sorting.
        let mut found = matches(volumes, q, options, |v, id, hit, tier| {
            sort_key(v, id, Sort::Relevance, tier) << 32 | u64::from(hit)
        });
        found.par_sort_unstable();
        found.into_par_iter().map(|f| f as u32).collect()
    } else {
        let mut found = matches(volumes, q, options, |v, id, hit, tier| {
            (sort_key(v, id, options.sort, tier), hit)
        });
        if options.sort == Sort::Name {
            found.par_sort_unstable_by(|a, b| {
                let name = |hit: u32| {
                    let (n, id) = unpack(hit);
                    volumes[n].lower_name(id)
                };
                name(a.1).cmp(name(b.1)).then(a.1.cmp(&b.1))
            });
        } else {
            found.par_sort_unstable();
        }
        found.into_par_iter().map(|f| f.1).collect()
    };
    out.fuzzy_start = out.hits.len();
    if out.hits.len() < FUZZY_BELOW {
        let more = fuzzy(volumes, q, options, &out.hits);
        out.hits.extend(more);
    }
    (out.total_logical, out.total_alloc) = out
        .hits
        .par_iter()
        .map(|&hit| {
            let (n, id) = unpack(hit);
            if volumes[n].hot(id).flags & (F_DIR | F_HARDLINK) != 0 {
                return (0, 0);
            }
            sizes(volumes[n], id)
        })
        .reduce(|| (0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
    out
}
