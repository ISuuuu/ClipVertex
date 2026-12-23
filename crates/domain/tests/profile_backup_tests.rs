mod common;

use std::fs;

use common::TempDir;
use domain::database::DatabaseService;
use domain::error::CoreError;
use domain::models::{
    sha256_hex, AppPolicyFlags, AppPolicyOrigin, AppPolicyRule, CategoryFilter, ClipboardItem,
    CustomActionItem, ItemType, OcrStatus,
};
use domain::profile_backup::{
    apply_pending_restore_if_present, apply_pending_restore_with_settings, export_full_backup,
    export_package_with_options, import_package, import_package_with_secret_protector,
    inspect_backup_custom_actions, inspect_full_backup, is_cvbak_file, merge_full_backup,
    stage_overwrite_backup, ProfileBackupPackage, MAX_BACKUP_FILE_BYTES,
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

#[test]
fn full_backup_plain_and_encrypted_export_inspect_and_wrong_password() {
    let src = TempDir::new("full_bak_src");
    let mut mgr = SettingsManager::load_with_root(src.to_path_buf());
    mgr.settings.lan_peer_pin = "TOP-SECRET-PIN-42".to_string();
    let db = DatabaseService::open(mgr.storage_dir()).expect("src db");
    db.clear_all().expect("clear seed");

    let mut text = text_item("hello full backup", true, "work");
    text.sha256 = sha256_hex(text.content.as_bytes());
    text.note = "important note".to_string();
    text.rich_format = "html".to_string();
    text.rich_content = "<b>hello</b>".to_string();
    db.insert_item(&mut text).expect("insert text");

    let img_name = format!("{}.png", "a".repeat(64));
    let img_bytes = b"fake-png-bytes-1234";
    fs::write(mgr.storage_dir().join("images").join(&img_name), img_bytes).expect("write img");
    let mut img_item = ClipboardItem {
        item_type: ItemType::Image,
        content: format!("images/{img_name}"),
        summary: "[Image]".to_string(),
        sha256: sha256_hex(img_bytes),
        ocr_text: "invoice 99".to_string(),
        ocr_status: OcrStatus::Done,
        ..Default::default()
    };
    db.insert_item(&mut img_item).expect("insert img");

    let plain_path = src.join("plain.cvbak");
    let plain_summary = export_full_backup(&plain_path, &mgr, &db, None).expect("plain export");
    assert!(plain_summary.output_bytes > 0);
    assert_eq!(plain_summary.manifest.encryption, "none");
    assert_eq!(plain_summary.manifest.total_count, 2);
    assert_eq!(plain_summary.manifest.text_count, 1);
    assert_eq!(plain_summary.manifest.image_count, 1);
    assert_eq!(plain_summary.manifest.file_count, 0);
    assert_eq!(
        plain_summary.manifest.resource_bytes,
        img_bytes.len() as u64
    );
    assert!(is_cvbak_file(&plain_path));

    // Plain archive payload must never contain lan_peer_pin.
    let plain_raw = fs::read(&plain_path).expect("read plain");
    let plain_lossy = String::from_utf8_lossy(&plain_raw);
    assert!(!plain_lossy.contains("TOP-SECRET-PIN-42"));

    let plain_info = inspect_full_backup(&plain_path).expect("inspect plain");
    assert!(!plain_info.encrypted);
    assert_eq!(plain_info.header.manifest.total_count, 2);

    // Rename without .cvbak extension to verify magic detection.
    let renamed = src.join("archive.bin");
    fs::copy(&plain_path, &renamed).expect("copy renamed");
    assert!(is_cvbak_file(&renamed));

    let not_bak = src.join("notes.txt");
    fs::write(&not_bak, b"hello world").expect("write txt");
    assert!(!is_cvbak_file(&not_bak));

    // Empty password rejected.
    assert!(matches!(
        export_full_backup(&src.join("empty_pw.cvbak"), &mgr, &db, Some("")),
        Err(CoreError::InvalidInput(_))
    ));

    // Encrypted export + passwordless inspect + wrong password rejection.
    let enc_path = src.join("secret.cvbak");
    let enc_summary =
        export_full_backup(&enc_path, &mgr, &db, Some("StrongPass!9")).expect("enc export");
    assert_eq!(enc_summary.manifest.encryption, "password");

    let enc_info = inspect_full_backup(&enc_path).expect("inspect enc");
    assert!(enc_info.encrypted);
    assert_eq!(enc_info.header.manifest.image_count, 1);

    let dst = TempDir::new("full_bak_wrong_pw_dst");
    let mut dst_mgr = SettingsManager::load_with_root(dst.to_path_buf());
    let dst_db = DatabaseService::open(dst_mgr.storage_dir()).expect("dst db");
    let err = merge_full_backup(
        &enc_path,
        Some("WrongPass!"),
        &mut dst_mgr,
        &dst_db,
        false,
        |p| Ok(format!("enc:{p}")),
    )
    .unwrap_err();
    assert!(matches!(err, CoreError::Crypto(_)), "unexpected: {err:?}");
    let stage_err =
        stage_overwrite_backup(&enc_path, Some("WrongPass!"), &dst_mgr.storage_dir()).unwrap_err();
    assert!(
        matches!(stage_err, CoreError::Crypto(_)),
        "unexpected: {stage_err:?}"
    );
}

#[test]
fn full_backup_merge_restores_assets_preserves_local_metadata_and_protects_secrets() {
    let src = TempDir::new("full_merge_src");
    let mut src_mgr = SettingsManager::load_with_root(src.to_path_buf());
    src_mgr.settings.lan_peer_pin = "SRC-LEAK-PIN".to_string();
    src_mgr.settings.custom_actions.push(CustomActionItem {
        id: "safe-tool".to_string(),
        name: "安全工具".to_string(),
        icon: String::new(),
        command_or_path: "notepad.exe".to_string(),
        activate_existing_instance: true,
        hotkey: String::new(),
    });
    src_mgr.settings.custom_actions.push(CustomActionItem {
        id: "unc-evil".to_string(),
        name: "危险UNC".to_string(),
        icon: String::new(),
        command_or_path: r"\\evil-host\share\run.exe".to_string(),
        activate_existing_instance: true,
        hotkey: String::new(),
    });

    let src_db = DatabaseService::open(src_mgr.storage_dir()).expect("src db");
    src_db.clear_all().expect("clear src seed");
    src_db.add_custom_tag("共享标签", "⭐").expect("src tag 1");
    src_db.add_custom_tag("备份独有", "🔥").expect("src tag 2");

    src_db
        .upsert_app_policy(&AppPolicyRule {
            process_name: "keepass.exe".to_string(),
            display_name: "KeePass Backup".to_string(),
            flags: AppPolicyFlags::PASTE_PLAIN,
            origin: AppPolicyOrigin::User,
            updated_at: String::new(),
        })
        .expect("src policy keepass");
    src_db
        .upsert_app_policy(&AppPolicyRule {
            process_name: "bitwarden.exe".to_string(),
            display_name: "Bitwarden".to_string(),
            flags: AppPolicyFlags::BLOCK_CAPTURE | AppPolicyFlags::BLOCK_WAKE,
            origin: AppPolicyOrigin::User,
            updated_at: String::new(),
        })
        .expect("src policy bitwarden");

    let shared_content = "shared snippet content";
    let mut shared_src = text_item(shared_content, false, "备份标签");
    shared_src.sha256 = sha256_hex(shared_content.as_bytes());
    shared_src.is_favorite = false;
    shared_src.note = "backup note should NOT overwrite".to_string();
    src_db.insert_item(&mut shared_src).expect("shared src");

    let mut rich_src = text_item("rich snippet", false, "备份独有");
    rich_src.sha256 = sha256_hex(rich_src.content.as_bytes());
    rich_src.note = "rich note".to_string();
    rich_src.use_count = 7;
    rich_src.updated_at = "2026-06-01T12:00:00+08:00".to_string();
    rich_src.rich_format = "html".to_string();
    rich_src.rich_content = "<p>rich html</p>".to_string();
    src_db.insert_item(&mut rich_src).expect("rich src");

    let img_name = format!("{}.png", "b".repeat(64));
    let img_bytes = b"restored-image-payload";
    fs::write(
        src_mgr.storage_dir().join("images").join(&img_name),
        img_bytes,
    )
    .expect("write src img");
    let icon_name = "app_demo.png";
    fs::write(
        src_mgr.storage_dir().join("app-icons").join(icon_name),
        b"icon-bytes",
    )
    .expect("write src icon");
    let file_icon_dir = src_mgr.storage_dir().join("file-icons");
    fs::create_dir_all(&file_icon_dir).expect("create file-icons");
    fs::write(file_icon_dir.join("pdf.png"), b"pdf-icon").expect("write file icon");

    let mut img_src = ClipboardItem {
        item_type: ItemType::Image,
        content: format!("images/{img_name}"),
        summary: "[Image]".to_string(),
        sha256: sha256_hex(img_bytes),
        source_icon: format!("app-icons/{icon_name}"),
        ocr_text: "hello ocr".to_string(),
        ocr_status: OcrStatus::Done,
        ..Default::default()
    };
    src_db.insert_item(&mut img_src).expect("img src");

    let backup_path = src.join("full_merge.cvbak");
    export_full_backup(&backup_path, &src_mgr, &src_db, Some("MergePass#1")).expect("export");

    // Prepare destination with pre-existing state that must NOT be overwritten.
    let dst = TempDir::new("full_merge_dst");
    let mut dst_mgr = SettingsManager::load_with_root(dst.to_path_buf());
    let original_storage = dst_mgr.settings.storage_directory.clone();
    dst_mgr.settings.lan_peer_pin = "DST-KEEP-PIN".to_string();
    let dst_db = DatabaseService::open(dst_mgr.storage_dir()).expect("dst db");
    dst_db.clear_all().expect("clear dst seed");
    dst_db.add_custom_tag("共享标签", "🏷️").expect("dst tag");
    dst_db
        .upsert_app_policy(&AppPolicyRule {
            process_name: "keepass".to_string(),
            display_name: "KeePass Local".to_string(),
            flags: AppPolicyFlags::BLOCK_CAPTURE,
            origin: AppPolicyOrigin::User,
            updated_at: String::new(),
        })
        .expect("dst policy keepass");

    let mut shared_dst = text_item(shared_content, true, "本地标签");
    shared_dst.sha256 = sha256_hex(shared_content.as_bytes());
    shared_dst.is_favorite = true;
    shared_dst.note = "local note preserved".to_string();
    let shared_dst_id = dst_db.insert_item(&mut shared_dst).expect("shared dst");

    let merged = merge_full_backup(
        &backup_path,
        Some("MergePass#1"),
        &mut dst_mgr,
        &dst_db,
        true,
        |pin| Ok(format!("dpapi:{pin}")),
    )
    .expect("merge full backup");

    assert_eq!(merged.tags_added, 1, "only 备份独有 is new");
    assert_eq!(merged.policies_merged, 1, "only bitwarden is new");
    assert_eq!(merged.items_added, 2, "rich text + image are new");
    assert_eq!(merged.images_restored, 1);
    assert_eq!(merged.actions_merged, 1, "only safe-tool merged");
    assert_eq!(merged.actions_skipped, 4, "3 default + 1 dangerous UNC");

    // Local metadata for duplicate item must remain intact.
    let kept = dst_db
        .get_item_by_id(shared_dst_id)
        .expect("get kept")
        .expect("kept exists");
    assert!(kept.is_pinned);
    assert!(kept.is_favorite);
    assert_eq!(kept.custom_tag, "本地标签");
    assert_eq!(kept.note, "local note preserved");

    // Local app policy must not be overwritten, new policy must be imported.
    let policies = dst_db.list_app_policies().expect("list policies");
    let kp = policies
        .iter()
        .find(|p| p.process_name == "keepass")
        .expect("keepass policy");
    assert_eq!(kp.display_name, "KeePass Local");
    assert_eq!(kp.flags, AppPolicyFlags::BLOCK_CAPTURE);
    let bw = policies
        .iter()
        .find(|p| p.process_name == "bitwarden")
        .expect("bitwarden policy");
    assert_eq!(
        bw.flags,
        AppPolicyFlags::BLOCK_CAPTURE | AppPolicyFlags::BLOCK_WAKE
    );

    // Rich text item metadata must be loaded completely via get_item_by_id.
    let rich_matches = dst_db
        .get_items("rich snippet", &CategoryFilter::All, 10)
        .expect("query rich");
    assert_eq!(rich_matches.len(), 1);
    let rich_full = dst_db
        .get_item_by_id(rich_matches[0].id)
        .expect("get rich")
        .expect("rich exists");
    assert_eq!(rich_full.note, "rich note");
    assert_eq!(rich_full.use_count, 7);
    assert_eq!(rich_full.updated_at, "2026-06-01T12:00:00+08:00");
    assert_eq!(rich_full.rich_format, "html");
    assert_eq!(rich_full.rich_content, "<p>rich html</p>");

    // Image, app-icon, and file-icon assets must be restored.
    assert_eq!(
        fs::read(dst_mgr.storage_dir().join("images").join(&img_name)).expect("restored img"),
        img_bytes
    );
    assert_eq!(
        fs::read(dst_mgr.storage_dir().join("app-icons").join(icon_name)).expect("restored icon"),
        b"icon-bytes"
    );
    assert_eq!(
        fs::read(dst_mgr.storage_dir().join("file-icons").join("pdf.png"))
            .expect("restored file icon"),
        b"pdf-icon"
    );

    // Secrets & storage_directory must never be overwritten; pin protected on disk.
    assert_eq!(dst_mgr.settings.lan_peer_pin, "DST-KEEP-PIN");
    assert_eq!(dst_mgr.settings.storage_directory, original_storage);
    let saved_settings = fs::read_to_string(dst_mgr.portable_config_path()).expect("read settings");
    assert!(saved_settings.contains("\"LanPeerPin\": \"dpapi:DST-KEEP-PIN\""));
    assert!(!saved_settings.contains("SRC-LEAK-PIN"));
    assert!(!saved_settings.contains("evil-host"));

    // Merging the exact same backup a second time must be idempotent.
    let merged_again = merge_full_backup(
        &backup_path,
        Some("MergePass#1"),
        &mut dst_mgr,
        &dst_db,
        true,
        |pin| Ok(format!("dpapi:{pin}")),
    )
    .expect("merge again");
    assert_eq!(merged_again.tags_added, 0);
    assert_eq!(merged_again.policies_merged, 0);
    assert_eq!(merged_again.items_added, 0);
    assert_eq!(merged_again.images_restored, 0);
    assert_eq!(merged_again.actions_merged, 0);
}

#[test]
fn stage_and_apply_pending_restore_replaces_db_and_assets_with_backup() {
    let src = TempDir::new("stage_src");
    let src_mgr = SettingsManager::load_with_root(src.to_path_buf());
    let src_db = DatabaseService::open(src_mgr.storage_dir()).expect("src db");
    src_db.clear_all().expect("clear src seed");

    let mut item = text_item("from staged snapshot", true, "restore-tag");
    item.sha256 = sha256_hex(item.content.as_bytes());
    src_db.insert_item(&mut item).expect("insert src item");
    let src_img = format!("{}.png", "c".repeat(64));
    fs::write(
        src_mgr.storage_dir().join("images").join(&src_img),
        b"snapshot-img",
    )
    .expect("write src img");

    let backup_path = src.join("overwrite.cvbak");
    export_full_backup(&backup_path, &src_mgr, &src_db, Some("Restore#2026")).expect("export");

    let dst = TempDir::new("stage_dst");
    let dst_mgr = SettingsManager::load_with_root(dst.to_path_buf());
    let dst_storage = dst_mgr.storage_dir().to_path_buf();
    let dst_db = DatabaseService::open(&dst_storage).expect("dst db");
    let mut old_item = text_item("old data to replace", false, "");
    old_item.sha256 = sha256_hex(old_item.content.as_bytes());
    dst_db.insert_item(&mut old_item).expect("insert old");
    let stale_img = format!("{}.png", "d".repeat(64));
    fs::write(dst_storage.join("images").join(&stale_img), b"old-img").expect("write old img");
    drop(dst_db);

    // No pending restore yet.
    assert!(!apply_pending_restore_if_present(&dst_storage).expect("no pending"));

    let manifest = stage_overwrite_backup(&backup_path, Some("Restore#2026"), &dst_storage)
        .expect("stage overwrite");
    assert_eq!(manifest.total_count, 1);
    assert!(dst_storage.join(".pending_restore").is_dir());

    let applied = apply_pending_restore_if_present(&dst_storage).expect("apply restore");
    assert!(applied);
    assert!(!dst_storage.join(".pending_restore").exists());
    assert!(dst_storage.join("clipboard.db.bak").is_file());

    let restored_db = DatabaseService::open(&dst_storage).expect("open restored db");
    let items = restored_db
        .get_items("", &CategoryFilter::All, 20)
        .expect("list restored");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].content, "from staged snapshot");
    assert_eq!(items[0].custom_tag, "restore-tag");
    assert_eq!(
        fs::read(dst_storage.join("images").join(&src_img)).expect("snapshot img"),
        b"snapshot-img"
    );
    assert!(!dst_storage.join("images").join(&stale_img).exists());
}

#[test]
fn merge_full_backup_preserves_sensitive_handling_skip_and_text_only_overwrite_clears_assets() {
    use domain::models::SensitiveHandling;

    let src = TempDir::new("skip_src");
    let mut src_mgr = SettingsManager::load_with_root(src.to_path_buf());
    src_mgr.settings.sensitive_handling = Some(SensitiveHandling::Skip);
    src_mgr.settings.auto_mask_sensitive_data = true;
    src_mgr.settings.max_storage_mb = 2048;
    let src_db = DatabaseService::open(src_mgr.storage_dir()).expect("src db");
    src_db.clear_all().expect("clear seed");
    let mut t = text_item("text only", false, "");
    t.sha256 = sha256_hex(t.content.as_bytes());
    src_db.insert_item(&mut t).expect("insert");

    let bak = src.join("text_only.cvbak");
    export_full_backup(&bak, &src_mgr, &src_db, None).expect("export");

    let dst = TempDir::new("skip_dst");
    let mut dst_mgr = SettingsManager::load_with_root(dst.to_path_buf());
    dst_mgr.settings.sensitive_handling = Some(SensitiveHandling::Show);
    dst_mgr.settings.auto_mask_sensitive_data = false;
    let dst_storage = dst_mgr.storage_dir().to_path_buf();
    let dst_db = DatabaseService::open(&dst_storage).expect("dst db");
    merge_full_backup(&bak, None, &mut dst_mgr, &dst_db, false, |p| {
        Ok(format!("enc:{p}"))
    })
    .expect("merge");
    assert_eq!(
        dst_mgr.settings.effective_sensitive_handling(),
        SensitiveHandling::Skip
    );
    assert!(dst_mgr.settings.auto_mask_sensitive_data);
    assert_eq!(dst_mgr.settings.max_storage_mb, 2048);

    // Overwrite restore from text-only backup clears stale images/.
    let stale_img = dst_storage
        .join("images")
        .join(format!("{}.png", "f".repeat(64)));
    fs::create_dir_all(dst_storage.join("images")).expect("mkdir images");
    fs::write(&stale_img, b"stale").expect("write stale");
    drop(dst_db);

    stage_overwrite_backup(&bak, None, &dst_storage).expect("stage");
    apply_pending_restore_with_settings(&dst_storage, &dst).expect("apply");
    assert!(
        !stale_img.exists(),
        "text-only overwrite must clear stale images"
    );
}
