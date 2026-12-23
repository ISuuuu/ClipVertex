//! Profile backup export/import.
//!
//! * Exports are written atomically (sibling temp file + `fsync` + rename).
//! * Optional masking runs [`crate::sensitive::inspect_and_mask`] over snippet
//!   content, summaries and OCR text before writing.
//! * Importing custom actions is gated behind `allow_custom_actions` so a
//!   backup from an untrusted source can never inject auto-run commands.
//! * Tag/snippet merging is one transaction (see
//!   [`DatabaseService::merge_backup_tags_and_items`]) and reports accurate
//!   counts.

use std::collections::HashSet;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::app_policy::normalize_process_name;
use crate::cvbak::{
    self, FullBackupInfo, FullBackupManifest, CVBAK_FORMAT_VERSION, CVBAK_MAGIC, MAX_CVBAK_BYTES,
};
use crate::database::{resolve_app_icon_path, resolve_image_path, DatabaseService, MergeResult};
use crate::error::{CoreError, CoreResult};
use crate::models::{
    now_iso_string, sha256_hex, AppPolicyFlags, AppPolicyOrigin, AppPolicyRule, BackdropMode,
    CardDensity, ClipboardItem, CustomActionItem, CustomTagItem, ItemType, OcrStatus,
    SensitiveHandling, SortMode, SoundPreset, ThemeKind,
};
use crate::sensitive::inspect_and_mask;
use crate::settings::SettingsManager;
use crate::APP_VERSION;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct ProfileBackupPackage {
    pub version: String,
    pub exported_at: String,
    pub custom_tags: Vec<CustomTagItem>,
    pub pinned_and_tagged_snippets: Vec<ClipboardItem>,
    pub custom_actions: Vec<CustomActionItem>,
    pub deduplicate_on_copy: bool,
    pub max_history_count: i32,
    pub custom_privacy_blacklist: String,
    pub theme_mode: String,
    pub backdrop_material: String,
    pub enable_sound_effects: bool,
    pub auto_mask_sensitive_data: bool,
}

impl Default for ProfileBackupPackage {
    fn default() -> Self {
        Self {
            version: APP_VERSION.to_string(),
            exported_at: now_iso_string(),
            custom_tags: Vec::new(),
            pinned_and_tagged_snippets: Vec::new(),
            custom_actions: Vec::new(),
            deduplicate_on_copy: true,
            max_history_count: 1000,
            custom_privacy_blacklist: String::new(),
            theme_mode: "Dark".to_string(),
            backdrop_material: "Default".to_string(),
            enable_sound_effects: false,
            auto_mask_sensitive_data: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BackupCounts {
    pub tags: usize,
    pub snippets: usize,
    pub actions: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ImportCounts {
    pub tags_added: usize,
    pub snippets_added: usize,
    pub actions_merged: usize,
    pub actions_skipped: usize,
}

fn theme_from_str(raw: &str) -> Option<ThemeKind> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "dark" => Some(ThemeKind::Dark),
        "light" => Some(ThemeKind::Light),
        "aurora" => Some(ThemeKind::Aurora),
        "sunset" => Some(ThemeKind::Sunset),
        "ocean" => Some(ThemeKind::Ocean),
        "custom" => Some(ThemeKind::Custom),
        _ => None,
    }
}

fn backdrop_from_str(raw: &str) -> Option<BackdropMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "default" => Some(BackdropMode::Default),
        "mica" => Some(BackdropMode::Mica),
        "acrylic" => Some(BackdropMode::Acrylic),
        "solid" => Some(BackdropMode::Solid),
        _ => None,
    }
}

static BACKUP_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn atomic_write(path: &Path, bytes: &[u8]) -> CoreResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "backup.json".to_string());
    let seq = BACKUP_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!("{name}.tmp.{}.{seq}", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(CoreError::Io(err));
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(CoreError::Io(err));
    }
    Ok(())
}

fn strip_null_fields(value: &mut Value) {
    if let Some(obj) = value.as_object_mut() {
        obj.retain(|_, v| !v.is_null());
    }
}

fn deserialize_lenient_vec<T: DeserializeOwned>(value: Option<Value>) -> Vec<T> {
    let Some(Value::Array(items)) = value else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(items.len());
    for mut item in items {
        strip_null_fields(&mut item);
        if let Ok(parsed) = serde_json::from_value::<T>(item) {
            out.push(parsed);
        }
    }
    out
}

fn parse_backup_package_lenient(trimmed: &str) -> CoreResult<ProfileBackupPackage> {
    let mut root: Value = serde_json::from_str(trimmed)?;
    let Some(obj) = root.as_object_mut() else {
        return Ok(serde_json::from_value::<ProfileBackupPackage>(root)?);
    };

    let tags_val = obj.remove("CustomTags");
    let snippets_val = obj.remove("PinnedAndTaggedSnippets");
    let actions_val = obj.remove("CustomActions");
    obj.retain(|_, v| !v.is_null());

    let mut package: ProfileBackupPackage = serde_json::from_value(root)?;
    package.custom_tags = deserialize_lenient_vec(tags_val);
    package.pinned_and_tagged_snippets = deserialize_lenient_vec(snippets_val);
    package.custom_actions = deserialize_lenient_vec(actions_val);
    Ok(package)
}

/// Exports a profile backup without masking.
pub fn export_package(
    file_path: &Path,
    settings_mgr: &SettingsManager,
    db: &DatabaseService,
) -> CoreResult<BackupCounts> {
    export_package_with_options(file_path, settings_mgr, db, false)
}

/// Exports a profile backup, optionally masking snippet content.
pub fn export_package_with_options(
    file_path: &Path,
    settings_mgr: &SettingsManager,
    db: &DatabaseService,
    mask_sensitive: bool,
) -> CoreResult<BackupCounts> {
    let settings = &settings_mgr.settings;
    let tags = db.get_custom_tags()?;
    let mut snippets = db.get_pinned_and_tagged_text_items()?;

    if mask_sensitive {
        for snippet in &mut snippets {
            snippet.content = inspect_and_mask(&snippet.content).masked_text;
            snippet.summary = inspect_and_mask(&snippet.summary).masked_text;
            snippet.ocr_text = inspect_and_mask(&snippet.ocr_text).masked_text;
            snippet.sha256 = sha256_hex(snippet.content.as_bytes());
            snippet.char_count = snippet.content.chars().count() as i64;
        }
    }

    let package = ProfileBackupPackage {
        version: APP_VERSION.to_string(),
        exported_at: now_iso_string(),
        custom_tags: tags,
        pinned_and_tagged_snippets: snippets,
        custom_actions: settings.custom_actions.clone(),
        deduplicate_on_copy: settings.deduplicate_on_copy,
        max_history_count: settings.max_history_count,
        custom_privacy_blacklist: settings.custom_privacy_blacklist.clone(),
        theme_mode: settings.theme_mode.as_str().to_string(),
        backdrop_material: settings.backdrop_material.as_str().to_string(),
        enable_sound_effects: settings.enable_sound_effects,
        auto_mask_sensitive_data: settings.auto_mask_sensitive_data,
    };

    let counts = BackupCounts {
        tags: package.custom_tags.len(),
        snippets: package.pinned_and_tagged_snippets.len(),
        actions: package.custom_actions.len(),
    };
    let bytes = serde_json::to_vec_pretty(&package)?;
    atomic_write(file_path, &bytes)?;
    Ok(counts)
}

pub const MAX_BACKUP_FILE_BYTES: u64 = 32 * 1024 * 1024; // 32 MiB

fn read_backup_bytes_bounded(file_path: &Path) -> CoreResult<Vec<u8>> {
    let meta = fs::metadata(file_path)?;
    if meta.len() > MAX_BACKUP_FILE_BYTES {
        return Err(CoreError::InvalidInput(format!(
            "备份文件过大（{} 字节），超过上限 {} 字节",
            meta.len(),
            MAX_BACKUP_FILE_BYTES
        )));
    }
    let file = fs::File::open(file_path)?;
    let mut buf = Vec::with_capacity((meta.len() as usize).min(1024 * 1024));
    file.take(MAX_BACKUP_FILE_BYTES + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > MAX_BACKUP_FILE_BYTES {
        return Err(CoreError::InvalidInput(format!(
            "备份文件过大（超过上限 {} 字节）",
            MAX_BACKUP_FILE_BYTES
        )));
    }
    Ok(buf)
}

fn load_backup_package_bounded(file_path: &Path) -> CoreResult<ProfileBackupPackage> {
    let raw = read_backup_bytes_bounded(file_path)?;
    let text = String::from_utf8_lossy(&raw);
    let trimmed = text.trim_start_matches('\u{feff}');
    parse_backup_package_lenient(trimmed)
}

/// Inspects non-empty custom actions contained in a backup file prior to import.
pub fn inspect_backup_custom_actions(file_path: &Path) -> CoreResult<Vec<CustomActionItem>> {
    let package = load_backup_package_bounded(file_path)?;
    Ok(package
        .custom_actions
        .into_iter()
        .filter(|a| !a.name.trim().is_empty() && !a.command_or_path.trim().is_empty())
        .collect())
}

/// Imports a profile backup.
///
/// `allow_custom_actions` must be explicitly granted by the user (or host
/// confirmation flow); when false, imported commands are counted but discarded.
pub fn import_package(
    file_path: &Path,
    settings_mgr: &mut SettingsManager,
    db: &DatabaseService,
    allow_custom_actions: bool,
) -> CoreResult<ImportCounts> {
    import_package_with_secret_protector(file_path, settings_mgr, db, allow_custom_actions, |pin| {
        Ok(pin.to_string())
    })
}

/// Imports a profile backup while protecting runtime secrets via `protector`
/// before persisting `settings.json`, avoiding any transient plaintext write.
pub fn import_package_with_secret_protector(
    file_path: &Path,
    settings_mgr: &mut SettingsManager,
    db: &DatabaseService,
    allow_custom_actions: bool,
    protector: impl Fn(&str) -> CoreResult<String>,
) -> CoreResult<ImportCounts> {
    let package = load_backup_package_bounded(file_path)?;

    let MergeResult {
        tags_added,
        items_added,
    } =
        db.merge_backup_tags_and_items(&package.custom_tags, &package.pinned_and_tagged_snippets)?;

    let mut counts = ImportCounts {
        tags_added,
        snippets_added: items_added,
        actions_merged: 0,
        actions_skipped: 0,
    };

    if allow_custom_actions {
        let mut existing: std::collections::HashSet<String> = settings_mgr
            .settings
            .custom_actions
            .iter()
            .map(|a| {
                format!(
                    "{}|{}",
                    a.name.to_lowercase(),
                    a.command_or_path.to_lowercase()
                )
            })
            .collect();
        for action in package.custom_actions {
            if action.name.trim().is_empty() || action.command_or_path.trim().is_empty() {
                counts.actions_skipped += 1;
                continue;
            }
            let key = format!(
                "{}|{}",
                action.name.to_lowercase(),
                action.command_or_path.to_lowercase()
            );
            if existing.insert(key) {
                settings_mgr.settings.custom_actions.push(action);
                counts.actions_merged += 1;
            } else {
                counts.actions_skipped += 1;
            }
        }
    } else {
        counts.actions_skipped = package.custom_actions.len();
    }

    settings_mgr.settings.deduplicate_on_copy = package.deduplicate_on_copy;
    if package.max_history_count > 0 {
        settings_mgr.settings.max_history_count = package.max_history_count;
    }
    if !package.custom_privacy_blacklist.trim().is_empty() {
        settings_mgr.settings.custom_privacy_blacklist = package.custom_privacy_blacklist;
    }
    if let Some(theme) = theme_from_str(&package.theme_mode) {
        settings_mgr.settings.theme_mode = theme;
    }
    if let Some(backdrop) = backdrop_from_str(&package.backdrop_material) {
        settings_mgr.settings.backdrop_material = backdrop;
    }
    settings_mgr.settings.enable_sound_effects = package.enable_sound_effects;
    settings_mgr.settings.auto_mask_sensitive_data = package.auto_mask_sensitive_data;
    settings_mgr.settings.sensitive_handling = Some(if package.auto_mask_sensitive_data {
        SensitiveHandling::Mask
    } else {
        SensitiveHandling::Show
    });
    settings_mgr.try_save_with_secret_protector(protector)?;

    Ok(counts)
}

// ============================================================================
// Full encrypted `.cvbak` backup API (R-02b)
// ============================================================================

/// Maximum total extracted payload size accepted when unpacking a `.cvbak` backup (2 GiB).
pub const MAX_FULL_BACKUP_EXTRACT_BYTES: u64 = 2 * 1024 * 1024 * 1024;

const PENDING_RESTORE_DIR_NAME: &str = ".pending_restore";
const RESOURCE_SUBDIRS: &[&str] = &["images", "app-icons", "file-icons", "sounds"];
const BACKUP_WHITELIST_FILES: &[&str] = &["manifest.json", "clipboard.db", "settings.json"];
const MAX_NOTE_CHARS: usize = 1000;

#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

/// Summary returned after exporting a full `.cvbak` backup archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FullBackupSummary {
    pub manifest: FullBackupManifest,
    pub output_bytes: u64,
}

/// Counts returned after merging a full `.cvbak` backup into local state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FullMergeResult {
    pub tags_added: usize,
    pub items_added: usize,
    pub policies_merged: usize,
    pub images_restored: usize,
    pub actions_merged: usize,
    pub actions_skipped: usize,
}

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(tag: &str) -> CoreResult<Self> {
        let seq = BACKUP_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "clipvertex_full_backup_{tag}_{}_{seq}",
            std::process::id()
        ));
        if path.exists() {
            let _ = fs::remove_dir_all(&path);
        }
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

fn sanitize_note(raw: &str) -> String {
    raw.trim().chars().take(MAX_NOTE_CHARS).collect()
}

fn parse_item_type_strict(raw: &str) -> Option<ItemType> {
    ItemType::from_str(raw).ok()
}

fn parse_ocr_status(raw: &str) -> OcrStatus {
    match raw.trim().to_ascii_lowercase().as_str() {
        "done" => OcrStatus::Done,
        "empty" => OcrStatus::Empty,
        "failed" => OcrStatus::Failed,
        _ => OcrStatus::Pending,
    }
}

fn is_unc_path(raw: &str) -> bool {
    raw.starts_with(r"\\") || raw.starts_with("//")
}

fn strip_outer_quotes(raw: &str) -> &str {
    if raw.len() >= 2
        && ((raw.starts_with('"') && raw.ends_with('"'))
            || (raw.starts_with('\'') && raw.ends_with('\'')))
    {
        &raw[1..raw.len() - 1]
    } else {
        raw
    }
}

fn is_dangerous_custom_action(action: &CustomActionItem) -> bool {
    let name = action.name.trim();
    let cmd = action.command_or_path.trim();
    if name.is_empty() || cmd.is_empty() {
        return true;
    }
    if name.chars().any(|c| c == '\0' || c.is_control())
        || cmd.chars().any(|c| c == '\0' || c.is_control())
    {
        return true;
    }
    let unquoted = strip_outer_quotes(cmd).trim();
    unquoted.is_empty() || is_unc_path(cmd) || is_unc_path(unquoted)
}

fn table_exists(conn: &Connection, table_name: &str) -> CoreResult<bool> {
    let found: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1 LIMIT 1",
            params![table_name],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

fn table_columns_lower(conn: &Connection, table_name: &str) -> CoreResult<HashSet<String>> {
    let mut cols = HashSet::new();
    let sql = format!("PRAGMA table_info({table_name})");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
    for row in rows {
        cols.insert(row?.to_ascii_lowercase());
    }
    Ok(cols)
}

fn validate_sqlite_clipboard_db(db_path: &Path) -> CoreResult<()> {
    let meta = fs::symlink_metadata(db_path).map_err(|_| {
        CoreError::InvalidInput("backup archive is missing clipboard.db".to_string())
    })?;
    if is_symlink_or_reparse(&meta) || !meta.is_file() {
        return Err(CoreError::InvalidInput(
            "backup clipboard.db is not a regular file".to_string(),
        ));
    }
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.busy_timeout(Duration::from_secs(3))?;
    let integrity: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
    if !integrity.eq_ignore_ascii_case("ok") {
        return Err(CoreError::InvalidInput(format!(
            "backup clipboard.db integrity check failed: {integrity}"
        )));
    }
    if !table_exists(&conn, "ClipboardItems")? {
        return Err(CoreError::InvalidInput(
            "backup clipboard.db is missing ClipboardItems table".to_string(),
        ));
    }
    let cols = table_columns_lower(&conn, "ClipboardItems")?;
    for required in ["itemtype", "content", "summary", "createdat"] {
        if !cols.contains(required) {
            return Err(CoreError::InvalidInput(format!(
                "backup clipboard.db is missing required column: {required}"
            )));
        }
    }
    let _: i64 = conn.query_row("SELECT COUNT(*) FROM ClipboardItems", [], |r| r.get(0))?;
    Ok(())
}

fn copy_resource_dir_for_staging(
    src_root: &Path,
    dst_root: &Path,
    folder: &str,
) -> CoreResult<u64> {
    let src_dir = src_root.join(folder);
    let src_meta = match fs::symlink_metadata(&src_dir) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(CoreError::Io(e)),
    };
    if is_symlink_or_reparse(&src_meta) || !src_meta.is_dir() {
        return Ok(0);
    }

    let dst_dir = dst_root.join(folder);
    let mut copied_bytes = 0u64;
    let mut created_dst = false;

    for entry in fs::read_dir(&src_dir)? {
        let entry = entry?;
        let src_path = entry.path();
        let meta = match fs::symlink_metadata(&src_path) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if is_symlink_or_reparse(&meta) || !meta.is_file() {
            continue;
        }
        let Ok(file_name) = entry.file_name().into_string() else {
            continue;
        };
        let rel = format!("{folder}/{file_name}");
        if cvbak::validate_archive_entry_name(&rel).is_err() {
            continue;
        }
        if !created_dst {
            fs::create_dir_all(&dst_dir)?;
            created_dst = true;
        }
        let dst_path = dst_dir.join(&file_name);
        let len = fs::copy(&src_path, &dst_path)?;
        copied_bytes = copied_bytes.saturating_add(len);
    }

    Ok(copied_bytes)
}

fn restore_missing_resource_files(
    src_root: &Path,
    dst_root: &Path,
    folder: &str,
) -> CoreResult<usize> {
    let src_dir = src_root.join(folder);
    let src_meta = match fs::symlink_metadata(&src_dir) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(CoreError::Io(e)),
    };
    if is_symlink_or_reparse(&src_meta) || !src_meta.is_dir() {
        return Ok(0);
    }

    let dst_dir = dst_root.join(folder);
    let mut restored = 0usize;

    for entry in fs::read_dir(&src_dir)? {
        let entry = entry?;
        let src_path = entry.path();
        let meta = match fs::symlink_metadata(&src_path) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if is_symlink_or_reparse(&meta) || !meta.is_file() {
            continue;
        }
        let Ok(file_name) = entry.file_name().into_string() else {
            continue;
        };
        let rel = format!("{folder}/{file_name}");
        if cvbak::validate_archive_entry_name(&rel).is_err() {
            continue;
        }
        let dst_path = match folder {
            "images" => resolve_image_path(dst_root, &rel),
            "app-icons" => resolve_app_icon_path(dst_root, &rel),
            _ => Some(dst_dir.join(&file_name)),
        };
        let Some(dst_path) = dst_path else {
            continue;
        };
        if fs::symlink_metadata(&dst_path).is_ok() {
            continue;
        }
        if !dst_dir.exists() {
            fs::create_dir_all(&dst_dir)?;
        }
        let mut src_file = fs::File::open(&src_path)?;
        let mut dst_file = match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dst_path)
        {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(CoreError::Io(e)),
        };
        if let Err(err) = std::io::copy(&mut src_file, &mut dst_file) {
            let _ = fs::remove_file(&dst_path);
            return Err(CoreError::Io(err));
        }
        restored += 1;
    }

    Ok(restored)
}

fn count_snapshot_items(db_path: &Path) -> CoreResult<(i64, i64, i64, i64)> {
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let (total_count, text_count, image_count, file_count) = conn.query_row(
        "SELECT \
             COUNT(*), \
             COALESCE(SUM(CASE WHEN LOWER(ItemType) IN ('text', 'code') THEN 1 ELSE 0 END), 0), \
             COALESCE(SUM(CASE WHEN LOWER(ItemType) IN ('image', 'png', 'picture') THEN 1 ELSE 0 END), 0), \
             COALESCE(SUM(CASE WHEN LOWER(ItemType) IN ('file', 'files') THEN 1 ELSE 0 END), 0) \
         FROM ClipboardItems",
        [],
        |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
            ))
        },
    )?;
    Ok((total_count, text_count, image_count, file_count))
}

fn read_backup_tags(conn: &Connection) -> CoreResult<Vec<CustomTagItem>> {
    if !table_exists(conn, "CustomTags")? {
        return Ok(Vec::new());
    }
    let mut stmt =
        conn.prepare("SELECT TagName, TagIcon, SortOrder, CreatedAt FROM CustomTags ORDER BY SortOrder ASC, Id ASC")?;
    let rows = stmt.query_map([], |r| {
        Ok(CustomTagItem {
            id: 0,
            tag_name: r.get::<_, String>(0)?,
            tag_icon: r
                .get::<_, Option<String>>(1)?
                .unwrap_or_else(|| "🏷️".to_string()),
            sort_order: r.get::<_, Option<i32>>(2)?.unwrap_or(0),
            created_at: r
                .get::<_, Option<String>>(3)?
                .unwrap_or_else(now_iso_string),
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn read_backup_policies(conn: &Connection) -> CoreResult<Vec<AppPolicyRule>> {
    if !table_exists(conn, "AppPolicies")? {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT ProcessName, DisplayName, Flags, Origin, UpdatedAt FROM AppPolicies ORDER BY ProcessName ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        let flags_raw = r.get::<_, i64>(2)?;
        let origin_raw = r.get::<_, Option<String>>(3)?.unwrap_or_default();
        Ok(AppPolicyRule {
            process_name: r.get(0)?,
            display_name: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
            flags: AppPolicyFlags::from_bits_truncate(flags_raw.clamp(0, i64::from(u8::MAX)) as u8),
            origin: AppPolicyOrigin::from_str_lossy(&origin_raw),
            updated_at: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn col_or_default(cols: &HashSet<String>, col: &str, default_expr: &str) -> String {
    if cols.contains(&col.to_ascii_lowercase()) {
        col.to_string()
    } else {
        default_expr.to_string()
    }
}

fn read_backup_items(conn: &Connection) -> CoreResult<Vec<ClipboardItem>> {
    let cols = table_columns_lower(conn, "ClipboardItems")?;
    let sql = format!(
        "SELECT {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {} \
         FROM ClipboardItems",
        col_or_default(&cols, "ItemType", "''"),
        col_or_default(&cols, "Content", "''"),
        col_or_default(&cols, "Summary", "''"),
        col_or_default(&cols, "SourceApp", "''"),
        col_or_default(&cols, "SourceProcess", "''"),
        col_or_default(&cols, "CreatedAt", "''"),
        col_or_default(&cols, "IsPinned", "0"),
        col_or_default(&cols, "CharCount", "0"),
        col_or_default(&cols, "Sha256", "''"),
        col_or_default(&cols, "CustomTag", "''"),
        col_or_default(&cols, "OcrText", "''"),
        col_or_default(&cols, "OcrStatus", "'Pending'"),
        col_or_default(&cols, "SourceIcon", "''"),
        col_or_default(&cols, "IsFavorite", "0"),
        col_or_default(&cols, "UseCount", "1"),
        col_or_default(&cols, "UpdatedAt", "''"),
        col_or_default(&cols, "Note", "''"),
        col_or_default(&cols, "RichFormat", "''"),
        col_or_default(&cols, "RichContent", "''"),
    );

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], |r| {
        let item_type_raw: String = r.get(0)?;
        let Some(item_type) = parse_item_type_strict(&item_type_raw) else {
            return Ok(None);
        };
        let created_at = r.get::<_, Option<String>>(5)?.unwrap_or_default();
        let updated_at_raw = r.get::<_, Option<String>>(15)?.unwrap_or_default();
        let updated_at = if updated_at_raw.trim().is_empty() {
            created_at.clone()
        } else {
            updated_at_raw
        };
        Ok(Some(ClipboardItem {
            id: 0,
            item_type,
            content: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
            summary: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
            source_app: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
            source_process: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
            created_at,
            is_pinned: r.get::<_, Option<i64>>(6)?.unwrap_or(0) == 1,
            char_count: r.get::<_, Option<i64>>(7)?.unwrap_or(0),
            sha256: r.get::<_, Option<String>>(8)?.unwrap_or_default(),
            custom_tag: r.get::<_, Option<String>>(9)?.unwrap_or_default(),
            ocr_text: r.get::<_, Option<String>>(10)?.unwrap_or_default(),
            ocr_status: parse_ocr_status(&r.get::<_, Option<String>>(11)?.unwrap_or_default()),
            source_icon: r.get::<_, Option<String>>(12)?.unwrap_or_default(),
            is_favorite: r.get::<_, Option<i64>>(13)?.unwrap_or(0) == 1,
            use_count: r.get::<_, Option<i64>>(14)?.unwrap_or(1).max(1),
            updated_at,
            note: r.get::<_, Option<String>>(16)?.unwrap_or_default(),
            rich_format: r.get::<_, Option<String>>(17)?.unwrap_or_default(),
            rich_content: r.get::<_, Option<String>>(18)?.unwrap_or_default(),
            full_image_path: String::new(),
            full_source_icon_path: String::new(),
            is_ocr_keyword_matched: false,
        }))
    })?;

    let mut out = Vec::new();
    for row in rows {
        if let Some(item) = row? {
            out.push(item);
        }
    }
    Ok(out)
}

fn read_tar_bounded(tar_path: &Path) -> CoreResult<Vec<u8>> {
    let meta = fs::metadata(tar_path)?;
    if meta.len() > MAX_CVBAK_BYTES {
        return Err(CoreError::InvalidInput(format!(
            "备份归档过大（{} 字节），超过上限 {} 字节",
            meta.len(),
            MAX_CVBAK_BYTES
        )));
    }
    let file = fs::File::open(tar_path)?;
    let mut buf = Vec::with_capacity((meta.len() as usize).min(64 * 1024 * 1024));
    file.take(MAX_CVBAK_BYTES + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > MAX_CVBAK_BYTES {
        return Err(CoreError::InvalidInput(format!(
            "备份归档过大（超过上限 {} 字节）",
            MAX_CVBAK_BYTES
        )));
    }
    Ok(buf)
}

fn extract_cvbak_to_dir(
    path: &Path,
    password: Option<&str>,
    dest_dir: &Path,
) -> CoreResult<cvbak::CvbakHeader> {
    let (header, tar_bytes) = cvbak::read_cvbak_payload(path, password)?;
    let tar_guard = TempDirGuard::new("tar")?;
    let tar_path = tar_guard.path().join("payload.tar");
    fs::write(&tar_path, &tar_bytes)?;
    drop(tar_bytes);
    cvbak::extract_tar_safely(&tar_path, dest_dir, MAX_FULL_BACKUP_EXTRACT_BYTES)?;
    Ok(header)
}

fn merge_settings_from_backup(
    settings_path: &Path,
    settings_mgr: &mut SettingsManager,
    allow_custom_actions: bool,
) -> CoreResult<(usize, usize)> {
    let meta = match fs::symlink_metadata(settings_path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((0, 0)),
        Err(e) => return Err(CoreError::Io(e)),
    };
    if is_symlink_or_reparse(&meta) || !meta.is_file() {
        return Ok((0, 0));
    }
    let raw = read_backup_bytes_bounded(settings_path)?;
    let text = String::from_utf8_lossy(&raw);
    let trimmed = text.trim_start_matches('\u{feff}');
    let mut root: Value = serde_json::from_str(trimmed)?;
    let Some(obj) = root.as_object_mut() else {
        return Ok((0, 0));
    };

    let actions_val = obj.remove("CustomActions");
    let backup_actions: Vec<CustomActionItem> = deserialize_lenient_vec(actions_val);

    let mut actions_merged = 0usize;
    let mut actions_skipped = 0usize;
    if allow_custom_actions {
        let mut existing: HashSet<String> = settings_mgr
            .settings
            .custom_actions
            .iter()
            .map(|a| {
                format!(
                    "{}|{}",
                    a.name.trim().to_lowercase(),
                    a.command_or_path.trim().to_lowercase()
                )
            })
            .collect();
        for action in backup_actions {
            if is_dangerous_custom_action(&action) {
                actions_skipped += 1;
                continue;
            }
            let key = format!(
                "{}|{}",
                action.name.trim().to_lowercase(),
                action.command_or_path.trim().to_lowercase()
            );
            if existing.insert(key) {
                settings_mgr.settings.custom_actions.push(action);
                actions_merged += 1;
            } else {
                actions_skipped += 1;
            }
        }
    } else {
        actions_skipped = backup_actions.len();
    }

    // Apply only non-sensitive preference fields present in the backup JSON.
    // Never overwrite `lan_peer_pin`, `storage_directory`, or `follow_app_directory`.
    if let Some(v) = obj.get("DeduplicateOnCopy").and_then(Value::as_bool) {
        settings_mgr.settings.deduplicate_on_copy = v;
    }
    if let Some(v) = obj.get("MaxHistoryCount").and_then(Value::as_i64) {
        if v > 0 && v <= i64::from(i32::MAX) {
            settings_mgr.settings.max_history_count = v as i32;
        }
    }
    if let Some(v) = obj.get("CustomPrivacyBlacklist").and_then(Value::as_str) {
        if !v.trim().is_empty() {
            settings_mgr.settings.custom_privacy_blacklist = v.to_string();
        }
    }
    if let Some(v) = obj.get("ThemeMode").and_then(Value::as_str) {
        if let Some(theme) = theme_from_str(v) {
            settings_mgr.settings.theme_mode = theme;
        }
    }
    if let Some(v) = obj.get("BackdropMaterial").and_then(Value::as_str) {
        if let Some(backdrop) = backdrop_from_str(v) {
            settings_mgr.settings.backdrop_material = backdrop;
        }
    }
    if let Some(v) = obj.get("EnableSoundEffects").and_then(Value::as_bool) {
        settings_mgr.settings.enable_sound_effects = v;
    }
    if let Some(v) = obj.get("CopySoundEnabled").and_then(Value::as_bool) {
        settings_mgr.settings.copy_sound_enabled = Some(v);
    }
    if let Some(v) = obj.get("PasteSoundEnabled").and_then(Value::as_bool) {
        settings_mgr.settings.paste_sound_enabled = Some(v);
    }
    if let Some(v) = obj.get("SoundPreset").and_then(Value::as_str) {
        if let Some(preset) = sound_preset_from_str(v) {
            settings_mgr.settings.sound_preset = preset;
        }
    }
    if let Some(v) = obj.get("SensitiveHandling").and_then(Value::as_str) {
        if let Some(mode) = sensitive_handling_from_str(v) {
            settings_mgr.settings.sensitive_handling = Some(mode);
            settings_mgr.settings.auto_mask_sensitive_data = mode != SensitiveHandling::Show;
        }
    } else if let Some(v) = obj.get("AutoMaskSensitiveData").and_then(Value::as_bool) {
        settings_mgr.settings.auto_mask_sensitive_data = v;
        settings_mgr.settings.sensitive_handling = Some(if v {
            SensitiveHandling::Mask
        } else {
            SensitiveHandling::Show
        });
    }
    if let Some(v) = obj.get("SortMode").and_then(Value::as_str) {
        if let Some(sort) = sort_mode_from_str(v) {
            settings_mgr.settings.sort_mode = sort;
        }
    }
    if let Some(v) = obj.get("CardDensity").and_then(Value::as_str) {
        if let Some(density) = card_density_from_str(v) {
            settings_mgr.settings.card_density = density;
        }
    }
    if let Some(v) = obj.get("MaxStorageMb").and_then(Value::as_u64) {
        if v <= u64::from(u32::MAX) {
            settings_mgr.settings.max_storage_mb = v as u32;
        }
    }
    if let Some(v) = obj.get("MaxTextMb").and_then(Value::as_u64) {
        if (1..=64).contains(&v) {
            settings_mgr.settings.max_text_mb = v as u32;
        }
    }
    if let Some(v) = obj.get("MaxImageMb").and_then(Value::as_u64) {
        if v <= 128 {
            settings_mgr.settings.max_image_mb = v as u32;
        }
    }
    if let Some(v) = obj.get("CopyThenHide").and_then(Value::as_bool) {
        settings_mgr.settings.copy_then_hide = v;
    }
    if let Some(v) = obj.get("ClearFiltersOnOpen").and_then(Value::as_bool) {
        settings_mgr.settings.clear_filters_on_open = v;
    }
    if let Some(v) = obj.get("ScrollToTopOnOpen").and_then(Value::as_bool) {
        settings_mgr.settings.scroll_to_top_on_open = v;
    }

    Ok((actions_merged, actions_skipped))
}

fn sensitive_handling_from_str(raw: &str) -> Option<SensitiveHandling> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "skip" => Some(SensitiveHandling::Skip),
        "mask" => Some(SensitiveHandling::Mask),
        "show" => Some(SensitiveHandling::Show),
        _ => None,
    }
}

fn sort_mode_from_str(raw: &str) -> Option<SortMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "updatedatdesc" => Some(SortMode::UpdatedAtDesc),
        "createdatdesc" => Some(SortMode::CreatedAtDesc),
        "usecountdesc" => Some(SortMode::UseCountDesc),
        _ => None,
    }
}

fn card_density_from_str(raw: &str) -> Option<CardDensity> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "compact" => Some(CardDensity::Compact),
        "standard" => Some(CardDensity::Standard),
        "comfortable" => Some(CardDensity::Comfortable),
        _ => None,
    }
}

fn sound_preset_from_str(raw: &str) -> Option<SoundPreset> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "tap" => Some(SoundPreset::Tap),
        "drop" => Some(SoundPreset::Drop),
        "chime" => Some(SoundPreset::Chime),
        "custom" => Some(SoundPreset::Custom),
        _ => None,
    }
}

/// Returns `true` when `path` begins with the `CVBAK2` magic header or has a
/// `.cvbak` extension (case-insensitive).
pub fn is_cvbak_file(path: &Path) -> bool {
    if let Ok(mut file) = fs::File::open(path) {
        let mut magic = [0u8; 6];
        if file.read_exact(&mut magic).is_ok() && &magic == CVBAK_MAGIC {
            return true;
        }
    }
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cvbak"))
}

/// Reads custom quick-command items from inside a `.cvbak` archive so the UI
/// can show an explicit SEC-08 confirmation prompt before merging them.
pub fn inspect_full_backup_custom_actions(
    path: &Path,
    password: Option<&str>,
) -> CoreResult<Vec<CustomActionItem>> {
    let extract_guard = TempDirGuard::new("inspect_actions")?;
    let extract_dir = extract_guard.path();
    let _header = extract_cvbak_to_dir(path, password, extract_dir)?;
    let settings_path = extract_dir.join("settings.json");
    let meta = match fs::symlink_metadata(&settings_path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(CoreError::Io(e)),
    };
    if is_symlink_or_reparse(&meta) || !meta.is_file() {
        return Ok(Vec::new());
    }
    let raw = read_backup_bytes_bounded(&settings_path)?;
    let text = String::from_utf8_lossy(&raw);
    let trimmed = text.trim_start_matches('\u{feff}');
    let mut root: Value = serde_json::from_str(trimmed)?;
    let Some(obj) = root.as_object_mut() else {
        return Ok(Vec::new());
    };
    let actions: Vec<CustomActionItem> = deserialize_lenient_vec(obj.remove("CustomActions"));
    Ok(actions
        .into_iter()
        .filter(|a| !is_dangerous_custom_action(a))
        .collect())
}

/// Reads the plaintext header/manifest of a `.cvbak` backup without requiring
/// the decryption password.
pub fn inspect_full_backup(path: &Path) -> CoreResult<FullBackupInfo> {
    cvbak::inspect_cvbak_file(path)
}

/// Exports a full `.cvbak` backup containing a consistent SQLite snapshot,
/// sanitized `settings.json` (with `lan_peer_pin` cleared), and resource dirs.
pub fn export_full_backup(
    out_path: &Path,
    settings_mgr: &SettingsManager,
    db: &DatabaseService,
    password: Option<&str>,
) -> CoreResult<FullBackupSummary> {
    if let Some("") = password {
        return Err(CoreError::InvalidInput(
            "backup password cannot be empty".to_string(),
        ));
    }

    let stage_guard = TempDirGuard::new("export_stage")?;
    let stage_dir = stage_guard.path();

    db.checkpoint_truncate()?;
    let snapshot_db = stage_dir.join("clipboard.db");
    let src_conn = Connection::open(db.db_path())?;
    src_conn.busy_timeout(Duration::from_secs(5))?;
    let snapshot_db_str = snapshot_db.to_string_lossy().into_owned();
    src_conn.execute("VACUUM INTO ?1", params![snapshot_db_str])?;
    drop(src_conn);

    // Force `lan_peer_pin` to empty in the exported snapshot (never leak secrets).
    settings_mgr.try_save_to_with_secret_protector(&stage_dir.join("settings.json"), |_| {
        Ok(String::new())
    })?;

    let storage_dir = db.storage_dir();
    let mut resource_bytes = 0u64;
    for &folder in RESOURCE_SUBDIRS {
        resource_bytes = resource_bytes.saturating_add(copy_resource_dir_for_staging(
            &storage_dir,
            stage_dir,
            folder,
        )?);
    }

    let (total_count, text_count, image_count, file_count) = count_snapshot_items(&snapshot_db)?;
    let encryption = if password.is_some() {
        "password"
    } else {
        "none"
    }
    .to_string();
    let manifest = FullBackupManifest {
        format_version: CVBAK_FORMAT_VERSION,
        app_version: APP_VERSION.to_string(),
        exported_at: now_iso_string(),
        encryption,
        total_count,
        text_count,
        image_count,
        file_count,
        resource_bytes,
    };

    let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
    fs::write(stage_dir.join("manifest.json"), manifest_bytes)?;

    let tar_guard = TempDirGuard::new("export_tar")?;
    let tar_path = tar_guard.path().join("backup.tar");
    cvbak::pack_directory_to_tar(stage_dir, &tar_path)?;
    let tar_bytes = read_tar_bounded(&tar_path)?;
    cvbak::write_cvbak_file(out_path, &tar_bytes, manifest.clone(), password)?;

    let output_bytes = fs::metadata(out_path)?.len();
    Ok(FullBackupSummary {
        manifest,
        output_bytes,
    })
}

/// Merges a `.cvbak` full backup into the live database, resource directories,
/// and settings while preserving existing local metadata and secrets.
pub fn merge_full_backup(
    path: &Path,
    password: Option<&str>,
    settings_mgr: &mut SettingsManager,
    db: &DatabaseService,
    allow_custom_actions: bool,
    protector: impl Fn(&str) -> CoreResult<String>,
) -> CoreResult<FullMergeResult> {
    let extract_guard = TempDirGuard::new("merge_extract")?;
    let extract_dir = extract_guard.path();
    let _header = extract_cvbak_to_dir(path, password, extract_dir)?;

    let backup_db_path = extract_dir.join("clipboard.db");
    validate_sqlite_clipboard_db(&backup_db_path)?;

    let backup_conn =
        Connection::open_with_flags(&backup_db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let backup_tags = read_backup_tags(&backup_conn)?;
    let backup_policies = read_backup_policies(&backup_conn)?;
    let backup_items = read_backup_items(&backup_conn)?;
    drop(backup_conn);

    let storage_dir = db.storage_dir();
    let mut images_restored = 0usize;
    for &folder in RESOURCE_SUBDIRS {
        let count = restore_missing_resource_files(extract_dir, &storage_dir, folder)?;
        if folder == "images" {
            images_restored = count;
        }
    }

    db.checkpoint_truncate()?;
    let mut local_conn = Connection::open(db.db_path())?;
    local_conn.execute_batch(
        "PRAGMA secure_delete = ON;
         PRAGMA journal_mode = WAL;
         PRAGMA busy_timeout = 3000;",
    )?;
    let tx = local_conn.transaction()?;

    let mut tags_added = 0usize;
    for t in &backup_tags {
        let name = t.tag_name.trim();
        if name.is_empty() {
            continue;
        }
        let icon = if t.tag_icon.trim().is_empty() {
            "🏷️"
        } else {
            t.tag_icon.trim()
        };
        let created = if t.created_at.trim().is_empty() {
            now_iso_string()
        } else {
            t.created_at.clone()
        };
        let inserted = tx.execute(
            "INSERT OR IGNORE INTO CustomTags (TagName, TagIcon, SortOrder, CreatedAt) \
             VALUES (?1, ?2, ?3, ?4)",
            params![name, icon, t.sort_order, created],
        )?;
        tags_added += inserted;
    }

    let mut policies_merged = 0usize;
    for p in &backup_policies {
        let process_name = normalize_process_name(&p.process_name);
        if process_name.is_empty() {
            continue;
        }
        let display_name = p.display_name.trim();
        let flags = i64::from(AppPolicyFlags::from_bits_truncate(p.flags.bits()).bits());
        let origin = p.origin.as_str();
        let updated_at = if p.updated_at.trim().is_empty() {
            now_iso_string()
        } else {
            p.updated_at.clone()
        };
        let inserted = tx.execute(
            "INSERT OR IGNORE INTO AppPolicies (ProcessName, DisplayName, Flags, Origin, UpdatedAt) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![process_name, display_name, flags, origin, updated_at],
        )?;
        policies_merged += inserted;
    }

    let mut items_added = 0usize;
    for item in &backup_items {
        if item.content.is_empty() {
            continue;
        }
        if item.item_type.is_image() && resolve_image_path(&storage_dir, &item.content).is_none() {
            continue;
        }

        let exists: bool = if !item.sha256.trim().is_empty() {
            tx.query_row(
                "SELECT 1 FROM ClipboardItems WHERE Sha256 = ?1 AND Content = ?2 LIMIT 1",
                params![item.sha256, item.content],
                |_| Ok(()),
            )
            .optional()?
            .is_some()
        } else {
            tx.query_row(
                "SELECT 1 FROM ClipboardItems \
                 WHERE (Sha256 IS NULL OR Sha256 = '') AND Content = ?1 AND LOWER(ItemType) = LOWER(?2) LIMIT 1",
                params![item.content, item.item_type.as_str()],
                |_| Ok(()),
            )
            .optional()?
            .is_some()
        };
        if exists {
            continue;
        }

        let created = if item.created_at.trim().is_empty() {
            now_iso_string()
        } else {
            item.created_at.clone()
        };
        let updated = if item.updated_at.trim().is_empty() {
            created.clone()
        } else {
            item.updated_at.clone()
        };
        let chars = if item.char_count > 0 {
            item.char_count
        } else {
            item.content.chars().count() as i64
        };
        let safe_icon = if resolve_app_icon_path(&storage_dir, &item.source_icon).is_some() {
            item.source_icon.as_str()
        } else {
            ""
        };
        let clean_note = sanitize_note(&item.note);
        let use_count = item.use_count.max(1);

        tx.execute(
            "INSERT INTO ClipboardItems \
             (ItemType, Content, Summary, SourceApp, SourceProcess, CreatedAt, IsPinned, \
              CharCount, Sha256, CustomTag, OcrText, OcrStatus, SourceIcon, IsFavorite, \
              UseCount, UpdatedAt, Note, RichFormat, RichContent) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)",
            params![
                item.item_type.as_str(),
                item.content,
                item.summary,
                item.source_app,
                item.source_process,
                created,
                i64::from(item.is_pinned),
                chars,
                item.sha256,
                item.custom_tag,
                item.ocr_text,
                item.ocr_status.as_str(),
                safe_icon,
                i64::from(item.is_favorite),
                use_count,
                updated,
                clean_note,
                item.rich_format,
                item.rich_content,
            ],
        )?;
        items_added += 1;
    }

    tx.commit()?;
    drop(local_conn);

    let (actions_merged, actions_skipped) = merge_settings_from_backup(
        &extract_dir.join("settings.json"),
        settings_mgr,
        allow_custom_actions,
    )?;
    settings_mgr.try_save_with_secret_protector(protector)?;

    Ok(FullMergeResult {
        tags_added,
        items_added,
        policies_merged,
        images_restored,
        actions_merged,
        actions_skipped,
    })
}

/// Validates and stages a `.cvbak` backup into `<storage_dir>/.pending_restore`
/// so [`apply_pending_restore_if_present`] can atomically swap it on restart.
pub fn stage_overwrite_backup(
    path: &Path,
    password: Option<&str>,
    storage_dir: &Path,
) -> CoreResult<FullBackupManifest> {
    let extract_guard = TempDirGuard::new("stage_overwrite")?;
    let extract_dir = extract_guard.path();
    let header = extract_cvbak_to_dir(path, password, extract_dir)?;

    let manifest_path = extract_dir.join("manifest.json");
    let manifest_meta = fs::symlink_metadata(&manifest_path).map_err(|_| {
        CoreError::InvalidInput("backup archive is missing manifest.json".to_string())
    })?;
    if is_symlink_or_reparse(&manifest_meta) || !manifest_meta.is_file() {
        return Err(CoreError::InvalidInput(
            "backup manifest.json is not a regular file".to_string(),
        ));
    }
    let manifest_bytes = read_backup_bytes_bounded(&manifest_path)?;
    let manifest: FullBackupManifest = serde_json::from_slice(&manifest_bytes)?;
    if manifest.format_version != CVBAK_FORMAT_VERSION {
        return Err(CoreError::InvalidInput(format!(
            "unsupported backup manifest version: {}",
            manifest.format_version
        )));
    }
    if manifest != header.manifest {
        return Err(CoreError::InvalidInput(
            "backup manifest.json does not match authenticated container header".to_string(),
        ));
    }

    validate_sqlite_clipboard_db(&extract_dir.join("clipboard.db"))?;

    fs::create_dir_all(storage_dir)?;
    let seq = BACKUP_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_pending = storage_dir.join(format!(
        "{PENDING_RESTORE_DIR_NAME}.tmp.{}.{seq}",
        std::process::id()
    ));
    let pending_dir = storage_dir.join(PENDING_RESTORE_DIR_NAME);

    let stage_res = (|| -> CoreResult<()> {
        fs::create_dir_all(&tmp_pending)?;
        for &file_name in BACKUP_WHITELIST_FILES {
            let src = extract_dir.join(file_name);
            if let Ok(meta) = fs::symlink_metadata(&src) {
                if !is_symlink_or_reparse(&meta) && meta.is_file() {
                    fs::copy(&src, tmp_pending.join(file_name))?;
                }
            }
        }
        for &folder in RESOURCE_SUBDIRS {
            // Always create resource subdirs so restoring a text-only backup clears
            // stale images/icons/sounds from the previous installation.
            fs::create_dir_all(tmp_pending.join(folder))?;
            copy_resource_dir_for_staging(extract_dir, &tmp_pending, folder)?;
        }
        Ok(())
    })();

    if let Err(err) = stage_res {
        let _ = fs::remove_dir_all(&tmp_pending);
        return Err(err);
    }

    if pending_dir.exists() {
        fs::remove_dir_all(&pending_dir)?;
    }
    if let Err(err) = fs::rename(&tmp_pending, &pending_dir) {
        let _ = fs::remove_dir_all(&tmp_pending);
        return Err(CoreError::Io(err));
    }

    Ok(manifest)
}

/// Applies a previously staged `.pending_restore` snapshot to `storage_dir`
/// before opening the database. Returns `true` if a restore was applied.
pub fn apply_pending_restore_if_present(storage_dir: &Path) -> CoreResult<bool> {
    apply_pending_restore_inner(storage_dir, None)
}

/// Applies a staged `.pending_restore` snapshot and merges safe preferences
/// from `.pending_restore/settings.json` into `settings_root` (preserving local
/// storage path, `lan_peer_pin`, and `custom_actions`).
pub fn apply_pending_restore_with_settings(
    storage_dir: &Path,
    settings_root: &Path,
) -> CoreResult<bool> {
    apply_pending_restore_inner(storage_dir, Some(settings_root))
}

fn apply_pending_restore_inner(
    storage_dir: &Path,
    settings_root: Option<&Path>,
) -> CoreResult<bool> {
    let pending_dir = storage_dir.join(PENDING_RESTORE_DIR_NAME);
    let pending_meta = match fs::symlink_metadata(&pending_dir) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(CoreError::Io(e)),
    };
    if is_symlink_or_reparse(&pending_meta) || !pending_meta.is_dir() {
        return Ok(false);
    }

    let pending_db = pending_dir.join("clipboard.db");
    validate_sqlite_clipboard_db(&pending_db)?;

    let live_db = storage_dir.join("clipboard.db");
    let backup_db = storage_dir.join("clipboard.db.bak");
    let wal_file = storage_dir.join("clipboard.db-wal");
    let wal_backup = storage_dir.join("clipboard.db-wal.bak");
    let shm_file = storage_dir.join("clipboard.db-shm");
    let shm_backup = storage_dir.join("clipboard.db-shm.bak");

    let had_live_db = live_db.is_file();
    let had_wal = wal_file.is_file();
    let had_shm = shm_file.is_file();

    if had_live_db {
        let _ = fs::remove_file(&backup_db);
        fs::rename(&live_db, &backup_db)?;
    }
    if had_wal {
        let _ = fs::remove_file(&wal_backup);
        if let Err(err) = fs::rename(&wal_file, &wal_backup) {
            if had_live_db {
                let _ = fs::rename(&backup_db, &live_db);
            }
            return Err(CoreError::Io(err));
        }
    }
    if had_shm {
        let _ = fs::remove_file(&shm_backup);
        if let Err(err) = fs::rename(&shm_file, &shm_backup) {
            if had_wal {
                let _ = fs::rename(&wal_backup, &wal_file);
            }
            if had_live_db {
                let _ = fs::rename(&backup_db, &live_db);
            }
            return Err(CoreError::Io(err));
        }
    }

    let rollback_db = || {
        let _ = fs::rename(&live_db, &pending_db);
        if had_live_db {
            let _ = fs::rename(&backup_db, &live_db);
        }
        if had_wal {
            let _ = fs::rename(&wal_backup, &wal_file);
        }
        if had_shm {
            let _ = fs::rename(&shm_backup, &shm_file);
        }
    };

    if let Err(err) = fs::rename(&pending_db, &live_db) {
        rollback_db();
        return Err(CoreError::Io(err));
    }

    let seq = BACKUP_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut swapped_dirs: Vec<(PathBuf, Option<PathBuf>, PathBuf)> = Vec::new();
    for &folder in RESOURCE_SUBDIRS {
        let src_dir = pending_dir.join(folder);
        let dst_dir = storage_dir.join(folder);
        let src_meta = match fs::symlink_metadata(&src_dir) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                rollback_resource_dirs(&swapped_dirs);
                rollback_db();
                return Err(CoreError::Io(e));
            }
        };
        if is_symlink_or_reparse(&src_meta) || !src_meta.is_dir() {
            continue;
        }
        let had_dst = dst_dir.exists();
        let old_backup = if had_dst {
            let p = storage_dir.join(format!("{folder}.old.{}.{seq}", std::process::id()));
            if p.exists() {
                let _ = fs::remove_dir_all(&p);
            }
            if let Err(err) = fs::rename(&dst_dir, &p) {
                rollback_resource_dirs(&swapped_dirs);
                rollback_db();
                return Err(CoreError::Io(err));
            }
            Some(p)
        } else {
            None
        };
        if let Err(err) = fs::rename(&src_dir, &dst_dir) {
            if let Some(ref old_p) = old_backup {
                let _ = fs::rename(old_p, &dst_dir);
            }
            rollback_resource_dirs(&swapped_dirs);
            rollback_db();
            return Err(CoreError::Io(err));
        }
        swapped_dirs.push((dst_dir, old_backup, src_dir));
    }

    // Merge safe preferences from staged settings.json before removing `.pending_restore`.
    if let Some(root) = settings_root {
        let staged_settings = pending_dir.join("settings.json");
        if staged_settings.is_file() {
            let mut mgr = SettingsManager::load_with_root_no_save(root.to_path_buf());
            let portable_cfg = mgr.portable_config_path();
            let cfg_path = if portable_cfg.is_file() {
                portable_cfg
            } else {
                crate::settings::get_local_app_data_dir()
                    .join("ClipVertex")
                    .join("settings.json")
            };
            let raw_existing_pin = fs::read_to_string(&cfg_path)
                .ok()
                .and_then(|s| serde_json::from_str::<Value>(s.trim_start_matches('\u{feff}')).ok())
                .and_then(|v| {
                    v.get("LanPeerPin")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .unwrap_or_default();
            if merge_settings_from_backup(&staged_settings, &mut mgr, false).is_ok() {
                let _ = mgr.try_save_with_secret_protector(|_| Ok(raw_existing_pin.clone()));
            }
        }
    }

    // Commit succeeded: remove superseded WAL/SHM backups, old resource dirs, and staging dir.
    let _ = fs::remove_file(&wal_backup);
    let _ = fs::remove_file(&shm_backup);
    for (_, old_opt, _) in swapped_dirs {
        if let Some(old_dir) = old_opt {
            let _ = fs::remove_dir_all(&old_dir);
        }
    }
    let _ = fs::remove_dir_all(&pending_dir);
    Ok(true)
}

fn rollback_resource_dirs(swapped: &[(PathBuf, Option<PathBuf>, PathBuf)]) {
    for (dst_dir, old_backup, pending_src) in swapped.iter().rev() {
        let _ = fs::rename(dst_dir, pending_src);
        if let Some(old_p) = old_backup {
            let _ = fs::rename(old_p, dst_dir);
        }
    }
}
