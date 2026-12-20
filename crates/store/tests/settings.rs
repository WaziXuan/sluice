//! Behaviour of settings.json: defaults, clamping, versions and damaged files.

use std::fs;
use std::path::Path;

use sluice_core::{CaptureMode, ErrorKind, ProxySetting, Settings};
use sluice_store::Store;
use tempfile::TempDir;

fn write_settings(dir: &Path, text: &str) {
    fs::write(dir.join("settings.json"), text).unwrap();
}

#[test]
fn defaults_when_file_is_missing() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().to_path_buf()).unwrap();

    let settings = store.load_settings().unwrap();
    assert!(!settings.download_dir.as_os_str().is_empty());
    assert!(settings.download_dir.is_absolute());
    assert_eq!(settings.connections, 16);
    assert_eq!(settings.max_active, 3);
    assert_eq!(settings.speed_limit, 0);
    assert_eq!(settings.capture, CaptureMode::Ask);
    assert!(settings.remux_mp4);
    assert!(settings.notify_done);
    // Loading defaults must not create the file.
    assert!(!dir.path().join("settings.json").exists());
}

#[test]
fn missing_fields_use_defaults_and_empty_dir_is_resolved() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().to_path_buf()).unwrap();

    write_settings(dir.path(), r#"{"version":1,"settings":{"connections":4}}"#);
    let settings = store.load_settings().unwrap();
    assert_eq!(settings.connections, 4);
    assert_eq!(settings.max_active, 3);
    assert!(settings.remux_mp4);
    assert_eq!(settings.capture, CaptureMode::Ask);
    assert!(!settings.download_dir.as_os_str().is_empty());
    assert!(settings.download_dir.is_absolute());

    // Empty download_dir in the file resolves to the system Downloads folder.
    write_settings(
        dir.path(),
        r#"{"version":1,"settings":{"download_dir":"","connections":2,"max_active":1}}"#,
    );
    let settings = store.load_settings().unwrap();
    assert!(settings.download_dir.is_absolute());
    assert!(settings.download_dir.ends_with("Downloads"));
    assert_eq!(settings.connections, 2);
    assert_eq!(settings.max_active, 1);

    // A document without the settings member is all defaults.
    write_settings(dir.path(), r#"{"version":1}"#);
    let settings = store.load_settings().unwrap();
    assert_eq!(settings.connections, 16);
    assert!(settings.download_dir.is_absolute());
}

#[test]
fn round_trip_and_clamping() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().to_path_buf()).unwrap();

    let settings = Settings {
        download_dir: std::path::PathBuf::from("D:/SluiceDownloads"),
        connections: 12,
        max_active: 4,
        speed_limit: 2048,
        capture: CaptureMode::Direct,
        capture_min_bytes: 4096,
        capture_skip_ext: vec!["exe".to_string(), "msi".to_string()],
        remux_mp4: false,
        notify_done: false,
        language: "en".to_string(),
        ..Settings::default()
    };
    store.save_settings(&settings).unwrap();
    assert_eq!(store.load_settings().unwrap(), settings);

    // Out-of-range values are clamped on save and on load.
    let mut wild = settings.clone();
    wild.connections = 200;
    wild.max_active = 99;
    store.save_settings(&wild).unwrap();
    let loaded = store.load_settings().unwrap();
    assert_eq!(loaded.connections, 32);
    assert_eq!(loaded.max_active, 16);

    let mut zero = settings.clone();
    zero.connections = 0;
    zero.max_active = 0;
    store.save_settings(&zero).unwrap();
    let loaded = store.load_settings().unwrap();
    assert_eq!(loaded.connections, 1);
    assert_eq!(loaded.max_active, 1);

    // Hand-edited out-of-range values are clamped on load too.
    write_settings(
        dir.path(),
        r#"{"version":1,"settings":{"connections":200,"max_active":0,"download_dir":"D:/dl"}}"#,
    );
    let loaded = store.load_settings().unwrap();
    assert_eq!(loaded.connections, 32);
    assert_eq!(loaded.max_active, 1);
    assert_eq!(loaded.download_dir, std::path::PathBuf::from("D:/dl"));
}

#[test]
fn future_version_settings_are_left_untouched() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().to_path_buf()).unwrap();
    let future = br#"{"version":99,"settings":{"connections":5,"future":true}}"#.to_vec();
    fs::write(dir.path().join("settings.json"), &future).unwrap();

    let settings = store.load_settings().unwrap();
    assert_eq!(settings.connections, 16);
    assert_eq!(fs::read(dir.path().join("settings.json")).unwrap(), future);

    let err = store.save_settings(&settings).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Internal);
    assert_eq!(fs::read(dir.path().join("settings.json")).unwrap(), future);
    assert!(!dir.path().join("settings.json.bad").exists());
}

#[test]
fn damaged_settings_are_moved_to_bad_and_defaults_returned() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().to_path_buf()).unwrap();
    fs::write(dir.path().join("settings.json"), b"{\"version\":1,\"sett").unwrap();

    let settings = store.load_settings().unwrap();
    assert_eq!(settings.connections, 16);
    assert!(!dir.path().join("settings.json").exists());
    assert_eq!(
        fs::read(dir.path().join("settings.json.bad")).unwrap(),
        b"{\"version\":1,\"sett"
    );

    // A second damaged file does not overwrite the first quarantine.
    fs::write(dir.path().join("settings.json"), b"garbage").unwrap();
    let _ = store.load_settings().unwrap();
    assert_eq!(
        fs::read(dir.path().join("settings.json.bad")).unwrap(),
        b"{\"version\":1,\"sett"
    );
    assert_eq!(
        fs::read(dir.path().join("settings.json.bad.1")).unwrap(),
        b"garbage"
    );

    // Save works again after the damaged file was moved aside.
    store.save_settings(&Settings::default()).unwrap();
    assert!(dir.path().join("settings.json").is_file());
}

#[test]
fn a_proxy_password_is_not_written_in_plain_text() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path().to_path_buf()).unwrap();
    for (url, plain) in [
        ("http://me:hunter2@127.0.0.1:8080", false),
        ("http://127.0.0.1:8080", true),
    ] {
        let settings = Settings {
            download_dir: "D:/dl".into(),
            proxy: ProxySetting::Manual { url: url.into() },
            ..Settings::default()
        };
        store.save_settings(&settings).unwrap();
        let text = fs::read_to_string(dir.path().join("settings.json")).unwrap();
        assert!(!text.contains("hunter2"));
        assert_eq!(text.contains(url), plain);
        assert_eq!(store.load_settings().unwrap(), settings);
    }
    // Encrypted by somebody else: everything but the address still loads.
    write_settings(
        dir.path(),
        r#"{"version":1,"settings":{"connections":7,"proxy":{"mode":"manual","url_enc":"00ff"}}}"#,
    );
    let settings = store.load_settings().unwrap();
    assert_eq!(settings.connections, 7);
    assert_eq!(settings.proxy, ProxySetting::None);
}
