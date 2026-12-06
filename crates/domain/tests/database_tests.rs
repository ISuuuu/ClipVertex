mod common;

use common::TempDir;
use domain::database::{resolve_image_path, DatabaseService};
use domain::models::{CategoryFilter, ClipboardItem, CustomTagItem, ItemType, OcrStatus};

fn text_item(content: &str, summary: &str) -> ClipboardItem {
    ClipboardItem {
        item_type: ItemType::Text,
        content: content.to_string(),
        summary: summary.to_string(),
        ..Default::default()
    }
}

#[test]
fn clear_all_does_not_resurrect_seed_cards() {
    let dir = TempDir::new("seeded");
    let db = DatabaseService::open(&dir).expect("open db");
    db.add_custom_tag("常用", "").expect("add tag");

    let mut pinned = text_item("pinned snippet", "pinned");
    pinned.is_pinned = true;
    db.insert_item(&mut pinned).expect("insert pinned");

    let mut tagged = text_item("tagged snippet", "tagged");
    tagged.custom_tag = "常用".to_string();
    db.insert_item(&mut tagged).expect("insert tagged");

    for i in 0..5 {
        let mut item = text_item(&format!("ordinary {i}"), &format!("ordinary {i}"));
        db.insert_item(&mut item).expect("insert ordinary");
    }

    db.clear_all().expect("clear all");
    let remaining = db.get_recent_items("", "all", 100).expect("query");
    assert_eq!(remaining.len(), 2, "only pinned + tagged survive");
    assert!(remaining
        .iter()
        .all(|item| item.is_pinned || item.has_custom_tag()));
    assert!(!remaining
        .iter()
        .any(|item| item.content.contains("欢迎使用 ClipVertex")));

    drop(db);
    let reopened = DatabaseService::open(&dir).expect("reopen db");
    let after = reopened.get_recent_items("", "all", 100).expect("query");
    assert_eq!(after.len(), 2, "demo cards must not be re-seeded");
}

#[test]
fn non_ascii_category_and_string_wrapper() {
    let dir = TempDir::new("category");
    let db = DatabaseService::open(&dir).expect("open db");
    db.add_custom_tag("中文标签", "").expect("add tag");
    let mut tagged = text_item("分类内容", "分类内容");
    tagged.custom_tag = "中文标签".to_string();
    db.insert_item(&mut tagged).expect("insert");

    let by_enum = db
        .get_items("", &CategoryFilter::Custom("中文标签".to_string()), 20)
        .expect("typed query");
    assert_eq!(by_enum.len(), 1);
    assert_eq!(by_enum[0].custom_tag, "中文标签");

    let by_legacy = db
        .get_recent_items("", "tag:中文标签", 20)
        .expect("legacy tag query");
    assert_eq!(by_legacy.len(), 1);
}

#[test]
fn like_special_characters_are_escaped() {
    let dir = TempDir::new("like");
    let db = DatabaseService::open(&dir).expect("open db");
    let mut percent = text_item("50%off_coupon\\path", "discount");
    db.insert_item(&mut percent).expect("insert percent");
    let mut plain = text_item("plain text", "plain");
    db.insert_item(&mut plain).expect("insert plain");

    let hits = db.get_recent_items("%", "all", 50).expect("percent query");
    assert!(hits.iter().any(|item| item.id == percent.id));
    assert!(!hits.iter().any(|item| item.id == plain.id));

    let underscore = db
        .get_recent_items("_", "all", 50)
        .expect("underscore query");
    assert!(underscore.iter().any(|item| item.id == percent.id));
    assert!(!underscore.iter().any(|item| item.id == plain.id));
}

#[test]
fn image_paths_are_sandboxed() {
    let dir = TempDir::new("imagepath");
    let db = DatabaseService::open(&dir).expect("open db");

    let mut traversal = ClipboardItem {
        item_type: ItemType::Image,
        content: "../evil.png".to_string(),
        summary: "evil".to_string(),
        ..Default::default()
    };
    db.insert_item(&mut traversal).expect("insert traversal");
    let loaded = db
        .get_item_by_id(traversal.id)
        .expect("query")
        .expect("found");
    assert!(
        loaded.full_image_path.is_empty(),
        "traversal must not resolve"
    );

    let mut absolute = ClipboardItem {
        item_type: ItemType::Image,
        content: "C:\\Windows\\evil.png".to_string(),
        ..Default::default()
    };
    db.insert_item(&mut absolute).expect("insert absolute");
    let loaded = db
        .get_item_by_id(absolute.id)
        .expect("query")
        .expect("found");
    assert!(
        loaded.full_image_path.is_empty(),
        "absolute must not resolve"
    );

    let mut good = ClipboardItem {
        item_type: ItemType::Image,
        content: "images/good.png".to_string(),
        ..Default::default()
    };
    db.insert_item(&mut good).expect("insert good");
    let loaded = db.get_item_by_id(good.id).expect("query").expect("found");
    let expected = dir.join("images").join("good.png");
    assert_eq!(loaded.full_image_path, expected.to_string_lossy());
}

#[test]
fn backup_merge_is_transactional_and_validates_type() {
    let dir = TempDir::new("merge");
    let db = DatabaseService::open(&dir).expect("open db");

    let tags = vec![CustomTagItem {
        tag_name: "导入标签".to_string(),
        tag_icon: "🏷️".to_string(),
        ..Default::default()
    }];
    let mut duplicate = text_item("backup snippet", "backup");
    duplicate.sha256 = "deadbeef".to_string();
    let image = ClipboardItem {
        item_type: ItemType::Image,
        content: "images/x.png".to_string(),
        ..Default::default()
    };
    let snippets = vec![duplicate.clone(), duplicate, image];

    let first = db
        .merge_backup_tags_and_items(&tags, &snippets)
        .expect("merge");
    assert_eq!(first.tags_added, 1);
    assert_eq!(first.items_added, 1, "image snippet must be skipped");

    let second = db
        .merge_backup_tags_and_items(&tags, &snippets)
        .expect("merge again");
    assert_eq!(second.tags_added, 0);
    assert_eq!(second.items_added, 0, "duplicates are ignored");
}

#[test]
fn ocr_status_tracks_pending_and_terminal_states() {
    let dir = TempDir::new("ocr");
    let db = DatabaseService::open(&dir).expect("open db");
    let mut image = ClipboardItem {
        item_type: ItemType::Image,
        content: "images/ocr.png".to_string(),
        ..Default::default()
    };
    db.insert_item(&mut image).expect("insert image");

    let pending = db.get_images_missing_ocr(50).expect("pending");
    assert!(pending.iter().any(|item| item.id == image.id));
    assert!(db.count_images_missing_ocr() >= 1);

    db.update_ocr_result(image.id, "识别文本", OcrStatus::Done)
        .expect("update done");
    let pending = db.get_images_missing_ocr(50).expect("pending");
    assert!(!pending.iter().any(|item| item.id == image.id));

    let loaded = db.get_item_by_id(image.id).expect("query").expect("found");
    assert_eq!(loaded.ocr_status, OcrStatus::Done);
    assert_eq!(loaded.ocr_text, "识别文本");

    db.update_ocr_result(image.id, "", OcrStatus::Empty)
        .expect("update empty");
    let loaded = db.get_item_by_id(image.id).expect("query").expect("found");
    assert_eq!(loaded.ocr_status, OcrStatus::Empty);
}

#[test]
fn batch_lookup_and_orphan_collection() {
    let dir = TempDir::new("batch");
    let db = DatabaseService::open(&dir).expect("open db");
    let mut a = text_item("batch a", "a");
    db.insert_item(&mut a).expect("insert a");
    let mut b = text_item("batch b", "b");
    db.insert_item(&mut b).expect("insert b");

    let empty = db.get_items_by_ids(&[]).expect("empty batch");
    assert!(empty.is_empty());

    let batch = db.get_items_by_ids(&[a.id, b.id, 999_999]).expect("batch");
    let ids: Vec<i64> = batch.iter().map(|item| item.id).collect();
    assert!(ids.contains(&a.id));
    assert!(ids.contains(&b.id));
    assert_eq!(batch.len(), 2);

    // A referenced image file must never be considered orphaned.
    let mut image = ClipboardItem {
        item_type: ItemType::Image,
        content: "images/ref.png".to_string(),
        ..Default::default()
    };
    db.insert_item(&mut image).expect("insert image");
    std::fs::write(dir.join("images").join("ref.png"), b"png").expect("write ref");
    let orphans = db.collect_orphan_image_paths().expect("collect");
    assert!(!orphans
        .iter()
        .any(|path| path.file_name().is_some_and(|n| n == "ref.png")));
}

#[test]
fn promote_duplicate_keeps_tags() {
    let dir = TempDir::new("promote");
    let db = DatabaseService::open(&dir).expect("open db");
    let mut tagged = text_item("duplicate target", "target");
    tagged.custom_tag = "常用".to_string();
    tagged.sha256 = "abc123".to_string();
    db.insert_item(&mut tagged).expect("insert");

    let promoted = db
        .promote_duplicate_by_hash("abc123", "VS Code", "Code.exe")
        .expect("promote")
        .expect("found");
    assert_eq!(promoted.custom_tag, "常用");
    assert_eq!(promoted.source_app, "VS Code");
}

#[test]
fn category_filters_text_code_file_images_and_empty_custom_tag() {
    let dir = TempDir::new("filters");
    let db = DatabaseService::open(&dir).expect("open db");
    db.clear_all().expect("clear seed items");

    let mut text = text_item("plain text item", "plain");
    db.insert_item(&mut text).expect("insert text");

    let mut code = ClipboardItem {
        item_type: ItemType::Code,
        content: "fn main() {}".to_string(),
        summary: "fn main".to_string(),
        ..Default::default()
    };
    db.insert_item(&mut code).expect("insert code");

    let mut file = ClipboardItem {
        item_type: ItemType::File,
        content: "C:\\docs\\readme.txt".to_string(),
        summary: "readme.txt".to_string(),
        ..Default::default()
    };
    db.insert_item(&mut file).expect("insert file");

    let mut img = ClipboardItem {
        item_type: ItemType::Image,
        content: "Images/shot.png".to_string(),
        summary: "shot".to_string(),
        ..Default::default()
    };
    db.insert_item(&mut img).expect("insert img");

    let texts = db.get_items("", &CategoryFilter::Text, 20).expect("text");
    assert_eq!(texts.len(), 1);
    assert_eq!(texts[0].id, text.id);

    let codes = db.get_items("", &CategoryFilter::Code, 20).expect("code");
    assert_eq!(codes.len(), 1);
    assert_eq!(codes[0].id, code.id);

    let files = db.get_items("", &CategoryFilter::File, 20).expect("file");
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].id, file.id);

    let imgs = db.get_items("", &CategoryFilter::Images, 20).expect("imgs");
    assert_eq!(imgs.len(), 1);
    assert_eq!(imgs[0].id, img.id);

    // Empty Custom tag must return no rows instead of returning all rows.
    let empty_custom = db
        .get_items("", &CategoryFilter::Custom("   ".to_string()), 20)
        .expect("empty custom");
    assert!(empty_custom.is_empty());
    let empty_legacy = db
        .get_recent_items("", "tag:", 20)
        .expect("empty legacy tag");
    assert!(empty_legacy.is_empty());

    // Bound LIMIT handles 0 and usize::MAX cleanly.
    assert!(db
        .get_items("", &CategoryFilter::All, 0)
        .expect("limit 0")
        .is_empty());
    assert_eq!(
        db.get_items("", &CategoryFilter::All, usize::MAX)
            .expect("limit max")
            .len(),
        4
    );
}

#[test]
fn resolve_image_path_accepts_case_insensitive_images_dir() {
    let dir = TempDir::new("imgcase");
    assert_eq!(
        resolve_image_path(&dir, "Images/clip.png"),
        Some(dir.join("images").join("clip.png"))
    );
    assert_eq!(
        resolve_image_path(&dir, "IMAGES\\clip.png"),
        Some(dir.join("images").join("clip.png"))
    );
    assert_eq!(resolve_image_path(&dir, "other/clip.png"), None);
}

#[test]
fn read_item_row_tolerates_legacy_null_pinned_and_char_count() {
    let dir = TempDir::new("legacy_null");
    {
        let conn = rusqlite::Connection::open(dir.join("clipboard.db")).expect("open sqlite");
        conn.execute_batch(
            "CREATE TABLE ClipboardItems (
                 Id INTEGER PRIMARY KEY AUTOINCREMENT,
                 ItemType TEXT NOT NULL,
                 Content TEXT NOT NULL,
                 Summary TEXT NOT NULL,
                 SourceApp TEXT,
                 SourceProcess TEXT,
                 CreatedAt TEXT NOT NULL,
                 IsPinned INTEGER,
                 CharCount INTEGER,
                 Sha256 TEXT
             );
             INSERT INTO ClipboardItems
                 (ItemType, Content, Summary, SourceApp, SourceProcess, CreatedAt, IsPinned, CharCount, Sha256)
             VALUES ('Text', 'null nums', 'null nums', NULL, NULL, '2024-01-01T00:00:00Z', NULL, NULL, NULL);",
        )
        .expect("seed legacy row");
    }

    let db = DatabaseService::open(&dir).expect("open db");
    let items = db.get_recent_items("", "all", 10).expect("query");
    assert_eq!(items.len(), 1);
    assert!(!items[0].is_pinned);
    assert_eq!(items[0].char_count, 0);
}

#[test]
fn get_stats_and_switch_storage_directory_work_cleanly() {
    let dir1 = TempDir::new("switch1");
    let dir2 = TempDir::new("switch2");
    let db = DatabaseService::open(&dir1).expect("open dir1");
    let mut item = text_item("before switch", "before");
    item.is_pinned = true;
    db.insert_item(&mut item).expect("insert");
    std::fs::write(dir1.join("images").join("pic.png"), b"12345").expect("write pic");

    let stats = db.get_stats();
    assert!(stats.total_count >= 1);
    assert!(stats.pinned_count >= 1);
    assert_eq!(stats.image_count, 1);
    assert_eq!(stats.images_size_bytes, 5);

    db.switch_storage_directory(&dir2).expect("switch");
    assert_eq!(db.storage_dir(), dir2.to_path_buf());
    let mut item2 = text_item("after switch", "after");
    db.insert_item(&mut item2).expect("insert in dir2");
    let items2 = db.get_recent_items("", "all", 20).expect("query dir2");
    assert!(items2.iter().any(|i| i.content == "after switch"));
}

#[test]
fn source_icon_paths_are_sandboxed_and_ignored_by_image_gc() {
    use domain::database::resolve_app_icon_path;

    let dir = TempDir::new("source_icon");
    let db = DatabaseService::open(&dir).expect("open db");

    assert_eq!(
        resolve_app_icon_path(&dir, "app-icons/abc.png"),
        Some(dir.join("app-icons").join("abc.png"))
    );
    assert_eq!(resolve_app_icon_path(&dir, "images/abc.png"), None);
    assert_eq!(resolve_app_icon_path(&dir, "../abc.png"), None);
    assert_eq!(resolve_app_icon_path(&dir, r"C:\Windows\abc.png"), None);

    std::fs::write(dir.join("app-icons").join("icon1.png"), b"png-icon").expect("write icon");

    let mut item = text_item("hello from code", "hello from code");
    item.sha256 = "sha-icon-1".to_string();
    item.source_app = "Code".to_string();
    item.source_process = "Code".to_string();
    item.source_icon = "app-icons/icon1.png".to_string();
    db.insert_item(&mut item).expect("insert");
    assert_eq!(
        item.full_source_icon_path,
        dir.join("app-icons")
            .join("icon1.png")
            .to_string_lossy()
            .as_ref()
    );

    let loaded = db.get_item_by_id(item.id).expect("query").expect("found");
    assert_eq!(loaded.source_icon, "app-icons/icon1.png");
    assert_eq!(loaded.full_source_icon_path, item.full_source_icon_path);

    let promoted = db
        .promote_duplicate_with_icon("sha-icon-1", "Edge", "msedge", "app-icons/icon2.png")
        .expect("promote")
        .expect("exists");
    assert_eq!(promoted.source_icon, "app-icons/icon2.png");
    assert_eq!(
        promoted.full_source_icon_path,
        dir.join("app-icons")
            .join("icon2.png")
            .to_string_lossy()
            .as_ref()
    );

    let orphans = db.collect_orphan_image_paths().expect("collect orphans");
    assert!(
        !orphans
            .iter()
            .any(|p| p.to_string_lossy().contains("app-icons")),
        "image GC must never touch app-icons"
    );
}
