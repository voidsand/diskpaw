//! Load isolated settings and pass actual serialized values to the frontend selector with mock volumes only.
use diskpaw::config::{resolve_data_dir, AppConfig, ConfigRecovery, APP_ID};
use std::{env, fs, path::Path, process::Command};

fn startup(root: &Path, expected: &[&str]) -> (AppConfig, Option<ConfigRecovery>) {
    let data = resolve_data_dir(Some(root), Some(&root.join("local"))).unwrap();
    let (cfg, warning) = data.load();
    let result = run_node(
        serde_json::json!([cfg, warning]),
        r#"
            import { startupTargets } from '../src/views/volumes.js';
            const [cfg, recovery] = JSON.parse(process.env.SETTINGS);
            const volumes = [{root:'C:\\', ready:true, autoIndex:true},
                             {root:'D:\\', ready:true, autoIndex:false}];
            console.log(JSON.stringify(startupTargets(volumes, cfg.autoIndex, recovery || cfg.autoIndexPaused)));
        "#,
    );
    let targets: Vec<String> = serde_json::from_slice(&result).unwrap();
    assert_eq!(targets, expected, "{cfg:?} {warning:?}");
    (cfg, warning)
}

#[test]
fn application_id_matches_tauri_and_fits_the_instance_window_class() {
    let config: serde_json::Value =
        serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
    assert_eq!(config["identifier"], APP_ID);
    assert_eq!(APP_ID, "io.github.voidsand.diskpaw");
    assert!(format!("{APP_ID}-sic").encode_utf16().count() < 256);
}

#[test]
fn first_run_missing_fields_and_valid_preferences() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    assert!(startup(root, &["C:\\"]).1.is_none());
    let file = root.join("data/diskpaw/config.json");
    fs::write(&file, r#"{"language":"en"}"#).unwrap();
    assert!(startup(root, &["C:\\"]).1.is_none());
    fs::write(file, r#"{"autoIndex":{"c:\\":false,"d:\\":true}}"#).unwrap();
    assert!(startup(root, &["D:\\"]).1.is_none());
}

#[test]
fn ordinary_settings_survive_portable_becoming_writable() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let local = root.join("local").join(APP_ID);
    fs::create_dir_all(&local).unwrap();
    fs::write(
        local.join("config.json"),
        r#"{"language":"en","autoIndex":{"c:\\":false}}"#,
    )
    .unwrap();
    let blocker = root.join("data");
    fs::write(&blocker, "").unwrap();
    assert_eq!(startup(root, &[]).0.language, "en");
    fs::remove_file(blocker).unwrap();
    assert_eq!(startup(root, &[]).0.language, "en");
    assert!(root.join("local").join(APP_ID).join("config.json").exists());
}

#[test]
fn portable_wins_without_mixing_or_overwriting() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let local = root.join("local").join(APP_ID);
    let portable = root.join("data/diskpaw");
    fs::create_dir_all(&local).unwrap();
    fs::create_dir_all(&portable).unwrap();
    let ordinary = r#"{"language":"zh","autoIndex":{"d:\\":true}}"#;
    let initial = r#"{"theme":"dark","autoIndex":{"c:\\":false}}"#;
    fs::write(local.join("config.json"), ordinary).unwrap();
    fs::write(portable.join("config.json"), initial).unwrap();
    let (cfg, warning) = startup(root, &[]);
    assert!(warning.is_none());
    assert_eq!(cfg.language, "auto");
    assert_eq!(cfg.theme, "dark");
    assert_eq!(
        fs::read_to_string(portable.join("config.json")).unwrap(),
        initial
    );
    let current = portable.join("config.json");
    fs::write(&current, r#"{"language":"en","autoIndex":{"c:\\":false}}"#).unwrap();
    let (cfg, _) = startup(root, &[]);
    assert_eq!(cfg.language, "en");
    assert_eq!(cfg.theme, "auto");
    assert_eq!(
        fs::read_to_string(local.join("config.json")).unwrap(),
        ordinary
    );
    assert!(fs::read_to_string(current).unwrap().contains("en"));
}

#[test]
fn only_repairing_current_file_resumes_startup() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let file = root.join("data/diskpaw/config.json");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, "{").unwrap();
    let (_, warning) = startup(root, &[]);
    assert_eq!(warning.unwrap().path, file);
    let local = root.join("local").join(APP_ID);
    fs::create_dir_all(&local).unwrap();
    fs::write(local.join("config.json"), "{}").unwrap();
    assert!(startup(root, &[]).1.is_some());
    fs::write(file, "{}").unwrap();
    assert!(startup(root, &["C:\\"]).1.is_none());
}

fn readonly_portable(folder: &str) {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let dir = root.join(folder);
    let settings = root.join("data/diskpaw");
    fs::create_dir_all(&settings).unwrap();
    let file = settings.join("config.json");
    let cfg = AppConfig {
        theme: "dark".into(),
        language: "en".into(),
        auto_index: ('a'..='z').map(|c| (format!("{c}:\\"), false)).collect(),
        ..Default::default()
    };
    fs::write(&file, serde_json::to_vec(&cfg).unwrap()).unwrap();
    // Deny file creation only in the temporary data directory without inheritance. Restore permissions even on assertion failure.
    let acl = |args: &[&str]| {
        let tool = Path::new(&env::var_os("SystemRoot").unwrap()).join("System32/icacls.exe");
        assert!(Command::new(tool)
            .arg(&dir)
            .args(args)
            .output()
            .unwrap()
            .status
            .success());
    };
    acl(&["/deny", "*S-1-1-0:(WD)"]);
    let result = std::panic::catch_unwind(|| {
        assert!(tempfile::NamedTempFile::new_in(&dir).is_err());
        let (loaded, warning) = startup(root, &[]);
        assert_eq!(loaded, cfg);
        let warning = warning.unwrap();
        assert_eq!(warning.path, file);
        assert!(warning.read_only && warning.backup.is_none());
        assert!(!root.join("local").exists());
    });
    acl(&["/remove:d", "*S-1-1-0"]);
    tempfile::NamedTempFile::new_in(&dir).unwrap();
    result.unwrap();
    let (loaded, warning) = startup(root, &[]);
    assert_eq!(loaded, cfg);
    assert!(!loaded.auto_index_paused && warning.is_none());
}

#[test]
fn readonly_portable_parent() {
    readonly_portable("data");
}
#[test]
fn readonly_portable_settings() {
    readonly_portable("data/diskpaw");
}

fn damaged(fields: &str) -> AppConfig {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("data/diskpaw");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("config.json"),
        format!(r#"{{"language":"en","theme":"dark",{fields}}}"#),
    )
    .unwrap();
    let (cfg, warning) = startup(t.path(), &[]);
    assert_eq!(cfg.language, "en");
    assert_eq!(cfg.theme, "dark");
    let warning = warning.unwrap();
    assert_eq!(warning.path, dir.join("config.json"));
    let backup = dir.join(warning.backup.unwrap());
    assert_eq!(
        fs::read(backup).unwrap(),
        fs::read(dir.join("config.json")).unwrap()
    );
    cfg
}

#[test]
fn invalid_pause_flag_is_protected() {
    assert!(damaged(r#""autoIndexPaused":"false""#).auto_index_paused);
}

#[test]
fn failed_confirmation_keeps_pause() {
    let t = tempfile::tempdir().unwrap();
    let mut cfg = AppConfig {
        auto_index_paused: true,
        ..Default::default()
    };
    assert!(cfg
        .save_update(&t.path().join("missing"), cfg.clone(), true)
        .is_err());
    assert!(cfg.auto_index_paused);
}

#[test]
fn bad_map() {
    damaged(r#""autoIndex":[]"#);
}
#[test]
fn bad_bool() {
    let cfg = damaged(r#""autoIndex":{"c:\\":"false","d:\\":true}"#);
    assert!(cfg.auto_index["d:\\"]);
}
#[test]
fn bad_exclude() {
    damaged(r#""exclude":null"#);
}
#[test]
fn bad_exclude_member() {
    assert_eq!(damaged(r#""exclude":["keep",42]"#).exclude, ["keep"]);
}

fn run_node(input: serde_json::Value, script: &str) -> Vec<u8> {
    let node = env::split_paths(&env::var_os("PATH").unwrap())
        .map(|dir| dir.join("node.exe"))
        .find(|p| p.is_absolute() && p.is_file())
        .unwrap();
    let result = Command::new(node)
        .args(["--input-type=module", "-e", script])
        .env("SETTINGS", input.to_string())
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    result.stdout
}

#[test]
fn saves_after_recovery_stay_paused_until_confirmation() {
    for damaged in [
        "{",
        r#"{"autoIndex":{"c:\\":"false"}}"#,
        r#"{"autoIndex":[]}"#,
        r#"{"exclude":["keep",42]}"#,
        r#"{"autoIndexPaused":null}"#,
    ] {
        for patch in [
            r#"{"language":"en"}"#,
            r#"{"theme":"dark"}"#,
            r#"{"sort":"name"}"#,
            r#"{"sizeMode":"logical"}"#,
            r#"{"autoIndex":{"d:\\":true}}"#,
        ] {
            let t = tempfile::tempdir().unwrap();
            let dir = t.path().join("data/diskpaw");
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("config.json"), damaged).unwrap();
            let (mut cfg, _) = startup(t.path(), &[]);
            assert!(cfg.auto_index_paused);
            let snapshot = run_node(
                serde_json::json!([cfg, patch]),
                r#"
                import {state, saveConfig} from '../src/state.js';
                import {api} from '../src/ipc.js';
                const [config, patch] = JSON.parse(process.env.SETTINGS);
                state.config = config;
                api.configSave = async next => console.log(JSON.stringify(next));
                await saveConfig(JSON.parse(patch));
            "#,
            );
            let next: AppConfig = serde_json::from_slice(&snapshot).unwrap();
            assert!(next.auto_index_paused);
            cfg.save_update(&dir, next, false).unwrap();
            let (mut reloaded, warning) = startup(t.path(), &[]);
            assert!(warning.is_none());
            assert_eq!(reloaded, cfg);
            // Simulate disabling C and enabling D after review. Only confirmation, not toggling, resumes indexing.
            let mut choices = reloaded.clone();
            choices.auto_index = [("c:\\".into(), false), ("d:\\".into(), true)].into();
            choices.auto_index_paused = false; // Ordinary snapshot with a stale or missing pause field
            reloaded.save_update(&dir, choices, false).unwrap();
            assert!(reloaded.auto_index_paused);
            reloaded.save_update(&dir, reloaded.clone(), true).unwrap();
            assert!(!startup(t.path(), &["D:\\"]).0.auto_index_paused);
        }
    }
}
