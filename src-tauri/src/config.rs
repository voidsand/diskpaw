//! Portable data directory resolution and settings I/O.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

pub const APP_ID: &str = "io.github.voidsand.diskpaw";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataDir {
    pub path: PathBuf,
    pub portable: bool,
    pub read_only: bool,
    existing: bool,
}

impl DataDir {
    pub fn load(&self) -> (AppConfig, Option<ConfigRecovery>) {
        AppConfig::load_from(&self.path, self.read_only, self.existing)
    }
}

fn with_path(path: &Path, e: io::Error) -> io::Error {
    io::Error::new(e.kind(), format!("{} — {e}", path.display()))
}

/// Existing settings take precedence even if read-only. Choose by writability only on first use.
pub fn resolve_data_dir(
    exe_dir: Option<&Path>,
    local_appdata: Option<&Path>,
) -> io::Result<DataDir> {
    let portable = exe_dir.map(|d| d.join("data").join("diskpaw"));
    let local = local_appdata.map(|d| d.join(APP_ID));
    for (dir, is_portable) in [(&portable, true), (&local, false)] {
        let Some(path) = dir else { continue };
        let target = path.join(AppConfig::FILE_NAME);
        if target.try_exists().map_err(|e| with_path(&target, e))? {
            let read_only = (is_portable && !path.parent().is_some_and(is_writable))
                || !is_writable(path)
                || fs::OpenOptions::new().write(true).open(&target).is_err();
            return Ok(DataDir {
                path: path.clone(),
                portable: is_portable,
                read_only,
                existing: true,
            });
        }
    }

    if let Some(path) = portable.filter(|p| p.parent().is_some_and(is_writable) && is_writable(p)) {
        return Ok(DataDir {
            path,
            portable: true,
            read_only: false,
            existing: false,
        });
    }
    let path = local.ok_or(io::ErrorKind::NotFound)?;
    fs::create_dir_all(&path).map_err(|e| with_path(&path, e))?;
    Ok(DataDir {
        path,
        portable: false,
        read_only: false,
        existing: false,
    })
}

/// Resolve the data directory from the current process environment.
pub fn current_data_dir() -> io::Result<DataDir> {
    let exe = std::env::current_exe()?;
    let local = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .ok_or(io::ErrorKind::NotFound)?;
    resolve_data_dir(exe.parent(), Some(&local))
}

/// Create the directory and write a probe. Only a real write reliably checks read-only flags and ACLs.
fn is_writable(dir: &Path) -> bool {
    if fs::create_dir_all(dir).is_err() {
        return false;
    }
    tempfile::NamedTempFile::new_in(dir).is_ok()
}

/// Write a `.tmp` file and replace via `rename`. On failure preserve the original and remove the temporary file.
pub fn write_atomic(
    path: &Path,
    write: impl FnOnce(&mut fs::File) -> io::Result<()>,
) -> io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = PathBuf::from(tmp);
    let result = fs::File::create(&tmp)
        .and_then(|mut f| {
            write(&mut f)?;
            f.sync_all()
        })
        .and_then(|()| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "serde_json::Value", rename_all = "camelCase")]
pub struct AppConfig {
    /// `error` / `warn` / `info` / `debug`
    pub log_level: String,
    /// Directory names excluded from searches
    pub exclude: Vec<String>,
    /// `allocated` / `logical`
    pub size_mode: String,
    pub sort: String,
    /// Startup indexing by lowercase drive root. Unlisted drives follow the default for their type.
    pub auto_index: BTreeMap<String, bool>,
    /// Keep the recovery pause across saves and restarts until the user confirms the rules.
    pub auto_index_paused: bool,
    /// UI language: `auto` follows the system, otherwise use a catalog code such as `zh` or `en`.
    pub language: String,
    pub theme: String,
}

// Settings span versions. Keep valid preferences even if one field or collection member is corrupt.
impl TryFrom<serde_json::Value> for AppConfig {
    type Error = &'static str;

    fn try_from(value: serde_json::Value) -> Result<Self, Self::Error> {
        let object = value.as_object().ok_or("expected a settings object")?;
        let mut cfg = Self::default();
        let string = |key: &str| object.get(key).and_then(|v| v.as_str());
        for (key, target, choices) in [
            ("theme", &mut cfg.theme, &["auto", "light", "dark"][..]),
            (
                "logLevel",
                &mut cfg.log_level,
                &["error", "warn", "info", "debug"],
            ),
            ("sizeMode", &mut cfg.size_mode, &["logical", "allocated"]),
            (
                "sort",
                &mut cfg.sort,
                &["relevance", "alloc", "logical", "mtime", "name"],
            ),
        ] {
            if let Some(valid) = string(key).filter(|v| choices.contains(v)) {
                valid.clone_into(target);
            }
        }
        if let Some(tag) = string("language").filter(|s| {
            !s.is_empty()
                && s.split('-').all(|p| {
                    !p.is_empty() && p.len() <= 8 && p.bytes().all(|b| b.is_ascii_alphanumeric())
                })
        }) {
            tag.clone_into(&mut cfg.language);
        }
        if let Some(paused) = object.get("autoIndexPaused") {
            cfg.auto_index_paused = paused.as_bool().unwrap_or(true);
        }
        if let Some(list) = value["exclude"].as_array() {
            cfg.exclude = list
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
        }
        if let Some(choices) = value["autoIndex"].as_object() {
            for (root, enabled) in choices {
                if let Some(enabled) = enabled.as_bool() {
                    cfg.auto_index.insert(root.to_lowercase(), enabled);
                }
            }
        }
        cfg.normalize();
        Ok(cfg)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigRecovery {
    pub path: PathBuf,
    pub read_only: bool,
    /// Disable saving for this session if backup fails to protect the only copy.
    pub backup: Option<String>,
}

fn backup_invalid(dir: &Path, bytes: &[u8]) -> io::Result<String> {
    for n in 1..=1000 {
        let name = format!("config.invalid-{n}.json.bak");
        let path = dir.join(&name);
        match fs::File::create_new(&path) {
            Ok(mut file) => {
                file.write_all(bytes)?;
                file.sync_all()?;
                return Ok(name);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                if fs::read(&path).is_ok_and(|saved| saved == bytes) {
                    return Ok(name);
                }
            }
            Err(e) => return Err(e),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            log_level: "info".into(),
            exclude: Vec::new(),
            size_mode: "allocated".into(),
            sort: "relevance".into(),
            auto_index: BTreeMap::new(),
            auto_index_paused: false,
            language: "auto".into(),
            theme: "auto".into(),
        }
    }
}

impl AppConfig {
    pub const FILE_NAME: &'static str = "config.json";

    #[cfg(test)]
    fn load(data_dir: &Path) -> (Self, Option<ConfigRecovery>) {
        Self::load_from(data_dir, false, false)
    }

    fn load_from(dir: &Path, read_only: bool, existing: bool) -> (Self, Option<ConfigRecovery>) {
        let path = dir.join(Self::FILE_NAME);
        let mut warning = ConfigRecovery {
            path,
            read_only,
            backup: None,
        };
        let bytes = match fs::read(&warning.path) {
            Ok(bytes) => bytes,
            Err(e) if !existing && e.kind() == io::ErrorKind::NotFound => {
                return (Self::default(), None)
            }
            Err(_) => return (Self::default(), Some(warning)),
        };
        // Allow omitted fields. Never silently default an explicit but unreadable indexing rule.
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
        let damaged = value.get("autoIndex").is_some_and(|v| {
            !v.as_object()
                .is_some_and(|m| m.values().all(serde_json::Value::is_boolean))
        }) || value.get("exclude").is_some_and(|v| {
            !v.as_array()
                .is_some_and(|a| a.iter().all(serde_json::Value::is_string))
        }) || value
            .get("autoIndexPaused")
            .is_some_and(|v| !v.is_boolean());
        let parsed = Self::try_from(value);
        let damaged = damaged || parsed.is_err();
        let mut cfg = parsed.unwrap_or_default();
        if read_only {
            return (cfg, Some(warning));
        }
        if damaged {
            cfg.auto_index_paused = true;
            warning.backup = backup_invalid(dir, &bytes).ok();
            return (cfg, Some(warning));
        }
        (cfg, None)
    }

    /// Trim exclusions and remove blanks and case-insensitive duplicates.
    pub fn normalize(&mut self) {
        let mut seen = HashSet::new();
        self.exclude.retain_mut(|name| {
            *name = name.trim().to_owned();
            !name.is_empty() && seen.insert(name.to_lowercase())
        });
    }

    /// Ordinary preference snapshots cannot change the pause, even for saves queued before confirmation.
    pub fn save_update(&mut self, dir: &Path, mut next: Self, resume: bool) -> io::Result<()> {
        next.auto_index_paused = self.auto_index_paused && !resume;
        next.normalize();
        next.save(dir)?;
        *self = next;
        Ok(())
    }

    pub fn save(&self, data_dir: &Path) -> io::Result<()> {
        // Temporary names are per process. Serialize saves within each process.
        static SAVING: Mutex<()> = Mutex::new(());
        let _guard = SAVING.lock().unwrap_or_else(|e| e.into_inner());
        let json = serde_json::to_vec_pretty(self)?;
        write_atomic(&data_dir.join(Self::FILE_NAME), |f| f.write_all(&json))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TempDir;

    #[test]
    fn regression_isolate_config_fields() {
        let t = TempDir::new("config-fields");
        fs::write(t.path().join(AppConfig::FILE_NAME),
            br#"{"language":null,"theme":42,"sizeMode":"legacy","sort":"bad","autoIndex":{"c:\\":false},"exclude":["keep"]}"#).unwrap();
        let (cfg, _) = AppConfig::load(t.path());
        assert_eq!(cfg.exclude, ["keep"]);
        assert_eq!(cfg.auto_index.get("c:\\"), Some(&false));
        assert_eq!(cfg.sort, "relevance");
        assert_eq!(cfg.size_mode, "allocated");
    }

    #[test]
    fn omitted_language_uses_system_language() {
        let old: AppConfig = serde_json::from_str(r#"{"autoIndex":{"x":false}}"#).unwrap();
        assert_eq!(old.language, "auto");
        assert_eq!(old.theme, "auto");
        assert!(!old.auto_index["x"]);
    }

    #[test]
    fn theme_accepts_known_values_and_isolates_invalid_settings() {
        for (value, expected) in [
            (r#""auto""#, "auto"),
            (r#""dark""#, "dark"),
            (r#""light""#, "light"),
            (r#""other""#, "auto"),
            ("null", "auto"),
            ("123", "auto"),
            ("{}", "auto"),
        ] {
            let cfg: AppConfig =
                serde_json::from_str(&format!(r#"{{"language":"zh","theme":{value}}}"#)).unwrap();
            assert_eq!(cfg.theme, expected);
            assert_eq!(cfg.language, "zh");
        }
    }

    #[test]
    fn first_save_round_trips_in_both_locations() {
        for portable in [true, false] {
            let t = tempfile::tempdir().unwrap();
            let exe = portable.then_some(t.path());
            let local = t.path().join("local");
            let resolve = || resolve_data_dir(exe, Some(&local)).unwrap();
            let data = resolve();
            assert_eq!(data.portable, portable);
            assert!(!data.existing && !data.read_only);
            let (mut cfg, warning) = data.load();
            assert_eq!(cfg, AppConfig::default());
            assert!(warning.is_none());
            cfg.auto_index.insert("c:\\".into(), false);
            cfg.language = "zh".into();
            cfg.save(&data.path).unwrap();
            let saved = fs::read(data.path.join("config.json")).unwrap();
            let reopened = resolve();
            assert_eq!(reopened.path, data.path);
            assert!(reopened.existing);
            assert_eq!(reopened.load(), (cfg, None));
            assert_eq!(fs::read(data.path.join("config.json")).unwrap(), saved);
        }
    }

    #[test]
    fn unreadable_or_corrupt_settings_do_not_switch_locations() {
        for portable in [true, false] {
            let t = tempfile::tempdir().unwrap();
            let exe = portable.then_some(t.path());
            let resolve = || resolve_data_dir(exe, Some(t.path())).unwrap();
            let path = resolve().path;
            let file = path.join("config.json");
            fs::create_dir(&file).unwrap();
            let data = resolve();
            assert_eq!(data.path, path);
            assert!(data.read_only && data.load().1.is_some());
            fs::remove_dir(&file).unwrap();
            fs::write(&file, b"{").unwrap();
            let data = resolve();
            let (cfg, warning) = data.load();
            assert_eq!(data.path, path);
            assert!(cfg.auto_index_paused);
            assert_eq!(
                fs::read(path.join(warning.unwrap().backup.unwrap())).unwrap(),
                b"{"
            );
            assert_eq!(fs::read(&file).unwrap(), b"{");
        }
    }

    #[test]
    fn prefers_portable_dir() {
        let t = TempDir::new("cfg-portable");
        let exe = t.path().join("app 中文");
        let local = t.path().join("local");
        let d = resolve_data_dir(Some(&exe), Some(&local)).unwrap();
        assert_eq!((d.path, d.portable), (exe.join("data/diskpaw"), true));
        assert!(!local.exists());
    }

    #[test]
    fn falls_back_when_exe_dir_unwritable() {
        let t = TempDir::new("cfg-fallback");
        // A file at exe_dir prevents creating data/.
        let exe = t.path().join("not-a-dir");
        fs::write(&exe, b"").unwrap();
        let local = t.path().join("local");
        let d = resolve_data_dir(Some(&exe), Some(&local)).unwrap();
        assert_eq!((d.path, d.portable), (local.join(APP_ID), false));
        assert!(resolve_data_dir(Some(&exe), Some(&exe)).is_err());
    }

    #[test]
    fn failed_atomic_write_keeps_old_file() {
        let t = TempDir::new("cfg-atomic");
        let target = t.path().join("config.json");
        fs::write(&target, b"old").unwrap();
        let err = write_atomic(&target, |f| {
            f.write_all(b"half")?;
            Err(io::Error::other("Simulated failure during write"))
        });
        assert!(err.is_err());
        assert_eq!(fs::read(&target).unwrap(), b"old");
        assert_eq!(fs::read_dir(t.path()).unwrap().count(), 1);
    }

    #[test]
    fn concurrent_saves_do_not_collide() {
        let t = TempDir::new("cfg-concurrent");
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    for _ in 0..20 {
                        AppConfig::default().save(t.path()).unwrap();
                    }
                });
            }
        });
    }

    #[test]
    fn exclude_list_is_trimmed_and_deduplicated() {
        let mut cfg = AppConfig {
            exclude: [" target ", "Target", "", ".git"]
                .map(String::from)
                .to_vec(),
            ..AppConfig::default()
        };
        cfg.normalize();
        assert_eq!(cfg.exclude, ["target", ".git"]);
    }

    #[test]
    fn save_load_round_trip_and_corrupt_file() {
        let t = TempDir::new("cfg-rt");
        assert_eq!(AppConfig::load(t.path()), (AppConfig::default(), None));
        let cfg = AppConfig {
            log_level: "debug".into(),
            ..AppConfig::default()
        };
        cfg.save(t.path()).unwrap();
        cfg.save(t.path()).unwrap(); // Replace an existing file.
        assert_eq!(AppConfig::load(t.path()), (cfg, None));
        fs::write(t.path().join(AppConfig::FILE_NAME), b"{").unwrap();
        let (loaded, warn) = AppConfig::load(t.path());
        assert_eq!(
            loaded,
            AppConfig {
                auto_index_paused: true,
                ..Default::default()
            }
        );
        let backup = warn.unwrap().backup.unwrap();
        assert_eq!(fs::read(t.path().join(&backup)).unwrap(), b"{");
        assert_eq!(fs::read(t.path().join(AppConfig::FILE_NAME)).unwrap(), b"{");
        fs::write(t.path().join(AppConfig::FILE_NAME), b"null").unwrap();
        let newer = AppConfig::load(t.path()).1.unwrap().backup.unwrap();
        assert_ne!(newer, backup);
        assert_eq!(fs::read(t.path().join(newer)).unwrap(), b"null");
        assert_eq!(fs::read(t.path().join(backup)).unwrap(), b"{");
    }
}
