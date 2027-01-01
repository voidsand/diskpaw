//! Windows version, elevation status and UAC relaunch.

use crate::error::AppError;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, ERROR_CANCELLED, HANDLE,
};
use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows_sys::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSidToSidW};
use windows_sys::Win32::Security::{
    GetTokenInformation, IsValidSid, TokenElevation, TokenUser, PSID, SECURITY_MAX_SID_SIZE,
    TOKEN_ELEVATION, TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime,
    TzSpecificLocalTimeToSystemTime,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use super::wide;

pub const HANDOFF_ARG: &str = "--handoff-from=";

/// `(major, minor, build)` independent of the compatibility manifest.
pub fn windows_version() -> (u32, u32, u32) {
    use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;
    let mut info: OSVERSIONINFOW = unsafe { std::mem::zeroed() };
    info.dwOSVersionInfoSize = std::mem::size_of::<OSVERSIONINFOW>() as u32;
    unsafe { windows_sys::Wdk::System::SystemServices::RtlGetVersion(&mut info) };
    (info.dwMajorVersion, info.dwMinorVersion, info.dwBuildNumber)
}

// GetTokenInformation or ConvertStringSidToSidW supplies a SID valid throughout the call.
unsafe fn sid_text(sid: PSID) -> Option<String> {
    unsafe {
        let mut text = std::ptr::null_mut();
        if sid.is_null() || IsValidSid(sid) == 0 || ConvertSidToStringSidW(sid, &mut text) == 0 {
            return None;
        }
        let result = windows::core::PCWSTR(text).to_string().ok();
        LocalFree(text.cast());
        result
    }
}

/// Shell operations run in this process's STA. Read the process token to avoid callback thread impersonation.
pub fn current_user_sid() -> Option<String> {
    #[repr(C)]
    struct UserInfo {
        user: TOKEN_USER,
        storage: [u8; SECURITY_MAX_SID_SIZE as usize],
    }
    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        let mut info: UserInfo = std::mem::zeroed();
        let mut len = 0;
        let ok = GetTokenInformation(
            token,
            TokenUser,
            (&raw mut info).cast(),
            std::mem::size_of::<UserInfo>() as u32,
            &mut len,
        );
        CloseHandle(token);
        if ok == 0 {
            return None;
        }
        sid_text(info.user.User.Sid)
    }
}

/// Windows accepts aliases such as BA. Require an exact round trip to canonical SID text.
pub fn is_canonical_sid(name: &str) -> bool {
    let input = wide(name);
    unsafe {
        let mut sid = std::ptr::null_mut();
        if ConvertStringSidToSidW(input.as_ptr(), &mut sid) == 0 {
            return false;
        }
        let canonical = sid_text(sid);
        LocalFree(sid);
        canonical.as_deref() == Some(name)
    }
}

/// Enable Mica only on Windows 11 (build 22000 or newer).
pub fn has_mica(build: u32) -> bool {
    build >= 22000
}

pub fn is_admin() -> bool {
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut len = 0;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            (&raw mut elevation).cast(),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        );
        CloseHandle(token);
        ok != 0 && elevation.TokenIsElevated != 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RestartResult {
    Started,
    /// UAC canceled. Keep the original process running.
    Cancelled,
}

/// Relaunch elevated with `--handoff-from=<pid>`.
/// After `Started`, exit promptly. The new process waits for this one.
/// Pass the main window handle as `hwnd` and call from an initialized STA.
pub fn restart_as_admin(hwnd: isize) -> Result<RestartResult, AppError> {
    let exe = std::env::current_exe().map_err(|e| AppError::detail("exePathFailed", e))?;
    let exe = wide(exe);
    let verb = wide("runas");
    let params = wide(format!("{HANDOFF_ARG}{}", std::process::id()));
    let (code, error) = unsafe {
        let code = ShellExecuteW(
            hwnd as _,
            verb.as_ptr(),
            exe.as_ptr(),
            params.as_ptr(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        ) as isize;
        (code, GetLastError())
    };
    if code > 32 {
        Ok(RestartResult::Started)
    } else if error == ERROR_CANCELLED {
        Ok(RestartResult::Cancelled)
    } else {
        Err(AppError::with(
            "elevateFailed",
            serde_json::json!({"code":error}),
        ))
    }
}

/// Parse `--handoff-from=<pid>`.
pub fn handoff_pid<S: AsRef<str>>(args: &[S]) -> Option<u32> {
    args.iter()
        .find_map(|a| a.as_ref().strip_prefix(HANDOFF_ARG))
        .and_then(|p| p.parse().ok())
}

/// Wait for the old process. Timeout returns `false` and an absent process counts as success.
pub fn wait_for_exit(pid: u32, timeout_ms: u32) -> bool {
    use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
    };
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            return true;
        }
        let result = WaitForSingleObject(handle, timeout_ms);
        CloseHandle(handle);
        result == WAIT_OBJECT_0
    }
}

const FILETIME_UNIX_EPOCH: i64 = 11_644_473_600;

/// Use time zone rules for the date of `secs`. Leave out-of-range values unchanged.
fn convert_zone(secs: i64, to_local: bool) -> i64 {
    let Some(ticks) = secs
        .checked_add(FILETIME_UNIX_EPOCH)
        .and_then(|s| s.checked_mul(10_000_000))
        .filter(|&t| t >= 0)
    else {
        return secs;
    };
    let file = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    unsafe {
        let mut from: SYSTEMTIME = std::mem::zeroed();
        let mut to: SYSTEMTIME = std::mem::zeroed();
        let mut out: FILETIME = std::mem::zeroed();
        let converted = FileTimeToSystemTime(&file, &mut from) != 0
            && if to_local {
                SystemTimeToTzSpecificLocalTime(std::ptr::null(), &from, &mut to) != 0
            } else {
                TzSpecificLocalTimeToSystemTime(std::ptr::null(), &from, &mut to) != 0
            }
            && SystemTimeToFileTime(&to, &mut out) != 0;
        if !converted {
            return secs;
        }
        let ticks = u64::from(out.dwHighDateTime) << 32 | u64::from(out.dwLowDateTime);
        (ticks / 10_000_000) as i64 - FILETIME_UNIX_EPOCH
    }
}

pub fn utc_to_local(secs: i64) -> i64 {
    convert_zone(secs, true)
}

pub fn local_to_utc(secs: i64) -> i64 {
    convert_zone(secs, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_real_windows_version() {
        let (major, _, build) = windows_version();
        assert!(major >= 10 && build >= 10240, "{major} {build}");
    }

    #[test]
    fn zone_conversion_round_trips() {
        // Noon on January 15 and July 15, 2025
        for utc in [1_736_942_400, 1_752_580_800] {
            let local = utc_to_local(utc);
            assert!((local - utc).abs() <= 14 * 3600 && (local - utc) % 900 == 0);
            assert_eq!(local_to_utc(local), utc);
        }
    }

    #[test]
    fn mica_threshold() {
        assert!(!has_mica(19045));
        assert!(has_mica(22000));
    }

    #[test]
    fn parses_handoff_argument() {
        assert_eq!(handoff_pid(&["app.exe", "--handoff-from=1234"]), Some(1234));
        assert_eq!(handoff_pid(&["app.exe", "--handoff-from=x"]), None);
        assert_eq!(handoff_pid(&["app.exe"]), None);
    }

    #[test]
    fn wait_for_exit_times_out_on_live_process() {
        assert!(!wait_for_exit(std::process::id(), 10));
    }
}
