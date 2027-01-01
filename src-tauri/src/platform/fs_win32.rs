//! Volume discovery and hot-plug notifications.

use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;

use serde::Serialize;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetFinalPathNameByHandleW, GetLogicalDrives,
    GetVolumeInformationW, GetVolumePathNameW, FILE_FLAG_BACKUP_SEMANTICS, FILE_NAME_NORMALIZED,
    VOLUME_NAME_DOS,
};
use windows_sys::Win32::System::Diagnostics::Debug::{SetThreadErrorMode, SEM_FAILCRITICALERRORS};
use windows_sys::Win32::System::WindowsProgramming::{
    DRIVE_CDROM, DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOTE, DRIVE_REMOVABLE,
};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{WM_DEVICECHANGE, WM_NCDESTROY};

use super::device::{self, DeviceEvent};
use super::{from_wide, wide};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DriveKind {
    Fixed,
    Removable,
    Network,
    CdRom,
    RamDisk,
    Unknown,
}

impl DriveKind {
    fn from_raw(raw: u32) -> Self {
        match raw {
            DRIVE_FIXED => Self::Fixed,
            DRIVE_REMOVABLE => Self::Removable,
            DRIVE_REMOTE => Self::Network,
            DRIVE_CDROM => Self::CdRom,
            DRIVE_RAMDISK => Self::RamDisk,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeInfo {
    /// A drive root such as C followed by a colon and backslash
    pub root: String,
    pub drive_kind: DriveKind,
    /// Index by default (fixed drives only)
    pub auto_index: bool,
    /// Media ready and volume information available
    pub ready: bool,
    pub label: String,
    pub fs_name: String,
    pub serial: u32,
    pub total_bytes: u64,
    pub used_bytes: u64,
}

fn roots_from_mask(mask: u32) -> impl Iterator<Item = String> {
    (0..26u8)
        .filter(move |i| mask & (1 << i) != 0)
        .map(|i| format!("{}:\\", char::from(b'A' + i)))
}

/// List network drives by letter only. Querying a disconnected share can block for a long time.
pub fn list_volumes() -> Vec<VolumeInfo> {
    // Suppress system error dialogs for empty optical drives and card readers.
    unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS, std::ptr::null_mut()) };
    let mask = unsafe { GetLogicalDrives() };
    roots_from_mask(mask).map(volume_info).collect()
}

fn volume_info(root: String) -> VolumeInfo {
    let wroot = wide(&root);
    let kind = DriveKind::from_raw(unsafe { GetDriveTypeW(wroot.as_ptr()) });
    let mut info = VolumeInfo {
        root,
        drive_kind: kind,
        auto_index: kind == DriveKind::Fixed,
        ready: false,
        label: String::new(),
        fs_name: String::new(),
        serial: 0,
        total_bytes: 0,
        used_bytes: 0,
    };
    if kind == DriveKind::Network {
        return info;
    }
    let mut label = [0u16; 261];
    let mut fs_name = [0u16; 261];
    let ok = unsafe {
        GetVolumeInformationW(
            wroot.as_ptr(),
            label.as_mut_ptr(),
            label.len() as u32,
            &mut info.serial,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            fs_name.as_mut_ptr(),
            fs_name.len() as u32,
        )
    };
    if ok == 0 {
        return info;
    }
    info.ready = true;
    info.label = from_wide(&label).to_string_lossy().into_owned();
    info.fs_name = from_wide(&fs_name).to_string_lossy().into_owned();
    let (mut total, mut free) = (0, 0);
    let ok =
        unsafe { GetDiskFreeSpaceExW(wroot.as_ptr(), std::ptr::null_mut(), &mut total, &mut free) };
    if ok != 0 {
        info.total_bytes = total;
        info.used_bytes = total.saturating_sub(free);
    }
    info
}

/// Resolve the actual volume type, including folder mount points and UNC paths.
pub fn drive_kind_of(path: &Path) -> DriveKind {
    let wpath = wide(path);
    let mut root = vec![0u16; wpath.len() + 1];
    let ok = unsafe { GetVolumePathNameW(wpath.as_ptr(), root.as_mut_ptr(), root.len() as u32) };
    if ok == 0 {
        return DriveKind::Unknown;
    }
    DriveKind::from_raw(unsafe { GetDriveTypeW(root.as_ptr()) })
}

/// Strip the extended-length prefix returned by `GetFinalPathNameByHandleW`.
fn strip_verbatim(path: &[u16]) -> PathBuf {
    let prefix: Vec<u16> = r"\\?\".encode_utf16().collect();
    let unc: Vec<u16> = r"\\?\UNC\".encode_utf16().collect();
    if let Some(rest) = path.strip_prefix(unc.as_slice()) {
        let mut full: Vec<u16> = r"\\".encode_utf16().collect();
        full.extend_from_slice(rest);
        return from_wide(&full).into();
    }
    from_wide(path.strip_prefix(prefix.as_slice()).unwrap_or(path)).into()
}

/// Canonicalize directory paths by expanding short names, following junctions and symlinks, and normalizing case and trailing separators.
/// Return `None` if opening fails or no drive-letter path exists.
pub fn final_path(path: &Path) -> Option<PathBuf> {
    // Request zero access for a name query. BACKUP_SEMANTICS permits opening directories.
    let dir = std::fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .ok()?;
    let mut buf = vec![0u16; 512];
    loop {
        let len = unsafe {
            GetFinalPathNameByHandleW(
                dir.as_raw_handle() as _,
                buf.as_mut_ptr(),
                buf.len() as u32,
                FILE_NAME_NORMALIZED | VOLUME_NAME_DOS,
            )
        } as usize;
        if len == 0 {
            return None;
        }
        // Return the required length if the buffer is too small.
        if len < buf.len() {
            return Some(strip_verbatim(&buf[..len]));
        }
        buf.resize(len + 1, 0);
    }
}

// ---- Hot plugging ----

const SUBCLASS_ID: usize = 0x444C;
const DBT_DEVICEARRIVAL: usize = 0x8000;
const DBT_DEVICEREMOVECOMPLETE: usize = 0x8004;
const DBT_DEVTYP_VOLUME: u32 = 2;

#[repr(C)]
struct DevBroadcastVolume {
    size: u32,
    device_type: u32,
    reserved: u32,
    unit_mask: u32,
    flags: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VolumeEvent {
    pub arrived: bool,
    /// Bit n maps to drive letter n.
    pub unit_mask: u32,
}

impl VolumeEvent {
    pub fn roots(&self) -> Vec<String> {
        roots_from_mask(self.unit_mask).collect()
    }
}

/// # Safety
/// `lparam` must be zero or the `DEV_BROADCAST_HDR` pointer from `WM_DEVICECHANGE`.
unsafe fn parse_device_change(wparam: WPARAM, lparam: LPARAM) -> Option<VolumeEvent> {
    let arrived = match wparam {
        DBT_DEVICEARRIVAL => true,
        DBT_DEVICEREMOVECOMPLETE => false,
        _ => return None,
    };
    let header = lparam as *const DevBroadcastVolume;
    if header.is_null() || (*header).device_type != DBT_DEVTYP_VOLUME {
        return None;
    }
    Some(VolumeEvent {
        arrived,
        unit_mask: (*header).unit_mask,
    })
}

struct Hooks {
    volumes: Sender<VolumeEvent>,
    handles: HandleHook,
}

/// Handle notification callback receiving the event and registration ID.
pub type HandleHook = Box<dyn Fn(DeviceEvent, isize)>;

/// Post volume changes without I/O. Handle notifications are synchronous because the return value controls removal.
unsafe extern "system" fn subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    if msg == WM_DEVICECHANGE {
        let hooks = &*(data as *const Hooks);
        if let Some(event) = parse_device_change(wparam, lparam) {
            let _ = hooks.volumes.send(event);
        } else if let Some((event, notification)) = device::parse(wparam, lparam) {
            (hooks.handles)(event, notification);
            // TRUE allows removal.
            return 1;
        }
    } else if msg == WM_NCDESTROY {
        RemoveWindowSubclass(hwnd, Some(subclass_proc), id);
        drop(Box::from_raw(data as *mut Hooks));
    }
    DefSubclassProc(hwnd, msg, wparam, lparam)
}

/// Subclass the top-level window for device notifications on the thread that created it.
pub fn watch_volume_changes(
    hwnd: isize,
    volumes: Sender<VolumeEvent>,
    handles: HandleHook,
) -> bool {
    let data = Box::into_raw(Box::new(Hooks { volumes, handles }));
    let ok = unsafe {
        SetWindowSubclass(
            hwnd as HWND,
            Some(subclass_proc),
            SUBCLASS_ID,
            data as usize,
        )
    } != 0;
    if !ok {
        drop(unsafe { Box::from_raw(data) });
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mask_to_roots() {
        let roots: Vec<_> = roots_from_mask(0b101 | 1 << 25).collect();
        assert_eq!(roots, ["A:\\", "C:\\", "Z:\\"]);
    }

    #[test]
    fn system_drive_is_listed_as_fixed() {
        let system = format!("{}\\", std::env::var("SystemDrive").unwrap());
        let volumes = list_volumes();
        let v = volumes.iter().find(|v| v.root == system).unwrap();
        assert_eq!(v.drive_kind, DriveKind::Fixed);
        assert!(v.ready && v.auto_index && v.total_bytes >= v.used_bytes && v.used_bytes > 0);
        assert_eq!(drive_kind_of(Path::new(&system)), DriveKind::Fixed);
    }

    #[test]
    fn strips_verbatim_prefixes() {
        let strip = |s: &str| strip_verbatim(&s.encode_utf16().collect::<Vec<_>>());
        assert_eq!(strip(r"\\?\C:\"), PathBuf::from(r"C:\"));
        assert_eq!(
            strip(r"\\?\UNC\host\share\a"),
            PathBuf::from(r"\\host\share\a")
        );
    }

    #[test]
    fn unc_path_is_network() {
        let unc = Path::new(r"\\localhost\C$\Windows");
        assert_eq!(drive_kind_of(unc), DriveKind::Network);
    }

    #[test]
    fn parses_only_volume_arrival_and_removal() {
        let mut v = DevBroadcastVolume {
            size: std::mem::size_of::<DevBroadcastVolume>() as u32,
            device_type: DBT_DEVTYP_VOLUME,
            reserved: 0,
            unit_mask: 1 << 4,
            flags: 0,
        };
        let parse = |w, v: &DevBroadcastVolume| unsafe {
            parse_device_change(w, std::ptr::from_ref(v) as LPARAM)
        };
        let event = parse(DBT_DEVICEARRIVAL, &v).unwrap();
        assert_eq!((event.arrived, event.roots()), (true, vec!["E:\\".into()]));
        assert!(!parse(DBT_DEVICEREMOVECOMPLETE, &v).unwrap().arrived);
        assert_eq!(parse(7, &v), None);
        v.device_type = 5;
        assert_eq!(parse(DBT_DEVICEARRIVAL, &v), None);
        assert_eq!(unsafe { parse_device_change(DBT_DEVICEARRIVAL, 0) }, None);
    }
}
