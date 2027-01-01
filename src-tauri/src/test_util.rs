//! Temporary test directory.

use std::path::{Path, PathBuf};

pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(name: &str) -> Self {
        Self::new_in(&std::env::temp_dir(), name)
    }

    pub fn new_in(base: &Path, name: &str) -> Self {
        let dir = base.join(format!("diskpaw-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // TEMP may contain 8.3 aliases. Use the same long path as the index and file handles.
        Self(crate::platform::fs_win32::final_path(&dir).expect("resolve test directory"))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Create a directory junction without external commands or administrator privileges.
pub fn create_junction(link: &Path, target: &Path) {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    };
    use windows_sys::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;
    use windows_sys::Win32::System::IO::DeviceIoControl;

    std::fs::create_dir(link).unwrap();
    let substitute: Vec<u16> = format!(r"\??\{}", target.display())
        .encode_utf16()
        .collect();
    let bytes = (substitute.len() * 2) as u16;
    // MountPoint REPARSE_DATA_BUFFER: tag, data length, reserved field, two offset/length pairs and path buffer
    let mut data = Vec::new();
    data.extend_from_slice(&0xA000_0003u32.to_le_bytes());
    for v in [bytes + 12, 0, 0, bytes, bytes + 2, 0] {
        data.extend_from_slice(&v.to_le_bytes());
    }
    for unit in substitute.iter().chain([0u16, 0].iter()) {
        data.extend_from_slice(&unit.to_le_bytes());
    }
    let dir = std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(link)
        .unwrap();
    let mut returned = 0;
    let ok = unsafe {
        DeviceIoControl(
            dir.as_raw_handle() as _,
            FSCTL_SET_REPARSE_POINT,
            data.as_ptr().cast(),
            data.len() as u32,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(ok, 0, "{}", std::io::Error::last_os_error());
}
