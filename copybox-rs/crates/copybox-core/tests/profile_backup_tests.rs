mod common;

use std::fs;

use copybox_core::database::DatabaseService;
use copybox_core::models::{ClipboardItem, CustomActionItem, ItemType};
use copybox_core::profile_backup::{export_package_with_options, import_package};
use copybox_core::settings::SettingsManager;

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
    let dir1 = common::temp_dir("backup_src");
    let db1 = DatabaseService::open(&dir1).expect("db1");
    db1.add_custom_tag("导出标签", "").expect("tag");

    let mut pinned = text_item("pinned secret payload", true, "");
    pinned.content = "password=SuperSecret123".to_string();
    db1.insert_item(&mut pinned).expect("pinned");
    let mut tagged = text_item("tagged snippet", false, "导出标签");
    db1.insert_item(&mut tagged).expect("tagged");

    let mut manager1 = SettingsManager::load_with_root(dir1.clone());
    manager1.settings.custom_actions.push(CustomActionItem {
        id: "custom-tool".to_string(),
        name: "自定义工具".to_string(),
        icon: String::new(),
        command_or_path: "customtool.exe".to_string(),
        activate_existing_instance: true,
        hotkey: String::new(),
    });

    let backup_path = dir1.join("profile.copybox.json");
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

    for entry in fs::read_dir(&dir1).expect("read dir").flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        assert!(!name.contains(".tmp."), "left temp file {name}");
    }

    // Import without granting custom actions.
    let dir2 = common::temp_dir("backup_dst");
    let db2 = DatabaseService::open(&dir2).expect("db2");
    let mut manager2 = SettingsManager::load_with_root(dir2.clone());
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
    let dir3 = common::temp_dir("backup_dst_actions");
    let db3 = DatabaseService::open(&dir3).expect("db3");
    let mut manager3 = SettingsManager::load_with_root(dir3.clone());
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

    common::cleanup(&dir3);
    common::cleanup(&dir2);
    common::cleanup(&dir1);
}
