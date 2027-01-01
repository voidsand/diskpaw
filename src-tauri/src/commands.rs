//! Tauri IPC: all commands that do I/O use `async` and `spawn_blocking`.

use crate::error::AppError;
use std::fmt::Write;
use std::path::PathBuf;
use std::sync::Arc;

use serde::Serialize;
use tauri::{AppHandle, Manager, State};

use crate::analyze::treemap::{self, TreemapData};
use crate::analyze::{self, DirSort, DirView, Distribution, LargeFile, SizeMode, TypeBreakdown};
use crate::config::AppConfig;
use crate::diag;
use crate::engine::recycle::{Reply as RecycleReply, Request as RecycleRequest};
use crate::engine::volume::VolumeIndex;
use crate::engine::{Engine, EntryRef, IndexStatus, SearchRequest, SearchResponse, SliceResponse};
use crate::platform::fs_win32::{self, VolumeInfo};
use crate::platform::shell;
use crate::platform::system::{self, RestartResult};
use crate::startup::{AppState, MAIN_WINDOW};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppInfo {
    is_admin: bool,
    pseudo_locale: bool,
    config_recovery: Option<crate::config::ConfigRecovery>,
    has_mica: bool,
    portable_mode: bool,
    data_dir: Option<String>,
    version: &'static str,
}

#[tauri::command]
pub fn app_info(state: State<'_, AppState>) -> AppInfo {
    AppInfo {
        is_admin: state.is_admin,
        config_recovery: state.config_recovery.clone(),
        pseudo_locale: cfg!(debug_assertions)
            && std::env::var("DISKPAW_PSEUDO").as_deref() == Ok("1"),
        has_mica: state.has_mica,
        portable_mode: state.data_dir.as_ref().is_some_and(|d| d.portable),
        data_dir: state
            .data_dir
            .as_ref()
            .map(|d| d.path.to_string_lossy().into_owned()),
        version: env!("CARGO_PKG_VERSION"),
    }
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, AppError> + Send + 'static,
) -> Result<T, AppError> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| AppError::detail("backgroundTask", e))?
}

fn main_hwnd(app: &AppHandle) -> Result<isize, AppError> {
    let window = app
        .get_webview_window(MAIN_WINDOW)
        .ok_or_else(|| AppError::new("mainWindowMissing"))?;
    Ok(window.hwnd().map_err(|e| AppError::detail("unknown", e))?.0 as isize)
}

#[tauri::command]
pub async fn restart_as_admin(app: AppHandle) -> Result<RestartResult, AppError> {
    let hwnd = main_hwnd(&app)?;
    let result = blocking(move || shell::run_sta(move || system::restart_as_admin(hwnd))).await?;
    log::info!("Restart with elevation: {result:?}");
    if result == RestartResult::Started {
        // Share the window-close barrier so the process cannot exit during a Shell operation.
        let engine = app.state::<Arc<Engine>>().inner().clone();
        engine.close_recycles();
        tauri::async_runtime::spawn_blocking(move || {
            engine.wait_recycles();
            std::thread::sleep(std::time::Duration::from_millis(200));
            app.exit(0);
        });
    }
    Ok(result)
}

#[tauri::command]
pub async fn volumes_list() -> Result<Vec<VolumeInfo>, AppError> {
    blocking(|| Ok(fs_win32::list_volumes())).await
}

#[tauri::command]
pub async fn pick_folder(app: AppHandle) -> Result<Option<String>, AppError> {
    let hwnd = main_hwnd(&app)?;
    let path = blocking(move || shell::pick_folder(hwnd)).await?;
    Ok(path.map(|p| p.to_string_lossy().into_owned()))
}

#[tauri::command]
pub async fn diag_export(state: State<'_, AppState>) -> Result<String, AppError> {
    let data_dir = state
        .data_dir
        .as_ref()
        .ok_or_else(|| AppError::new("dataDirNotWritableExport"))?
        .path
        .clone();
    let (major, minor, build) = system::windows_version();
    let mut header = format!(
        "product=DiskPaw\nversion={}\nwindows={major}.{minor}.{build}\nisAdmin={}\nwebview2={}\ndataDir={}\n\n[volumes]",
        env!("CARGO_PKG_VERSION"),
        state.is_admin,
        state.webview2,
        data_dir.display(),
    );
    blocking(move || {
        for v in fs_win32::list_volumes() {
            let _ = write!(
                header,
                "\nroot={} kind={:?} fs={} totalBytes={} usedBytes={}",
                v.root, v.drive_kind, v.fs_name, v.total_bytes, v.used_bytes
            );
        }
        let path = diag::export_report(&data_dir, &header)
            .map_err(|e| AppError::detail("exportFailed", e))?;
        // The report exists. Just log failures to reveal it.
        if let Err(e) = shell::reveal(&path) {
            log::warn!("{e}");
        }
        Ok(path.to_string_lossy().into_owned())
    })
    .await
}

type EngineState<'a> = State<'a, Arc<Engine>>;

/// Maximum hits per response.
const MAX_HITS: usize = 500;

#[tauri::command]
pub async fn volumes_index_start(
    engine: EngineState<'_>,
    targets: Vec<String>,
) -> Result<(), AppError> {
    let engine = engine.inner().clone();
    blocking(move || {
        targets
            .into_iter()
            .try_for_each(|t| engine.index(PathBuf::from(t)))
    })
    .await
}

#[tauri::command]
pub async fn volumes_index_cancel(
    engine: EngineState<'_>,
    target: Option<String>,
) -> Result<(), AppError> {
    let engine = engine.inner().clone();
    blocking(move || {
        engine.cancel(target.as_deref());
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn volumes_index_progress(engine: EngineState<'_>) -> Result<Vec<IndexStatus>, AppError> {
    let engine = engine.inner().clone();
    blocking(move || Ok(engine.status())).await
}

/// Accept a path only for read-only indexing.
#[tauri::command]
pub async fn volumes_add_folder(engine: EngineState<'_>, path: String) -> Result<(), AppError> {
    let engine = engine.inner().clone();
    blocking(move || {
        let path = PathBuf::from(path);
        if !path.is_absolute() || !path.is_dir() {
            return Err(AppError::new("invalidFolder"));
        }
        engine.add_folder(path)
    })
    .await
}

#[tauri::command]
pub async fn volumes_remove_folder(engine: EngineState<'_>, vol_id: u64) -> Result<(), AppError> {
    let engine = engine.inner().clone();
    blocking(move || {
        engine.remove(vol_id);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn search_query(
    engine: EngineState<'_>,
    mut request: SearchRequest,
) -> Result<SearchResponse, AppError> {
    let engine = engine.inner().clone();
    request.limit = request.limit.min(MAX_HITS);
    blocking(move || engine.search(&request)).await
}

#[tauri::command]
pub async fn search_slice(
    engine: EngineState<'_>,
    token: u64,
    offset: usize,
    limit: usize,
) -> Result<SliceResponse, AppError> {
    let engine = engine.inner().clone();
    blocking(move || Ok(engine.slice(token, offset, limit.min(MAX_HITS)))).await
}

/// Per-page limits for directory entries and large files
const MAX_ROWS: usize = 1000;

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayedDir {
    #[serde(flatten)]
    entry: EntryRef,
    expected_path: String,
}

/// Analyze a directory on a worker thread after checking its three-part reference.
async fn analyze_at<T: Send + 'static>(
    engine: EngineState<'_>,
    dir: DisplayedDir,
    f: impl FnOnce(&VolumeIndex, u32) -> T + Send + 'static,
) -> Result<T, AppError> {
    let engine = engine.inner().clone();
    blocking(move || {
        engine.with_dir(dir.entry, |v, id| {
            crate::engine::verify_path(v.path_of(id), &dir.expected_path)?;
            Ok(f(v, id))
        })?
    })
    .await
}

#[tauri::command]
pub async fn analyze_dir(
    engine: EngineState<'_>,
    dir: DisplayedDir,
    size_mode: SizeMode,
    sort: DirSort,
    offset: usize,
    limit: usize,
) -> Result<DirView, AppError> {
    analyze_at(engine, dir, move |v, id| {
        analyze::dir_view(v, id, size_mode, sort, offset, limit.min(MAX_ROWS))
    })
    .await
}

#[tauri::command]
pub async fn analyze_treemap(
    engine: EngineState<'_>,
    dir: DisplayedDir,
    size_mode: SizeMode,
    max_nodes: Option<usize>,
) -> Result<TreemapData, AppError> {
    analyze_at(engine, dir, move |v, id| {
        treemap::build(
            v,
            id,
            size_mode,
            max_nodes.unwrap_or(treemap::DEFAULT_NODES),
        )
    })
    .await
}

#[tauri::command]
pub async fn analyze_types(
    engine: EngineState<'_>,
    dir: DisplayedDir,
    size_mode: SizeMode,
) -> Result<TypeBreakdown, AppError> {
    analyze_at(engine, dir, move |v, id| analyze::types(v, id, size_mode)).await
}

#[tauri::command]
pub async fn analyze_largest(
    engine: EngineState<'_>,
    dir: DisplayedDir,
    size_mode: SizeMode,
    limit: usize,
) -> Result<Vec<LargeFile>, AppError> {
    analyze_at(engine, dir, move |v, id| {
        analyze::largest(v, id, size_mode, limit.min(MAX_ROWS))
    })
    .await
}

#[tauri::command]
pub async fn search_distribution(
    engine: EngineState<'_>,
    token: u64,
    size_mode: SizeMode,
) -> Result<Distribution, AppError> {
    let engine = engine.inner().clone();
    blocking(move || engine.distribution(token, size_mode)).await
}

#[tauri::command]
pub async fn entry_recycle(
    engine: EngineState<'_>,
    vol_id: u64,
    generation: u64,
    entry_id: u32,
    expected_path: RecycleRequest,
) -> Result<RecycleReply, AppError> {
    let engine = engine.inner().clone();
    let item = EntryRef {
        vol_id,
        generation,
        entry_id,
    };
    blocking(move || engine.recycle(item, expected_path)).await
}

#[tauri::command]
pub async fn config_get(state: State<'_, AppState>) -> Result<AppConfig, AppError> {
    let config = state.config.clone();
    blocking(move || Ok(config.lock().unwrap_or_else(|e| e.into_inner()).clone())).await
}

#[tauri::command]
pub async fn config_save(
    state: State<'_, AppState>,
    config: AppConfig,
    resume_auto_index: Option<bool>,
) -> Result<(), AppError> {
    if state
        .config_recovery
        .as_ref()
        .is_some_and(|r| r.backup.is_none())
    {
        return Err(AppError::new("dataDirNotWritableSettings"));
    }
    let current = state.config.clone();
    let dir = state.data_dir.as_ref().map(|d| d.path.clone());
    blocking(move || {
        let mut current = current.lock().unwrap_or_else(|e| e.into_inner());
        let dir = dir.ok_or_else(|| AppError::new("dataDirNotWritableSettings"))?;
        current
            .save_update(&dir, config, resume_auto_index == Some(true))
            .map_err(|e| AppError::detail("saveSettingsFailed", e))
    })
    .await
}

#[tauri::command]
pub async fn entry_menu_identity(
    engine: EngineState<'_>,
    vol_id: u64,
    generation: u64,
    entry_id: u32,
    expected_path: String,
) -> Result<Option<String>, AppError> {
    let engine = engine.inner().clone();
    blocking(move || {
        let path = engine.displayed_path(
            EntryRef {
                vol_id,
                generation,
                entry_id,
            },
            &expected_path,
        )?;
        match shell::menu_identity(&path) {
            Ok(key) => Ok(Some(key)),
            Err(e) if e.code == "identityUnavailable" => Ok(None),
            Err(e) => Err(e),
        }
    })
    .await
}

#[tauri::command]
pub async fn entry_path(
    engine: EngineState<'_>,
    vol_id: u64,
    generation: u64,
    entry_id: u32,
    expected_path: String,
    menu_identity: Option<String>,
) -> Result<String, AppError> {
    let engine = engine.inner().clone();
    blocking(move || {
        let path = engine.action_path(
            EntryRef {
                vol_id,
                generation,
                entry_id,
            },
            &expected_path,
            menu_identity.as_deref(),
        )?;
        Ok(path.to_string_lossy().into_owned())
    })
    .await
}

#[tauri::command]
pub async fn entry_reveal(
    engine: EngineState<'_>,
    vol_id: u64,
    generation: u64,
    entry_id: u32,
    expected_path: String,
    menu_identity: Option<String>,
) -> Result<(), AppError> {
    let engine = engine.inner().clone();
    blocking(move || {
        shell::reveal(&engine.action_path(
            EntryRef {
                vol_id,
                generation,
                entry_id,
            },
            &expected_path,
            menu_identity.as_deref(),
        )?)
    })
    .await
}

#[tauri::command]
pub async fn entry_open(
    engine: EngineState<'_>,
    vol_id: u64,
    generation: u64,
    entry_id: u32,
    expected_path: String,
    menu_identity: Option<String>,
) -> Result<(), AppError> {
    let engine = engine.inner().clone();
    blocking(move || {
        shell::open_path(&engine.action_path(
            EntryRef {
                vol_id,
                generation,
                entry_id,
            },
            &expected_path,
            menu_identity.as_deref(),
        )?)
    })
    .await
}
