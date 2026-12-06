mod common;

use std::fs;

use common::TempDir;
use domain::database::DatabaseService;
use domain::models::{
    BackdropMode, ClipboardItem, ItemType, MonitorStrategy, ThemeKind, WindowMode,
};
use domain::settings::{self, SettingsManager};

fn write_settings(dir: &std::path::Path, body: &str) {
    fs::create_dir_all(dir).expect("create settings dir");
    fs::write(dir.join("settings.json"), body).expect("write settings");
}

fn data_dir(root: &std::path::Path) -> std::path::PathBuf {
    settings::get_portable_data_dir(root)
}

#[test]
fn loads_v39_partial_and_coerces_unknown_enums() {
    let dir = TempDir::new("v39");
    let storage = dir.join("store");
    let body = format!(
        r#"{{
            "ThemeMode": "light",
            "WindowMode": "Sideways",
            "BackdropMaterial": "mica",
            "MonitorStrategy": "Primary",
            "Language": "en-US",
            "StorageDirectory": "{}",
            "WindowOpacity": 0.0,
            "LegacyOnlyField": 123
        }}"#,
        storage.to_string_lossy().replace('\\', "\\\\")
    );
    write_settings(&dir, &body);

    let manager = SettingsManager::load_with_root(dir.to_path_buf());
    assert_eq!(manager.settings.theme_mode, ThemeKind::Light);
    assert_eq!(manager.settings.window_mode, WindowMode::Sidebar);
    assert_eq!(manager.settings.backdrop_material, BackdropMode::Mica);
    assert_eq!(
        manager.settings.monitor_strategy,
        MonitorStrategy::PrimaryOnly
    );
    assert_eq!(manager.settings.language, "en-US");
    assert!(manager.settings.window_opacity >= 0.15);
    assert!(!manager.settings.follow_app_directory);
    assert_eq!(
        manager.settings.storage_directory,
        storage.to_string_lossy()
    );
    assert!(!manager.report.recovered_from_corrupt);
}

#[test]
fn roundtrips_full_v41_settings() {
    let dir = TempDir::new("v41");
    let mut manager = SettingsManager::load_with_root(dir.to_path_buf());
    manager.settings.theme_mode = ThemeKind::Ocean;
    manager.settings.window_mode = WindowMode::Centered;
    manager.settings.backdrop_material = BackdropMode::Acrylic;
    manager.settings.monitor_strategy = MonitorStrategy::PrimaryOnly;
    manager.settings.auto_mask_sensitive_data = false;
    manager.settings.window_opacity = 0.5;
    manager.save().expect("save");

    let reloaded = SettingsManager::load_with_root(dir.to_path_buf());
    assert_eq!(reloaded.settings.theme_mode, ThemeKind::Ocean);
    assert_eq!(reloaded.settings.window_mode, WindowMode::Centered);
    assert_eq!(reloaded.settings.backdrop_material, BackdropMode::Acrylic);
    assert_eq!(
        reloaded.settings.monitor_strategy,
        MonitorStrategy::PrimaryOnly
    );
    assert!(!reloaded.settings.auto_mask_sensitive_data);
    assert!((reloaded.settings.window_opacity - 0.5).abs() < 1e-9);
}

#[test]
fn corrupt_config_is_backed_up_and_reported() {
    let dir = TempDir::new("corrupt");
    let data = data_dir(&dir);
    let corrupt = b"{ this is definitely not json";
    write_settings(&data, "{ this is definitely not json");

    let manager = SettingsManager::load_with_root(dir.to_path_buf());
    assert!(manager.report.recovered_from_corrupt);
    let backup = manager
        .report
        .corrupt_backup
        .clone()
        .expect("backup path recorded");
    assert!(backup.exists(), "corrupt backup must exist");
    assert_eq!(fs::read(&backup).expect("read backup"), corrupt);
    assert_eq!(manager.settings.theme_mode, ThemeKind::Dark);
}

#[test]
fn save_is_atomic_and_leaves_no_temp_files() {
    let dir = TempDir::new("atomic");
    let data = data_dir(&dir);
    let manager = SettingsManager::load_with_root(dir.to_path_buf());
    manager.save().expect("save");

    let mut temp_files = Vec::new();
    for entry in fs::read_dir(&data).expect("read dir").flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.contains(".tmp.") {
            temp_files.push(name);
        }
    }
    assert!(temp_files.is_empty(), "no temp files left: {temp_files:?}");

    let saved = fs::read_to_string(data.join("settings.json")).expect("read saved");
    assert!(saved.contains("\"ThemeMode\""));
    assert!(saved.contains("\"MonitorStrategy\""));
}

#[test]
fn wal_safe_storage_migration_copies_committed_rows() {
    let dir = TempDir::new("migrate");
    let old = dir.join("old");
    fs::create_dir_all(&old).expect("old dir");
    let db = DatabaseService::open(&old).expect("open old db");
    let mut item = ClipboardItem {
        item_type: ItemType::Text,
        content: "migrated payload".to_string(),
        summary: "migrated".to_string(),
        ..Default::default()
    };
    db.insert_item(&mut item).expect("insert");

    let new = dir.join("new");
    settings::migrate_storage_directory(&old, &new, Some(&db)).expect("migrate");
    drop(db);

    let reopened = DatabaseService::open(&new).expect("open migrated db");
    let items = reopened.get_recent_items("", "all", 50).expect("query");
    assert!(items.iter().any(|row| row.content == "migrated payload"));
}

#[test]
fn settings_search_order_prefers_portable_data_then_root_then_local_appdata() {
    let app_root = TempDir::new("legacy_app");
    let local_app = TempDir::new("legacy_local");

    let clipvertex_dir = local_app.join("ClipVertex");
    fs::create_dir_all(&clipvertex_dir).expect("clipvertex");
    write_settings(
        &clipvertex_dir,
        r#"{"Language":"en-US","MaxHistoryCount":111}"#,
    );

    // 1. Falls back to %LOCALAPPDATA%\ClipVertex\settings.json when portable dirs have none.
    let mgr = SettingsManager::load_with_local_data(
        app_root.to_path_buf(),
        local_app.to_path_buf(),
        false,
    );
    assert!(mgr.report.loaded_from_legacy);
    assert_eq!(mgr.settings.language, "en-US");
    assert_eq!(mgr.settings.max_history_count, 111);

    // 2. App root settings.json takes priority over %LOCALAPPDATA%\ClipVertex.
    write_settings(&app_root, r#"{"MaxHistoryCount":222}"#);
    let mgr2 = SettingsManager::load_with_local_data(
        app_root.to_path_buf(),
        local_app.to_path_buf(),
        false,
    );
    assert!(mgr2.report.loaded_from_legacy);
    assert_eq!(mgr2.settings.max_history_count, 222);

    // 3. Portable data/settings.json takes highest priority.
    write_settings(&data_dir(&app_root), r#"{"MaxHistoryCount":333}"#);
    let mgr3 = SettingsManager::load_with_local_data(
        app_root.to_path_buf(),
        local_app.to_path_buf(),
        false,
    );
    assert!(!mgr3.report.loaded_from_legacy);
    assert_eq!(mgr3.settings.max_history_count, 333);
}

#[test]
fn portable_move_updates_storage_and_relocates_wallpaper() {
    let dir = TempDir::new("portable_move");
    let data = data_dir(&dir);
    let local_app = TempDir::new("portable_local");
    // Create a DB at the new portable data directory and a wallpaper under data/Wallpapers/.
    {
        let _db = DatabaseService::open(&data).expect("db at new data dir");
    }
    let wallpapers = data.join("Wallpapers");
    fs::create_dir_all(&wallpapers).expect("wallpapers dir");
    let moved_wp = wallpapers.join("bg.png");
    fs::write(&moved_wp, b"png").expect("write wallpaper");

    let old_path = "Z:\\OldPortable\\ClipVertex";
    let old_wp = "Z:\\OldPortable\\ClipVertex\\Wallpapers\\bg.png";
    let body = format!(
        r#"{{
            "StorageDirectory": "{}",
            "CustomBackgroundImagePath": "{}"
        }}"#,
        old_path.replace('\\', "\\\\"),
        old_wp.replace('\\', "\\\\"),
    );
    write_settings(&data, &body);

    let mgr =
        SettingsManager::load_with_local_data(dir.to_path_buf(), local_app.to_path_buf(), false);
    assert!(mgr.settings.follow_app_directory);
    assert_eq!(mgr.settings.storage_directory, data.to_string_lossy());
    assert_eq!(
        mgr.settings.custom_background_image_path,
        moved_wp.to_string_lossy()
    );
}

#[test]
fn no_save_and_unique_corrupt_backups_work() {
    let dir = TempDir::new("nosave");
    let data = data_dir(&dir);
    let corrupt = b"{ broken json";
    write_settings(&data, "{ broken json");

    let first = SettingsManager::load_with_root_no_save(dir.to_path_buf());
    assert!(first.report.recovered_from_corrupt);
    let bak1 = first.report.corrupt_backup.clone().expect("bak1");
    assert_eq!(fs::read(data.join("settings.json")).expect("read"), corrupt);

    // Calling load_with_root immediately afterwards must still see corrupt JSON
    // and produce a distinct backup path in the same second.
    let second = SettingsManager::load_with_root(dir.to_path_buf());
    assert!(second.report.recovered_from_corrupt);
    let bak2 = second.report.corrupt_backup.clone().expect("bak2");
    assert_ne!(bak1, bak2);
    assert!(bak1.exists());
    assert!(bak2.exists());
}

#[test]
fn sanitize_strips_null_values_and_save_falls_back_on_permission_denied() {
    let dir = TempDir::new("nulls");
    let data = data_dir(&dir);
    let local_app = TempDir::new("nulls_local");
    let body = r#"{
        "Language": null,
        "FollowAppDirectory": null,
        "LanPeerPin": null,
        "ThemeMode": "Ocean",
        "CustomActions": [
            { "Name": "Tool", "Icon": null, "CommandOrPath": "calc" }
        ]
    }"#;
    write_settings(&data, body);

    let mgr =
        SettingsManager::load_with_local_data(dir.to_path_buf(), local_app.to_path_buf(), false);
    assert!(!mgr.report.recovered_from_corrupt);
    assert_eq!(mgr.settings.language, "zh-CN");
    assert_eq!(mgr.settings.theme_mode, ThemeKind::Ocean);
    assert_eq!(mgr.settings.custom_actions.len(), 1);
    assert_eq!(mgr.settings.custom_actions[0].icon, "");

    // Replace data/settings.json with a directory so portable rename hits PermissionDenied.
    fs::remove_file(data.join("settings.json")).expect("remove file");
    fs::create_dir_all(data.join("settings.json")).expect("dir blocks file rename");
    mgr.save_with_local_data(&local_app)
        .expect("save should fall back to local app data");
    assert!(local_app.join("ClipVertex").join("settings.json").is_file());
    assert!(data.join("settings.json").is_dir());
}

#[test]
fn migrate_storage_directory_handles_clipboard_wal_and_ignores_shm() {
    let dir = TempDir::new("wal_rules");
    let old = dir.join("old");
    let new1 = dir.join("new1");
    let new2 = dir.join("new2");
    fs::create_dir_all(&old).expect("old");
    fs::create_dir_all(&new2).expect("new2");

    fs::write(old.join("clipboard.db"), b"cb-db").expect("db");
    fs::write(old.join("clipboard.db-wal"), b"cb-wal").expect("wal");
    fs::write(old.join("clipboard.db-shm"), b"cb-shm").expect("cb-shm");

    settings::migrate_storage_directory(&old, &new1, None).expect("migrate new1");
    assert!(new1.join("clipboard.db").is_file());
    assert!(new1.join("clipboard.db-wal").is_file());
    assert!(!new1.join("clipboard.db-shm").exists());

    // Existing destination clipboard.db / clipboard.db-wal must not be overwritten.
    fs::write(new2.join("clipboard.db"), b"existing").expect("existing clipboard.db");
    fs::write(new2.join("clipboard.db-wal"), b"existing-wal").expect("existing wal");
    settings::migrate_storage_directory(&old, &new2, None).expect("migrate new2");
    assert_eq!(
        fs::read(new2.join("clipboard.db")).expect("read db"),
        b"existing"
    );
    assert_eq!(
        fs::read(new2.join("clipboard.db-wal")).expect("read wal"),
        b"existing-wal"
    );
}

#[test]
fn set_follow_app_directory_with_db_migrates_and_checkpoints() {
    let app_root = TempDir::new("follow_app");
    let local_app = TempDir::new("follow_local");
    let custom_dir = TempDir::new("follow_custom");
    let mut mgr = SettingsManager::load_with_local_data(
        app_root.to_path_buf(),
        local_app.to_path_buf(),
        true,
    );
    mgr.settings.follow_app_directory = false;
    mgr.settings.storage_directory = custom_dir.to_string_lossy().into_owned();
    mgr.save().expect("save custom");

    let db = DatabaseService::open(&custom_dir).expect("open custom db");
    let mut item = ClipboardItem {
        item_type: ItemType::Text,
        content: "checkpointed follow payload".to_string(),
        summary: "follow".to_string(),
        ..Default::default()
    };
    db.insert_item(&mut item).expect("insert");

    let migrated = mgr
        .set_follow_app_directory_with_db(true, true, Some(&db))
        .expect("follow app dir");
    assert!(migrated);
    let expected_data = data_dir(&app_root);
    assert_eq!(mgr.storage_dir(), expected_data);
    drop(db);

    let reopened = DatabaseService::open(&expected_data).expect("open data db");
    let items = reopened.get_recent_items("", "all", 50).expect("query");
    assert!(items
        .iter()
        .any(|i| i.content == "checkpointed follow payload"));
}

#[test]
fn migrates_legacy_root_data_into_portable_data_subdir() {
    let app_root = TempDir::new("legacy_root_data");
    let local_app = TempDir::new("legacy_root_local");

    {
        let db = DatabaseService::open(&app_root).expect("open root db");
        let mut item = ClipboardItem {
            item_type: ItemType::Text,
            content: "legacy root clipboard item".to_string(),
            summary: "legacy".to_string(),
            ..Default::default()
        };
        db.insert_item(&mut item).expect("insert");
    }
    let root_body = format!(
        r#"{{"StorageDirectory":"{}","ThemeMode":"Aurora"}}"#,
        app_root.to_string_lossy().replace('\\', "\\\\")
    );
    write_settings(&app_root, &root_body);

    let mgr = SettingsManager::load_with_local_data(
        app_root.to_path_buf(),
        local_app.to_path_buf(),
        true,
    );
    let expected_data = data_dir(&app_root);
    assert!(mgr.report.loaded_from_legacy);
    assert!(mgr.report.migrated_storage);
    assert!(mgr.settings.follow_app_directory);
    assert_eq!(mgr.settings.theme_mode, ThemeKind::Aurora);
    assert_eq!(mgr.storage_dir(), expected_data);
    assert!(expected_data.join("settings.json").is_file());

    let reopened = DatabaseService::open(&expected_data).expect("open data db");
    let items = reopened.get_recent_items("", "all", 50).expect("query");
    assert!(items
        .iter()
        .any(|i| i.content == "legacy root clipboard item"));
}

#[test]
fn v02_settings_fields_default_for_legacy_and_persist_across_reload() {
    let dir = TempDir::new("v02_settings");
    let data = data_dir(&dir);

    // 1. Legacy settings without v0.2 fields must receive proper defaults.
    write_settings(&data, r#"{"ThemeMode":"Dark","MaxHistoryCount":500}"#);
    let mut mgr = SettingsManager::load_with_root(dir.to_path_buf());
    assert!(!mgr.settings.hide_tray_and_taskbar);
    assert_eq!(mgr.settings.history_retention_days, 180);
    assert!(mgr.settings.auto_check_update);
    assert_eq!(mgr.settings.last_update_check_ts, 0);

    // 2. Mutating and saving persists all v0.2 fields.
    mgr.settings.hide_tray_and_taskbar = true;
    mgr.settings.history_retention_days = 30;
    mgr.settings.auto_check_update = false;
    mgr.settings.last_update_check_ts = 1_765_000_000;
    mgr.save().expect("save v0.2 settings");

    let saved = fs::read_to_string(data.join("settings.json")).expect("read saved");
    assert!(saved.contains("\"HideTrayAndTaskbar\": true"));
    assert!(saved.contains("\"HistoryRetentionDays\": 30"));
    assert!(saved.contains("\"AutoCheckUpdate\": false"));
    assert!(saved.contains("\"LastUpdateCheckTs\": 1765000000"));

    let reloaded = SettingsManager::load_with_root(dir.to_path_buf());
    assert!(reloaded.settings.hide_tray_and_taskbar);
    assert_eq!(reloaded.settings.history_retention_days, 30);
    assert!(!reloaded.settings.auto_check_update);
    assert_eq!(reloaded.settings.last_update_check_ts, 1_765_000_000);
}

#[test]
fn save_with_secret_protector_encrypts_on_disk_without_mutating_memory() {
    let dir = TempDir::new("secret_protector");
    let data = data_dir(&dir);
    let mut mgr = SettingsManager::load_with_root(dir.to_path_buf());
    mgr.settings.lan_peer_pin = "ClipVertex-Secret-99".to_string();

    mgr.save_with_secret_protector(|plain| format!("dpapi-mock:{plain}"))
        .expect("save with secret protector");

    assert_eq!(
        mgr.settings.lan_peer_pin, "ClipVertex-Secret-99",
        "in-memory plaintext pin must remain untouched"
    );

    let saved = fs::read_to_string(data.join("settings.json")).expect("read saved");
    assert!(saved.contains("\"LanPeerPin\": \"dpapi-mock:ClipVertex-Secret-99\""));
    assert!(!saved.contains("\"LanPeerPin\": \"ClipVertex-Secret-99\""));

    let custom_target = dir.join("custom_settings.json");
    mgr.save_to_with_secret_protector(&custom_target, |plain| format!("enc2:{plain}"))
        .expect("save_to with secret protector");
    assert_eq!(mgr.settings.lan_peer_pin, "ClipVertex-Secret-99");
    let saved_custom = fs::read_to_string(&custom_target).expect("read custom");
    assert!(saved_custom.contains("\"LanPeerPin\": \"enc2:ClipVertex-Secret-99\""));
}

#[test]
fn fallible_protector_preserves_existing_settings_on_error_and_protects_dir_updates() {
    let dir = TempDir::new("fallible_protector");
    let data = data_dir(&dir);
    let mut mgr = SettingsManager::load_with_root(dir.to_path_buf());
    mgr.settings.lan_peer_pin = "ClipVertex-Secret-99".to_string();
    mgr.try_save_with_secret_protector(|plain| Ok(format!("dpapi-mock:{plain}")))
        .expect("initial protected save");

    let err = mgr
        .try_save_with_secret_protector(|_| {
            Err(domain::error::CoreError::Crypto("dpapi down".into()))
        })
        .unwrap_err();
    assert!(err.to_string().contains("dpapi down"));

    let on_disk = fs::read_to_string(data.join("settings.json")).expect("read existing");
    assert!(
        on_disk.contains("\"LanPeerPin\": \"dpapi-mock:ClipVertex-Secret-99\""),
        "failed protector must not overwrite or zero out stored PIN"
    );

    let new_dir = dir.join("custom_storage");
    let db = DatabaseService::open(&data).expect("open db");
    let moved = mgr
        .update_storage_directory_with_db_and_protector(
            &new_dir.to_string_lossy(),
            true,
            Some(&db),
            |plain| Ok(format!("dpapi-mock:{plain}")),
        )
        .expect("update storage dir with protector");
    assert!(moved);
    let after_move = fs::read_to_string(data.join("settings.json")).expect("read after move");
    assert!(after_move.contains("\"LanPeerPin\": \"dpapi-mock:ClipVertex-Secret-99\""));
    assert!(!after_move.contains("\"LanPeerPin\": \"ClipVertex-Secret-99\""));

    let followed = mgr
        .set_follow_app_directory_with_db_and_protector(false, false, Some(&db), |plain| {
            Ok(format!("dpapi-mock:{plain}"))
        })
        .expect("set follow app dir with protector");
    assert!(!followed);
    let after_follow = fs::read_to_string(data.join("settings.json")).expect("read after follow");
    assert!(after_follow.contains("\"LanPeerPin\": \"dpapi-mock:ClipVertex-Secret-99\""));
    assert!(!after_follow.contains("\"LanPeerPin\": \"ClipVertex-Secret-99\""));
}
