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

use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::database::{DatabaseService, MergeResult};
use crate::error::{CoreError, CoreResult};
use crate::models::{
    now_iso_string, sha256_hex, BackdropMode, ClipboardItem, CustomActionItem, CustomTagItem,
    ThemeKind,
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
    settings_mgr.try_save_with_secret_protector(protector)?;

    Ok(counts)
}
