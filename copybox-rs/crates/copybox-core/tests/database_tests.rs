mod common;

use copybox_core::database::DatabaseService;
use copybox_core::models::{CategoryFilter, ClipboardItem, CustomTagItem, ItemType, OcrStatus};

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
    let dir = common::temp_dir("seeded");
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
        .any(|item| item.content.contains("欢迎使用 CopyBox")));

    drop(db);
    let reopened = DatabaseService::open(&dir).expect("reopen db");
    let after = reopened.get_recent_items("", "all", 100).expect("query");
    assert_eq!(after.len(), 2, "demo cards must not be re-seeded");
    common::cleanup(&dir);
}

#[test]
fn non_ascii_category_and_string_wrapper() {
    let dir = common::temp_dir("category");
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
    common::cleanup(&dir);
}

#[test]
fn like_special_characters_are_escaped() {
    let dir = common::temp_dir("like");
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
    common::cleanup(&dir);
}

#[test]
fn image_paths_are_sandboxed() {
    let dir = common::temp_dir("imagepath");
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
    common::cleanup(&dir);
}

#[test]
fn backup_merge_is_transactional_and_validates_type() {
    let dir = common::temp_dir("merge");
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
    common::cleanup(&dir);
}

#[test]
fn ocr_status_tracks_pending_and_terminal_states() {
    let dir = common::temp_dir("ocr");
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
    common::cleanup(&dir);
}

#[test]
fn batch_lookup_and_orphan_collection() {
    let dir = common::temp_dir("batch");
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
    common::cleanup(&dir);
}

#[test]
fn promote_duplicate_keeps_tags() {
    let dir = common::temp_dir("promote");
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
    common::cleanup(&dir);
}
