//! Build directly from an NTFS volume's `$MFT` with administrator privileges.
//!
//! Read all records in one sequential pass, filtering unused slots by header flags.

pub mod build;
pub mod live;
pub mod record;

#[cfg(test)]
mod tests;

use crate::error::AppError;
use std::fs::File;
use std::io;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::{Component, Path, Prefix};
use std::sync::atomic::{AtomicBool, Ordering};

use self::build::Builder;
use self::record::{Body, InvalidTally, Record, Run, RECORD_MASK};
use super::{ScanError, ScanProgress, VolumeScanner};
use crate::engine::volume::VolumeIndex;

const CHUNK: u64 = 4 << 20;

#[derive(Debug, Clone, Copy)]
struct Geometry {
    sector: u64,
    cluster: u64,
    record: u64,
    mft_offset: u64,
}

fn parse_boot(boot: &[u8]) -> Option<Geometry> {
    if boot.get(3..11)? != b"NTFS    " {
        return None;
    }
    let sector = u64::from(u16::from_le_bytes([boot[0x0B], boot[0x0C]]));
    // Values above 0x80 encode a negative exponent for a power-of-two size.
    let per_cluster = match boot[0x0D] {
        n @ 0..=0x80 => u64::from(n),
        n => 1u64.checked_shl(256 - u32::from(n))?,
    };
    let cluster = sector.checked_mul(per_cluster)?;
    let record = match boot[0x40] as i8 {
        n if n < 0 => 1u64.checked_shl(u32::from(n.unsigned_abs()))?,
        n => cluster.checked_mul(n as u64)?,
    };
    let mft_lcn = u64::from_le_bytes(boot[0x30..0x38].try_into().ok()?);
    let valid = sector.is_power_of_two()
        && cluster.is_power_of_two()
        && record.is_power_of_two()
        && (512..=4096).contains(&sector)
        && (512..=65536).contains(&record)
        && cluster <= CHUNK;
    valid.then_some(Geometry {
        sector,
        cluster,
        record,
        mft_offset: mft_lcn.checked_mul(cluster)?,
    })
}

fn invalid(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_string())
}

/// Raw volume. Align offsets and lengths to sectors.
struct Volume {
    file: File,
    geo: Geometry,
}

impl Volume {
    fn open(letter: u8) -> io::Result<Self> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            // FILE_SHARE_READ | WRITE | DELETE
            .share_mode(7)
            .open(format!(r"\\.\{}:", letter as char))?;
        let mut boot = vec![0u8; 4096];
        read_exact_at(&file, &mut boot, 0)?;
        let geo = parse_boot(&boot).ok_or_else(|| invalid("Not an NTFS volume"))?;
        Ok(Self { file, geo })
    }

    /// Read any range, aligning to sectors internally.
    fn read(&self, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        let sector = self.geo.sector;
        let start = offset / sector * sector;
        let end = (offset + len as u64).next_multiple_of(sector);
        let mut buf = vec![0u8; (end - start) as usize];
        read_exact_at(&self.file, &mut buf, start)?;
        buf.drain(..(offset - start) as usize);
        buf.truncate(len);
        Ok(buf)
    }

    /// Read part of the stream described by `runs`.
    fn read_stream(&self, runs: &[Run], offset: u64, len: usize) -> io::Result<Vec<u8>> {
        let mut out = Vec::with_capacity(len);
        let mut start = 0u64;
        for run in runs {
            let bytes = run.clusters.saturating_mul(self.geo.cluster);
            let end = start.saturating_add(bytes);
            let want = offset + out.len() as u64;
            if want < end && out.len() < len {
                let take = (end - want).min((len - out.len()) as u64) as usize;
                let lcn = run
                    .lcn
                    .ok_or_else(|| invalid("Sparse run in metadata stream"))?;
                out.extend(self.read(lcn * self.geo.cluster + (want - start), take)?);
            }
            start = end;
        }
        if out.len() < len {
            return Err(invalid("Data runs are too short"));
        }
        Ok(out)
    }

    fn record(&self, mft: &[Run], number: u64) -> io::Result<Vec<u8>> {
        let size = self.geo.record;
        let mut rec = self.read_stream(mft, number * size, size as usize)?;
        record::apply_fixup(&mut rec).map_err(|_| invalid("MFT record integrity check failed"))?;
        Ok(rec)
    }

    /// `$MFT` data runs and valid length from record 0, including segments referenced by its attribute list.
    fn mft_layout(&self) -> io::Result<(Vec<Run>, u64)> {
        let mut first = self.read(self.geo.mft_offset, self.geo.record as usize)?;
        record::apply_fixup(&mut first)
            .map_err(|_| invalid("$MFT record integrity check failed"))?;
        let parsed = Record::parse(&first).ok_or_else(|| invalid("Failed to parse $MFT record"))?;
        let mut runs = Vec::new();
        let mut size = 0;
        let mut list = None;
        for attr in parsed.attributes() {
            match attr.body {
                Body::NonResident {
                    lowest_vcn: 0,
                    data_size,
                    runs: raw,
                } if attr.kind == record::ATTR_DATA && attr.name.is_empty() => {
                    runs = record::decode_runs(raw);
                    size = data_size;
                }
                Body::Resident(value) if attr.kind == record::ATTR_ATTRIBUTE_LIST => {
                    list = Some(value.to_vec());
                }
                Body::NonResident {
                    data_size,
                    runs: raw,
                    ..
                } if attr.kind == record::ATTR_ATTRIBUTE_LIST => {
                    let len = data_size.min(CHUNK) as usize;
                    list = Some(self.read_stream(&record::decode_runs(raw), 0, len)?);
                }
                _ => {}
            }
        }
        if runs.is_empty() {
            return Err(invalid("Missing $MFT data stream"));
        }
        let mut extents = list
            .as_deref()
            .map(record::data_extents)
            .unwrap_or_default();
        extents.sort_unstable();
        for (_, frn) in extents.into_iter().filter(|&(vcn, _)| vcn > 0) {
            let ext = self.record(&runs, frn & RECORD_MASK)?;
            let parsed = Record::parse(&ext)
                .ok_or_else(|| invalid("Failed to parse $MFT extension record"))?;
            for attr in parsed.attributes() {
                if let Body::NonResident { runs: raw, .. } = attr.body {
                    if attr.kind == record::ATTR_DATA && attr.name.is_empty() {
                        runs.extend(record::decode_runs(raw));
                    }
                }
            }
        }
        Ok((runs, size))
    }
}

fn read_exact_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
    while !buf.is_empty() {
        match file.seek_read(buf, offset)? {
            0 => return Err(io::ErrorKind::UnexpectedEof.into()),
            n => {
                buf = &mut buf[n..];
                offset += n as u64;
            }
        }
    }
    Ok(())
}

/// Return the drive letter only for a drive root.
pub fn drive_letter(root: &Path) -> Option<u8> {
    let mut parts = root.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return None;
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        return None;
    };
    let rest_is_root = parts.all(|c| c == Component::RootDir);
    rest_is_root.then_some(letter)
}

pub struct MftScanner;

impl VolumeScanner for MftScanner {
    fn scan(
        &self,
        root: &Path,
        cancel: &AtomicBool,
        progress: &ScanProgress,
    ) -> Result<VolumeIndex, ScanError> {
        let fail = |e: io::Error| ScanError::Root(AppError::detail("mftRead", e));
        let letter = drive_letter(root)
            .ok_or_else(|| ScanError::Root(AppError::new("driveRootRequired")))?;
        let volume = Volume::open(letter).map_err(fail)?;
        let geo = volume.geo;
        let (runs, size) = volume.mft_layout().map_err(fail)?;

        let mut builder = Builder::new(geo.cluster);
        let record = geo.record as usize;
        let mut pending = Vec::new();
        let mut number = 0u64;
        let mut remaining = size;
        let mut bad = InvalidTally::default();
        let step = CHUNK / geo.cluster;
        for run in &runs {
            let mut lcn = run.lcn.ok_or_else(|| fail(invalid("Sparse run in $MFT")))?;
            let mut clusters = run.clusters;
            while clusters > 0 && remaining > 0 {
                if cancel.load(Ordering::Relaxed) {
                    return Err(ScanError::Cancelled);
                }
                let take = clusters.min(step);
                let len = (take * geo.cluster) as usize;
                let at = pending.len();
                pending.resize(at + len, 0);
                read_exact_at(&volume.file, &mut pending[at..], lcn * geo.cluster).map_err(fail)?;
                lcn += take;
                clusters -= take;
                // Discard trailing bytes beyond the valid length.
                let valid = (len as u64).min(remaining);
                pending.truncate(at + valid as usize);
                remaining -= valid;

                // When clusters are smaller than records, carry a split record into the next block.
                let whole = pending.len() / record * record;
                let (mut files, mut dirs, mut bytes) = (0, 0, 0);
                for rec in pending[..whole].chunks_exact_mut(record) {
                    // Never parse a record that fails validation.
                    match record::apply_fixup(rec) {
                        Ok(()) => {
                            let added = builder.add(number, rec);
                            files += added.0;
                            dirs += added.1;
                            bytes += added.2;
                        }
                        Err(reason) => bad.add(reason, number),
                    }
                    number += 1;
                }
                pending.drain(..whole);
                progress.add(files, dirs, bytes);
            }
        }
        let mut index = builder.finish(root.to_path_buf());
        // Exclude never-used, zero-filled slots from the summary.
        for (reason, count, first) in bad.summary() {
            index.unread += count;
            log::warn!(
                "Volume {} skipped {count} MFT records due to {reason} (first record {first})",
                letter as char
            );
        }
        Ok(index)
    }
}
