//! Settings load/save with v3.9/v4.1 compatibility, corruption recovery and
//! crash-safe atomic writes.
//!
//! * Legacy configs are parsed leniently: missing fields fall back to defaults,
//!   unknown fields are ignored, unknown enum spellings are coerced.
//! * A corrupt `settings.json` is renamed/copied to
//!   `settings.json.corrupt.<timestamp>.bak` before defaults are used, and the
//!   recovery is reported through [`SettingsManager::report`].
//! * Saving writes a sibling temp file, `fsync`s it, then atomically replaces
//!   the target (on Windows `std::fs::rename` maps to `MoveFileExW` with
//!   `MOVEFILE_REPLACE_EXISTING`).
//! * Directory migration checkpoints the WAL (`TRUNCATE`) before copying so no
//!   committed rows are stranded in `-wal`.

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use chrono::Local;
use serde_json::Value;

use crate::database::DatabaseService;
use crate::error::{CoreError, CoreResult};
use crate::models::AppSettings;
use crate::theme::normalize_window_opacity;

#[derive(Debug, Clone, Default)]
pub struct SettingsLoadReport {
    pub loaded_from_legacy: bool,
    pub recovered_from_corrupt: bool,
    pub corrupt_backup: Option<PathBuf>,
    pub migrated_storage: bool,
}

pub fn get_app_root_directory() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if dir.exists() {
                return dir.to_path_buf();
            }
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

pub fn get_local_app_data_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(get_app_root_directory)
}

/// Prefer the portable directory next to the executable when it is writable,
/// otherwise fall back to `%LOCALAPPDATA%\\ClipVertex\\Data`.
pub fn get_default_storage_path_for(app_root: &Path) -> PathBuf {
    let probe = app_root.join(".write_test.tmp");
    if fs::write(&probe, b"ok").is_ok() {
        let _ = fs::remove_file(&probe);
        return app_root.to_path_buf();
    }
    get_local_app_data_dir().join("ClipVertex").join("Data")
}

fn normalize_path_str(path: &str) -> String {
    path.trim_end_matches(['\\', '/']).to_ascii_lowercase()
}

pub struct SettingsManager {
    app_root: PathBuf,
    pub settings: AppSettings,
    pub report: SettingsLoadReport,
}

impl SettingsManager {
    pub fn load_default() -> Self {
        Self::load_with_root(get_app_root_directory())
    }

    pub fn load_with_root(app_root: PathBuf) -> Self {
        let (settings, report) = load_settings_from_root(&app_root);
        let mut manager = Self {
            app_root,
            settings,
            report,
        };
        manager.ensure_storage_directory_ready();
        // Persist the normalized config so the next launch is deterministic.
        let _ = manager.save();
        manager
    }

    pub fn app_root(&self) -> &Path {
        &self.app_root
    }

    pub fn portable_config_path(&self) -> PathBuf {
        self.app_root.join("settings.json")
    }

    pub fn storage_dir(&self) -> PathBuf {
        PathBuf::from(&self.settings.storage_directory)
    }

    pub fn ensure_storage_directory_ready(&mut self) {
        if self.settings.follow_app_directory || self.settings.storage_directory.trim().is_empty() {
            let default = get_default_storage_path_for(&self.app_root);
            self.settings.storage_directory = default.to_string_lossy().into_owned();
        }
        let dir = PathBuf::from(&self.settings.storage_directory);
        let _ = fs::create_dir_all(&dir);
        let _ = fs::create_dir_all(dir.join("images"));
    }

    pub fn save(&self) -> CoreResult<()> {
        self.save_to(&self.portable_config_path())
    }

    pub fn save_to(&self, target: &Path) -> CoreResult<()> {
        let mut snapshot = self.settings.clone();
        snapshot.window_opacity = normalize_window_opacity(snapshot.window_opacity);
        let bytes = serde_json::to_vec_pretty(&snapshot)?;
        write_atomic(target, &bytes)
    }

    pub fn set_follow_app_directory(&mut self, follow: bool, migrate: bool) -> bool {
        self.settings.follow_app_directory = follow;
        if follow {
            let app_storage = get_default_storage_path_for(&self.app_root);
            let app_storage_str = app_storage.to_string_lossy().into_owned();
            if normalize_path_str(&app_storage_str)
                != normalize_path_str(&self.settings.storage_directory)
            {
                return self
                    .update_storage_directory_with_db(&app_storage_str, migrate, None)
                    .unwrap_or(false);
            }
        }
        let _ = self.save();
        false
    }

    pub fn update_storage_directory(&mut self, new_path: &str, migrate: bool) -> bool {
        self.update_storage_directory_with_db(new_path, migrate, None)
            .unwrap_or(false)
    }

    /// Switches the storage directory. When `migrate` is true and a live
    /// database is supplied, its WAL is checkpointed before copying.
    pub fn update_storage_directory_with_db(
        &mut self,
        new_path: &str,
        migrate: bool,
        db: Option<&DatabaseService>,
    ) -> CoreResult<bool> {
        let trimmed = new_path.trim().trim_end_matches(['\\', '/']);
        if trimmed.is_empty() {
            return Ok(false);
        }
        let old_dir = self
            .settings
            .storage_directory
            .trim()
            .trim_end_matches(['\\', '/'])
            .to_string();
        if normalize_path_str(trimmed) == normalize_path_str(&old_dir) {
            return Ok(false);
        }

        let new_pb = PathBuf::from(trimmed);
        fs::create_dir_all(&new_pb)?;
        fs::create_dir_all(new_pb.join("images"))?;

        if migrate && !old_dir.is_empty() {
            migrate_storage_directory(Path::new(&old_dir), &new_pb, db)?;
            self.report.migrated_storage = true;
        }

        self.settings.storage_directory = trimmed.to_string();
        self.save()?;
        Ok(true)
    }
}

/// Copies a storage directory (database + images) to a new location.
///
/// If a live `db` handle is provided it is checkpointed first; this is the only
/// safe way to copy a WAL-mode SQLite database that other threads still use.
pub fn migrate_storage_directory(
    old_path: &Path,
    new_path: &Path,
    db: Option<&DatabaseService>,
) -> CoreResult<()> {
    if normalize_path_str(&old_path.to_string_lossy())
        == normalize_path_str(&new_path.to_string_lossy())
    {
        return Ok(());
    }
    fs::create_dir_all(new_path)?;
    fs::create_dir_all(new_path.join("images"))?;

    if let Some(db) = db {
        db.checkpoint_truncate()?;
    }

    for name in [
        "clipboard.db",
        "clipvault.db",
        "clipboard.db-wal",
        "clipboard.db-shm",
    ] {
        let src = old_path.join(name);
        if !src.is_file() {
            continue;
        }
        let dest = new_path.join(name);
        if !dest.exists() {
            fs::copy(&src, &dest)?;
        }
    }

    let old_images = old_path.join("images");
    if old_images.is_dir() {
        let new_images = new_path.join("images");
        for entry in fs::read_dir(&old_images)?.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name() else {
                continue;
            };
            let dest = new_images.join(name);
            if !dest.exists() {
                fs::copy(&path, &dest)?;
            }
        }
    }
    Ok(())
}

fn write_atomic(target: &Path, bytes: &[u8]) -> CoreResult<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = temp_path_for(target);
    {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    match fs::rename(&tmp, target) {
        Ok(()) => Ok(()),
        Err(err) => {
            // Some platforms refuse to replace an existing target. Fall back to
            // remove-then-rename, still leaving a valid file behind.
            if err.kind() == ErrorKind::AlreadyExists || target.exists() {
                let _ = fs::remove_file(target);
                fs::rename(&tmp, target)?;
                Ok(())
            } else {
                let _ = fs::remove_file(&tmp);
                Err(CoreError::Io(err))
            }
        }
    }
}

fn temp_path_for(target: &Path) -> PathBuf {
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "settings.json".to_string());
    target.with_file_name(format!("{name}.tmp.{}", std::process::id()))
}

fn backup_corrupt(path: &Path) -> Option<PathBuf> {
    let stamp = Local::now().format("%Y%m%d_%H%M%S");
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "settings.json".to_string());
    let backup = path.with_file_name(format!("{name}.corrupt.{stamp}.bak"));
    fs::copy(path, &backup).ok()?;
    Some(backup)
}

const THEME_VALUES: &[&str] = &["Dark", "Light", "Aurora", "Sunset", "Ocean", "Custom"];
const WINDOW_VALUES: &[&str] = &["Sidebar", "Centered"];
const BACKDROP_VALUES: &[&str] = &["Default", "Mica", "Acrylic", "Solid"];
const MONITOR_VALUES: &[&str] = &["FollowCursor", "FollowMouse", "PrimaryOnly", "Primary"];

fn coerce_enum_field(
    obj: &mut serde_json::Map<String, Value>,
    key: &str,
    allowed: &[&str],
    fallback: &str,
) {
    let Some(existing) = obj.get(key) else {
        return;
    };
    let Some(raw) = existing.as_str() else {
        obj.insert(key.to_string(), Value::String(fallback.to_string()));
        return;
    };
    let canonical = allowed
        .iter()
        .find(|candidate| candidate.eq_ignore_ascii_case(raw.trim()))
        .copied()
        .unwrap_or(fallback);
    obj.insert(key.to_string(), Value::String(canonical.to_string()));
}

fn sanitize_settings_value(value: &mut Value) {
    let Some(obj) = value.as_object_mut() else {
        return;
    };
    coerce_enum_field(obj, "ThemeMode", THEME_VALUES, "Dark");
    coerce_enum_field(obj, "WindowMode", WINDOW_VALUES, "Sidebar");
    coerce_enum_field(obj, "BackdropMaterial", BACKDROP_VALUES, "Default");
    coerce_enum_field(obj, "MonitorStrategy", MONITOR_VALUES, "FollowCursor");
}

fn parse_settings_bytes(bytes: &[u8]) -> Option<AppSettings> {
    let text = String::from_utf8_lossy(bytes);
    let trimmed = text.trim_start_matches('\u{feff}');
    let mut value: Value = serde_json::from_str(trimmed).ok()?;
    sanitize_settings_value(&mut value);
    serde_json::from_value::<AppSettings>(value).ok()
}

fn load_settings_from_root(app_root: &Path) -> (AppSettings, SettingsLoadReport) {
    let local = app_root.join("settings.json");
    let legacy_clipvertex = get_local_app_data_dir()
        .join("ClipVertex")
        .join("settings.json");
    let legacy_clipvault = get_local_app_data_dir()
        .join("ClipVault")
        .join("settings.json");

    let (target, loaded_from_legacy) = if local.exists() {
        (local.clone(), false)
    } else if legacy_clipvertex.exists() {
        (legacy_clipvertex, true)
    } else if legacy_clipvault.exists() {
        (legacy_clipvault, true)
    } else {
        (local.clone(), false)
    };

    let mut report = SettingsLoadReport {
        loaded_from_legacy,
        ..Default::default()
    };

    let mut settings = if target.exists() {
        let raw = fs::read(&target);
        match raw {
            Ok(bytes) => match parse_settings_bytes(&bytes) {
                Some(parsed) => {
                    let mut parsed = parsed;
                    parsed.window_opacity = normalize_window_opacity(parsed.window_opacity);
                    parsed.portable_mode = true;
                    parsed
                }
                None => {
                    report.recovered_from_corrupt = true;
                    report.corrupt_backup = backup_corrupt(&target);
                    AppSettings::default()
                }
            },
            Err(_) => {
                report.recovered_from_corrupt = true;
                report.corrupt_backup = backup_corrupt(&target);
                AppSettings::default()
            }
        }
    } else {
        AppSettings::default()
    };

    let default_root = get_default_storage_path_for(app_root);
    let default_root_str = default_root.to_string_lossy().into_owned();
    let had_follow_prop = target.exists() && file_has_key(&target, "FollowAppDirectory");

    if !had_follow_prop {
        let storage = settings.storage_directory.trim();
        settings.follow_app_directory = storage.is_empty()
            || normalize_path_str(storage) == normalize_path_str(&default_root_str);
    }

    if settings.follow_app_directory {
        settings.storage_directory = default_root_str;
    } else if settings.storage_directory.trim().is_empty() {
        settings.follow_app_directory = true;
        settings.storage_directory = default_root_str;
    }

    (settings, report)
}

fn file_has_key(path: &Path, key: &str) -> bool {
    fs::read(path)
        .ok()
        .map(|bytes| {
            let text = String::from_utf8_lossy(&bytes);
            let trimmed = text.trim_start_matches('\u{feff}');
            serde_json::from_str::<Value>(trimmed)
                .ok()
                .and_then(|v| v.as_object().map(|o| o.contains_key(key)))
                .unwrap_or(false)
        })
        .unwrap_or(false)
}
