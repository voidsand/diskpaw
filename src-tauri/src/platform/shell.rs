//! Shell actions for revealing, opening, recycling and choosing folders.
//!
//! Path arguments are backend-only. IPC must use `(vol_id, generation, entry_id)`.

use crate::error::AppError;
use std::fs::{File, OpenOptions};
use std::os::windows::{
    fs::{MetadataExt, OpenOptionsExt},
    io::AsRawHandle,
};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use windows::Win32::UI::Shell as win;
use windows_sys::Win32::Storage::FileSystem as fs;

use windows::core::{implement, Interface, Ref, BSTR, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_CANCELLED, E_ABORT, HWND};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IDispatch, IServiceProvider,
    CLSCTX_ALL, CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::{
    FileOpenDialog, FileOperation, IFileOpenDialog, IFileOperation, IFileOperationProgressSink,
    IFileOperationProgressSink_Impl, ILCreateFromPathW, ILFree, IShellBrowser, IShellDispatch2,
    IShellFolderViewDual, IShellItem, IShellWindows, SHCreateItemFromParsingName,
    SHOpenFolderAndSelectItems, SID_STopLevelBrowser, ShellExecuteW, ShellWindows,
    FOFX_RECYCLEONDELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
    FOF_WANTNUKEWARNING, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, SIGDN_FILESYSPATH, SVGIO_BACKGROUND,
    SWC_DESKTOP, SWFO_NEEDDISPATCH, TSF_DELETE_RECYCLE_IF_POSSIBLE,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use super::fs_win32::{drive_kind_of, DriveKind};
use super::{system, wide};

struct ComApartment;

impl Drop for ComApartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

/// Use a fresh STA thread to avoid changing a pool thread's COM apartment.
pub fn run_sta<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, AppError> + Send + 'static,
) -> Result<T, AppError> {
    std::thread::Builder::new()
        .spawn(move || {
            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
                .ok()
                .map_err(|e| AppError::detail("comInitFailed", e))?;
            let _com = ComApartment;
            f()
        })
        .map_err(|e| AppError::detail("shellThreadExited", e))?
        .join()
        .map_err(|_| AppError::new("shellThreadExited"))?
}

/// Reveal and select in Explorer.
pub fn reveal(path: &Path) -> Result<(), AppError> {
    let wpath = wide(path);
    run_sta(move || unsafe {
        let pidl = ILCreateFromPathW(PCWSTR(wpath.as_ptr()));
        if pidl.is_null() {
            return Err(AppError::new("revealTargetMissing"));
        }
        let result = SHOpenFolderAndSelectItems(pidl, None, 0);
        ILFree(Some(pidl));
        result.map_err(|e| AppError::detail("revealFailed", e))
    })
}

/// Open files or URLs with the default app. When elevated, use the desktop Shell to avoid passing on elevation.
/// Report failure directly. Never fall back to `ShellExecuteW` in this process.
pub fn open_path(path: &Path) -> Result<(), AppError> {
    let path = path.to_owned();
    run_sta(move || {
        if system::is_admin() {
            open_via_desktop(&path).map_err(|e| AppError::detail("openFailed", e))
        } else {
            open_direct(&path)
        }
    })
}

fn open_direct(path: &Path) -> Result<(), AppError> {
    let wpath = wide(path);
    let verb = wide("open");
    let code = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(wpath.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if code.0 as isize > 32 {
        Ok(())
    } else {
        Err(AppError::with(
            "openFailedCode",
            serde_json::json!({"code":code.0 as isize}),
        ))
    }
}

fn open_via_desktop(path: &Path) -> windows::core::Result<()> {
    // BSTR carries its length, so pass the original UTF-16 losslessly.
    let wpath = wide(path);
    let file = BSTR::from_wide(&wpath[..wpath.len() - 1]);
    unsafe {
        let shell_windows: IShellWindows =
            CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
        let empty = VARIANT::default();
        let mut hwnd = 0i32;
        let desktop: IDispatch = shell_windows.FindWindowSW(
            &empty,
            &empty,
            SWC_DESKTOP,
            &mut hwnd,
            SWFO_NEEDDISPATCH,
        )?;
        let browser: IShellBrowser = desktop
            .cast::<IServiceProvider>()?
            .QueryService(&SID_STopLevelBrowser)?;
        let background: IDispatch = browser
            .QueryActiveShellView()?
            .GetItemObject(SVGIO_BACKGROUND)?;
        let shell: IShellDispatch2 = background
            .cast::<IShellFolderViewDual>()?
            .Application()?
            .cast()?;
        shell.ShellExecute(&file, &empty, &empty, &empty, &empty)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Identity {
    pub volume: u64,
    pub frn: u64,
    pub directory: bool,
}

/// Keep a delete-sharing handle through verification to prevent NTFS record reuse if deleted during confirmation.
pub(crate) struct Pinned {
    file: File,
    pub identity: Identity,
    pub size: u64,
}

fn unavailable(e: impl ToString) -> AppError {
    AppError::detail("identityUnavailable", e)
}

fn open(path: &Path) -> Result<File, AppError> {
    OpenOptions::new()
        .access_mode(fs::FILE_READ_ATTRIBUTES)
        .share_mode(fs::FILE_SHARE_READ | fs::FILE_SHARE_WRITE | fs::FILE_SHARE_DELETE)
        .custom_flags(fs::FILE_FLAG_BACKUP_SEMANTICS | fs::FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                AppError::new("itemGone")
            } else {
                unavailable(e)
            }
        })
}

fn file_id(file: &File) -> Result<fs::FILE_ID_INFO, AppError> {
    let mut info = fs::FILE_ID_INFO::default();
    let ok = unsafe {
        fs::GetFileInformationByHandleEx(
            file.as_raw_handle() as _,
            fs::FileIdInfo,
            (&mut info as *mut fs::FILE_ID_INFO).cast(),
            std::mem::size_of_val(&info) as u32,
        )
    };
    if ok == 0 {
        return Err(unavailable(std::io::Error::last_os_error()));
    }
    if info.VolumeSerialNumber == 0 || info.FileId.Identifier == [0; 16] {
        return Err(AppError::new("identityUnavailable"));
    }
    Ok(info)
}

// Read only attributes for menus. Preserve the full 128-bit ID without rounding through JS Number.
fn menu_key(volume: u64, id: u128) -> String {
    format!("{volume:016x}{id:032x}")
}

pub(crate) fn menu_identity(path: &Path) -> Result<String, AppError> {
    match open(path) {
        Ok(file) => match file_id(&file) {
            Ok(id) => Ok(menu_key(
                id.VolumeSerialNumber,
                u128::from_le_bytes(id.FileId.Identifier),
            )),
            Err(_) => menu_metadata(file.metadata().or_else(|_| path.symlink_metadata())),
        },
        Err(e) if e.code == "identityUnavailable" => menu_metadata(path.symlink_metadata()),
        Err(e) => Err(e),
    }
}

// Do not follow links. Metadata detects changes but cannot establish identity for recycling.
fn menu_metadata(result: std::io::Result<std::fs::Metadata>) -> Result<String, AppError> {
    let m = result.map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            AppError::new("itemGone")
        } else {
            unavailable(e)
        }
    })?;
    // Active files and directories change size or write time without being replaced.
    Ok(format!("meta:{}:{}", m.is_dir(), m.creation_time()))
}

// Empty means no metadata. Compare available type and creation time only if both checks lack a real ID.
pub(crate) fn verify_menu(
    expected: &str,
    actual: Result<String, AppError>,
) -> Result<(), AppError> {
    let fallback = expected.is_empty() || expected.starts_with("meta:");
    match actual {
        Err(e) if fallback && e.code == "identityUnavailable" => Ok(()),
        Err(e) => Err(e),
        Ok(key) if key == expected && !expected.is_empty() => Ok(()),
        Ok(key) if fallback && key.starts_with("meta:") => {
            if expected.is_empty() {
                return Ok(());
            }
            // Windows reports zero for missing creation times. Still check the type.
            if let (Some((a, t)), Some((b, u))) = (expected.rsplit_once(':'), key.rsplit_once(':'))
            {
                if a == b && (t == "0" || u == "0") {
                    return Ok(());
                }
            }
            Err(AppError::new("menuRetry"))
        }
        Ok(_) if fallback => Err(AppError::new("menuRetry")),
        Ok(key) if key.starts_with("meta:") => Err(AppError::new("identityUnavailable")),
        Ok(_) => Err(AppError::new("menuReplaced")),
    }
}

impl Identity {
    pub(crate) fn check_menu(self, expected: Option<&str>) -> Result<(), AppError> {
        // For recycling compare the NTFS identity verified by pin directly against its handle. Avoid reopening by path.
        if let Some(key) = expected {
            verify_menu(key, Ok(menu_key(self.volume, self.frn.into())))?;
        }
        Ok(())
    }
}

pub(crate) fn volume_serial(root: &Path) -> Option<u64> {
    Some(file_id(&open(root).ok()?).ok()?.VolumeSerialNumber)
}

fn handle_path(file: &File) -> Result<PathBuf, AppError> {
    let mut buf = vec![0u16; 32768];
    let len = unsafe {
        fs::GetFinalPathNameByHandleW(
            file.as_raw_handle() as _,
            buf.as_mut_ptr(),
            buf.len() as u32,
            fs::FILE_NAME_NORMALIZED | fs::VOLUME_NAME_DOS,
        )
    } as usize;
    if len == 0 || len >= buf.len() {
        return Err(unavailable(std::io::Error::last_os_error()));
    }
    let path = String::from_utf16(&buf[..len]).map_err(unavailable)?;
    Ok(PathBuf::from(path.strip_prefix(r"\\?\").unwrap_or(&path)))
}

fn check_recyclable(path: &Path, kind: DriveKind) -> Result<(), AppError> {
    if !path.is_absolute() || path.parent().is_none() {
        return Err(AppError::new("recycleInvalidTarget"));
    }
    if kind != DriveKind::Fixed {
        return Err(AppError::new("recycleUnsupportedDrive"));
    }
    // Reject the Recycle Bin and its contents, UNC and device paths, and streams.
    let dos_drive = matches!(path.components().next(), Some(std::path::Component::Prefix(p))
        if matches!(p.kind(), std::path::Prefix::Disk(_)));
    let unsafe_name = path.components().any(|part| {
        matches!(part, std::path::Component::Normal(n)
            if n.eq_ignore_ascii_case("$Recycle.Bin") || n.as_encoded_bytes().contains(&b':'))
    });
    if !dos_drive || unsafe_name {
        return Err(AppError::new("recycleInvalidTarget"));
    }
    Ok(())
}

// Ignore drive-letter case only. Exact names distinguish links sharing an FRN.
fn same_path(a: &Path, b: &Path) -> bool {
    let a = a.as_os_str().as_encoded_bytes();
    let b = b.as_os_str().as_encoded_bytes();
    a.len() >= 3
        && b.len() >= 3
        && a[1] == b':'
        && a[0].eq_ignore_ascii_case(&b[0])
        && a[1..] == b[1..]
}

pub(crate) fn pin(path: &Path) -> Result<Pinned, AppError> {
    check_recyclable(path, drive_kind_of(path))?;
    let file = open(path)?;
    let meta = file.metadata().map_err(unavailable)?;
    if meta.file_attributes() & fs::FILE_ATTRIBUTE_REPARSE_POINT != 0
        || !same_path(&handle_path(&file)?, path)
    {
        return Err(AppError::new("identityUnavailable"));
    }
    let mut name = [0u16; 32];
    let ok = unsafe {
        fs::GetVolumeInformationByHandleW(
            file.as_raw_handle() as _,
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            name.as_mut_ptr(),
            name.len() as u32,
        )
    };
    if ok == 0 {
        return Err(unavailable(std::io::Error::last_os_error()));
    }
    let id = file_id(&file)?;
    if super::from_wide(&name) != "NTFS" || id.FileId.Identifier[8..] != [0; 8] {
        return Err(AppError::new("identityUnavailable"));
    }
    let identity = Identity {
        volume: id.VolumeSerialNumber,
        frn: u64::from_le_bytes(id.FileId.Identifier[..8].try_into().unwrap()),
        directory: meta.is_dir(),
    };
    Ok(Pinned {
        file,
        identity,
        size: meta.len(),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Location {
    #[default]
    Original,
    Recycled,
    Unknown,
}

/// Call once just before submission. Closing the window blocks transition from preparation to PerformOperations.
pub(crate) type Submit = Box<dyn FnOnce() -> Result<(), AppError> + Send>;

pub(crate) trait RecycleOps {
    fn inspect(&self, path: &Path) -> Result<Pinned, AppError> {
        pin(path)
    }
    fn perform(&self, path: &Path, expected: Identity, submit: Submit) -> Result<(), AppError>;
    fn location(&self, path: &Path, original: &Pinned) -> Location;
}

pub(crate) struct WindowsRecycle;

impl RecycleOps for WindowsRecycle {
    fn perform(&self, path: &Path, expected: Identity, submit: Submit) -> Result<(), AppError> {
        let path = path.to_owned();
        run_sta(move || perform_recycle(&path, expected, submit))
    }

    fn location(&self, path: &Path, original: &Pinned) -> Location {
        // Replacement, relocation and access failure establish neither continued presence nor recycling.
        let Ok(destination) = handle_path(&original.file) else {
            return Location::Unknown;
        };
        if same_path(path, &destination) && pin(path).is_ok_and(|p| p.identity == original.identity)
        {
            return Location::Original;
        }
        if matches!(std::fs::symlink_metadata(path),Err(e) if e.kind()==std::io::ErrorKind::NotFound)
            && verified_destination(path, &destination, original.identity)
        {
            return Location::Recycled;
        }
        Location::Unknown
    }
}

fn verified_destination(source: &Path, destination: &Path, expected: Identity) -> bool {
    let Some(root) = source.ancestors().last() else {
        return false;
    };
    verified_destination_under(root, destination, expected)
}

fn recycle_sid(name: &str, user: Option<&str>) -> bool {
    match user {
        Some(sid) => name == sid,
        None => system::is_canonical_sid(name),
    }
}

fn verified_destination_under(root: &Path, destination: &Path, expected: Identity) -> bool {
    let Ok(relative) = destination.strip_prefix(root) else {
        return false;
    };
    let mut parts = relative.iter();
    if !(parts
        .next()
        .is_some_and(|s| s.eq_ignore_ascii_case("$Recycle.Bin"))
        && parts
            .next()
            .and_then(|s| s.to_str())
            .is_some_and(|s| recycle_sid(s, system::current_user_sid().as_deref()))
        && parts
            .next()
            .is_some_and(|s| s.as_encoded_bytes().starts_with(b"$R"))
        && parts.next().is_none())
    {
        return false;
    }
    let Ok(file) = open(destination) else {
        return false;
    };
    file_id(&file).is_ok_and(|id| {
        id.VolumeSerialNumber == expected.volume
            && id.FileId.Identifier == u128::from(expected.frn).to_le_bytes()
    }) && handle_path(&file).is_ok_and(|p| same_path(&p, destination))
}

fn shell_error(hr: HRESULT) -> AppError {
    let detail = format!("{:#010x}", hr.0);
    match hr {
        win::COPYENGINE_E_USER_CANCELLED | win::COPYENGINE_E_CANCELLED => {
            AppError::detail("recycleAborted", detail)
        }
        win::COPYENGINE_E_RECYCLE_SIZE_TOO_BIG
        | win::COPYENGINE_E_RECYCLE_FORCE_NUKE
        | win::COPYENGINE_E_RECYCLE_PATH_TOO_LONG
        | win::COPYENGINE_E_RECYCLE_BIN_NOT_FOUND
        | win::COPYENGINE_E_RECYCLE_UNKNOWN_ERROR => AppError::detail("recycleQuota", detail),
        win::COPYENGINE_E_ACCESS_DENIED_SRC
        | win::COPYENGINE_E_ACCESS_DENIED_DEST
        | win::COPYENGINE_E_ACCESSDENIED_READONLY
        | win::COPYENGINE_E_REQUIRES_ELEVATION
        | windows::Win32::Foundation::E_ACCESSDENIED => AppError::detail("recycleDenied", detail),
        _ if hr == HRESULT::from_win32(ERROR_CANCELLED.0) => {
            AppError::detail("recycleAborted", detail)
        }
        _ => AppError::detail("recycleFailed", detail),
    }
}

#[derive(Default)]
struct Receipt {
    denied: Option<AppError>,
    started: bool,
    pre: bool,
    post: Option<(HRESULT, bool)>,
    finish: Option<HRESULT>,
}

// COM callbacks can reenter or cross apartments. Lock briefly to exchange state, never during COM calls or disk reads.
// None means another callback is active. Abort on conflicts, poisoning or panic. Never unwind across the ABI.
struct CallbackState {
    slot: Mutex<Option<Receipt>>,
    failed: AtomicBool,
}
impl Default for CallbackState {
    fn default() -> Self {
        Self {
            slot: Mutex::new(Some(Receipt::default())),
            failed: AtomicBool::new(false),
        }
    }
}
impl CallbackState {
    fn update(
        &self,
        f: impl FnOnce(&mut Receipt) -> Result<(), AppError>,
    ) -> windows::core::Result<()> {
        let ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if self.failed.load(Ordering::SeqCst) {
                return None;
            }
            let mut receipt = self.slot.try_lock().ok()?.take()?;
            let result = f(&mut receipt);
            let accepted = result.is_ok();
            if let Err(e) = result {
                receipt.denied = Some(e);
            }
            *self.slot.try_lock().ok()? = Some(receipt);
            (accepted && !self.failed.load(Ordering::SeqCst)).then_some(())
        }));
        if matches!(ok, Ok(Some(()))) {
            return Ok(());
        }
        self.failed.store(true, Ordering::SeqCst);
        Err(E_ABORT.into())
    }
    fn result(
        &self,
        performed: Result<(), HRESULT>,
        aborted: Result<bool, HRESULT>,
    ) -> Result<(), AppError> {
        let unknown = || AppError::new("recycleUnverified");
        let receipt = self
            .slot
            .try_lock()
            .ok()
            .and_then(|mut s| s.take())
            .ok_or_else(unknown)?;
        if self.failed.load(Ordering::SeqCst) && receipt.denied.is_none() {
            return Err(unknown());
        }
        receipt.result(performed, aborted)
    }
}

// Windows 11 can skip child processing when recycling a whole item. Still verify destination and identity.
fn accepted_delete_status(hr: HRESULT) -> bool {
    matches!(hr, HRESULT(0) | win::COPYENGINE_S_DONT_PROCESS_CHILDREN)
}

impl Receipt {
    fn result(
        &self,
        performed: Result<(), HRESULT>,
        aborted: Result<bool, HRESULT>,
    ) -> Result<(), AppError> {
        if let Some(error) = self.denied.clone() {
            return Err(error);
        }
        // Queue success does not imply item success. Preserve the specific item failure first.
        if let Some((hr, _)) = self.post {
            if hr.is_err() {
                return Err(shell_error(hr));
            }
        }
        performed.map_err(shell_error)?;
        if let Some(hr) = self.finish.filter(|hr| hr.is_err()) {
            return Err(shell_error(hr));
        }
        if aborted.map_err(shell_error)? {
            // The aborted flag alone does not prove user cancellation.
            return Err(AppError::new("recycleUnverified"));
        }
        if self.finish != Some(HRESULT(0))
            || !self.started
            || !self.pre
            || !matches!(self.post, Some((hr, true)) if accepted_delete_status(hr))
        {
            return Err(AppError::new("recycleUnverified"));
        }
        Ok(())
    }
}

fn perform_recycle(path: &Path, expected: Identity, submit: Submit) -> Result<(), AppError> {
    let wpath = wide(path);
    let fail = |e: windows::core::Error| shell_error(e.code());
    let receipt = Arc::new(CallbackState::default());
    unsafe {
        let root = wide(
            path.ancestors()
                .last()
                .ok_or_else(|| AppError::new("recycleInvalidTarget"))?,
        );
        let mut info = win::SHQUERYRBINFO {
            cbSize: std::mem::size_of::<win::SHQUERYRBINFO>() as u32,
            ..Default::default()
        };
        win::SHQueryRecycleBinW(PCWSTR(root.as_ptr()), &mut info)
            .map_err(|e| AppError::detail("recycleDenied", e))?;
        let op: IFileOperation =
            CoCreateInstance(&FileOperation, None, CLSCTX_ALL).map_err(fail)?;
        op.SetOperationFlags(
            FOF_ALLOWUNDO
                | FOFX_RECYCLEONDELETE
                | FOF_NOCONFIRMATION
                | FOF_NOERRORUI
                | FOF_SILENT
                | FOF_WANTNUKEWARNING
                | win::FOF_NO_CONNECTED_ELEMENTS
                | win::FOFX_EARLYFAILURE,
        )
        .map_err(fail)?;
        let item: IShellItem =
            SHCreateItemFromParsingName(PCWSTR(wpath.as_ptr()), None).map_err(fail)?;
        let sink: IFileOperationProgressSink = RecycleGuard {
            receipt: receipt.clone(),
            path: path.to_owned(),
            expected,
        }
        .into();
        let cookie = op.Advise(&sink).map_err(fail)?;
        // DeleteItem only queues locally. Closing and submission share a linearization point without locking across COM waits.
        let performed = match op.DeleteItem(&item, None) {
            Ok(()) => {
                if let Err(e) = submit() {
                    let _ = op.Unadvise(cookie);
                    return Err(e);
                }
                op.PerformOperations().map_err(|e| e.code())
            }
            Err(e) => Err(e.code()),
        };
        let aborted = op
            .GetAnyOperationsAborted()
            .map(|v| v.as_bool())
            .map_err(|e| e.code());
        let _ = op.Unadvise(cookie);
        receipt.result(performed, aborted)
    }
}

#[implement(IFileOperationProgressSink)]
struct RecycleGuard {
    receipt: Arc<CallbackState>,
    path: PathBuf,
    expected: Identity,
}

fn guard_item(
    path: &Path,
    expected: Identity,
    flags: u32,
    item: Ref<IShellItem>,
) -> Result<(), AppError> {
    if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 == 0 {
        return Err(AppError::new("recycleQuota"));
    }
    let actual = shell_path(item.ok().map_err(unavailable)?).map_err(unavailable)?;
    if !same_path(&actual, path) || pin(Path::new(&actual))?.identity != expected {
        return Err(AppError::new("identityChanged"));
    }
    Ok(())
}

struct ShellName(PWSTR);
impl Drop for ShellName {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(Some(self.0 .0.cast_const().cast())) };
    }
}
fn shell_path(item: &IShellItem) -> windows::core::Result<PathBuf> {
    let name = ShellName(unsafe { item.GetDisplayName(SIGDN_FILESYSPATH)? });
    if name.0.is_null() {
        return Err(E_ABORT.into());
    }
    let path = unsafe { String::from_utf16(name.0.as_wide()) }
        .map_err(|_| windows::core::Error::from(E_ABORT))?;
    if path.is_empty() {
        return Err(E_ABORT.into());
    }
    Ok(path.into())
}

impl IFileOperationProgressSink_Impl for RecycleGuard_Impl {
    fn PreDeleteItem(&self, flags: u32, item: Ref<IShellItem>) -> windows::core::Result<()> {
        self.receipt.update(|r| {
            if !r.started || r.pre || r.finish.is_some() {
                return Err(AppError::new("recycleDenied"));
            }
            r.pre = true;
            guard_item(&self.path, self.expected, flags, item)
        })
    }

    fn StartOperations(&self) -> windows::core::Result<()> {
        // One item per submission and one sink per PerformOperations call.
        self.receipt.update(|r| {
            if r.started || r.finish.is_some() {
                return Err(AppError::new("recycleUnverified"));
            }
            r.started = true;
            Ok(())
        })
    }
    fn FinishOperations(&self, hr: HRESULT) -> windows::core::Result<()> {
        self.receipt.update(|r| {
            if r.finish.replace(hr).is_some() {
                return Err(AppError::new("recycleUnverified"));
            }
            Ok(())
        })
    }
    fn PreRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostRenameItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreMoveItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostMoveItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreCopyItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostCopyItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostDeleteItem(
        &self,
        _: u32,
        source: Ref<IShellItem>,
        hr: HRESULT,
        destination: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        self.receipt.update(|r| {
            if !r.pre || r.post.is_some() || r.finish.is_some() {
                return Err(AppError::new("recycleUnverified"));
            }
            let verified = accepted_delete_status(hr)
                && source
                    .ok()
                    .and_then(shell_path)
                    .is_ok_and(|p| same_path(&p, &self.path))
                && destination
                    .ok()
                    .and_then(shell_path)
                    .is_ok_and(|p| verified_destination(&self.path, &p, self.expected));
            r.post = Some((hr, verified));
            Ok(())
        })
    }
    fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        _: &PCWSTR,
        _: u32,
        _: HRESULT,
        _: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn UpdateProgress(&self, _: u32, _: u32) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
}

/// Native folder picker. Cancellation returns `Ok(None)`.
pub fn pick_folder(owner: isize) -> Result<Option<PathBuf>, AppError> {
    run_sta(move || {
        show_folder_dialog(owner).map_err(|e| AppError::detail("folderPickerFailed", e))
    })
}

fn show_folder_dialog(owner: isize) -> windows::core::Result<Option<PathBuf>> {
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL)?;
        dialog.SetOptions(dialog.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)?;
        if let Err(e) = dialog.Show(Some(HWND(owner as *mut _))) {
            return if e.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
                Ok(None)
            } else {
                Err(e)
            };
        }
        shell_path(&dialog.GetResult()?).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TempDir;

    #[test]
    fn unavailable_menu_identity_only_falls_back_while_still_unavailable() {
        let unavailable = || Err(AppError::new("identityUnavailable"));
        assert!(verify_menu("", unavailable()).is_ok());
        let snapshot = "meta:false:200";
        assert!(verify_menu(snapshot, Ok(snapshot.into())).is_ok());
        assert!(verify_menu(snapshot, unavailable()).is_ok());
        assert!(verify_menu("", Ok(snapshot.into())).is_ok());
        assert!(verify_menu(snapshot, Ok("meta:false:0".into())).is_ok());
        assert!(verify_menu("meta:false:0", Ok(snapshot.into())).is_ok());
        for changed in ["meta:false:201", "meta:true:200", "meta:true:0", "known"] {
            assert_eq!(
                verify_menu(snapshot, Ok(changed.into())).unwrap_err().code,
                "menuRetry"
            );
        }
        assert_eq!(
            verify_menu("known", unavailable()).unwrap_err().code,
            "identityUnavailable"
        );
        assert_eq!(
            verify_menu("", Err(AppError::new("itemGone")))
                .unwrap_err()
                .code,
            "itemGone"
        );
    }

    #[test]
    fn active_menu_targets_do_not_need_a_new_click_without_ids() {
        let t = TempDir::new("active-menu");
        let file = t.path().join("growing.txt");
        std::fs::write(&file, b"x").unwrap();
        let read = |p: &Path| menu_metadata(p.symlink_metadata());
        let mut retries = (0, 0);
        for i in 0..15 {
            let f = read(&file).unwrap();
            let dir = read(t.path()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(30));
            std::fs::write(&file, vec![b'x'; i + 2]).unwrap();
            std::fs::write(t.path().join(format!("child{i}")), b"x").unwrap();
            retries.0 += usize::from(verify_menu(&f, read(&file)).is_err());
            retries.1 += usize::from(verify_menu(&dir, read(t.path())).is_err());
        }
        assert_eq!(retries, (0, 0));
    }

    #[test]
    fn menu_metadata_detects_replacement_without_requiring_a_file_id() {
        let t = TempDir::new("fallback");
        let path = t.path().join("a");
        let read = || menu_metadata(path.symlink_metadata());
        assert_eq!(read().unwrap_err().code, "itemGone");
        std::fs::write(&path, b"a").unwrap();
        let before = read().unwrap();
        std::fs::write(t.path().join("b"), b"unrelated").unwrap();
        verify_menu(&before, read()).unwrap();
        std::fs::rename(&path, t.path().join("old")).unwrap();
        // Replacements can inherit creation times. Change the item type to avoid relying on timestamp precision.
        std::fs::create_dir(&path).unwrap();
        assert_eq!(verify_menu(&before, read()).unwrap_err().code, "menuRetry");
        assert_eq!(
            verify_menu("known", read()).unwrap_err().code,
            "identityUnavailable"
        );
        let id = Identity {
            volume: 1,
            frn: 2,
            directory: false,
        };
        assert_eq!(id.check_menu(Some(&before)).unwrap_err().code, "menuRetry");
    }

    #[test]
    fn recycle_start_notification_must_be_unique() {
        let receipt = Arc::new(CallbackState::default());
        let sink: IFileOperationProgressSink = RecycleGuard {
            receipt: receipt.clone(),
            path: PathBuf::new(),
            expected: Identity {
                volume: 1,
                frn: 2,
                directory: false,
            },
        }
        .into();
        unsafe {
            sink.StartOperations().unwrap();
            assert_eq!(sink.StartOperations().unwrap_err().code(), E_ABORT);
        }
        assert!(receipt.result(Ok(()), Ok(false)).is_err());
    }

    #[test]
    fn agile_guard_aborts_on_conflicting_callback() {
        fn thread_safe<T: Send + Sync>() {}
        thread_safe::<RecycleGuard>();
        let receipt = Arc::new(CallbackState::default());
        let sink: IFileOperationProgressSink = RecycleGuard {
            receipt: receipt.clone(),
            path: PathBuf::new(),
            expected: Identity {
                volume: 1,
                frn: 2,
                directory: false,
            },
        }
        .into();
        assert!(sink
            .cast::<windows::Win32::System::Com::IAgileObject>()
            .is_ok());
        let lock = receipt.slot.lock().unwrap();
        assert_eq!(
            unsafe { sink.FinishOperations(HRESULT(0)) }
                .unwrap_err()
                .code(),
            E_ABORT
        );
        drop(lock);
        assert!(receipt.result(Ok(()), Ok(false)).is_err());
        assert!(same_path(Path::new(r"c:\A"), Path::new(r"C:\A")));
        assert!(!same_path(Path::new(r"C:\A"), Path::new(r"C:\a")));
    }

    #[test]
    fn rejects_non_fixed_drives() {
        let path = Path::new(r"E:\a.txt");
        for kind in [
            DriveKind::Removable,
            DriveKind::Network,
            DriveKind::CdRom,
            DriveKind::RamDisk,
            DriveKind::Unknown,
        ] {
            assert_eq!(
                check_recyclable(path, kind),
                Err(AppError::new("recycleUnsupportedDrive"))
            );
        }
        assert_eq!(check_recyclable(path, DriveKind::Fixed), Ok(()));
    }

    #[test]
    fn rejects_roots_and_relative_paths() {
        for bad in [r"C:\", r"\\server\share", r"a\b.txt", "C:"] {
            assert_eq!(
                check_recyclable(Path::new(bad), DriveKind::Fixed),
                Err(AppError::new("recycleInvalidTarget")),
                "{bad}"
            );
        }
    }

    #[test]
    fn unc_target_is_refused_before_touching_it() {
        assert_eq!(
            check_recyclable(
                Path::new(r"\\localhost\C$\no-such-file"),
                DriveKind::Network
            ),
            Err(AppError::new("recycleUnsupportedDrive"))
        );
        assert!(check_recyclable(Path::new(r"C:\$Recycle.Bin\old"), DriveKind::Fixed).is_err());
    }

    #[test]
    fn retained_handle_tracks_renames_and_replacement_without_shell() {
        let tmp = TempDir::new("pinned-identity");
        let path = tmp.path().join("item.txt");
        let renamed = tmp.path().join("renamed.txt");
        std::fs::write(&path, b"original").unwrap();
        let original = pin(&path).unwrap();
        std::fs::rename(&path, &renamed).unwrap();
        assert_eq!(handle_path(&original.file).unwrap(), renamed);
        assert_eq!(pin(&renamed).unwrap().identity, original.identity);
        assert_eq!(WindowsRecycle.location(&path, &original), Location::Unknown);
        std::fs::write(&path, b"replacement").unwrap();
        assert_ne!(pin(&path).unwrap().identity, original.identity);
        assert_eq!(WindowsRecycle.location(&path, &original), Location::Unknown);
    }

    #[test]
    fn recycle_sid_fallback_requires_a_complete_canonical_sid() {
        let sample = "S-1-5-21-123456789-234567890-345678901-1001";
        assert!(recycle_sid(sample, None));
        assert!(recycle_sid(sample, Some(sample)));
        assert!(!recycle_sid("S-1-5-18", Some(sample)));
        for bad in [
            "S-1-NOTASID",
            "BA",
            "s-1-5-18",
            "S-1-5-18x",
            "S-1-5-18-",
            "S-1-5-4294967296",
        ] {
            assert!(!recycle_sid(bad, None), "{bad}");
        }
    }

    #[test]
    fn observed_recycle_destination_requires_the_original_object() {
        // Simulate a volume root with a temporary directory and a recycle destination with a rename. No Shell calls.
        let tmp = TempDir::new("receipt-destination");
        let root = tmp.path();
        let path = root.join("source.txt");
        std::fs::write(&path, b"original").unwrap();
        let original = pin(&path).unwrap();
        let check = |relative: &str| {
            let target = root.join(relative);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::rename(&path, &target).unwrap();
            let verified = verified_destination_under(root, &target, original.identity);
            std::fs::rename(&target, &path).unwrap();
            verified
        };
        let invalid = Receipt {
            started: true,
            pre: true,
            post: Some((
                win::COPYENGINE_S_DONT_PROCESS_CHILDREN,
                check(r"$RECYCLE.BIN\S-1-NOTASID\$Rtest.txt"),
            )),
            finish: Some(HRESULT(0)),
            ..Default::default()
        };
        assert_eq!(
            invalid.result(Ok(()), Ok(false)).unwrap_err().code,
            "recycleUnverified"
        );
        let sid = system::current_user_sid().unwrap();
        assert!(system::is_canonical_sid(&sid));
        let other = if sid == "S-1-5-18" {
            "S-1-5-19"
        } else {
            "S-1-5-18"
        };
        assert!(!check(&format!(r"$RECYCLE.BIN\{other}\$R1.txt")));
        assert!(!check(&format!(r"$RECYCLE.BIN2\{sid}\$R1.txt")));
        assert!(!check(&format!(r"$RECYCLE.BIN\{sid}\$r1.txt")));
        assert!(!check(&format!(r"$RECYCLE.BIN\{sid}\extra\$R1.txt")));
        // Use separate mock roots so Windows cannot reuse an existing directory's casing.
        for (drive, bin) in [("first", "$RECYCLE.BIN"), ("second", "$Recycle.Bin")] {
            let drive = root.join(drive);
            let target = drive.join(bin).join(&sid).join("$R1.txt");
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            let verify = || verified_destination_under(&drive, &target, original.identity);
            assert!(!verify());
            std::fs::rename(&path, &target).unwrap();
            for hr in [HRESULT(0), win::COPYENGINE_S_DONT_PROCESS_CHILDREN] {
                let receipt = Receipt {
                    started: true,
                    pre: true,
                    post: Some((hr, accepted_delete_status(hr) && verify())),
                    finish: Some(HRESULT(0)),
                    ..Default::default()
                };
                receipt.result(Ok(()), Ok(false)).unwrap();
            }
            std::fs::rename(&target, &path).unwrap();
            std::fs::write(&target, b"replacement").unwrap();
            assert!(!verify());
        }
    }

    #[test]
    fn observed_recycle_status_requires_complete_evidence() {
        let status = win::COPYENGINE_S_DONT_PROCESS_CHILDREN;
        let mut r = Receipt {
            started: true,
            pre: true,
            finish: Some(HRESULT(0)),
            ..Default::default()
        };
        let rejected = |r: &Receipt| {
            assert_eq!(
                r.result(Ok(()), Ok(false)).unwrap_err().code,
                "recycleUnverified"
            );
        };
        rejected(&r);
        for other in [
            HRESULT(1),
            win::COPYENGINE_S_ALREADY_DONE,
            win::COPYENGINE_S_PENDING_DELETE,
            win::COPYENGINE_S_PENDING,
            win::COPYENGINE_S_USER_IGNORED,
            win::COPYENGINE_S_YES,
        ] {
            r.post = Some((other, true));
            rejected(&r);
        }
        r.post = Some((status, false));
        rejected(&r);
        r.post = Some((status, true));
        r.started = false;
        rejected(&r);
        r.started = true;
        r.pre = false;
        rejected(&r);
        r.pre = true;
        r.finish = None;
        rejected(&r);
        r.finish = Some(status);
        rejected(&r);
        r.finish = Some(win::COPYENGINE_E_ACCESS_DENIED_SRC);
        assert_eq!(
            r.result(Ok(()), Ok(false)).unwrap_err().code,
            "recycleDenied"
        );
        r.finish = Some(HRESULT(0));
        assert_eq!(
            r.result(Ok(()), Ok(true)).unwrap_err().code,
            "recycleUnverified"
        );
        r.result(Ok(()), Ok(false)).unwrap();
    }

    #[test]
    fn receipt_requires_positive_item_evidence() {
        let mut r = Receipt {
            started: true,
            pre: true,
            ..Default::default()
        };
        let result = |r: &Receipt| r.result(Ok(()), Ok(false)).unwrap_err().code;
        assert_eq!(result(&r), "recycleUnverified");
        r.post = Some((HRESULT(0), false));
        assert_eq!(result(&r), "recycleUnverified");
        r.post = Some((win::COPYENGINE_S_USER_IGNORED, true));
        assert_eq!(result(&r), "recycleUnverified");
        r.post = Some((win::COPYENGINE_E_RECYCLE_SIZE_TOO_BIG, false));
        assert_eq!(result(&r), "recycleQuota");
        r.post = Some((win::COPYENGINE_E_USER_CANCELLED, false));
        assert_eq!(result(&r), "recycleAborted");
        r.post = Some((windows::Win32::Foundation::E_FAIL, false));
        assert_eq!(result(&r), "recycleFailed");
        r.post = Some((HRESULT(0), true));
        assert_eq!(
            r.result(Ok(()), Ok(true)).unwrap_err().code,
            "recycleUnverified"
        );
        assert_eq!(result(&r), "recycleUnverified");
        r.finish = Some(HRESULT(0));
        assert!(r.result(Ok(()), Ok(false)).is_ok());
        r.finish = Some(win::COPYENGINE_E_ACCESS_DENIED_SRC);
        assert_eq!(result(&r), "recycleDenied");
    }

    #[test]
    fn rejects_permanent_delete_before_resolving_shell_item() {
        let id = Identity {
            volume: 1,
            frn: 2,
            directory: false,
        };
        assert_eq!(
            guard_item(Path::new(r"C:\a"), id, 0, Ref::default())
                .unwrap_err()
                .code,
            "recycleQuota"
        );
    }

    #[test]
    #[ignore = "Uses the Windows Recycle Bin. Only use newly created temporary files"]
    fn real_recycle_and_guard() {
        let t = TempDir::new("shell-recycle");
        let path = t.path().join("可回收 file.txt");
        std::fs::write(&path, b"x").unwrap();
        let original = pin(&path).unwrap();
        WindowsRecycle
            .perform(&path, original.identity, Box::new(|| Ok(())))
            .unwrap();
        assert_eq!(
            WindowsRecycle.location(&path, &original),
            Location::Recycled
        );
    }
}
