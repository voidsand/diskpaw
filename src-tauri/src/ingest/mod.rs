//! `$MFT` scanning and directory traversal implement the same ingestion trait.

pub mod mft;
pub mod walk;

use crate::error::AppError;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::engine::volume::VolumeIndex;

#[derive(Default)]
pub struct ScanProgress {
    pub files: AtomicU64,
    pub dirs: AtomicU64,
    pub bytes: AtomicU64,
}

impl ScanProgress {
    /// Reset when retrying with another scanner.
    pub fn reset(&self) {
        self.files.store(0, Ordering::Relaxed);
        self.dirs.store(0, Ordering::Relaxed);
        self.bytes.store(0, Ordering::Relaxed);
    }

    pub fn add(&self, files: u64, dirs: u64, bytes: u64) {
        self.files.fetch_add(files, Ordering::Relaxed);
        self.dirs.fetch_add(dirs, Ordering::Relaxed);
        self.bytes.fetch_add(bytes, Ordering::Relaxed);
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ScanError {
    Cancelled,
    /// Cannot read the root directory
    Root(AppError),
}

pub trait VolumeScanner {
    /// Return a sealed index.
    fn scan(
        &self,
        root: &Path,
        cancel: &AtomicBool,
        progress: &ScanProgress,
    ) -> Result<VolumeIndex, ScanError>;
}
