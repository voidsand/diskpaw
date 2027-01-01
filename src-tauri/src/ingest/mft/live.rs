//! Live volume access for USN journal reads and individual MFT lookups by FRN.

use std::io;
use std::os::windows::io::AsRawHandle;

use windows_sys::Win32::System::Ioctl::{
    FSCTL_GET_NTFS_FILE_RECORD, FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_USN_JOURNAL,
    READ_USN_JOURNAL_DATA_V0, USN_JOURNAL_DATA_V0,
};
use windows_sys::Win32::System::IO::DeviceIoControl;

use super::build::{self, FileState};
use super::record::{self, Body, Record, RECORD_MASK};
use super::{invalid, Volume};

/// For these reasons alone, wait for `CLOSE` to avoid repeated refreshes during writes.
const DATA_ONLY: u32 = 0x1 | 0x2 | 0x4 | 0x10 | 0x20 | 0x40;

pub struct LiveVolume {
    volume: Volume,
}

/// Journal read position.
#[derive(Debug, Clone, Copy)]
pub struct Position {
    journal: u64,
    next: i64,
}

fn control(volume: &Volume, code: u32, input: &[u8], output: &mut [u8]) -> io::Result<usize> {
    let mut returned = 0;
    let ok = unsafe {
        DeviceIoControl(
            volume.file.as_raw_handle(),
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
        Ok(returned as usize)
    }
}

fn bytes_of<T>(value: &T) -> &[u8] {
    // SAFETY: Only for padding-free `repr(C)` input structures.
    unsafe { std::slice::from_raw_parts((value as *const T).cast(), size_of::<T>()) }
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap_or_default())
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap_or_default())
}

/// Extract changed FRNs from a USN buffer. The first eight bytes hold the next USN.
fn changed_frns(data: &[u8], out: &mut Vec<u64>) {
    let mut at = 8;
    // The fixed portion of USN_RECORD_V2 is 60 bytes.
    while at + 60 <= data.len() {
        let len = u32_at(data, at) as usize;
        if len < 60 || at + len > data.len() {
            break;
        }
        let major = u16::from_le_bytes([data[at + 4], data[at + 5]]);
        if major == 2 && u32_at(data, at + 40) & !DATA_ONLY != 0 {
            out.push(u64_at(data, at + 8));
        }
        at += len;
    }
}

impl LiveVolume {
    pub fn open(letter: u8) -> io::Result<Self> {
        Ok(Self {
            volume: Volume::open(letter)?,
        })
    }

    pub fn handle(&self) -> isize {
        self.volume.file.as_raw_handle() as isize
    }

    /// Get the current journal end. Return an error if disabled, never create a journal.
    pub fn position(&self) -> io::Result<Position> {
        let mut out = [0u8; size_of::<USN_JOURNAL_DATA_V0>()];
        control(&self.volume, FSCTL_QUERY_USN_JOURNAL, &[], &mut out)?;
        Ok(Position {
            journal: u64_at(&out, 0),
            next: u64_at(&out, 16) as i64,
        })
    }

    /// Read a batch and advance. Return `false` when caught up.
    /// Fail if the journal was deleted or recreated, or records were overwritten.
    pub fn read_changes(&self, at: &mut Position, out: &mut Vec<u64>) -> io::Result<bool> {
        let input = READ_USN_JOURNAL_DATA_V0 {
            StartUsn: at.next,
            ReasonMask: u32::MAX,
            ReturnOnlyOnClose: 0,
            Timeout: 0,
            BytesToWaitFor: 0,
            UsnJournalID: at.journal,
        };
        let mut data = vec![0u8; 64 << 10];
        let len = control(
            &self.volume,
            FSCTL_READ_USN_JOURNAL,
            bytes_of(&input),
            &mut data,
        )?;
        if len < 8 {
            return Ok(false);
        }
        let next = u64_at(&data, 0) as i64;
        let advanced = next != at.next;
        at.next = next;
        changed_frns(&data[..len], out);
        Ok(advanced && len > 8)
    }

    /// Read and fix up the requested record. Return `None` for an unused number.
    fn record_at(&self, number: u64) -> io::Result<Option<Vec<u8>>> {
        let mut out = vec![0u8; 12 + self.volume.geo.record as usize + 8];
        let len = control(
            &self.volume,
            FSCTL_GET_NTFS_FILE_RECORD,
            &number.to_le_bytes(),
            &mut out,
        )?;
        if len < 12 {
            return Err(invalid("Incomplete MFT record returned"));
        }
        // For unused numbers Windows returns an earlier record.
        if u64_at(&out, 0) & RECORD_MASK != number {
            return Ok(None);
        }
        let size = (u32_at(&out, 8) as usize).min(out.len() - 12);
        out.drain(..12);
        out.truncate(size);
        Ok(Some(out))
    }

    fn attribute_list(&self, base: &[u8]) -> io::Result<Vec<u64>> {
        let Some(rec) = Record::parse(base) else {
            return Ok(Vec::new());
        };
        for attr in rec.attributes() {
            if attr.kind != record::ATTR_ATTRIBUTE_LIST {
                continue;
            }
            return Ok(match attr.body {
                Body::Resident(value) => record::listed_records(value),
                Body::NonResident {
                    runs, data_size, ..
                } => {
                    let runs = record::decode_runs(runs);
                    let size = data_size.min(1 << 20) as usize;
                    record::listed_records(&self.volume.read_stream(&runs, 0, size)?)
                }
            });
        }
        Ok(Vec::new())
    }

    /// Current file state, or `None` on deletion or record number reuse.
    pub fn file_state(&self, frn: u64) -> io::Result<Option<FileState>> {
        let number = frn & RECORD_MASK;
        let Some(base) = self.record_at(number)? else {
            return Ok(None);
        };
        let mut extensions = Vec::new();
        for other in self.attribute_list(&base)? {
            if other != number {
                extensions.extend(self.record_at(other)?);
            }
        }
        Ok(build::file_state(
            frn,
            &base,
            &extensions,
            self.volume.geo.cluster,
        ))
    }
}
