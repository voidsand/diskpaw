//! Parse MFT records from byte slices independently of disk access.
//! Bounds-check all offsets. Return `None` or skip corrupt attributes instead of panicking.

pub const ATTR_STANDARD_INFORMATION: u32 = 0x10;
pub const ATTR_ATTRIBUTE_LIST: u32 = 0x20;
pub const ATTR_FILE_NAME: u32 = 0x30;
pub const ATTR_DATA: u32 = 0x80;
pub const ATTR_REPARSE_POINT: u32 = 0xC0;
const ATTR_END: u32 = 0xFFFF_FFFF;

const RECORD_IN_USE: u16 = 1;
const RECORD_IS_DIR: u16 = 2;
/// DOS 8.3 short name namespace
const NAMESPACE_DOS: u8 = 2;
/// The USA stride is always 512 bytes regardless of sector size.
const FIXUP_STRIDE: usize = 512;
/// The low 48 FRN bits hold the record number.
pub const RECORD_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;

pub fn frn(record: u64, sequence: u16) -> u64 {
    (record & RECORD_MASK) | (u64::from(sequence) << 48)
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// Why a record cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Invalid {
    /// A zero signature is normal for an unused slot.
    Unused,
    /// Signature other than `FILE`, such as NTFS's `BAAD` marker
    Signature,
    /// Invalid update sequence array offset or length
    UsaLayout,
    /// Sector trailer mismatch indicating a torn write
    Torn,
}

/// Verify the `FILE` signature and apply USA fixup. Discard the record on failure.
pub fn apply_fixup(rec: &mut [u8]) -> Result<(), Invalid> {
    match rec.get(..4) {
        Some(b"FILE") => {}
        Some([0, 0, 0, 0]) => return Err(Invalid::Unused),
        _ => return Err(Invalid::Signature),
    }
    let (Some(off), Some(count)) = (u16_at(rec, 4), u16_at(rec, 6)) else {
        return Err(Invalid::UsaLayout);
    };
    let (off, count) = (off as usize, count as usize);
    // The array must cover every sector of the record exactly.
    if count == 0 || (count - 1) * FIXUP_STRIDE != rec.len() || off + count * 2 > rec.len() {
        return Err(Invalid::UsaLayout);
    }
    let usn = [rec[off], rec[off + 1]];
    for i in 1..count {
        let end = i * FIXUP_STRIDE - 2;
        if rec[end..end + 2] != usn {
            return Err(Invalid::Torn);
        }
        rec.copy_within(off + i * 2..off + i * 2 + 2, end);
    }
    Ok(())
}

/// Group corrupt records by cause. Log each cause once per scan.
#[derive(Default)]
pub struct InvalidTally([(u64, u64); 3]);

impl InvalidTally {
    const REASONS: [(Invalid, &str); 3] = [
        (
            Invalid::Signature,
            "unexpected record signature (expected FILE)",
        ),
        (Invalid::UsaLayout, "invalid update sequence array"),
        (Invalid::Torn, "sector trailer mismatch"),
    ];

    pub fn add(&mut self, reason: Invalid, number: u64) {
        if let Some(i) = Self::REASONS.iter().position(|r| r.0 == reason) {
            let (count, first) = &mut self.0[i];
            if *count == 0 {
                *first = number;
            }
            *count += 1;
        }
    }

    /// `(cause, count, first record number)` for observed causes only.
    pub fn summary(&self) -> impl Iterator<Item = (&'static str, u64, u64)> + '_ {
        Self::REASONS
            .iter()
            .zip(&self.0)
            .filter(|(_, &(count, _))| count > 0)
            .map(|(r, &(count, first))| (r.1, count, first))
    }
}

/// Contiguous clusters. A missing `lcn` denotes a sparse run with no disk allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Run {
    pub lcn: Option<u64>,
    pub clusters: u64,
}

/// Decode data runs, keeping the valid prefix on malformed input.
pub fn decode_runs(mut bytes: &[u8]) -> Vec<Run> {
    let mut runs = Vec::new();
    let mut lcn = 0i64;
    while let Some((&head, rest)) = bytes.split_first() {
        let len_size = (head & 0x0F) as usize;
        let off_size = (head >> 4) as usize;
        if head == 0 || len_size == 0 || len_size > 8 || off_size > 8 {
            break;
        }
        if rest.len() < len_size + off_size {
            break;
        }
        let mut raw = [0u8; 8];
        raw[..len_size].copy_from_slice(&rest[..len_size]);
        let clusters = u64::from_le_bytes(raw);
        let at = if off_size == 0 {
            None
        } else {
            let mut raw = [0u8; 8];
            raw[..off_size].copy_from_slice(&rest[len_size..len_size + off_size]);
            // Signed offset relative to the previous run
            let shift = 64 - 8 * off_size as u32;
            lcn = lcn.wrapping_add((i64::from_le_bytes(raw) << shift) >> shift);
            Some(lcn as u64)
        };
        runs.push(Run { lcn: at, clusters });
        bytes = &rest[len_size + off_size..];
    }
    runs
}

pub fn allocated_clusters(runs: &[Run]) -> u64 {
    runs.iter()
        .filter(|r| r.lcn.is_some())
        .fold(0, |sum, r| sum.saturating_add(r.clusters))
}

/// Attribute header and contents.
pub struct Attribute<'a> {
    pub kind: u32,
    /// UTF-16LE attribute name, empty for unnamed attributes
    pub name: &'a [u8],
    pub body: Body<'a>,
}

pub enum Body<'a> {
    Resident(&'a [u8]),
    NonResident {
        lowest_vcn: u64,
        data_size: u64,
        runs: &'a [u8],
    },
}

/// Record header and attribute iteration.
pub struct Record<'a> {
    pub sequence: u16,
    pub is_dir: bool,
    /// Base FRN referenced by an extension, zero for a base record
    pub base_frn: u64,
    bytes: &'a [u8],
    first_attr: usize,
}

impl<'a> Record<'a> {
    /// Apply fixup to `rec` first. Return `None` for unused records.
    pub fn parse(rec: &'a [u8]) -> Option<Self> {
        if rec.get(..4)? != b"FILE" {
            return None;
        }
        let flags = u16_at(rec, 22)?;
        if flags & RECORD_IN_USE == 0 {
            return None;
        }
        let used = (u32_at(rec, 24)? as usize).min(rec.len());
        Some(Self {
            sequence: u16_at(rec, 16)?,
            is_dir: flags & RECORD_IS_DIR != 0,
            base_frn: u64_at(rec, 32)?,
            bytes: &rec[..used],
            first_attr: u16_at(rec, 20)? as usize,
        })
    }

    pub fn attributes(&self) -> impl Iterator<Item = Attribute<'a>> {
        let bytes = self.bytes;
        let mut at = self.first_attr;
        std::iter::from_fn(move || loop {
            let kind = u32_at(bytes, at)?;
            if kind == ATTR_END {
                return None;
            }
            let len = u32_at(bytes, at + 4)? as usize;
            if len < 24 {
                return None;
            }
            let attr = bytes.get(at..at.checked_add(len)?)?;
            at += len;
            if let Some(parsed) = parse_attribute(kind, attr) {
                return Some(parsed);
            }
        })
    }
}

fn parse_attribute(kind: u32, attr: &[u8]) -> Option<Attribute<'_>> {
    let non_resident = *attr.get(8)? != 0;
    let name_len = *attr.get(9)? as usize * 2;
    let name_off = u16_at(attr, 10)? as usize;
    let name = attr.get(name_off..name_off + name_len)?;
    let body = if non_resident {
        Body::NonResident {
            lowest_vcn: u64_at(attr, 16)?,
            data_size: u64_at(attr, 48)?,
            runs: attr.get(u16_at(attr, 32)? as usize..)?,
        }
    } else {
        let len = u32_at(attr, 16)? as usize;
        let off = u16_at(attr, 20)? as usize;
        Body::Resident(attr.get(off..off.checked_add(len)?)?)
    };
    Some(Attribute { kind, name, body })
}

pub struct StandardInfo {
    /// FILETIME in 100 ns ticks since 1601
    pub modified: i64,
    pub attributes: u32,
}

pub fn standard_info(value: &[u8]) -> Option<StandardInfo> {
    Some(StandardInfo {
        modified: u64_at(value, 8)? as i64,
        attributes: u32_at(value, 32)?,
    })
}

pub struct FileName<'a> {
    pub parent_frn: u64,
    /// Reparse tag cached in `FILE_NAME`, meaningful only with REPARSE_POINT
    pub reparse_tag: u32,
    /// UTF-16LE
    pub name: &'a [u8],
}

/// Return `None` for DOS 8.3 short names.
pub fn file_name(value: &[u8]) -> Option<FileName<'_>> {
    let len = *value.get(64)? as usize * 2;
    if *value.get(65)? == NAMESPACE_DOS {
        return None;
    }
    Some(FileName {
        parent_frn: u64_at(value, 0)?,
        reparse_tag: u32_at(value, 60)?,
        name: value.get(66..66 + len)?,
    })
}

pub fn reparse_tag(value: &[u8]) -> Option<u32> {
    u32_at(value, 0)
}

/// Further `$DATA` segments in `$ATTRIBUTE_LIST` as (starting VCN, containing FRN).
pub fn data_extents(mut list: &[u8]) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    while let (Some(kind), Some(len)) = (u32_at(list, 0), u16_at(list, 4)) {
        let len = len as usize;
        if len < 26 || len > list.len() {
            break;
        }
        let unnamed = list[6] == 0;
        if let (true, Some(vcn), Some(frn)) = (
            kind == ATTR_DATA && unnamed,
            u64_at(list, 8),
            u64_at(list, 16),
        ) {
            out.push((vcn, frn));
        }
        list = &list[len..];
    }
    out
}

/// All record numbers in `$ATTRIBUTE_LIST`, preserving order and removing duplicates.
pub fn listed_records(mut list: &[u8]) -> Vec<u64> {
    let mut out = Vec::new();
    while let (Some(len), Some(frn)) = (u16_at(list, 4), u64_at(list, 16)) {
        let len = len as usize;
        if len < 26 || len > list.len() {
            break;
        }
        let number = frn & RECORD_MASK;
        if !out.contains(&number) {
            out.push(number);
        }
        list = &list[len..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_runs_with_sparse_and_negative_offsets() {
        // 24 clusters at 0x5634, 8 sparse, 16 at 0x5634-0x100
        let bytes = [0x21, 24, 0x34, 0x56, 0x01, 8, 0x21, 16, 0x00, 0xFF, 0x00];
        let runs = decode_runs(&bytes);
        assert_eq!(
            runs,
            [
                Run {
                    lcn: Some(0x5634),
                    clusters: 24
                },
                Run {
                    lcn: None,
                    clusters: 8
                },
                Run {
                    lcn: Some(0x5534),
                    clusters: 16
                },
            ]
        );
        assert_eq!(allocated_clusters(&runs), 40);
        assert!(decode_runs(&[0x88, 1]).is_empty());
    }

    #[test]
    fn fixup_restores_sector_tails_and_detects_torn_writes() {
        let mut rec = vec![0u8; 1024];
        rec[..4].copy_from_slice(b"FILE");
        rec[4] = 48; // usa_off
        rec[6] = 3; // usa_count
        rec[48..54].copy_from_slice(&[7, 0, 0xAA, 0xBB, 0xCC, 0xDD]);
        rec[510..512].copy_from_slice(&[7, 0]);
        rec[1022..1024].copy_from_slice(&[7, 0]);
        let mut torn = rec.clone();
        torn[1022] = 6;
        assert_eq!(apply_fixup(&mut rec), Ok(()));
        assert_eq!((rec[510], rec[511]), (0xAA, 0xBB));
        assert_eq!((rec[1022], rec[1023]), (0xCC, 0xDD));
        assert_eq!(apply_fixup(&mut torn), Err(Invalid::Torn));
    }

    #[test]
    fn rejects_bad_records_and_tallies_by_reason() {
        let mut good_head = vec![0u8; 1024];
        good_head[..4].copy_from_slice(b"FILE");
        good_head[4] = 48;
        // Sequence array covering just one sector
        good_head[6] = 2;
        assert_eq!(apply_fixup(&mut good_head), Err(Invalid::UsaLayout));
        let mut baad = good_head.clone();
        baad[..4].copy_from_slice(b"BAAD");
        assert_eq!(apply_fixup(&mut baad), Err(Invalid::Signature));
        assert_eq!(apply_fixup(&mut [0u8; 1024]), Err(Invalid::Unused));

        let mut tally = InvalidTally::default();
        tally.add(Invalid::Unused, 1);
        for number in [7, 8, 9] {
            tally.add(Invalid::Torn, number);
        }
        tally.add(Invalid::Signature, 3);
        let lines: Vec<_> = tally.summary().map(|(_, n, first)| (n, first)).collect();
        assert_eq!(lines, [(1, 3), (3, 7)]);
    }

    #[test]
    fn garbage_never_panics() {
        let mut seed = 1u32;
        for _ in 0..2000 {
            let mut rec = vec![0u8; 1024];
            for b in &mut rec {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                *b = (seed >> 16) as u8;
            }
            rec[..4].copy_from_slice(b"FILE");
            rec[22] = 1;
            rec[20] = 56;
            rec[21] = 0;
            let _ = apply_fixup(&mut rec.clone());
            if let Some(r) = Record::parse(&rec) {
                for a in r.attributes() {
                    let _ = a.name.len();
                }
            }
            let _ = (
                decode_runs(&rec),
                data_extents(&rec),
                file_name(&rec).map(|f| f.name.len()),
            );
        }
    }
}
