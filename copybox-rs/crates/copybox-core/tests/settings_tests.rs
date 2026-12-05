mod common;

use std::fs;

use copybox_core::database::DatabaseService;
use copybox_core::models::{
    BackdropMode, ClipboardItem, ItemType, MonitorStrategy, ThemeKind, WindowMode,
};
use copybox_core::settings::{self, SettingsManager};

fn write_settings(dir: &std::path::Path, body: &str) {
    fs::write(dir.join("settings.json"), body).expect("write settings");
}

#[test]
fn loads_v39_partial_and_coerces_unknown_enums() {
    let dir = common::temp_dir("v39");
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

    let manager = SettingsManager::load_with_root(dir.clone());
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
    common::cleanup(&dir);
}

#[test]
fn roundtrips_full_v41_settings() {
    let dir = common::temp_dir("v41");
    let mut manager = SettingsManager::load_with_root(dir.clone());
    manager.settings.theme_mode = ThemeKind::Ocean;
    manager.settings.window_mode = WindowMode::Centered;
    manager.settings.backdrop_material = BackdropMode::Acrylic;
    manager.settings.monitor_strategy = MonitorStrategy::PrimaryOnly;
    manager.settings.auto_mask_sensitive_data = false;
    manager.settings.window_opacity = 0.5;
    manager.save().expect("save");

    let reloaded = SettingsManager::load_with_root(dir.clone());
    assert_eq!(reloaded.settings.theme_mode, ThemeKind::Ocean);
    assert_eq!(reloaded.settings.window_mode, WindowMode::Centered);
    assert_eq!(reloaded.settings.backdrop_material, BackdropMode::Acrylic);
    assert_eq!(
        reloaded.settings.monitor_strategy,
        MonitorStrategy::PrimaryOnly
    );
    assert!(!reloaded.settings.auto_mask_sensitive_data);
    assert!((reloaded.settings.window_opacity - 0.5).abs() < 1e-9);
    common::cleanup(&dir);
}

#[test]
fn corrupt_config_is_backed_up_and_reported() {
    let dir = common::temp_dir("corrupt");
    let corrupt = b"{ this is definitely not json";
    fs::write(dir.join("settings.json"), corrupt).expect("write corrupt");

    let manager = SettingsManager::load_with_root(dir.clone());
    assert!(manager.report.recovered_from_corrupt);
    let backup = manager
        .report
        .corrupt_backup
        .clone()
        .expect("backup path recorded");
    assert!(backup.exists(), "corrupt backup must exist");
    assert_eq!(fs::read(&backup).expect("read backup"), corrupt);
    assert_eq!(manager.settings.theme_mode, ThemeKind::Dark);
    common::cleanup(&dir);
}

#[test]
fn save_is_atomic_and_leaves_no_temp_files() {
    let dir = common::temp_dir("atomic");
    let manager = SettingsManager::load_with_root(dir.clone());
    manager.save().expect("save");

    let mut temp_files = Vec::new();
    for entry in fs::read_dir(&dir).expect("read dir").flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.contains(".tmp.") {
            temp_files.push(name);
        }
    }
    assert!(temp_files.is_empty(), "no temp files left: {temp_files:?}");

    let saved = fs::read_to_string(dir.join("settings.json")).expect("read saved");
    assert!(saved.contains("\"ThemeMode\""));
    assert!(saved.contains("\"MonitorStrategy\""));
    common::cleanup(&dir);
}

#[test]
fn wal_safe_storage_migration_copies_committed_rows() {
    let dir = common::temp_dir("migrate");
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
    common::cleanup(&dir);
}
