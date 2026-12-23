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

#[test]
fn migrates_legacy_db_without_is_favorite_column() {
    let dir = TempDir::new("migrate_fav");
    {
        let conn = rusqlite::Connection::open(dir.join("clipboard.db")).expect("open legacy");
        conn.execute_batch(
            "CREATE TABLE ClipboardItems (
                 Id INTEGER PRIMARY KEY AUTOINCREMENT,
                 ItemType TEXT NOT NULL,
                 Content TEXT NOT NULL,
                 Summary TEXT NOT NULL,
                 SourceApp TEXT,
                 SourceProcess TEXT,
                 CreatedAt TEXT NOT NULL,
                 IsPinned INTEGER DEFAULT 0,
                 CharCount INTEGER DEFAULT 0,
                 Sha256 TEXT,
                 CustomTag TEXT DEFAULT '',
                 OcrText TEXT DEFAULT '',
                 OcrStatus TEXT DEFAULT 'Pending',
                 SourceIcon TEXT DEFAULT ''
             );
             INSERT INTO ClipboardItems
                 (ItemType, Content, Summary, SourceApp, SourceProcess, CreatedAt, IsPinned, CharCount, Sha256)
             VALUES ('Text', 'before fav migration', 'before', 'App', 'app.exe', '2024-05-01T10:00:00Z', 0, 20, 'h1');",
        )
        .expect("seed legacy schema");
    }

    let db = DatabaseService::open(&dir).expect("open migrated db");
    let items = db.get_recent_items("", "all", 10).expect("query all");
    assert_eq!(items.len(), 1);
    assert!(!items[0].is_favorite);

    {
        let conn = rusqlite::Connection::open(dir.join("clipboard.db")).expect("inspect sqlite");
        let mut cols_stmt = conn
            .prepare("PRAGMA table_info(ClipboardItems)")
            .expect("pragma table_info");
        let cols: Vec<String> = cols_stmt
            .query_map([], |r| r.get::<_, String>(1))
            .expect("query cols")
            .collect::<Result<Vec<_>, _>>()
            .expect("collect cols");
        assert!(cols.iter().any(|c| c.eq_ignore_ascii_case("IsFavorite")));

        let mut idx_stmt = conn
            .prepare("PRAGMA index_list(ClipboardItems)")
            .expect("pragma index_list");
        let idxs: Vec<String> = idx_stmt
            .query_map([], |r| r.get::<_, String>(1))
            .expect("query idxs")
            .collect::<Result<Vec<_>, _>>()
            .expect("collect idxs");
        assert!(idxs
            .iter()
            .any(|i| i.eq_ignore_ascii_case("idx_items_favorite")));
    }

    let id = items[0].id;
    db.toggle_favorite(id).expect("toggle favorite on");
    let favs = db
        .get_items("", &CategoryFilter::Favorite, 10)
        .expect("query favs");
    assert_eq!(favs.len(), 1);
    assert_eq!(favs[0].id, id);
    assert!(favs[0].is_favorite);
}

#[test]
fn toggle_favorite_and_favorite_filter_preserve_pin_order() {
    let dir = TempDir::new("fav_filter");
    let db = DatabaseService::open(&dir).expect("open db");
    db.clear_all().expect("clear seed");

    let mut fav_unpinned = text_item("fav newer unpinned", "fav1");
    fav_unpinned.created_at = "2026-01-02T12:00:00Z".to_string();
    db.insert_item(&mut fav_unpinned).expect("insert 1");

    let mut fav_pinned = text_item("fav older pinned", "fav2");
    fav_pinned.is_pinned = true;
    fav_pinned.created_at = "2026-01-01T12:00:00Z".to_string();
    db.insert_item(&mut fav_pinned).expect("insert 2");

    let mut ordinary = text_item("not favorite", "ord");
    ordinary.created_at = "2026-01-03T12:00:00Z".to_string();
    db.insert_item(&mut ordinary).expect("insert 3");

    db.toggle_favorite(fav_unpinned.id).expect("fav 1");
    db.toggle_favorite(fav_pinned.id).expect("fav 2");

    let favs = db
        .get_items("", &CategoryFilter::Favorite, 20)
        .expect("query favorite");
    assert_eq!(favs.len(), 2);
    assert_eq!(
        favs[0].id, fav_pinned.id,
        "pinned favorite must sort before unpinned favorite"
    );
    assert_eq!(favs[1].id, fav_unpinned.id);

    let legacy_favs = db
        .get_recent_items("", "Favorites", 20)
        .expect("legacy favorite");
    assert_eq!(legacy_favs.len(), 2);

    db.toggle_favorite(fav_unpinned.id).expect("unfav 1");
    let after = db
        .get_items("", &CategoryFilter::Favorite, 20)
        .expect("query after unfav");
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].id, fav_pinned.id);
}

#[test]
fn clear_all_and_prune_old_items_protect_pinned_favorite_and_tagged() {
    let dir = TempDir::new("protect_all");
    let db = DatabaseService::open(&dir).expect("open db");
    db.clear_all().expect("clear seed");
    db.add_custom_tag("保护", "").expect("add tag");

    let mut pinned = text_item("pinned", "pinned");
    pinned.is_pinned = true;
    pinned.created_at = "2026-01-01T00:00:00Z".to_string();
    db.insert_item(&mut pinned).expect("insert pinned");

    let mut favorite = text_item("favorite", "favorite");
    favorite.is_favorite = true;
    favorite.created_at = "2026-01-01T00:00:00Z".to_string();
    db.insert_item(&mut favorite).expect("insert favorite");

    let mut tagged = text_item("tagged", "tagged");
    tagged.custom_tag = "保护".to_string();
    tagged.created_at = "2026-01-01T00:00:00Z".to_string();
    db.insert_item(&mut tagged).expect("insert tagged");

    let mut ord_old = text_item("ord_old", "ord_old");
    ord_old.created_at = "2026-01-02T00:00:00Z".to_string();
    db.insert_item(&mut ord_old).expect("insert ord_old");

    let mut ord_new = text_item("ord_new", "ord_new");
    ord_new.created_at = "2026-01-03T00:00:00Z".to_string();
    db.insert_item(&mut ord_new).expect("insert ord_new");

    let pruned = db.prune_old_items(1).expect("prune_old_items");
    assert_eq!(pruned, 1, "only ord_old should be pruned");

    let after_prune = db.get_items("", &CategoryFilter::All, 50).expect("query");
    let ids_after_prune: Vec<i64> = after_prune.iter().map(|i| i.id).collect();
    assert!(ids_after_prune.contains(&pinned.id));
    assert!(ids_after_prune.contains(&favorite.id));
    assert!(ids_after_prune.contains(&tagged.id));
    assert!(ids_after_prune.contains(&ord_new.id));
    assert!(!ids_after_prune.contains(&ord_old.id));

    db.clear_all().expect("clear_all");
    let after_clear = db.get_items("", &CategoryFilter::All, 50).expect("query");
    let ids_after_clear: Vec<i64> = after_clear.iter().map(|i| i.id).collect();
    assert_eq!(after_clear.len(), 3);
    assert!(ids_after_clear.contains(&pinned.id));
    assert!(ids_after_clear.contains(&favorite.id));
    assert!(ids_after_clear.contains(&tagged.id));
}

#[test]
fn prune_expired_items_handles_mixed_formats_protects_items_and_respects_zero() {
    use chrono::{Duration, Local};

    let dir = TempDir::new("prune_expired");
    let db = DatabaseService::open(&dir).expect("open db");
    db.clear_all().expect("clear seed");
    db.add_custom_tag("保留", "").expect("add tag");

    let now = Local::now();
    let old_rfc3339 = (now - Duration::days(200)).to_rfc3339();
    let old_naive_space = (now - Duration::days(200))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    let old_naive_t = (now - Duration::days(181))
        .format("%Y-%m-%dT%H:%M:%S")
        .to_string();
    let fresh_rfc3339 = (now - Duration::days(10)).to_rfc3339();
    let fresh_naive = (now - Duration::days(179))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();

    let mut exp_rfc = text_item("expired rfc3339", "exp1");
    exp_rfc.created_at = old_rfc3339.clone();
    db.insert_item(&mut exp_rfc).expect("insert exp_rfc");

    let mut exp_space = text_item("expired naive space", "exp2");
    exp_space.created_at = old_naive_space.clone();
    db.insert_item(&mut exp_space).expect("insert exp_space");

    let mut exp_t = text_item("expired naive T", "exp3");
    exp_t.created_at = old_naive_t.clone();
    db.insert_item(&mut exp_t).expect("insert exp_t");

    let mut fresh_1 = text_item("fresh rfc3339", "fresh1");
    fresh_1.created_at = fresh_rfc3339;
    db.insert_item(&mut fresh_1).expect("insert fresh_1");

    let mut fresh_2 = text_item("fresh naive", "fresh2");
    fresh_2.created_at = fresh_naive;
    db.insert_item(&mut fresh_2).expect("insert fresh_2");

    let mut malformed = text_item("malformed date", "bad");
    malformed.created_at = "not-a-valid-date".to_string();
    db.insert_item(&mut malformed).expect("insert malformed");

    let mut prot_pinned = text_item("old pinned", "p");
    prot_pinned.is_pinned = true;
    prot_pinned.created_at = old_rfc3339;
    db.insert_item(&mut prot_pinned).expect("insert pinned");

    let mut prot_fav = text_item("old favorite", "f");
    prot_fav.is_favorite = true;
    prot_fav.created_at = old_naive_space;
    db.insert_item(&mut prot_fav).expect("insert fav");

    let mut prot_tag = text_item("old tagged", "t");
    prot_tag.custom_tag = "保留".to_string();
    prot_tag.created_at = old_naive_t;
    db.insert_item(&mut prot_tag).expect("insert tag");

    assert_eq!(
        db.prune_expired_items(0).expect("0 days"),
        0,
        "0 means never expire"
    );
    assert_eq!(
        db.prune_expired_items(-30).expect("negative days"),
        0,
        "negative means never expire"
    );
    assert_eq!(
        db.get_items("", &CategoryFilter::All, 50)
            .expect("all before")
            .len(),
        9
    );

    let removed = db.prune_expired_items(180).expect("prune 180d");
    assert_eq!(removed, 3, "only the 3 expired ordinary items are removed");

    let remaining = db
        .get_items("", &CategoryFilter::All, 50)
        .expect("all after");
    let remaining_ids: Vec<i64> = remaining.iter().map(|i| i.id).collect();
    assert_eq!(remaining.len(), 6);
    assert!(!remaining_ids.contains(&exp_rfc.id));
    assert!(!remaining_ids.contains(&exp_space.id));
    assert!(!remaining_ids.contains(&exp_t.id));
    assert!(remaining_ids.contains(&fresh_1.id));
    assert!(remaining_ids.contains(&fresh_2.id));
    assert!(remaining_ids.contains(&malformed.id));
    assert!(remaining_ids.contains(&prot_pinned.id));
    assert!(remaining_ids.contains(&prot_fav.id));
    assert!(remaining_ids.contains(&prot_tag.id));
}

#[test]
fn prune_expired_items_batches_over_500_items() {
    use chrono::{Duration, Local};

    let dir = TempDir::new("prune_batch");
    let db = DatabaseService::open(&dir).expect("open db");
    db.clear_all().expect("clear seed");

    let old_ts = (Local::now() - Duration::days(60)).to_rfc3339();
    for i in 0..525 {
        let mut item = text_item(&format!("expired {i}"), &format!("expired {i}"));
        item.created_at = old_ts.clone();
        db.insert_item(&mut item).expect("insert expired");
    }
    let mut fav = text_item("protected fav", "protected fav");
    fav.is_favorite = true;
    fav.created_at = old_ts;
    db.insert_item(&mut fav).expect("insert fav");

    let deleted = db.prune_expired_items(30).expect("prune > 500");
    assert_eq!(deleted, 525);
    let remaining = db.get_items("", &CategoryFilter::All, 1000).expect("query");
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, fav.id);
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn secure_delete_enabled_and_clear_all_scrubs_canary_from_db_and_wal() {
    let dir = TempDir::new("secure_delete_canary");
    let db = DatabaseService::open(&dir).expect("open db");
    assert!(
        db.secure_delete_enabled().expect("query secure_delete"),
        "PRAGMA secure_delete must equal 1"
    );

    const CANARY: &str = "SECRET_CANARY_XYZ_999";
    let mut item = text_item(CANARY, CANARY);
    db.insert_item(&mut item).expect("insert canary");

    // Verify the seed welcome card reflects SEC-12 honest offline/update copy.
    let all = db.get_recent_items("", "all", 50).expect("query all");
    assert!(all
        .iter()
        .any(|it| it.content.contains("核心剪贴板功能 100% 本地离线")
            && it.content.contains("GitHub")));

    db.clear_all().expect("clear all");

    let db_bytes = std::fs::read(dir.join("clipboard.db")).expect("read clipboard.db");
    assert!(
        !contains_bytes(&db_bytes, CANARY.as_bytes()),
        "clipboard.db still contains deleted canary plaintext"
    );

    let wal_path = dir.join("clipboard.db-wal");
    if wal_path.exists() {
        let wal_bytes = std::fs::read(&wal_path).expect("read clipboard.db-wal");
        assert!(
            !contains_bytes(&wal_bytes, CANARY.as_bytes()),
            "clipboard.db-wal still contains deleted canary plaintext"
        );
    }
}

#[test]
fn managed_image_filename_whitelist() {
    use domain::database::is_managed_image_filename;

    let sha64 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let uuid32 = "0123456789abcdef0123456789abcdef";
    assert!(is_managed_image_filename(&format!("{sha64}.png")));
    assert!(is_managed_image_filename(&format!("{sha64}.webp")));
    assert!(is_managed_image_filename(&format!("{uuid32}.JPG")));

    // User files, uppercase hex, wrong lengths or non-image extensions are rejected.
    assert!(!is_managed_image_filename("my_photo.png"));
    assert!(!is_managed_image_filename("ref.png"));
    assert!(!is_managed_image_filename(&format!(
        "{}.png",
        sha64.to_ascii_uppercase()
    )));
    assert!(!is_managed_image_filename(&format!("{uuid32}.txt")));
    assert!(!is_managed_image_filename("noext"));
}

#[test]
fn search_shortcut_syntax_filters_app_tag_regex_and_date() {
    let dir = TempDir::new("search_syntax");
    let db = DatabaseService::open(&dir).expect("open db");
    db.clear_all().expect("clear seed cards");

    let mut a = ClipboardItem {
        item_type: ItemType::Text,
        content: "hello sk-abc12345 world".to_string(),
        summary: "hello key".to_string(),
        source_app: "WeChat".to_string(),
        source_process: "WeChat.exe".to_string(),
        custom_tag: "工作".to_string(),
        created_at: domain::models::now_iso_string(),
        sha256: "s1".to_string(),
        ..Default::default()
    };
    db.insert_item(&mut a).expect("insert a");

    let mut b = ClipboardItem {
        item_type: ItemType::Text,
        content: "old note sk-xyz999".to_string(),
        summary: "old note".to_string(),
        source_app: "VS Code".to_string(),
        source_process: "Code.exe".to_string(),
        custom_tag: "学习".to_string(),
        created_at: (chrono::Local::now() - chrono::Duration::days(45))
            .to_rfc3339_opts(chrono::SecondsFormat::AutoSi, false),
        sha256: "s2".to_string(),
        ..Default::default()
    };
    db.insert_item(&mut b).expect("insert b");

    let by_app = db
        .get_items("@wechat", &CategoryFilter::All, 50)
        .expect("app query");
    assert_eq!(by_app.len(), 1);
    assert_eq!(by_app[0].id, a.id);

    let by_tag = db
        .get_items("#工作", &CategoryFilter::All, 50)
        .expect("tag query");
    assert_eq!(by_tag.len(), 1);
    assert_eq!(by_tag[0].id, a.id);

    let by_regex = db
        .get_items("/sk-[a-z0-9]+/", &CategoryFilter::All, 50)
        .expect("regex query");
    assert_eq!(by_regex.len(), 2);

    let by_today = db
        .get_items("@today", &CategoryFilter::All, 50)
        .expect("today query");
    assert_eq!(by_today.len(), 1);
    assert_eq!(by_today[0].id, a.id);

    let by_cn_today = db
        .get_items("@今天", &CategoryFilter::All, 50)
        .expect("cn today query");
    assert_eq!(by_cn_today.len(), 1);
    assert_eq!(by_cn_today[0].id, a.id);

    let by_7d = db
        .get_items("@7d", &CategoryFilter::All, 50)
        .expect("7d query");
    assert_eq!(by_7d.len(), 1);
    assert_eq!(by_7d[0].id, a.id);

    let by_date_60d = db
        .get_items("date:60d", &CategoryFilter::All, 50)
        .expect("60d query");
    assert_eq!(by_date_60d.len(), 2);

    let combined = db
        .get_items("@wechat #工作 hello", &CategoryFilter::All, 50)
        .expect("combined query");
    assert_eq!(combined.len(), 1);
    assert_eq!(combined[0].id, a.id);

    // Invalid regex must gracefully degrade to plain text without erroring.
    let bad_re = db
        .get_items("/[unclosed", &CategoryFilter::All, 50)
        .expect("invalid regex degrades");
    assert!(bad_re.is_empty());
}

#[test]
fn restore_items_preserves_metadata_after_delete() {
    let dir = TempDir::new("restore_items");
    let db = DatabaseService::open(&dir).expect("open db");

    let mut item = ClipboardItem {
        item_type: ItemType::Text,
        content: "important note".to_string(),
        summary: "important".to_string(),
        source_app: "Notepad".to_string(),
        source_process: "notepad.exe".to_string(),
        created_at: "2026-10-01T08:00:00+08:00".to_string(),
        is_pinned: true,
        is_favorite: true,
        char_count: 14,
        sha256: "restore-sha-1".to_string(),
        custom_tag: "重要".to_string(),
        ocr_text: "ocr sample".to_string(),
        ocr_status: OcrStatus::Done,
        ..Default::default()
    };
    db.insert_item(&mut item).expect("insert");
    let snapshot = db.get_item_by_id(item.id).expect("get").expect("exists");
    db.delete_item(item.id).expect("delete");
    assert!(db.get_item_by_id(item.id).expect("get gone").is_none());

    let restored = db.restore_items(&[snapshot]).expect("restore");
    assert_eq!(restored, 1);

    let all = db
        .get_items("important", &CategoryFilter::All, 10)
        .expect("list");
    assert_eq!(all.len(), 1);
    assert!(all[0].is_pinned);
    assert!(all[0].is_favorite);
    assert_eq!(all[0].custom_tag, "重要");
    assert_eq!(all[0].created_at, "2026-10-01T08:00:00+08:00");
    assert_eq!(all[0].ocr_text, "ocr sample");
    assert_eq!(all[0].ocr_status, OcrStatus::Done);
}

#[test]
fn use_count_updated_at_migration_and_sort_modes() {
    use domain::models::SortMode;
    use rusqlite::Connection;

    let dir = TempDir::new("sort_modes");
    let db_path = dir.join("clipboard.db");
    // Simulate a legacy DB lacking UseCount and UpdatedAt columns.
    {
        let conn = Connection::open(&db_path).expect("open legacy");
        conn.execute_batch(
            "CREATE TABLE ClipboardItems (
                 Id INTEGER PRIMARY KEY AUTOINCREMENT,
                 ItemType TEXT NOT NULL,
                 Content TEXT NOT NULL,
                 Summary TEXT NOT NULL,
                 SourceApp TEXT,
                 SourceProcess TEXT,
                 CreatedAt TEXT NOT NULL,
                 IsPinned INTEGER DEFAULT 0,
                 CharCount INTEGER DEFAULT 0,
                 Sha256 TEXT,
                 CustomTag TEXT DEFAULT '',
                 OcrText TEXT DEFAULT '',
                 OcrStatus TEXT DEFAULT 'Pending',
                 SourceIcon TEXT DEFAULT '',
                 IsFavorite INTEGER DEFAULT 0
             );
             CREATE TABLE AppMeta (Key TEXT PRIMARY KEY, Value TEXT NOT NULL);
             INSERT INTO AppMeta (Key, Value) VALUES ('seeded', '1');
             INSERT INTO ClipboardItems (ItemType, Content, Summary, CreatedAt, IsPinned, Sha256)
             VALUES ('Text', 'legacy-old', 'legacy-old', '2026-01-01T10:00:00+08:00', 0, 'sha-legacy');",
        )
        .expect("seed legacy");
    }

    let db = DatabaseService::open(&dir).expect("migrate legacy");
    let migrated = db
        .get_items_sorted("", &CategoryFilter::All, 10, SortMode::CreatedAtDesc)
        .expect("query migrated");
    assert_eq!(migrated.len(), 1);
    assert_eq!(migrated[0].use_count, 1);
    assert_eq!(migrated[0].updated_at, "2026-01-01T10:00:00+08:00");

    let mut newer = text_item("newer-item", "newer-item");
    newer.created_at = "2026-02-01T10:00:00+08:00".to_string();
    newer.sha256 = "sha-newer".to_string();
    db.insert_item(&mut newer).expect("insert newer");

    let mut pinned = text_item("pinned-item", "pinned-item");
    pinned.created_at = "2025-01-01T10:00:00+08:00".to_string();
    pinned.is_pinned = true;
    pinned.sha256 = "sha-pinned".to_string();
    db.insert_item(&mut pinned).expect("insert pinned");

    // Reuse the legacy item twice so it leads both UpdatedAtDesc and UseCountDesc (after pinned).
    db.record_item_used(migrated[0].id).expect("use 1");
    let promoted = db
        .promote_duplicate_with_icon("sha-legacy", "Code", "Code.exe", "")
        .expect("promote")
        .expect("found");
    assert_eq!(promoted.use_count, 3);
    assert_eq!(
        promoted.created_at, "2026-01-01T10:00:00+08:00",
        "promote must preserve original CreatedAt"
    );

    let by_recent = db
        .get_items_sorted("", &CategoryFilter::All, 10, SortMode::UpdatedAtDesc)
        .expect("by recent");
    assert_eq!(
        by_recent
            .iter()
            .map(|i| i.content.as_str())
            .collect::<Vec<_>>(),
        vec!["pinned-item", "legacy-old", "newer-item"]
    );

    let by_use = db
        .get_items_sorted("", &CategoryFilter::All, 10, SortMode::UseCountDesc)
        .expect("by use");
    assert_eq!(
        by_use
            .iter()
            .map(|i| i.content.as_str())
            .collect::<Vec<_>>(),
        vec!["pinned-item", "legacy-old", "newer-item"]
    );

    let by_created = db
        .get_items_sorted("", &CategoryFilter::All, 10, SortMode::CreatedAtDesc)
        .expect("by created");
    assert_eq!(
        by_created
            .iter()
            .map(|i| i.content.as_str())
            .collect::<Vec<_>>(),
        vec!["pinned-item", "newer-item", "legacy-old"]
    );
}

#[test]
fn app_policies_crud_normalizes_and_deduplicates() {
    use domain::models::{AppPolicyFlags, AppPolicyOrigin, AppPolicyRule};

    let dir = TempDir::new("app_policies_crud");
    let db = DatabaseService::open(&dir).expect("open db");

    assert!(db.list_app_policies().expect("initial list").is_empty());

    // Empty or whitespace-only process names are ignored.
    db.upsert_app_policy(&AppPolicyRule {
        process_name: "   ".to_string(),
        display_name: "Empty".to_string(),
        flags: AppPolicyFlags::BLOCK_CAPTURE,
        origin: AppPolicyOrigin::User,
        updated_at: String::new(),
    })
    .expect("ignore empty");
    assert!(db.list_app_policies().expect("still empty").is_empty());

    db.upsert_app_policy(&AppPolicyRule {
        process_name: r"C:\Program Files\KeePassXC\KeePassXC.exe".to_string(),
        display_name: "KeePassXC".to_string(),
        flags: AppPolicyFlags::BLOCK_CAPTURE | AppPolicyFlags::BLOCK_WAKE,
        origin: AppPolicyOrigin::System,
        updated_at: String::new(),
    })
    .expect("insert keepassxc");

    db.upsert_app_policy(&AppPolicyRule {
        process_name: "Code.EXE".to_string(),
        display_name: "VS Code".to_string(),
        flags: AppPolicyFlags::COPY_PLAIN | AppPolicyFlags::PASTE_PLAIN,
        origin: AppPolicyOrigin::User,
        updated_at: String::new(),
    })
    .expect("insert code");

    let list = db.list_app_policies().expect("list after insert");
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].process_name, "code");
    assert_eq!(list[0].display_name, "VS Code");
    assert_eq!(
        list[0].flags,
        AppPolicyFlags::COPY_PLAIN | AppPolicyFlags::PASTE_PLAIN
    );
    assert_eq!(list[0].origin, AppPolicyOrigin::User);
    assert!(!list[0].updated_at.is_empty());

    assert_eq!(list[1].process_name, "keepassxc");
    assert_eq!(list[1].display_name, "KeePassXC");
    assert_eq!(
        list[1].flags,
        AppPolicyFlags::BLOCK_CAPTURE | AppPolicyFlags::BLOCK_WAKE
    );
    assert_eq!(list[1].origin, AppPolicyOrigin::System);
    assert!(!list[1].updated_at.is_empty());

    // Overwrite via an equivalent unnormalized process name.
    db.upsert_app_policy(&AppPolicyRule {
        process_name: "  code  ".to_string(),
        display_name: "Visual Studio Code".to_string(),
        flags: AppPolicyFlags::SKIP_SENSITIVE,
        origin: AppPolicyOrigin::User,
        updated_at: String::new(),
    })
    .expect("upsert code");

    let updated = db.list_app_policies().expect("list after upsert");
    assert_eq!(updated.len(), 2);
    assert_eq!(updated[0].process_name, "code");
    assert_eq!(updated[0].display_name, "Visual Studio Code");
    assert_eq!(updated[0].flags, AppPolicyFlags::SKIP_SENSITIVE);
    assert!(!updated[0].updated_at.is_empty());

    // Delete using normalized-equivalent input and ignore empty deletes.
    db.delete_app_policy("").expect("delete empty");
    db.delete_app_policy(r"C:\Apps\CODE.EXE")
        .expect("delete code");
    let after_delete = db.list_app_policies().expect("list after delete");
    assert_eq!(after_delete.len(), 1);
    assert_eq!(after_delete[0].process_name, "keepassxc");
}

#[test]
fn list_known_source_apps_deduplicates_and_skips_empty_processes() {
    let dir = TempDir::new("known_source_apps");
    let db = DatabaseService::open(&dir).expect("open db");
    db.clear_all().expect("clear seed cards");

    let mut empty_proc = text_item("no proc", "no proc");
    empty_proc.source_app = "Unknown".to_string();
    empty_proc.source_process = "   ".to_string();
    db.insert_item(&mut empty_proc).expect("insert empty");

    let mut code_old = text_item("code old", "code old");
    code_old.source_app = "VS Code".to_string();
    code_old.source_process = r"C:\Apps\Code.exe".to_string();
    code_old.created_at = "2026-01-01T10:00:00+08:00".to_string();
    db.insert_item(&mut code_old).expect("insert code old");

    let mut code_new_no_label = text_item("code new", "code new");
    code_new_no_label.source_app = String::new();
    code_new_no_label.source_process = "code.EXE".to_string();
    code_new_no_label.created_at = "2026-01-02T10:00:00+08:00".to_string();
    db.insert_item(&mut code_new_no_label)
        .expect("insert code new");

    let mut notepad = text_item("note", "note");
    notepad.source_app = "Notepad".to_string();
    notepad.source_process = "notepad.exe".to_string();
    notepad.created_at = "2026-01-03T10:00:00+08:00".to_string();
    db.insert_item(&mut notepad).expect("insert notepad");

    let mut raw_only = text_item("raw", "raw");
    raw_only.source_app = "  ".to_string();
    raw_only.source_process = "WeChat.exe".to_string();
    raw_only.created_at = "2026-01-04T10:00:00+08:00".to_string();
    db.insert_item(&mut raw_only).expect("insert wechat");

    let apps = db.list_known_source_apps().expect("list known apps");
    assert_eq!(
        apps,
        vec![
            ("code".to_string(), "VS Code".to_string()),
            ("notepad".to_string(), "Notepad".to_string()),
            ("wechat".to_string(), String::new()),
        ]
    );
}

#[test]
fn history_storage_bytes_includes_db_and_images_dir() {
    let dir = TempDir::new("history_storage_bytes");
    let db = DatabaseService::open(&dir).expect("open db");
    db.clear_all().expect("clear seed");

    let base_bytes = db.history_storage_bytes().expect("base storage bytes");
    assert!(base_bytes > 0, "sqlite table pages should be non-zero");

    let img_payload = vec![7u8; 4096];
    let img_name = format!("{}.png", "b".repeat(64));
    std::fs::write(dir.join("images").join(&img_name), &img_payload).expect("write image");
    assert_eq!(
        db.history_storage_bytes().expect("unreferenced ignored"),
        base_bytes,
        "unreferenced image file must not inflate history_storage_bytes"
    );

    let mut img_item = ClipboardItem {
        item_type: ItemType::Image,
        content: format!("images/{img_name}"),
        summary: "[Image]".to_string(),
        ..Default::default()
    };
    db.insert_item(&mut img_item).expect("insert image item");

    let after_img_bytes = db.history_storage_bytes().expect("after image bytes");
    assert!(
        after_img_bytes >= base_bytes + img_payload.len() as u64,
        "referenced images/ file bytes must be added to DB history bytes (base={base_bytes}, after={after_img_bytes})"
    );
}

#[test]
fn prune_by_storage_limit_respects_zero_and_under_limit() {
    let dir = TempDir::new("prune_storage_noop");
    let db = DatabaseService::open(&dir).expect("open db");
    db.clear_all().expect("clear seed");

    let mut item = text_item(&"a".repeat(2048), "a");
    item.created_at = "2026-01-01T00:00:00Z".to_string();
    db.insert_item(&mut item).expect("insert");

    let current = db.history_storage_bytes().expect("storage bytes");
    assert_eq!(
        db.prune_by_storage_limit(0).expect("zero limit"),
        0,
        "0 means unlimited"
    );
    assert_eq!(
        db.prune_by_storage_limit(current).expect("exact limit"),
        0,
        "equal to limit must not prune"
    );
    assert_eq!(
        db.prune_by_storage_limit(current + 1024)
            .expect("over current limit"),
        0,
        "under limit must not prune"
    );
    assert_eq!(
        db.get_items("", &CategoryFilter::All, 10)
            .expect("query")
            .len(),
        1
    );
}

#[test]
fn prune_by_storage_limit_removes_oldest_unprotected_and_protects_special_items() {
    let dir = TempDir::new("prune_storage_protect");
    let db = DatabaseService::open(&dir).expect("open db");
    db.clear_all().expect("clear seed");
    db.add_custom_tag("保留标签", "").expect("add tag");

    let large_text = "x".repeat(8192);

    let mut pinned = text_item(&large_text, "pinned");
    pinned.is_pinned = true;
    pinned.created_at = "2025-01-01T00:00:00Z".to_string();
    db.insert_item(&mut pinned).expect("insert pinned");

    let mut favorite = text_item(&large_text, "favorite");
    favorite.is_favorite = true;
    favorite.created_at = "2025-01-02T00:00:00Z".to_string();
    db.insert_item(&mut favorite).expect("insert favorite");

    let mut tagged = text_item(&large_text, "tagged");
    tagged.custom_tag = "保留标签".to_string();
    tagged.created_at = "2025-01-03T00:00:00Z".to_string();
    db.insert_item(&mut tagged).expect("insert tagged");

    let mut ord_oldest = text_item(&large_text, "ord_oldest");
    ord_oldest.created_at = "2026-01-01T00:00:00Z".to_string();
    db.insert_item(&mut ord_oldest).expect("insert ord_oldest");

    let mut ord_newest = text_item(&large_text, "ord_newest");
    ord_newest.created_at = "2026-01-02T00:00:00Z".to_string();
    db.insert_item(&mut ord_newest).expect("insert ord_newest");

    let before_bytes = db.history_storage_bytes().expect("before bytes");
    // Require freeing some bytes, enough to remove ord_oldest but leave ord_newest.
    let target_limit = before_bytes.saturating_sub(4096);
    let pruned = db
        .prune_by_storage_limit(target_limit)
        .expect("prune oldest");
    assert!(pruned >= 1, "expected at least oldest unprotected removed");

    let remaining = db.get_items("", &CategoryFilter::All, 50).expect("query");
    let remaining_ids: Vec<i64> = remaining.iter().map(|i| i.id).collect();
    assert!(!remaining_ids.contains(&ord_oldest.id));
    assert!(remaining_ids.contains(&pinned.id));
    assert!(remaining_ids.contains(&favorite.id));
    assert!(remaining_ids.contains(&tagged.id));

    // Even with an impossibly tiny limit (1 byte), protected items must never be deleted.
    let _ = db.prune_by_storage_limit(1).expect("prune to 1 byte");
    let after_tiny = db.get_items("", &CategoryFilter::All, 50).expect("query");
    let after_tiny_ids: Vec<i64> = after_tiny.iter().map(|i| i.id).collect();
    assert_eq!(after_tiny.len(), 3);
    assert!(after_tiny_ids.contains(&pinned.id));
    assert!(after_tiny_ids.contains(&favorite.id));
    assert!(after_tiny_ids.contains(&tagged.id));

    // Calling again when only protected items remain returns 0 cleanly.
    assert_eq!(db.prune_by_storage_limit(1).expect("prune noop"), 0);
}

#[test]
fn prune_by_storage_limit_counts_image_sizes_without_double_counting_shared_file() {
    let dir = TempDir::new("prune_storage_images");
    let db = DatabaseService::open(&dir).expect("open db");
    db.clear_all().expect("clear seed");

    let big_img_name = "1111111111111111111111111111111111111111111111111111111111111111.png";
    let small_img_name = "2222222222222222222222222222222222222222222222222222222222222222.png";
    std::fs::write(dir.join("images").join(big_img_name), vec![1u8; 50_000]).expect("write big");
    std::fs::write(dir.join("images").join(small_img_name), vec![2u8; 10_000])
        .expect("write small");

    let mut old_big = ClipboardItem {
        item_type: ItemType::Image,
        content: format!("images/{big_img_name}"),
        summary: "[截图/图片] big".to_string(),
        created_at: "2026-01-01T00:00:00Z".to_string(),
        ..Default::default()
    };
    db.insert_item(&mut old_big).expect("insert old big");

    let mut mid_small = ClipboardItem {
        item_type: ItemType::Image,
        content: format!("images/{small_img_name}"),
        summary: "[截图/图片] small".to_string(),
        created_at: "2026-01-02T00:00:00Z".to_string(),
        ..Default::default()
    };
    db.insert_item(&mut mid_small).expect("insert mid small");

    let before_bytes = db.history_storage_bytes().expect("before bytes");
    let target_limit = before_bytes - 30_000;
    let deleted = db
        .prune_by_storage_limit(target_limit)
        .expect("prune big image");
    assert_eq!(
        deleted, 1,
        "deleting old_big alone reclaims 50KB > 30KB excess, keeping mid_small"
    );
    let remaining = db.get_items("", &CategoryFilter::All, 10).expect("query");
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, mid_small.id);
}

#[test]
fn migrates_legacy_db_without_note_column_idempotently() {
    let dir = TempDir::new("migrate_note");
    {
        let conn = rusqlite::Connection::open(dir.join("clipboard.db")).expect("open legacy");
        conn.execute_batch(
            "CREATE TABLE ClipboardItems (
                 Id INTEGER PRIMARY KEY AUTOINCREMENT,
                 ItemType TEXT NOT NULL,
                 Content TEXT NOT NULL,
                 Summary TEXT NOT NULL,
                 SourceApp TEXT,
                 SourceProcess TEXT,
                 CreatedAt TEXT NOT NULL,
                 IsPinned INTEGER DEFAULT 0,
                 CharCount INTEGER DEFAULT 0,
                 Sha256 TEXT,
                 CustomTag TEXT DEFAULT '',
                 OcrText TEXT DEFAULT '',
                 OcrStatus TEXT DEFAULT 'Pending',
                 SourceIcon TEXT DEFAULT '',
                 IsFavorite INTEGER DEFAULT 0,
                 UseCount INTEGER DEFAULT 1,
                 UpdatedAt TEXT DEFAULT ''
             );
             CREATE TABLE AppMeta (Key TEXT PRIMARY KEY, Value TEXT NOT NULL);
             INSERT INTO AppMeta (Key, Value) VALUES ('seeded', '1');
             INSERT INTO ClipboardItems
                 (ItemType, Content, Summary, CreatedAt, IsPinned, CharCount, Sha256)
             VALUES ('Text', 'legacy before note', 'legacy', '2026-01-01T00:00:00Z', 0, 18, 'h-note');",
        )
        .expect("seed legacy");
    }

    let db = DatabaseService::open(&dir).expect("open migrated db");
    let items = db.get_items("", &CategoryFilter::All, 10).expect("query");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].note, "");
    db.update_item_note(items[0].id, "migrated note")
        .expect("update note");
    drop(db);

    // Reopening must be idempotent and preserve the written note.
    let reopened = DatabaseService::open(&dir).expect("reopen migrated db");
    let loaded = reopened
        .get_item_by_id(items[0].id)
        .expect("get")
        .expect("exists");
    assert_eq!(loaded.note, "migrated note");
}

#[test]
fn update_item_note_trims_limits_length_and_clears() {
    let dir = TempDir::new("note_crud");
    let db = DatabaseService::open(&dir).expect("open db");
    let mut item = text_item("payload", "payload");
    db.insert_item(&mut item).expect("insert");

    db.update_item_note(item.id, "  发布用 token 备注  ")
        .expect("save trimmed note");
    let saved = db.get_item_by_id(item.id).expect("get").expect("exists");
    assert_eq!(saved.note, "发布用 token 备注");

    let long_note = "中".repeat(1205);
    db.update_item_note(item.id, &long_note)
        .expect("save long note");
    let capped = db.get_item_by_id(item.id).expect("get").expect("exists");
    assert_eq!(capped.note.chars().count(), 1000);

    db.update_item_note(item.id, "   \t\n  ")
        .expect("clear note");
    let cleared = db.get_item_by_id(item.id).expect("get").expect("exists");
    assert_eq!(cleared.note, "");
}

#[test]
fn search_matches_item_note_with_like_escape_and_regex() {
    let dir = TempDir::new("note_search");
    let db = DatabaseService::open(&dir).expect("open db");
    db.clear_all().expect("clear seed");

    let mut special = text_item("plain body alpha", "alpha");
    special.note = "折扣码 50%_off\\prod ticket-99".to_string();
    db.insert_item(&mut special).expect("insert special");

    let mut plain = text_item("plain body beta", "beta");
    plain.note = "ordinary memo".to_string();
    db.insert_item(&mut plain).expect("insert plain");

    let by_plain = db
        .get_items("折扣码", &CategoryFilter::All, 20)
        .expect("plain note search");
    assert_eq!(by_plain.len(), 1);
    assert_eq!(by_plain[0].id, special.id);

    let by_percent = db
        .get_items("%", &CategoryFilter::All, 20)
        .expect("percent escape");
    assert_eq!(by_percent.len(), 1);
    assert_eq!(by_percent[0].id, special.id);

    let by_underscore = db
        .get_items("_", &CategoryFilter::All, 20)
        .expect("underscore escape");
    assert_eq!(by_underscore.len(), 1);
    assert_eq!(by_underscore[0].id, special.id);

    let by_backslash = db
        .get_items("\\prod", &CategoryFilter::All, 20)
        .expect("backslash escape");
    assert_eq!(by_backslash.len(), 1);
    assert_eq!(by_backslash[0].id, special.id);

    let by_regex = db
        .get_items("/ticket-\\d+/", &CategoryFilter::All, 20)
        .expect("regex note search");
    assert_eq!(by_regex.len(), 1);
    assert_eq!(by_regex[0].id, special.id);
}

#[test]
fn restore_items_and_backup_merge_preserve_note() {
    let dir = TempDir::new("note_restore_merge");
    let db = DatabaseService::open(&dir).expect("open db");

    let mut item = text_item("secret config", "config");
    item.note = "预发环境专用".to_string();
    item.sha256 = "sha-note-restore".to_string();
    db.insert_item(&mut item).expect("insert");

    let snapshot = db.get_item_by_id(item.id).expect("get").expect("exists");
    db.delete_item(item.id).expect("delete");
    let restored_count = db
        .restore_items(std::slice::from_ref(&snapshot))
        .expect("restore");
    assert_eq!(restored_count, 1);

    let restored = db
        .get_items("预发环境专用", &CategoryFilter::All, 10)
        .expect("query restored");
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].note, "预发环境专用");

    let mut backup_item = snapshot;
    backup_item.content = "merged config".to_string();
    backup_item.sha256 = "sha-note-merge".to_string();
    backup_item.note = "备份导入备注".to_string();
    let merge = db
        .merge_backup_tags_and_items(&[], &[backup_item])
        .expect("merge backup");
    assert_eq!(merge.items_added, 1);

    let merged = db
        .get_items("备份导入备注", &CategoryFilter::All, 10)
        .expect("query merged");
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].note, "备份导入备注");
}

#[test]
fn fts5_is_enabled_and_matches_all_indexed_columns_source_app_and_short_fallback() {
    let dir = TempDir::new("fts5_match_all");
    let db = DatabaseService::open(&dir).expect("open db");
    assert!(
        db.is_fts5_enabled(),
        "rusqlite bundled should enable FTS5 trigram"
    );
    db.clear_all().expect("clear seed");

    let mut content_item = text_item("剪贴板高性能搜索引擎 rust-engine", "普通摘要");
    content_item.source_app = "VisualStudioCode".to_string();
    content_item.custom_tag = "核心模块标签".to_string();
    content_item.note = "生产发布备注清单".to_string();
    db.insert_item(&mut content_item).expect("insert content");

    let mut ocr_item = ClipboardItem {
        item_type: ItemType::Image,
        content: "images/fts-ocr.png".to_string(),
        summary: "发票截图概览".to_string(),
        source_app: "Snipaste".to_string(),
        ocr_text: "增值税电子发票金额汇总".to_string(),
        ocr_status: OcrStatus::Done,
        ..Default::default()
    };
    db.insert_item(&mut ocr_item).expect("insert ocr");

    // 3+ char hits across Content, Summary, OcrText, CustomTag, Note, SourceApp.
    for (query, expected_id, label) in [
        ("高性能搜索", content_item.id, "content zh"),
        (
            "RUST-ENGINE",
            content_item.id,
            "content en case-insensitive",
        ),
        ("发票截图概览", ocr_item.id, "summary zh"),
        ("电子发票金", ocr_item.id, "ocr zh"),
        ("核心模块", content_item.id, "custom_tag zh"),
        ("发布备注清", content_item.id, "note zh"),
        ("VisualStudio", content_item.id, "source_app en"),
        ("Snipaste", ocr_item.id, "source_app en ocr item"),
    ] {
        let hits = db
            .get_items(query, &CategoryFilter::All, 20)
            .unwrap_or_else(|e| panic!("query {label} failed: {e}"));
        assert_eq!(hits.len(), 1, "expected 1 hit for {label} ({query})");
        assert_eq!(hits[0].id, expected_id, "wrong item for {label}");
    }

    // Verify OCR keyword match flag is still populated when FTS5 matches OcrText.
    let ocr_hits = db
        .get_items("电子发票", &CategoryFilter::All, 20)
        .expect("ocr hit flag");
    assert_eq!(ocr_hits.len(), 1);
    assert!(ocr_hits[0].is_ocr_keyword_matched);

    // 1-2 char terms must fall back to LIKE and still match.
    for (query, expected_id, label) in [
        ("搜索", content_item.id, "2-char zh"),
        ("发", ocr_item.id, "1-char zh"),
        ("ru", content_item.id, "2-char en"),
        ("Sn", ocr_item.id, "2-char source_app"),
    ] {
        let hits = db
            .get_items(query, &CategoryFilter::All, 20)
            .unwrap_or_else(|e| panic!("fallback query {label} failed: {e}"));
        assert!(
            hits.iter().any(|i| i.id == expected_id),
            "expected fallback hit for {label} ({query})"
        );
    }

    // Shortcut filter syntax remains composable with FTS5 terms.
    let combined = db
        .get_items(
            "@visual #核心模块 /rust-engine/ 高性能",
            &CategoryFilter::All,
            20,
        )
        .expect("combined fts5 query");
    assert_eq!(combined.len(), 1);
    assert_eq!(combined[0].id, content_item.id);
}

#[test]
fn fts5_escapes_special_syntax_characters_safely() {
    let dir = TempDir::new("fts5_escape");
    let db = DatabaseService::open(&dir).expect("open db");
    db.clear_all().expect("clear seed");

    let mut quoted = text_item(r#"say "hello" OR "world""#, "quoted");
    db.insert_item(&mut quoted).expect("insert quoted");

    let mut ops = text_item("alpha-beta AND gamma*delta NOT (omega)", "ops");
    db.insert_item(&mut ops).expect("insert ops");

    // Raw FTS5 operators/punctuation must be treated as literal phrase chars.
    let q_hit = db
        .get_items(r#""hello""#, &CategoryFilter::All, 20)
        .expect("double quote search");
    assert_eq!(q_hit.len(), 1);
    assert_eq!(q_hit[0].id, quoted.id);

    let or_hit = db
        .get_items(r#""hello" OR "world""#, &CategoryFilter::All, 20)
        .expect("OR phrase search");
    assert_eq!(or_hit.len(), 1);
    assert_eq!(or_hit[0].id, quoted.id);

    for (term, expected_id) in [
        ("AND", ops.id),
        ("gamma*delta", ops.id),
        ("alpha-beta", ops.id),
        ("(omega)", ops.id),
        ("NOT", ops.id),
    ] {
        let hits = db
            .get_items(term, &CategoryFilter::All, 20)
            .unwrap_or_else(|e| panic!("query {term:?} errored: {e}"));
        assert_eq!(hits.len(), 1, "expected literal hit for {term:?}");
        assert_eq!(hits[0].id, expected_id);
    }

    // Syntax-breaking sequences must return empty cleanly instead of SQL error.
    for tricky in [r#""""#, r#""""hello"#, "col:val*", "foo^bar", "a - b )("] {
        let _ = db
            .get_items(tricky, &CategoryFilter::All, 20)
            .unwrap_or_else(|e| panic!("tricky query {tricky:?} errored: {e}"));
    }
}

#[test]
fn fts5_stays_in_sync_across_note_ocr_delete_restore_and_clear_all() {
    let dir = TempDir::new("fts5_sync");
    let db = DatabaseService::open(&dir).expect("open db");
    db.clear_all().expect("clear seed");
    assert!(db.is_fts5_enabled());

    let mut item = text_item("待同步文本条目", "待同步");
    item.note = "初始备注关键字".to_string();
    db.insert_item(&mut item).expect("insert item");

    assert_eq!(
        db.get_items("初始备注关键字", &CategoryFilter::All, 10)
            .expect("initial note")
            .len(),
        1
    );

    // Update note: old token disappears, new token immediately searchable.
    db.update_item_note(item.id, "更新后的新备注词")
        .expect("update note");
    assert!(db
        .get_items("初始备注关键字", &CategoryFilter::All, 10)
        .expect("old note gone")
        .is_empty());
    assert_eq!(
        db.get_items("更新后的新备注词", &CategoryFilter::All, 10)
            .expect("new note hit")
            .len(),
        1
    );

    // Update OCR result on an image item.
    let mut img = ClipboardItem {
        item_type: ItemType::Image,
        content: "images/sync.png".to_string(),
        summary: "截图".to_string(),
        ..Default::default()
    };
    db.insert_item(&mut img).expect("insert img");
    db.update_ocr_result(img.id, "识别出订单编号XYZ123", OcrStatus::Done)
        .expect("update ocr");
    assert_eq!(
        db.get_items("订单编号XYZ123", &CategoryFilter::All, 10)
            .expect("ocr hit")
            .len(),
        1
    );

    // Update custom tag syncs FTS5.
    db.set_item_custom_tag(item.id, "专项归档标签")
        .expect("set tag");
    assert_eq!(
        db.get_items("专项归档标签", &CategoryFilter::All, 10)
            .expect("tag hit")
            .len(),
        1
    );

    // Delete & restore keep FTS5 accurate.
    let snapshot = db.get_item_by_id(item.id).expect("get").expect("exists");
    db.delete_item(item.id).expect("delete");
    assert!(db
        .get_items("更新后的新备注词", &CategoryFilter::All, 10)
        .expect("deleted gone")
        .is_empty());
    db.restore_items(&[snapshot]).expect("restore");
    assert_eq!(
        db.get_items("更新后的新备注词", &CategoryFilter::All, 10)
            .expect("restored back")
            .len(),
        1
    );

    // Clear all removes ordinary items from FTS5 while keeping protected items searchable.
    let mut pinned = text_item("置顶保护全文检索样本", "置顶保护");
    pinned.is_pinned = true;
    db.insert_item(&mut pinned).expect("insert pinned");

    db.clear_all().expect("clear all");
    assert!(db
        .get_items("订单编号XYZ123", &CategoryFilter::All, 10)
        .expect("cleared ocr gone")
        .is_empty());
    assert_eq!(
        db.get_items("置顶保护全文检索样本", &CategoryFilter::All, 10)
            .expect("pinned stays indexed")
            .len(),
        1
    );
}

#[test]
fn fts5_migrates_legacy_db_and_rebuilds_existing_rows() {
    let dir = TempDir::new("fts5_legacy_rebuild");
    {
        let conn = rusqlite::Connection::open(dir.join("clipboard.db")).expect("open legacy");
        conn.execute_batch(
            "CREATE TABLE ClipboardItems (
                 Id INTEGER PRIMARY KEY AUTOINCREMENT,
                 ItemType TEXT NOT NULL,
                 Content TEXT NOT NULL,
                 Summary TEXT NOT NULL,
                 SourceApp TEXT,
                 SourceProcess TEXT,
                 CreatedAt TEXT NOT NULL,
                 IsPinned INTEGER DEFAULT 0,
                 CharCount INTEGER DEFAULT 0,
                 Sha256 TEXT,
                 CustomTag TEXT DEFAULT '',
                 OcrText TEXT DEFAULT '',
                 OcrStatus TEXT DEFAULT 'Pending',
                 SourceIcon TEXT DEFAULT '',
                 IsFavorite INTEGER DEFAULT 0,
                 UseCount INTEGER DEFAULT 1,
                 UpdatedAt TEXT DEFAULT ''
             );
             CREATE TABLE AppMeta (Key TEXT PRIMARY KEY, Value TEXT NOT NULL);
             INSERT INTO AppMeta (Key, Value) VALUES ('seeded', '1');
             INSERT INTO ClipboardItems
                 (ItemType, Content, Summary, SourceApp, SourceProcess, CreatedAt, IsPinned, CharCount, Sha256, CustomTag, OcrText)
             VALUES
                 ('Text', '历史遗留中文全文检索记录 LegacyArchiveToken', '老数据摘要', 'OldApp', 'old.exe', '2025-06-01T00:00:00Z', 0, 30, 'h-fts-old', '历史标签', '历史OCR文本');",
        )
        .expect("seed legacy db");
    }

    let db = DatabaseService::open(&dir).expect("open migrated db");
    assert!(db.is_fts5_enabled());

    // Existing rows created before FTS5 existed must be rebuilt and searchable.
    for q in [
        "历史遗留中文",
        "legacyarchivetoken",
        "历史标签",
        "历史OCR文本",
    ] {
        let hits = db
            .get_items(q, &CategoryFilter::All, 10)
            .unwrap_or_else(|e| panic!("legacy query {q} failed: {e}"));
        assert_eq!(hits.len(), 1, "expected rebuilt hit for {q}");
    }
    drop(db);

    // Marker persisted and reopening is idempotent.
    {
        let conn = rusqlite::Connection::open(dir.join("clipboard.db")).expect("inspect meta");
        let marker: String = conn
            .query_row("SELECT Value FROM AppMeta WHERE Key = 'fts5_v1'", [], |r| {
                r.get(0)
            })
            .expect("fts5_v1 marker");
        assert_eq!(marker, "1");
    }

    let reopened = DatabaseService::open(&dir).expect("reopen");
    assert!(reopened.is_fts5_enabled());
    assert_eq!(
        reopened
            .get_items("历史遗留中文", &CategoryFilter::All, 10)
            .expect("reopen query")
            .len(),
        1
    );
}

#[test]
fn migrates_legacy_db_without_rich_columns_idempotently() {
    let dir = TempDir::new("migrate_rich");
    {
        let conn = rusqlite::Connection::open(dir.join("clipboard.db")).expect("open legacy");
        conn.execute_batch(
            "CREATE TABLE ClipboardItems (
                 Id INTEGER PRIMARY KEY AUTOINCREMENT,
                 ItemType TEXT NOT NULL,
                 Content TEXT NOT NULL,
                 Summary TEXT NOT NULL,
                 SourceApp TEXT,
                 SourceProcess TEXT,
                 CreatedAt TEXT NOT NULL,
                 IsPinned INTEGER DEFAULT 0,
                 CharCount INTEGER DEFAULT 0,
                 Sha256 TEXT,
                 CustomTag TEXT DEFAULT '',
                 OcrText TEXT DEFAULT '',
                 OcrStatus TEXT DEFAULT 'Pending',
                 SourceIcon TEXT DEFAULT '',
                 IsFavorite INTEGER DEFAULT 0,
                 UseCount INTEGER DEFAULT 1,
                 UpdatedAt TEXT DEFAULT '',
                 Note TEXT DEFAULT ''
             );
             CREATE TABLE AppMeta (Key TEXT PRIMARY KEY, Value TEXT NOT NULL);
             INSERT INTO AppMeta (Key, Value) VALUES ('seeded', '1');
             INSERT INTO ClipboardItems
                 (ItemType, Content, Summary, CreatedAt)
             VALUES ('Text', 'legacy plain', 'legacy plain', '2026-01-01T00:00:00Z');",
        )
        .expect("seed legacy schema");
    }

    let db = DatabaseService::open(&dir).expect("open migrated");
    let rows = db.get_items("", &CategoryFilter::All, 10).expect("list");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].rich_format, "");
    assert_eq!(rows[0].rich_content, "");

    drop(db);
    let reopened = DatabaseService::open(&dir).expect("reopen idempotent");
    let item = reopened
        .get_item_by_id(rows[0].id)
        .expect("get_item_by_id")
        .expect("exists");
    assert_eq!(item.rich_format, "");
    assert_eq!(item.rich_content, "");
}

#[test]
fn rich_content_lazy_loaded_in_list_and_preserved_in_detail_batch_and_restore() {
    let dir = TempDir::new("rich_lazy");
    let db = DatabaseService::open(&dir).expect("open db");
    db.clear_all().expect("clear seed");

    let large_html = format!("<p>{}</p>", "x".repeat(4096));
    let mut rich = text_item("plain summary text", "plain summary text");
    rich.rich_format = "html".to_string();
    rich.rich_content = large_html.clone();
    rich.sha256 = "rich-sha-1".to_string();
    db.insert_item(&mut rich).expect("insert rich");

    let list = db.get_items("", &CategoryFilter::All, 10).expect("list");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].content, "plain summary text");
    assert_eq!(list[0].rich_format, "html");
    assert!(
        list[0].rich_content.is_empty(),
        "list queries must not drag large RichContent into memory"
    );

    let detail = db.get_item_by_id(rich.id).expect("detail").expect("exists");
    assert_eq!(detail.rich_format, "html");
    assert_eq!(detail.rich_content, large_html);

    let batch = db.get_items_by_ids(&[rich.id]).expect("batch");
    assert_eq!(batch.len(), 1);
    assert_eq!(batch[0].rich_format, "html");
    assert_eq!(batch[0].rich_content, large_html);

    // Delete & restore keep rich format and content intact.
    db.delete_item(rich.id).expect("delete");
    assert!(db.get_item_by_id(rich.id).expect("after del").is_none());
    db.restore_items(&[detail]).expect("restore");
    let after_restore = db.get_items("", &CategoryFilter::All, 10).expect("list");
    assert_eq!(after_restore.len(), 1);
    assert_eq!(after_restore[0].rich_format, "html");
    assert!(after_restore[0].rich_content.is_empty());
    let restored_detail = db
        .get_item_by_id(after_restore[0].id)
        .expect("restored detail")
        .expect("exists");
    assert_eq!(restored_detail.rich_content, large_html);

    // Backup merge also preserves rich format and content.
    let mut backup_rtf = text_item("rtf text", "rtf text");
    backup_rtf.rich_format = "rtf".to_string();
    backup_rtf.rich_content = r"{\rtf1\ansi hello}".to_string();
    backup_rtf.sha256 = "rich-sha-2".to_string();
    let merged = db
        .merge_backup_tags_and_items(&[], &[backup_rtf])
        .expect("merge backup");
    assert_eq!(merged.items_added, 1);
    let rtf_row = db
        .get_items("rtf text", &CategoryFilter::All, 10)
        .expect("query rtf")
        .pop()
        .expect("exists");
    let rtf_detail = db
        .get_item_by_id(rtf_row.id)
        .expect("rtf detail")
        .expect("exists");
    assert_eq!(rtf_detail.rich_format, "rtf");
    assert_eq!(rtf_detail.rich_content, r"{\rtf1\ansi hello}");
}

#[test]
fn prune_by_storage_limit_accounts_for_rich_content_size() {
    let dir = TempDir::new("prune_rich");
    let db = DatabaseService::open(&dir).expect("open db");
    db.clear_all().expect("clear seed");

    let mut old_rich = text_item("tiny", "tiny");
    old_rich.created_at = "2025-01-01T00:00:00Z".to_string();
    old_rich.rich_format = "html".to_string();
    old_rich.rich_content = format!("<div>{}</div>", "A".repeat(256 * 1024));
    db.insert_item(&mut old_rich).expect("insert old rich");

    let mut new_plain = text_item("keep newest", "keep newest");
    new_plain.created_at = "2026-01-01T00:00:00Z".to_string();
    db.insert_item(&mut new_plain).expect("insert new plain");

    let total_before = db.history_storage_bytes().expect("bytes before");
    assert!(
        total_before > 200 * 1024,
        "expected RichContent to contribute to storage usage, got {total_before}"
    );

    // Setting limit to 64 KiB should prune ONLY the single 256 KiB rich row
    // in one estimate pass instead of also deleting the newer tiny row.
    let deleted = db.prune_by_storage_limit(64 * 1024).expect("prune");
    assert_eq!(deleted, 1, "large RichContent row alone covers the excess");
    let remaining = db.get_items("", &CategoryFilter::All, 10).expect("list");
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, new_plain.id);
}

#[test]
fn promote_duplicate_with_rich_upgrades_format_and_preserves_created_at() {
    let dir = TempDir::new("promote_rich");
    let db = DatabaseService::open(&dir).expect("open db");
    db.clear_all().expect("clear seed");

    let mut plain = text_item("hello rich", "hello rich");
    plain.created_at = "2025-05-01T08:00:00+08:00".to_string();
    plain.updated_at = "2025-05-01T08:00:00+08:00".to_string();
    plain.sha256 = "sha-rich-upgrade".to_string();
    db.insert_item(&mut plain).expect("insert plain");

    let promoted = db
        .promote_duplicate_with_rich(
            "sha-rich-upgrade",
            "Browser",
            "msedge.exe",
            "",
            "html",
            "<b>hello rich</b>",
        )
        .expect("promote")
        .expect("found");
    assert_eq!(promoted.created_at, "2025-05-01T08:00:00+08:00");
    assert_ne!(promoted.updated_at, "2025-05-01T08:00:00+08:00");
    assert_eq!(promoted.use_count, 2);
    assert_eq!(promoted.rich_format, "html");
    assert_eq!(promoted.rich_content, "<b>hello rich</b>");

    let stored = db.get_item_by_id(plain.id).expect("get").expect("exists");
    assert_eq!(stored.rich_format, "html");
    assert_eq!(stored.rich_content, "<b>hello rich</b>");
    assert_eq!(stored.created_at, "2025-05-01T08:00:00+08:00");
}

#[test]
fn restore_and_merge_backup_preserve_use_count_and_updated_at() {
    let dir = TempDir::new("preserve_use_updated");
    let db = DatabaseService::open(&dir).expect("open db");
    db.clear_all().expect("clear seed");

    let mut item = text_item("undo keep", "undo keep");
    item.created_at = "2025-01-01T00:00:00+08:00".to_string();
    item.updated_at = "2026-06-01T12:00:00+08:00".to_string();
    item.use_count = 7;
    item.sha256 = "sha-undo-keep".to_string();
    db.restore_items(&[item]).expect("restore");

    let mut merged_item = text_item("backup keep", "backup keep");
    merged_item.created_at = "2025-02-01T00:00:00+08:00".to_string();
    merged_item.updated_at = "2026-07-01T12:00:00+08:00".to_string();
    merged_item.use_count = 5;
    merged_item.sha256 = "sha-backup-keep".to_string();
    db.merge_backup_tags_and_items(&[], &[merged_item])
        .expect("merge");

    let rows = db
        .get_items_sorted(
            "",
            &CategoryFilter::All,
            10,
            domain::models::SortMode::UseCountDesc,
        )
        .expect("list");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].content, "undo keep");
    assert_eq!(rows[0].use_count, 7);
    assert_eq!(rows[0].updated_at, "2026-06-01T12:00:00+08:00");
    assert_eq!(rows[1].content, "backup keep");
    assert_eq!(rows[1].use_count, 5);
    assert_eq!(rows[1].updated_at, "2026-07-01T12:00:00+08:00");
}

#[test]
fn prune_by_storage_limit_ignores_unreferenced_orphan_images() {
    let dir = TempDir::new("prune_ignores_orphans");
    let db = DatabaseService::open(&dir).expect("open db");
    db.clear_all().expect("clear seed");

    let images_dir = dir.join("images");
    std::fs::create_dir_all(&images_dir).expect("create images");
    std::fs::write(images_dir.join("orphan.png"), vec![0u8; 512 * 1024]).expect("write orphan");

    let mut keep = text_item("keep me", "keep me");
    db.insert_item(&mut keep).expect("insert keep");

    let bytes = db.history_storage_bytes().expect("history bytes");
    assert!(
        bytes < 256 * 1024,
        "unreferenced orphan PNG must not inflate history_storage_bytes, got {bytes}"
    );
    let deleted = db.prune_by_storage_limit(256 * 1024).expect("prune");
    assert_eq!(deleted, 0);
    assert_eq!(
        db.get_items("", &CategoryFilter::All, 10)
            .expect("list")
            .len(),
        1
    );
}

#[test]
fn fts5_v2_indexes_source_app_without_or_like_scan() {
    let dir = TempDir::new("fts5_source_app");
    let db = DatabaseService::open(&dir).expect("open db");
    db.clear_all().expect("clear seed");

    let mut item = text_item("ordinary body", "ordinary body");
    item.source_app = "ObsidianVault".to_string();
    db.insert_item(&mut item).expect("insert item");

    let hits = db
        .get_items("Obsidian", &CategoryFilter::All, 10)
        .expect("search by source_app via fts5");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, item.id);

    let conn = rusqlite::Connection::open(dir.join("clipboard.db")).expect("open raw");
    let v2: String = conn
        .query_row("SELECT Value FROM AppMeta WHERE Key = 'fts5_v2'", [], |r| {
            r.get(0)
        })
        .expect("fts5_v2 flag");
    assert_eq!(v2, "1");
}
