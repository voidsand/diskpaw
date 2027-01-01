//! Handle notifications (`DBT_DEVTYP_HANDLE`) let us close volume handles before safe ejection.

use windows_sys::Win32::Foundation::{HANDLE, LPARAM, WPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    RegisterDeviceNotificationW, UnregisterDeviceNotification, DEVICE_NOTIFY_WINDOW_HANDLE,
};

const DBT_DEVICEQUERYREMOVE: usize = 0x8001;
const DBT_DEVICEQUERYREMOVEFAILED: usize = 0x8002;
const DBT_DEVICEREMOVECOMPLETE: usize = 0x8004;
const DBT_DEVTYP_HANDLE: u32 = 6;

/// Prefix of `DEV_BROADCAST_HANDLE`.
#[repr(C)]
struct BroadcastHandle {
    size: u32,
    device_type: u32,
    reserved: u32,
    handle: HANDLE,
    notification: isize,
    guid: [u8; 16],
    name_offset: i32,
    data: [u8; 1],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceEvent {
    QueryRemove,
    RemoveFailed,
    Removed,
}

/// One registration. Unregister on drop.
pub struct Notification(isize);

impl Notification {
    /// Value carried in the notification
    pub fn id(&self) -> isize {
        self.0
    }
}

impl Drop for Notification {
    fn drop(&mut self) {
        unsafe { UnregisterDeviceNotification(self.0 as _) };
    }
}

/// Notify `window` of removal of the device behind `handle` even after that handle closes.
pub fn register(window: isize, handle: isize) -> Option<Notification> {
    let mut filter: BroadcastHandle = unsafe { std::mem::zeroed() };
    filter.size = size_of::<BroadcastHandle>() as u32;
    filter.device_type = DBT_DEVTYP_HANDLE;
    filter.handle = handle as HANDLE;
    let id = unsafe {
        RegisterDeviceNotificationW(
            window as HANDLE,
            (&raw const filter).cast(),
            DEVICE_NOTIFY_WINDOW_HANDLE,
        )
    };
    if id.is_null() {
        log::warn!(
            "Failed to register device notifications: {}",
            std::io::Error::last_os_error()
        );
        return None;
    }
    Some(Notification(id as isize))
}

/// # Safety
/// `lparam` must be zero or the `DEV_BROADCAST_HDR` pointer from `WM_DEVICECHANGE`.
pub unsafe fn parse(wparam: WPARAM, lparam: LPARAM) -> Option<(DeviceEvent, isize)> {
    let event = match wparam {
        DBT_DEVICEQUERYREMOVE => DeviceEvent::QueryRemove,
        DBT_DEVICEQUERYREMOVEFAILED => DeviceEvent::RemoveFailed,
        DBT_DEVICEREMOVECOMPLETE => DeviceEvent::Removed,
        _ => return None,
    };
    let header = lparam as *const BroadcastHandle;
    if header.is_null() || (*header).device_type != DBT_DEVTYP_HANDLE {
        return None;
    }
    Some((event, (*header).notification))
}
