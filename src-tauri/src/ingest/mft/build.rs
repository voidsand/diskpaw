//! Assemble parsed MFT records into a [`VolumeIndex`].
//!
//! Buffer by record number because records can arrive in any order, even extensions before their base.
//! Once complete, build the tree breadth first from root record 5.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;

use super::record::{self, Body, Record, RECORD_MASK};
use crate::engine::volume::{
    ColdEntry, VolumeIndex, F_CLOUD, F_COMPRESSED, F_DIR, F_HARDLINK, F_HIDDEN_META, F_LINK,
};
use crate::ingest::walk::is_name_surrogate;

const ROOT_RECORD: usize = 5;
/// Lower record numbers are system metadata files.
const FIRST_USER_RECORD: usize = 24;

const ATTR_SPARSE: u32 = 0x200;
const ATTR_REPARSE: u32 = 0x400;
const ATTR_COMPRESSED: u32 = 0x800;
const TAG_WOF: u32 = 0x8000_0017;
/// `IO_REPARSE_TAG_CLOUD[_1.._F]` uses four middle bits to distinguish sync providers.
const TAG_CLOUD: u32 = 0x9000_001A;
const TAG_CLOUD_MASK: u32 = 0xFFFF_0FFF;
const FILETIME_UNIX_EPOCH: i64 = 116_444_736_000_000_000;

#[derive(Default)]
struct Link {
    parent_frn: u64,
    name: Box<[u16]>,
}

/// Contents contributed by one base or extension record.
#[derive(Default)]
struct Part {
    links: Vec<Link>,
    logical: u64,
    /// Space allocated to file data streams
    data_alloc: u64,
    /// Space allocated to non-data attributes such as directory indexes and attribute lists
    other_alloc: u64,
    attributes: u32,
    mtime: i64,
    reparse_tag: u32,
    /// Cached `FILE_NAME` tag for a nonresident `$REPARSE_POINT`
    name_tag: u32,
}

impl Part {
    fn merge(&mut self, ext: Part) {
        self.links.extend(ext.links);
        self.logical += ext.logical;
        self.data_alloc += ext.data_alloc;
        self.other_alloc += ext.other_alloc;
        self.reparse_tag |= ext.reparse_tag;
        if self.name_tag == 0 {
            self.name_tag = ext.name_tag;
        }
    }
}

#[derive(Default)]
struct Node {
    used: bool,
    is_dir: bool,
    sequence: u16,
    part: Part,
}

fn utf16_units(bytes: &[u8]) -> impl Iterator<Item = u16> + '_ {
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
}

fn name_is(name: &[u8], expected: &str) -> bool {
    utf16_units(name).eq(expected.encode_utf16())
}

fn parse_part(rec: &Record<'_>, cluster: u64) -> Part {
    let mut part = Part::default();
    for attr in rec.attributes() {
        let allocated = match attr.body {
            Body::NonResident { runs, .. } => {
                record::allocated_clusters(&record::decode_runs(runs)).saturating_mul(cluster)
            }
            Body::Resident(_) => 0,
        };
        if attr.kind == record::ATTR_DATA {
            part.data_alloc += allocated;
            // WofCompressedData is the compressed copy. $BadClus:$Bad nominally spans the volume.
            if !name_is(attr.name, "WofCompressedData") && !name_is(attr.name, "$Bad") {
                part.logical += match attr.body {
                    Body::Resident(value) => value.len() as u64,
                    Body::NonResident {
                        lowest_vcn: 0,
                        data_size,
                        ..
                    } => data_size,
                    Body::NonResident { .. } => 0,
                };
            }
            continue;
        }
        part.other_alloc += allocated;
        let Body::Resident(value) = attr.body else {
            continue;
        };
        match attr.kind {
            record::ATTR_STANDARD_INFORMATION => {
                if let Some(info) = record::standard_info(value) {
                    part.attributes = info.attributes;
                    part.mtime = (info.modified - FILETIME_UNIX_EPOCH).div_euclid(10_000_000);
                }
            }
            record::ATTR_FILE_NAME => {
                if let Some(f) = record::file_name(value) {
                    part.name_tag = f.reparse_tag;
                    part.links.push(Link {
                        parent_frn: f.parent_frn,
                        name: utf16_units(f.name).collect(),
                    });
                }
            }
            record::ATTR_REPARSE_POINT => {
                part.reparse_tag = record::reparse_tag(value).unwrap_or(0);
            }
            _ => {}
        }
    }
    part
}

/// Entry flags and sizes from record contents. The caller determines hard-link flags.
fn entry_of(part: &Part, is_dir: bool, hidden: bool) -> (u8, ColdEntry) {
    let tag = if part.reparse_tag != 0 {
        part.reparse_tag
    } else if part.attributes & ATTR_REPARSE != 0 {
        part.name_tag
    } else {
        0
    };
    // Ignore `$STANDARD_INFORMATION` flags here. On disk 0x40000 indicates extended attributes.
    let cloud = !is_dir && tag & TAG_CLOUD_MASK == TAG_CLOUD;
    let mut flags = 0;
    if is_dir {
        flags |= F_DIR;
    }
    if hidden {
        flags |= F_HIDDEN_META;
    }
    if is_name_surrogate(tag) {
        flags |= F_LINK;
    }
    if cloud {
        flags |= F_CLOUD;
    }
    if part.attributes & (ATTR_SPARSE | ATTR_COMPRESSED) != 0 || tag == TAG_WOF {
        flags |= F_COMPRESSED;
    }
    let mut cold = ColdEntry {
        mtime: part.mtime,
        ..ColdEntry::default()
    };
    if !is_dir {
        // Online-only placeholders consist of sparse runs and contribute zero. Count downloaded data normally.
        cold.alloc_size = part.data_alloc;
        // Metadata files often have huge sparse streams with meaningless logical sizes.
        cold.logical_size = if hidden {
            cold.alloc_size
        } else {
            part.logical
        };
    }
    (flags, cold)
}

/// Current file state used to reconcile live updates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileState {
    pub flags: u8,
    pub cold: ColdEntry,
    /// `(parent FRN, name)`, one pair per hard link
    pub links: Vec<(u64, OsString)>,
}

/// Derive state from fixed-up base and extension records using full-scan accounting.
/// Return `None` for unused records, mismatched `frn` sequences or missing names.
pub fn file_state(
    frn: u64,
    base: &[u8],
    extensions: &[Vec<u8>],
    cluster: u64,
) -> Option<FileState> {
    let rec = Record::parse(base)?;
    if u64::from(rec.sequence) != frn >> 48 || rec.base_frn != 0 {
        return None;
    }
    let mut part = parse_part(&rec, cluster);
    for ext in extensions {
        if let Some(ext) = Record::parse(ext) {
            if ext.base_frn == frn {
                part.merge(parse_part(&ext, cluster));
            }
        }
    }
    if part.links.is_empty() {
        return None;
    }
    let (flags, cold) = entry_of(&part, rec.is_dir, false);
    let links = part
        .links
        .iter()
        .map(|l| (l.parent_frn, OsString::from_wide(&l.name)))
        .collect();
    Some(FileState { flags, cold, links })
}

pub struct Builder {
    cluster: u64,
    nodes: Vec<Node>,
    /// `(base record FRN, contents)`
    extensions: Vec<(u64, Part)>,
}

/// Files, directories and bytes added by this record for progress reporting.
pub type Added = (u64, u64, u64);

impl Builder {
    pub fn new(cluster: u64) -> Self {
        Self {
            cluster,
            nodes: Vec::new(),
            extensions: Vec::new(),
        }
    }

    /// Apply fixup to `rec` first. Ignore unused or corrupt records.
    pub fn add(&mut self, number: u64, rec: &[u8]) -> Added {
        let Some(rec) = Record::parse(rec) else {
            return (0, 0, 0);
        };
        let part = parse_part(&rec, self.cluster);
        let bytes = part.data_alloc;
        if rec.base_frn != 0 {
            self.extensions.push((rec.base_frn, part));
            return (0, 0, bytes);
        }
        let number = number as usize;
        if number >= self.nodes.len() {
            self.nodes.resize_with(number + 1, Node::default);
        }
        self.nodes[number] = Node {
            used: true,
            is_dir: rec.is_dir,
            sequence: rec.sequence,
            part,
        };
        (u64::from(!rec.is_dir), u64::from(rec.is_dir), bytes)
    }

    /// In-use record matching both record and sequence numbers.
    fn node_of(&self, frn: u64) -> Option<usize> {
        let number = (frn & RECORD_MASK) as usize;
        let node = self.nodes.get(number)?;
        (node.used && u64::from(node.sequence) == frn >> 48).then_some(number)
    }

    pub fn finish(mut self, root: PathBuf) -> VolumeIndex {
        let mut unmatched_extensions = 0;
        for (base, part) in std::mem::take(&mut self.extensions) {
            if let Some(number) = self.node_of(base) {
                self.nodes[number].part.merge(part);
            } else {
                unmatched_extensions += 1;
            }
        }

        // Sort (parent record, record number, name index) to group each directory's children.
        let mut edges = Vec::new();
        let mut overhead = 0u64;
        for (number, node) in self.nodes.iter().enumerate().filter(|(_, n)| n.used) {
            overhead += node.part.other_alloc;
            if node.is_dir {
                overhead += node.part.data_alloc;
            }
            if number == ROOT_RECORD {
                continue;
            }
            for (i, link) in node.part.links.iter().enumerate() {
                if let Some(parent) = self.node_of(link.parent_frn) {
                    if self.nodes[parent].is_dir {
                        edges.push((parent as u32, number as u32, i as u32));
                    }
                }
            }
        }
        edges.sort_unstable();

        let mut index = VolumeIndex::new(root);
        let mut emitted = vec![false; self.nodes.len()];
        let mut frns = Vec::with_capacity(edges.len());
        let mut queue = VecDeque::from([(ROOT_RECORD, 0u32, false)]);
        while let Some((parent, parent_id, parent_hidden)) = queue.pop_front() {
            let from = edges.partition_point(|e| (e.0 as usize) < parent);
            for &(_, number, link) in edges[from..].iter().take_while(|e| e.0 as usize == parent) {
                let number = number as usize;
                let node = &self.nodes[number];
                let again = std::mem::replace(&mut emitted[number], true);
                // Directories have one name. Guard against cycles from corrupt records.
                if again && node.is_dir {
                    continue;
                }
                let part = &node.part;
                let hidden = parent_hidden || number < FIRST_USER_RECORD;
                let (mut flags, cold) = entry_of(part, node.is_dir, hidden);
                if again {
                    flags |= F_HARDLINK;
                }
                let name = OsString::from_wide(&part.links[link as usize].name);
                let id = index.push(parent_id, &name, flags, cold);
                frns.push((record::frn(number as u64, node.sequence), id));
                if node.is_dir {
                    queue.push_back((number, id, hidden));
                }
            }
        }

        let orphans = self
            .nodes
            .iter()
            .enumerate()
            .filter(|(n, node)| node.used && *n != ROOT_RECORD && !emitted[*n])
            .filter(|(_, node)| !node.part.links.is_empty())
            .count();
        if orphans > 0 {
            log::info!("Skipped {orphans} MFT records with missing parents");
        }
        index.scan_method = crate::engine::volume::ScanMethod::Mft;
        index.unread = orphans as u64 + unmatched_extensions;
        index.overhead_alloc = overhead;
        index.seal();
        index.set_frns(frns);
        index
    }
}
