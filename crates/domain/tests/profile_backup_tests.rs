mod common;

use std::fs;

use common::TempDir;
use domain::database::DatabaseService;
use domain::error::CoreError;
use domain::models::{sha256_hex, ClipboardItem, CustomActionItem, ItemType};
use domain::profile_backup::{
    export_package_with_options, import_package, import_package_with_secret_protector,
    inspect_backup_custom_actions, ProfileBackupPackage, MAX_BACKUP_FILE_BYTES,
};
use domain::settings::SettingsManager;

fn text_item(content: &str, pinned: bool, tag: &str) -> ClipboardItem {
    ClipboardItem {
        item_type: ItemType::Text,
        content: content.to_string(),
        summary: content.chars().take(40).collect(),
        is_pinned: pinned,
        custom_tag: tag.to_string(),
        ..Default::default()
    }
}

#[test]
fn export_import_roundtrip_counts_accurately() {
    let dir1 = TempDir::new("backup_src");
    let db1 = DatabaseService::open(&dir1).expect("db1");
    db1.add_custom_tag("导出标签", "").expect("tag");

    let mut pinned = text_item("pinned secret payload", true, "");
    pinned.content = "password=SuperSecret123".to_string();
    pinned.sha256 = sha256_hex(pinned.content.as_bytes());
    db1.insert_item(&mut pinned).expect("pinned");
    let mut tagged = text_item("tagged snippet", false, "导出标签");
    db1.insert_item(&mut tagged).expect("tagged");

    let mut manager1 = SettingsManager::load_with_root(dir1.to_path_buf());
    manager1.settings.custom_actions.push(CustomActionItem {
        id: "custom-tool".to_string(),
        name: "自定义工具".to_string(),
        icon: String::new(),
        command_or_path: "customtool.exe".to_string(),
        activate_existing_instance: true,
        hotkey: String::new(),
    });

    let backup_path = dir1.join("profile.clipvertex.json");
    let exported =
        export_package_with_options(&backup_path, &manager1, &db1, true).expect("export masked");
    assert_eq!(exported.tags, 1);
    assert_eq!(exported.snippets, 2);
    assert_eq!(exported.actions, 4, "3 defaults + 1 custom");

    let raw = fs::read_to_string(&backup_path).expect("read backup");
    assert!(
        !raw.contains("SuperSecret123"),
        "masked export leaks secret"
    );
    assert!(raw.contains("••"));

    // Recomputed sha256 and char_count must match the masked content, not the raw secret.
    let pkg: ProfileBackupPackage = serde_json::from_str(&raw).expect("parse backup");
    let masked_pinned = pkg
        .pinned_and_tagged_snippets
        .iter()
        .find(|s| s.is_pinned)
        .expect("masked pinned snippet");
    assert_eq!(
        masked_pinned.sha256,
        sha256_hex(masked_pinned.content.as_bytes())
    );
    assert_ne!(masked_pinned.sha256, pinned.sha256);
    assert_eq!(
        masked_pinned.char_count,
        masked_pinned.content.chars().count() as i64
    );

    for entry in fs::read_dir(&dir1).expect("read dir").flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        assert!(!name.contains(".tmp."), "left temp file {name}");
    }

    // Import without granting custom actions.
    let dir2 = TempDir::new("backup_dst");
    let db2 = DatabaseService::open(&dir2).expect("db2");
    let mut manager2 = SettingsManager::load_with_root(dir2.to_path_buf());
    let imported = import_package(&backup_path, &mut manager2, &db2, false).expect("import false");
    assert_eq!(imported.tags_added, 1);
    assert_eq!(imported.snippets_added, 2);
    assert_eq!(imported.actions_merged, 0);
    assert_eq!(imported.actions_skipped, 4);
    assert!(!manager2
        .settings
        .custom_actions
        .iter()
        .any(|action| action.id == "custom-tool"));

    // Import with custom actions allowed.
    let dir3 = TempDir::new("backup_dst_actions");
    let db3 = DatabaseService::open(&dir3).expect("db3");
    let mut manager3 = SettingsManager::load_with_root(dir3.to_path_buf());
    let imported = import_package(&backup_path, &mut manager3, &db3, true).expect("import true");
    assert_eq!(imported.tags_added, 1);
    assert_eq!(imported.snippets_added, 2);
    assert_eq!(imported.actions_merged, 1, "only the custom action is new");
    assert_eq!(imported.actions_skipped, 3);
    assert!(manager3
        .settings
        .custom_actions
        .iter()
        .any(|action| action.id == "custom-tool"));
}

#[test]
fn lenient_import_skips_invalid_item_type_and_null_fields() {
    let dir = TempDir::new("backup_lenient");
    let db = DatabaseService::open(&dir).expect("db");
    let mut manager = SettingsManager::load_with_root(dir.to_path_buf());

    let raw = r#"{
        "Version": "0.1.0",
        "CustomPrivacyBlacklist": null,
        "CustomTags": [
            { "TagName": "工作", "TagIcon": null }
        ],
        "PinnedAndTaggedSnippets": [
            { "ItemType": "", "Content": "empty type skipped", "Summary": "bad" },
            { "ItemType": "UnknownType", "Content": "unknown type skipped", "Summary": "bad" },
            { "ItemType": "Text", "Content": "valid snippet", "Summary": "valid", "IsPinned": true, "OcrText": null }
        ],
        "CustomActions": null
    }"#;
    let path = dir.join("legacy.json");
    fs::write(&path, raw).expect("write legacy backup");

    let counts = import_package(&path, &mut manager, &db, false).expect("lenient import");
    assert_eq!(counts.tags_added, 1);
    assert_eq!(counts.snippets_added, 1);
    let items = db.get_recent_items("", "all", 50).expect("query");
    assert!(items.iter().any(|i| i.content == "valid snippet"));
    assert!(!items.iter().any(|i| i.content.contains("skipped")));
}

#[test]
fn export_to_directory_target_fails_without_removing_target_or_leaving_temp() {
    let dir = TempDir::new("backup_fail");
    let db = DatabaseService::open(&dir).expect("db");
    let manager = SettingsManager::load_with_root(dir.to_path_buf());

    let target_dir = dir.join("not_a_file");
    fs::create_dir_all(&target_dir).expect("create dir target");

    let res = export_package_with_options(&target_dir, &manager, &db, false);
    assert!(res.is_err());
    assert!(target_dir.is_dir(), "target must never be removed");
    for entry in fs::read_dir(&dir).expect("read dir").flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        assert!(!name.contains(".tmp."), "temp file leaked: {name}");
    }
}

#[test]
fn export_import_roundtrip_preserves_favorite_only_items() {
    use domain::models::CategoryFilter;

    let dir_src = TempDir::new("backup_fav_src");
    let db_src = DatabaseService::open(&dir_src).expect("db_src");
    db_src.clear_all().expect("clear seed");

    let mut fav_only = text_item("favorite only snippet", false, "");
    fav_only.is_favorite = true;
    fav_only.sha256 = sha256_hex(fav_only.content.as_bytes());
    db_src.insert_item(&mut fav_only).expect("insert fav_only");

    let mut ordinary = text_item("ordinary should not export", false, "");
    ordinary.sha256 = sha256_hex(ordinary.content.as_bytes());
    db_src.insert_item(&mut ordinary).expect("insert ordinary");

    let mgr_src = SettingsManager::load_with_root(dir_src.to_path_buf());
    let backup_path = dir_src.join("fav_backup.json");
    let counts =
        export_package_with_options(&backup_path, &mgr_src, &db_src, false).expect("export");
    assert_eq!(counts.snippets, 1);

    let raw = fs::read_to_string(&backup_path).expect("read backup");
    let pkg: ProfileBackupPackage = serde_json::from_str(&raw).expect("parse backup");
    assert_eq!(pkg.pinned_and_tagged_snippets.len(), 1);
    assert!(pkg.pinned_and_tagged_snippets[0].is_favorite);
    assert!(!pkg.pinned_and_tagged_snippets[0].is_pinned);

    let dir_dst = TempDir::new("backup_fav_dst");
    let db_dst = DatabaseService::open(&dir_dst).expect("db_dst");
    db_dst.clear_all().expect("clear dst seed");
    let mut mgr_dst = SettingsManager::load_with_root(dir_dst.to_path_buf());

    let imported = import_package(&backup_path, &mut mgr_dst, &db_dst, false).expect("import");
    assert_eq!(imported.snippets_added, 1);

    let favs = db_dst
        .get_items("", &CategoryFilter::Favorite, 20)
        .expect("query favs");
    assert_eq!(favs.len(), 1);
    assert_eq!(favs[0].content, "favorite only snippet");
    assert!(favs[0].is_favorite);
    assert!(!favs[0].is_pinned);
}

#[test]
fn inspect_backup_custom_actions_filters_empty_entries() {
    let dir = TempDir::new("backup_inspect_actions");
    let path = dir.join("actions.json");
    let raw = r#"{
        "Version": "0.2.0",
        "CustomActions": [
            { "Id": "1", "Name": "记事本", "CommandOrPath": "notepad.exe" },
            { "Id": "2", "Name": "   ", "CommandOrPath": "calc.exe" },
            { "Id": "3", "Name": "空命令", "CommandOrPath": "   " },
            { "Id": "4", "Name": "PowerShell", "CommandOrPath": "powershell.exe -NoExit" }
        ]
    }"#;
    fs::write(&path, raw).expect("write backup");

    let actions = inspect_backup_custom_actions(&path).expect("inspect actions");
    assert_eq!(actions.len(), 2);
    assert_eq!(actions[0].name, "记事本");
    assert_eq!(actions[0].command_or_path, "notepad.exe");
    assert_eq!(actions[1].name, "PowerShell");
    assert_eq!(actions[1].command_or_path, "powershell.exe -NoExit");
}

#[test]
fn oversized_backup_file_is_rejected_without_reading_into_memory() {
    let dir = TempDir::new("backup_oversize");
    let path = dir.join("huge.json");
    let file = fs::File::create(&path).expect("create huge");
    file.set_len(MAX_BACKUP_FILE_BYTES + 1)
        .expect("set sparse length");
    drop(file);

    let inspect_err = inspect_backup_custom_actions(&path).unwrap_err();
    assert!(
        matches!(inspect_err, CoreError::InvalidInput(_)),
        "unexpected error: {inspect_err:?}"
    );

    let db = DatabaseService::open(&dir).expect("db");
    let mut mgr = SettingsManager::load_with_root(dir.to_path_buf());
    let import_err = import_package(&path, &mut mgr, &db, false).unwrap_err();
    assert!(
        matches!(import_err, CoreError::InvalidInput(_)),
        "unexpected error: {import_err:?}"
    );
}

#[test]
fn import_package_with_secret_protector_never_writes_plaintext_pin() {
    let src = TempDir::new("backup_prot_src");
    let dst = TempDir::new("backup_prot_dst");
    let src_mgr = SettingsManager::load_with_root(src.to_path_buf());
    let src_db = DatabaseService::open(src_mgr.storage_dir()).expect("src db");
    let backup_path = src.join("backup.json");
    export_package_with_options(&backup_path, &src_mgr, &src_db, false).expect("export");

    let mut dst_mgr = SettingsManager::load_with_root(dst.to_path_buf());
    let dst_db = DatabaseService::open(dst_mgr.storage_dir()).expect("dst db");
    dst_mgr.settings.lan_peer_pin = "ClipVertex-Runtime-Plain-99".to_string();

    import_package_with_secret_protector(&backup_path, &mut dst_mgr, &dst_db, false, |plain| {
        Ok(format!("dpapi-mock:{plain}"))
    })
    .expect("import with protector");

    assert_eq!(dst_mgr.settings.lan_peer_pin, "ClipVertex-Runtime-Plain-99");
    let saved = fs::read_to_string(dst_mgr.portable_config_path()).expect("read settings");
    assert!(saved.contains("\"LanPeerPin\": \"dpapi-mock:ClipVertex-Runtime-Plain-99\""));
    assert!(!saved.contains("\"LanPeerPin\": \"ClipVertex-Runtime-Plain-99\""));
}
