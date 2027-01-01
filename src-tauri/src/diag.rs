//! Rotating file logs and diagnostic reports.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use log::{Level, LevelFilter, Metadata, Record};

pub const LOG_FILE: &str = "diskpaw.log";
const MAX_BYTES: u64 = 5 * 1024 * 1024;
const MAX_FILES: usize = 5;
/// Number of warning and error lines to include
const REPORT_LINES: usize = 200;

/// `diskpaw.log` is current. Rotated files run from `.1` (newest) to `.{max_files-1}` (oldest).
pub struct RollingFile {
    dir: PathBuf,
    max_bytes: u64,
    max_files: usize,
    file: Option<File>,
    size: u64,
}

impl RollingFile {
    pub fn new(dir: &Path, max_bytes: u64, max_files: usize) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let mut this = Self {
            dir: dir.to_owned(),
            max_bytes,
            max_files,
            file: None,
            size: 0,
        };
        this.open()?;
        Ok(this)
    }

    fn path(&self, index: usize) -> PathBuf {
        match index {
            0 => self.dir.join(LOG_FILE),
            i => self.dir.join(format!("{LOG_FILE}.{i}")),
        }
    }

    fn open(&mut self) -> io::Result<()> {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.path(0))?;
        self.size = file.metadata()?.len();
        self.file = Some(file);
        Ok(())
    }

    fn rotate(&mut self) -> io::Result<()> {
        self.file = None;
        let _ = fs::remove_file(self.path(self.max_files - 1));
        for i in (0..self.max_files - 1).rev() {
            // Skip missing sequence numbers.
            let _ = fs::rename(self.path(i), self.path(i + 1));
        }
        self.open()
    }

    pub fn write_line(&mut self, line: &str) -> io::Result<()> {
        let len = line.len() as u64 + 1;
        if self.size > 0 && self.size + len > self.max_bytes {
            self.rotate()?;
        }
        if let Some(file) = self.file.as_mut() {
            file.write_all(format!("{line}\n").as_bytes())?;
            self.size += len;
        }
        Ok(())
    }
}

struct FileLogger(Mutex<RollingFile>);

impl log::Log for FileLogger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        // Third-party debug logs are noisy and may contain paths. Keep warnings and errors only.
        metadata.target().starts_with("diskpaw") || metadata.level() <= Level::Warn
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let line = format!(
            "{} {:5} [{}] {} {}",
            timestamp(),
            record.level(),
            std::process::id(),
            record.target(),
            record.args()
        );
        if let Ok(mut file) = self.0.lock() {
            let _ = file.write_line(&line);
        }
    }

    fn flush(&self) {}
}

/// Initialize global logging. Silently disable it on failure so the app can continue.
pub fn init(data_dir: &Path, level: &str) {
    let Ok(file) = RollingFile::new(&data_dir.join("logs"), MAX_BYTES, MAX_FILES) else {
        return;
    };
    if log::set_boxed_logger(Box::new(FileLogger(Mutex::new(file)))).is_ok() {
        log::set_max_level(level.parse().unwrap_or(LevelFilter::Info));
    }
    std::panic::set_hook(Box::new(|info| log::error!("panic: {info}")));
}

fn local_time() -> windows_sys::Win32::Foundation::SYSTEMTIME {
    let mut t = unsafe { std::mem::zeroed() };
    unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t) };
    t
}

fn timestamp() -> String {
    let t = local_time();
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    )
}

/// Collect recent warnings and errors newest first, then return them in chronological order.
fn recent_problems(log_dir: &Path, limit: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for i in 0..MAX_FILES {
        let path = match i {
            0 => log_dir.join(LOG_FILE),
            i => log_dir.join(format!("{LOG_FILE}.{i}")),
        };
        let Ok(bytes) = fs::read(path) else { continue };
        let text = String::from_utf8_lossy(&bytes);
        let found = text
            .lines()
            .rev()
            // The level follows a fixed 23-byte timestamp.
            .filter(|l| matches!(l.get(24..29), Some("WARN " | "ERROR")))
            .take(limit - lines.len());
        lines.extend(found.map(str::to_owned));
        if lines.len() >= limit {
            break;
        }
    }
    lines.reverse();
    lines
}

/// Write `<data_dir>/logs/diskpaw-diagnostics-<timestamp>.txt`. The caller supplies version and volume details in `header`.
pub fn export_report(data_dir: &Path, header: &str) -> io::Result<PathBuf> {
    let log_dir = data_dir.join("logs");
    fs::create_dir_all(&log_dir)?;
    let t = local_time();
    let path = log_dir.join(format!(
        "diskpaw-diagnostics-{:04}{:02}{:02}-{:02}{:02}{:02}.txt",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    ));
    let problems = recent_problems(&log_dir, REPORT_LINES).join("\n");
    let body = format!("{header}\n\n[recentWarningsAndErrors]\n{problems}\n");
    crate::config::write_atomic(&path, |f| f.write_all(body.as_bytes()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TempDir;

    #[test]
    fn rotates_and_caps_file_count() {
        let t = TempDir::new("diag-roll");
        let mut f = RollingFile::new(t.path(), 100, 3).unwrap();
        for i in 0..50 {
            f.write_line(&format!("line {i:02} ................................"))
                .unwrap();
        }
        let files: Vec<_> = fs::read_dir(t.path())
            .unwrap()
            .map(|e| e.unwrap().metadata().unwrap().len())
            .collect();
        assert_eq!(files.len(), 3);
        assert!(files.iter().all(|&len| len <= 100), "{files:?}");
        assert!(fs::read_to_string(f.path(0)).unwrap().contains("line 49"));
    }

    #[test]
    fn report_contains_only_recent_problems() {
        let t = TempDir::new("diag-report");
        let logs = t.path().join("logs");
        fs::create_dir_all(&logs).unwrap();
        let line =
            |level: &str, msg: &str| format!("2026-01-01 00:00:00.000 {level:5} [1] x {msg}\n");
        fs::write(logs.join(format!("{LOG_FILE}.1")), line("ERROR", "older")).unwrap();
        fs::write(
            logs.join(LOG_FILE),
            line("INFO", "noise") + &line("WARN", "newer"),
        )
        .unwrap();
        let report = fs::read_to_string(export_report(t.path(), "HEADER").unwrap()).unwrap();
        assert!(report.starts_with("HEADER"));
        assert!(!report.contains("noise"));
        assert!(report.find("older").unwrap() < report.find("newer").unwrap());
    }
}
