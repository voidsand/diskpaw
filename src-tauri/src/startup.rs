//! Startup order: data directory and logs, WebView2 check, elevation handoff, single instance, main window.

use std::sync::{mpsc, Arc};
use std::time::Duration;

use tauri::{Emitter, Manager, WebviewUrl, WebviewWindowBuilder};
use webview2_com::Microsoft::Web::WebView2::Win32::GetAvailableCoreWebView2BrowserVersionString;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CAPTION_COLOR};
use windows_sys::Win32::System::Registry::{
    RegGetValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ,
};
use windows_sys::Win32::UI::WindowsAndMessaging as wm;

use crate::config::{self, AppConfig, DataDir, APP_ID};
use crate::engine::Engine;
use crate::platform::{from_wide, fs_win32, shell, system, wide};
use crate::{commands, diag};

pub const MAIN_WINDOW: &str = "main";
const DOWNLOAD_URL: &str = "https://developer.microsoft.com/microsoft-edge/webview2/";
const HANDOFF_TIMEOUT_MS: u32 = 10_000;

/// Process-wide state for commands.
pub struct AppState {
    pub data_dir: Option<DataDir>,
    pub config: Arc<std::sync::Mutex<AppConfig>>,
    pub config_recovery: Option<config::ConfigRecovery>,
    pub is_admin: bool,
    pub has_mica: bool,
    pub webview2: String,
}

/// Treat empty, `0.0.0.0` and non-numeric or non-four-part WebView2 versions as missing.
pub fn parse_webview2_version(s: &str) -> Option<[u32; 4]> {
    // Beta and Dev channels append a suffix such as "120.0.1.0 beta".
    let head = s.split_whitespace().next()?;
    let mut parts = head.split('.').map(|p| p.parse::<u32>().ok());
    let mut version = [0; 4];
    for slot in &mut version {
        *slot = parts.next()??;
    }
    (parts.next().is_none() && version != [0; 4]).then_some(version)
}

fn loader_version() -> Option<String> {
    unsafe {
        let mut out = PWSTR::null();
        GetAvailableCoreWebView2BrowserVersionString(PCWSTR::null(), &mut out).ok()?;
        if out.is_null() {
            return None;
        }
        let version = out.to_string().ok();
        CoTaskMemFree(Some(out.0.cast_const().cast()));
        version
    }
}

/// Evergreen runtime registry value `pv` (read-only fallback).
fn registry_version(root: HKEY, prefix: &str) -> Option<String> {
    let key = wide(format!(
        "{prefix}\\Microsoft\\EdgeUpdate\\Clients\\{{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}}"
    ));
    let name = wide("pv");
    let mut buf = [0u16; 64];
    let mut bytes = std::mem::size_of_val(&buf) as u32;
    let status = unsafe {
        RegGetValueW(
            root,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    (status == 0).then(|| from_wide(&buf).to_string_lossy().into_owned())
}

fn webview2_version() -> Option<String> {
    // Simulate a missing runtime for manual dialog testing in debug builds only.
    if cfg!(debug_assertions) && std::env::var_os("DISKPAW_FAKE_NO_WEBVIEW2").is_some() {
        return None;
    }
    let valid = |v: &String| parse_webview2_version(v).is_some();
    loader_version()
        .filter(valid)
        .or_else(|| registry_version(HKEY_LOCAL_MACHINE, "SOFTWARE\\WOW6432Node").filter(valid))
        .or_else(|| registry_version(HKEY_CURRENT_USER, "Software").filter(valid))
}

fn message_box(text: &str, style: u32) -> i32 {
    let text = wide(text);
    let title = wide("DiskPaw");
    unsafe { wm::MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), style) }
}

fn native_chinese(preference: &str) -> bool {
    if preference == "auto" || preference.is_empty() {
        // PRIMARYLANGID covers both Simplified and Traditional Chinese.
        return unsafe {
            windows_sys::Win32::Globalization::GetUserDefaultUILanguage() & 0x3ff == 4
        };
    }
    preference
        .split('-')
        .next()
        .is_some_and(|s| s.eq_ignore_ascii_case("zh"))
}

fn prompt_missing_webview2(zh: bool) {
    let text = if zh {
        format!(
            "未检测到 Microsoft Edge WebView2 运行时，DiskPaw 无法启动。\n\n\
         请从官方页面下载安装：\n{DOWNLOAD_URL}\n\n现在打开下载页吗？"
        )
    } else {
        format!("DiskPaw requires the Microsoft Edge WebView2 Runtime.\n\nDownload it from Microsoft:\n{DOWNLOAD_URL}\n\nOpen the download page now?")
    };
    if message_box(&text, wm::MB_YESNO | wm::MB_ICONWARNING) == wm::IDYES {
        if let Err(e) = shell::open_path(std::path::Path::new(DOWNLOAD_URL)) {
            log::error!("Failed to open download page: {e}");
            message_box(
                if zh {
                    "无法打开下载页，请手动访问微软网站。"
                } else {
                    "Could not open the download page. Visit the Microsoft website manually."
                },
                wm::MB_OK | wm::MB_ICONERROR,
            );
        }
    }
}

/// Allow `WM_COPYDATA` on the elevated plugin window so UIPI does not block a standard second instance.
/// The class and title are plugin internals. Recheck them on upgrade.
fn allow_second_instance_message() -> bool {
    let class = wide(format!("{APP_ID}-sic"));
    let name = wide(format!("{APP_ID}-siw"));
    unsafe {
        let hwnd = wm::FindWindowW(class.as_ptr(), name.as_ptr());
        if hwnd.is_null() {
            return false;
        }
        let mut pid = 0;
        wm::GetWindowThreadProcessId(hwnd, &mut pid);
        pid == std::process::id()
            && wm::ChangeWindowMessageFilterEx(
                hwnd,
                wm::WM_COPYDATA,
                wm::MSGFLT_ALLOW,
                std::ptr::null_mut(),
            ) != 0
    }
}

fn system_dark() -> bool {
    let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let name = wide("AppsUseLightTheme");
    let mut light = 1u32;
    let mut bytes = std::mem::size_of_val(&light) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            windows_sys::Win32::System::Registry::RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            std::ptr::addr_of_mut!(light).cast(),
            &mut bytes,
        )
    };
    status == 0 && light == 0
}

fn surface(dark: bool) -> tauri::window::Color {
    if dark {
        tauri::window::Color(0x20, 0x24, 0x2e, 255)
    } else {
        tauri::window::Color(255, 255, 255, 255)
    }
}

// Work area and borders use physical pixels. Minimum and preferred content sizes use logical pixels.
fn centered_offset(work: u32, outer: u32) -> i32 {
    (work.saturating_sub(outer) / 2) as i32
}

fn fit_window(work: (u32, u32), frame: (u32, u32), scale: f64) -> (u32, u32) {
    let fit = |available: u32, trim: u32, min: f64, ideal: f64| {
        available
            .saturating_sub(trim)
            .clamp((min * scale).round() as u32, (ideal * scale).round() as u32)
    };
    (
        fit(work.0, frame.0, 640., 1200.),
        fit(work.1, frame.1, 420., 760.),
    )
}

fn create_main_window(
    app: &tauri::App,
    state: &AppState,
    preference: &str,
) -> tauri::Result<tauri::WebviewWindow> {
    let theme = match preference {
        "light" => Some(tauri::Theme::Light),
        "dark" => Some(tauri::Theme::Dark),
        _ => None,
    };
    let dark = theme.map_or_else(system_dark, |t| t == tauri::Theme::Dark);
    let mut builder =
        WebviewWindowBuilder::new(app, MAIN_WINDOW, WebviewUrl::App("index.html".into()))
            .title("DiskPaw")
            .center()
            .visible(false)
            .inner_size(1200.0, 760.0)
            .min_inner_size(640.0, 420.0)
            .theme(theme)
            .background_color(surface(dark));
    // Separate normal and elevated WebView2 profiles because integrity levels cannot share user data.
    if let Some(data) = &state.data_dir {
        let name = if state.is_admin {
            "webview-admin"
        } else {
            "webview"
        };
        builder = builder.data_directory(data.path.join(name));
    } else {
        builder = builder.incognito(true);
    }
    let window = builder.build()?;
    if let Some(monitor) = window.current_monitor()? {
        let work = monitor.work_area();
        let outer = window.outer_size()?;
        let inner = window.inner_size()?;
        let frame = (
            outer.width.saturating_sub(inner.width),
            outer.height.saturating_sub(inner.height),
        );
        let (w, h) = fit_window(
            (work.size.width, work.size.height),
            frame,
            monitor.scale_factor(),
        );
        window.set_size(tauri::PhysicalSize::new(w, h))?;
        window.set_position(tauri::PhysicalPosition::new(
            work.position.x + centered_offset(work.size.width, w + frame.0),
            work.position.y + centered_offset(work.size.height, h + frame.1),
        ))?;
    }
    let hwnd = window.hwnd()?.0 as isize;
    install_icons(&window, hwnd);
    paint_title_bar(hwnd, dark);
    window.on_window_event(move |event| {
        if let tauri::WindowEvent::ThemeChanged(theme) = event {
            paint_title_bar(hwnd, *theme == tauri::Theme::Dark);
        }
    });
    window.show()?;
    Ok(window)
}

// Tauri embeds a multi-size ICO at resource 32512. Pick frames for the title bar and taskbar separately.
fn install_icons(window: &tauri::WebviewWindow, hwnd: isize) {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    let module = unsafe { GetModuleHandleW(std::ptr::null()) };
    for (kind, metric) in [
        (wm::ICON_SMALL, wm::SM_CXSMICON),
        (wm::ICON_BIG, wm::SM_CXICON),
    ] {
        let icon = unsafe {
            let size = wm::GetSystemMetrics(metric);
            wm::LoadImageW(module, wm::IDI_APPLICATION, wm::IMAGE_ICON, size, size, 0)
        };
        if !icon.is_null() {
            let icon = icon as isize;
            unsafe { wm::SendMessageW(hwnd as _, wm::WM_SETICON, kind as usize, icon) };
            window.on_window_event(move |event| {
                if matches!(event, tauri::WindowEvent::Destroyed) {
                    unsafe { wm::DestroyIcon(icon as _) };
                }
            });
        }
    }
}

/// Override Windows 11 wallpaper tint with `--bg` from `style.css`. Ignore unsupported older systems.
fn paint_title_bar(hwnd: isize, dark: bool) {
    // COLORREF：0x00BBGGRR
    let tauri::window::Color(r, g, b, _) = surface(dark);
    let color = u32::from_le_bytes([r, g, b, 0]);
    unsafe {
        DwmSetWindowAttribute(
            hwnd as _,
            DWMWA_CAPTION_COLOR as u32,
            (&raw const color).cast(),
            size_of::<u32>() as u32,
        );
    }
}

/// Coalesce volume arrivals and removals before requesting a UI refresh.
fn start_volume_watch(app: &tauri::AppHandle, engine: Arc<Engine>, hwnd: isize) {
    let (sender, receiver) = mpsc::channel();
    engine.set_device_window(hwnd);
    let handles = engine.clone();
    let on_handle = Box::new(move |event, id| handles.device_event(event, id));
    if !fs_win32::watch_volume_changes(hwnd, sender, on_handle) {
        log::warn!("Could not monitor volume connections and removals");
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || {
        while let Ok(first) = receiver.recv() {
            let mut events = vec![first];
            while let Ok(next) = receiver.recv_timeout(Duration::from_millis(500)) {
                events.push(next);
            }
            for e in &events {
                log::info!("Volume change arrived={} roots={:?}", e.arrived, e.roots());
                if !e.arrived {
                    for root in e.roots() {
                        engine.remove_drive(&root);
                    }
                }
            }
            if let Err(e) = app.emit("volumes-changed", ()) {
                log::warn!("Failed to notify the frontend: {e}");
            }
        }
    });
}

fn activate_main_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

pub fn run(context: tauri::Context) {
    let data = config::current_data_dir().unwrap_or_else(|e| {
        let message = if native_chinese("auto") {
            format!("无法准备设置目录。未启动磁盘索引。请检查权限和可用空间后重试。\n\n{e}")
        } else {
            format!("Could not prepare the settings folder. Disk indexing did not start. Check permissions and free space, then retry.\n\n{e}")
        };
        message_box(&message, wm::MB_OK | wm::MB_ICONERROR);
        std::process::exit(4);
    });
    let (config, config_recovery) = data.load();
    if !data.read_only {
        diag::init(&data.path, &config.log_level);
    }
    if let Some(warning) = &config_recovery {
        log::warn!("Settings unavailable, skipping startup indexing {warning:?}");
    }
    let theme = config.theme.clone();
    let zh = native_chinese(&config.language);
    let is_admin = system::is_admin();
    let build = system::windows_version().2;
    log::info!(
        "Startup version={} build={build} admin={is_admin} portable={}",
        env!("CARGO_PKG_VERSION"),
        data.portable
    );

    let Some(webview2) = webview2_version() else {
        log::error!("WebView2 Runtime not detected");
        prompt_missing_webview2(zh);
        std::process::exit(2);
    };

    // Wait for the old process before registering the single-instance plugin.
    let args: Vec<String> = std::env::args_os()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    if let Some(pid) = system::handoff_pid(&args) {
        if !system::wait_for_exit(pid, HANDOFF_TIMEOUT_MS) {
            log::error!("Elevation handoff timed out pid={pid}");
            message_box(
                if zh {
                    "原 DiskPaw 进程 10 秒内未退出，请关闭它后重试。"
                } else {
                    "DiskPaw is still running. Close it and try again."
                },
                wm::MB_OK | wm::MB_ICONERROR,
            );
            std::process::exit(3);
        }
    }

    let state = AppState {
        data_dir: (!data.read_only).then_some(data),
        config: Arc::new(std::sync::Mutex::new(config)),
        config_recovery,
        is_admin,
        has_mica: system::has_mica(build),
        webview2,
    };
    let result = tauri::Builder::default()
        // Ignore arguments from potentially less privileged processes. Only activate the window.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            activate_main_window(app);
        }))
        .invoke_handler(tauri::generate_handler![
            commands::app_info,
            commands::restart_as_admin,
            commands::volumes_list,
            commands::pick_folder,
            commands::diag_export,
            commands::volumes_index_start,
            commands::volumes_index_cancel,
            commands::volumes_index_progress,
            commands::volumes_add_folder,
            commands::volumes_remove_folder,
            commands::search_query,
            commands::search_slice,
            commands::search_distribution,
            commands::analyze_dir,
            commands::analyze_treemap,
            commands::analyze_types,
            commands::analyze_largest,
            commands::entry_menu_identity,
            commands::entry_path,
            commands::entry_recycle,
            commands::config_get,
            commands::config_save,
            commands::entry_reveal,
            commands::entry_open,
        ])
        .setup(move |app| {
            if state.is_admin && !allow_second_instance_message() {
                log::warn!("Could not allow single-instance messages. A second launch with standard permissions will not activate this window");
            }
            let window = create_main_window(app, &state, &theme)?;
            let engine = Arc::new(Engine::default());
            let cleanup = engine.clone();
            let handle = app.handle().clone();
            let waiting = std::sync::atomic::AtomicBool::new(false);
            window.on_window_event(move |event| match event {
                tauri::WindowEvent::CloseRequested { api, .. } if cleanup.close_recycles() => {
                    api.prevent_close();
                    if !waiting.swap(true, std::sync::atomic::Ordering::SeqCst) {
                        let engine = cleanup.clone();
                        let app = handle.clone();
                        tauri::async_runtime::spawn_blocking(move || {
                            engine.wait_recycles();
                            app.exit(0);
                        });
                    }
                }
                tauri::WindowEvent::Destroyed => {
                    cleanup.close_recycles();
                }
                _ => {}
            });
            start_volume_watch(app.handle(), engine.clone(), window.hwnd()?.0 as isize);
            app.manage(engine);
            app.manage(state);
            Ok(())
        })
        .run(context);
    if let Err(e) = result {
        log::error!("Tauri startup failed: {e}");
        message_box(
            &if zh {
                format!("DiskPaw 启动失败：{e}")
            } else {
                format!("DiskPaw could not start: {e}")
            },
            wm::MB_OK | wm::MB_ICONERROR,
        );
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_fits_work_area() {
        assert_eq!(fit_window((2560, 1440), (24, 56), 1.5), (1800, 1140));
        assert_eq!(fit_window((1536, 960), (24, 56), 1.5), (1512, 904));
        assert_eq!(fit_window((500, 360), (16, 40), 1.), (640, 420));
        assert_eq!(centered_offset(360, 460), 0);
        assert_eq!(centered_offset(900, 800), 50);
        assert_eq!(surface(true), tauri::window::Color(32, 36, 46, 255));
        assert_eq!(surface(false), tauri::window::Color(255, 255, 255, 255));
    }

    #[test]
    fn native_language_preference() {
        assert!(native_chinese("zh-Hant"));
        assert!(!native_chinese("en-US"));
        assert!(!native_chinese("zhx"));
    }

    #[test]
    fn webview2_version_parsing() {
        assert_eq!(
            parse_webview2_version("159.0.4402.55"),
            Some([159, 0, 4402, 55])
        );
        assert_eq!(
            parse_webview2_version("120.0.1.0 beta"),
            Some([120, 0, 1, 0])
        );
        for bad in ["", "  ", "0.0.0.0", "1.2.3", "1.2.3.4.5", "a.b.c.d"] {
            assert_eq!(parse_webview2_version(bad), None, "{bad:?}");
        }
    }
}
