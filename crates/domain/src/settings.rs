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
use std::sync::atomic::{AtomicU64, Ordering};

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

/// Returns the portable `data` directory under `app_root`.
pub fn get_portable_data_dir(app_root: &Path) -> PathBuf {
    app_root.join("data")
}

/// Prefer `<app_root>\\data` when the executable directory is writable,
/// otherwise fall back to `%LOCALAPPDATA%\\ClipVertex\\Data`.
pub fn get_default_storage_path_for(app_root: &Path) -> PathBuf {
    default_storage_path_for(app_root, &get_local_app_data_dir())
}

fn default_storage_path_for(app_root: &Path, local_app_data: &Path) -> PathBuf {
    let probe = app_root.join(".write_test.tmp");
    if fs::write(&probe, b"ok").is_ok() {
        let _ = fs::remove_file(&probe);
        return get_portable_data_dir(app_root);
    }
    local_app_data.join("ClipVertex").join("Data")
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
        Self::load_with_local_data(app_root, get_local_app_data_dir(), true)
    }

    /// Loads settings and ensures storage directories exist without overwriting
    /// `settings.json` on disk (useful during pre-UI startup checks).
    pub fn load_with_root_no_save(app_root: PathBuf) -> Self {
        Self::load_with_local_data(app_root, get_local_app_data_dir(), false)
    }

    pub fn load_with_local_data(app_root: PathBuf, local_app_data: PathBuf, persist: bool) -> Self {
        let (settings, report, should_save) =
            load_settings_from_root_with_local_data(&app_root, &local_app_data);
        let mut manager = Self {
            app_root,
            settings,
            report,
        };
        manager.ensure_storage_directory_ready_with_local_data(&local_app_data);
        if persist && should_save {
            // Persist the normalized config so the next launch is deterministic.
            let _ = manager.save_with_local_data(&local_app_data);
        }
        manager
    }

    pub fn app_root(&self) -> &Path {
        &self.app_root
    }

    pub fn portable_config_path(&self) -> PathBuf {
        get_portable_data_dir(&self.app_root).join("settings.json")
    }

    pub fn storage_dir(&self) -> PathBuf {
        PathBuf::from(&self.settings.storage_directory)
    }

    pub fn ensure_storage_directory_ready(&mut self) {
        self.ensure_storage_directory_ready_with_local_data(&get_local_app_data_dir());
    }

    fn ensure_storage_directory_ready_with_local_data(&mut self, local_app_data: &Path) {
        if self.settings.follow_app_directory || self.settings.storage_directory.trim().is_empty() {
            let default = default_storage_path_for(&self.app_root, local_app_data);
            self.settings.storage_directory = default.to_string_lossy().into_owned();
        }
        let dir = PathBuf::from(&self.settings.storage_directory);
        let _ = fs::create_dir_all(&dir);
        let _ = fs::create_dir_all(dir.join("images"));
    }

    pub fn save(&self) -> CoreResult<()> {
        self.save_with_local_data(&get_local_app_data_dir())
    }

    /// Saves settings atomically, transforming `lan_peer_pin` via `protector`
    /// only on the serialized snapshot so the in-memory plaintext stays intact.
    pub fn save_with_secret_protector(&self, protector: impl Fn(&str) -> String) -> CoreResult<()> {
        self.try_save_with_secret_protector(|pin| Ok(protector(pin)))
    }

    /// Fallible variant of [`Self::save_with_secret_protector`]: if `protector`
    /// fails, returns `Err` without overwriting the existing config file.
    pub fn try_save_with_secret_protector(
        &self,
        protector: impl Fn(&str) -> CoreResult<String>,
    ) -> CoreResult<()> {
        self.try_save_with_local_data_and_protector(&get_local_app_data_dir(), protector)
    }

    pub fn save_with_local_data(&self, local_app_data: &Path) -> CoreResult<()> {
        self.try_save_with_local_data_and_protector(local_app_data, |pin| Ok(pin.to_string()))
    }

    pub fn save_with_local_data_and_protector(
        &self,
        local_app_data: &Path,
        protector: impl Fn(&str) -> String,
    ) -> CoreResult<()> {
        self.try_save_with_local_data_and_protector(local_app_data, |pin| Ok(protector(pin)))
    }

    pub fn try_save_with_local_data_and_protector(
        &self,
        local_app_data: &Path,
        protector: impl Fn(&str) -> CoreResult<String>,
    ) -> CoreResult<()> {
        let portable = self.portable_config_path();
        match self.try_save_to_with_secret_protector(&portable, &protector) {
            Ok(()) => Ok(()),
            Err(CoreError::Io(err)) if err.kind() == ErrorKind::PermissionDenied => {
                let fallback = local_app_data.join("ClipVertex").join("settings.json");
                if normalize_path_str(&portable.to_string_lossy())
                    == normalize_path_str(&fallback.to_string_lossy())
                {
                    return Err(CoreError::Io(err));
                }
                self.try_save_to_with_secret_protector(&fallback, &protector)
            }
            Err(err) => Err(err),
        }
    }

    pub fn save_to(&self, target: &Path) -> CoreResult<()> {
        self.try_save_to_with_secret_protector(target, |pin| Ok(pin.to_string()))
    }

    /// Atomically writes settings to `target` while transforming `lan_peer_pin`
    /// only in the serialized snapshot.
    pub fn save_to_with_secret_protector(
        &self,
        target: &Path,
        protector: impl Fn(&str) -> String,
    ) -> CoreResult<()> {
        self.try_save_to_with_secret_protector(target, |pin| Ok(protector(pin)))
    }

    /// Fallible variant of [`Self::save_to_with_secret_protector`]: transforms
    /// `lan_peer_pin` before serialization and refuses to overwrite `target` on error.
    pub fn try_save_to_with_secret_protector(
        &self,
        target: &Path,
        protector: impl Fn(&str) -> CoreResult<String>,
    ) -> CoreResult<()> {
        let mut snapshot = self.settings.clone();
        snapshot.window_opacity = normalize_window_opacity(snapshot.window_opacity);
        snapshot.lan_peer_pin = protector(&snapshot.lan_peer_pin)?;
        let bytes = serde_json::to_vec_pretty(&snapshot)?;
        write_atomic(target, &bytes)
    }

    pub fn set_follow_app_directory(&mut self, follow: bool, migrate: bool) -> bool {
        self.set_follow_app_directory_with_db(follow, migrate, None)
            .unwrap_or(false)
    }

    pub fn set_follow_app_directory_with_db(
        &mut self,
        follow: bool,
        migrate: bool,
        db: Option<&DatabaseService>,
    ) -> CoreResult<bool> {
        self.set_follow_app_directory_with_db_and_protector(follow, migrate, db, |pin| {
            Ok(pin.to_string())
        })
    }

    /// Returns whether toggling `follow_app_directory` to `follow` requires
    /// moving files from the current storage directory.
    pub fn needs_follow_app_dir_migration(&self, follow: bool) -> bool {
        if !follow {
            return false;
        }
        let app_storage = get_default_storage_path_for(&self.app_root);
        let app_storage_str = app_storage.to_string_lossy();
        normalize_path_str(&app_storage_str) != normalize_path_str(&self.settings.storage_directory)
    }

    /// Updates `follow_app_directory` and persists via `protector` so runtime
    /// secrets are never written in plaintext even transiently.
    pub fn set_follow_app_directory_with_db_and_protector(
        &mut self,
        follow: bool,
        migrate: bool,
        db: Option<&DatabaseService>,
        protector: impl Fn(&str) -> CoreResult<String>,
    ) -> CoreResult<bool> {
        self.settings.follow_app_directory = follow;
        if follow {
            let app_storage = get_default_storage_path_for(&self.app_root);
            let app_storage_str = app_storage.to_string_lossy().into_owned();
            if normalize_path_str(&app_storage_str)
                != normalize_path_str(&self.settings.storage_directory)
            {
                return self.update_storage_directory_with_db_and_protector(
                    &app_storage_str,
                    migrate,
                    db,
                    protector,
                );
            }
        }
        self.try_save_with_secret_protector(protector)?;
        Ok(false)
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
        self.update_storage_directory_with_db_and_protector(new_path, migrate, db, |pin| {
            Ok(pin.to_string())
        })
    }

    /// Switches the storage directory and persists settings via `protector`.
    pub fn update_storage_directory_with_db_and_protector(
        &mut self,
        new_path: &str,
        migrate: bool,
        db: Option<&DatabaseService>,
        protector: impl Fn(&str) -> CoreResult<String>,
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
        self.try_save_with_secret_protector(protector)?;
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

    let copy_if_missing = |name: &str| -> CoreResult<()> {
        let src = old_path.join(name);
        if src.is_file() {
            let dest = new_path.join(name);
            if !dest.exists() {
                fs::copy(&src, &dest)?;
            }
        }
        Ok(())
    };

    copy_if_missing("clipboard.db")?;
    copy_if_missing("clipboard.db-wal")?;

    copy_subdir_if_missing(old_path, new_path, "images")?;
    copy_subdir_if_missing(old_path, new_path, "app-icons")?;
    Ok(())
}

fn copy_subdir_if_missing(old_root: &Path, new_root: &Path, sub: &str) -> CoreResult<()> {
    let old_dir = old_root.join(sub);
    if !old_dir.is_dir() {
        return Ok(());
    }
    let new_dir = new_root.join(sub);
    fs::create_dir_all(&new_dir)?;
    for entry in fs::read_dir(&old_dir)?.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name() else {
            continue;
        };
        let dest = new_dir.join(name);
        if !dest.exists() {
            fs::copy(&path, &dest)?;
        }
    }
    Ok(())
}

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);
static BACKUP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

fn write_atomic(target: &Path, bytes: &[u8]) -> CoreResult<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = temp_path_for(target);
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
    if let Err(err) = fs::rename(&tmp, target) {
        let _ = fs::remove_file(&tmp);
        return Err(CoreError::Io(err));
    }
    Ok(())
}

fn temp_path_for(target: &Path) -> PathBuf {
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "settings.json".to_string());
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    target.with_file_name(format!("{name}.tmp.{}.{seq}", std::process::id()))
}

fn backup_corrupt(path: &Path) -> Option<PathBuf> {
    let stamp = Local::now().format("%Y%m%d_%H%M%S_%3f");
    let seq = BACKUP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "settings.json".to_string());
    let backup = path.with_file_name(format!("{name}.corrupt.{stamp}.{seq}.bak"));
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
    obj.retain(|_, v| !v.is_null());
    if let Some(Value::Array(actions)) = obj.get_mut("CustomActions") {
        for item in actions.iter_mut() {
            if let Some(item_obj) = item.as_object_mut() {
                item_obj.retain(|_, v| !v.is_null());
            }
        }
    }
    coerce_enum_field(obj, "ThemeMode", THEME_VALUES, "Dark");
    coerce_enum_field(obj, "WindowMode", WINDOW_VALUES, "Sidebar");
    coerce_enum_field(obj, "BackdropMaterial", BACKDROP_VALUES, "Default");
    coerce_enum_field(obj, "MonitorStrategy", MONITOR_VALUES, "FollowCursor");
}

fn parse_settings_bytes_with_meta(bytes: &[u8]) -> Option<(AppSettings, bool)> {
    let text = String::from_utf8_lossy(bytes);
    let trimmed = text.trim_start_matches('\u{feff}');
    let mut value: Value = serde_json::from_str(trimmed).ok()?;
    sanitize_settings_value(&mut value);
    let had_follow_prop = value
        .as_object()
        .is_some_and(|obj| obj.contains_key("FollowAppDirectory"));
    let settings = serde_json::from_value::<AppSettings>(value).ok()?;
    Some((settings, had_follow_prop))
}

fn dir_has_db(dir: &Path) -> bool {
    dir.join("clipboard.db").is_file()
}

fn dir_has_legacy_data(dir: &Path) -> bool {
    if dir_has_db(dir) {
        return true;
    }
    let images = dir.join("images");
    images.is_dir()
        && fs::read_dir(images)
            .ok()
            .is_some_and(|mut entries| entries.any(|e| e.ok().is_some_and(|f| f.path().is_file())))
}

fn try_migrate_first_legacy_data(candidates: &[&Path], dest: &Path) -> bool {
    for src in candidates {
        if dir_has_legacy_data(src) && migrate_storage_directory(src, dest, None).is_ok() {
            return true;
        }
    }
    false
}

fn load_settings_from_root_with_local_data(
    app_root: &Path,
    local_app_data: &Path,
) -> (AppSettings, SettingsLoadReport, bool) {
    let data_dir = get_portable_data_dir(app_root);
    let local = data_dir.join("settings.json");
    let legacy_root_config = app_root.join("settings.json");
    let local_clipvertex = local_app_data.join("ClipVertex").join("settings.json");

    let (target, loaded_from_legacy, loaded_from_app_root) = if local.exists() {
        (local.clone(), false, false)
    } else if legacy_root_config.exists() {
        (legacy_root_config, true, true)
    } else if local_clipvertex.exists() {
        (local_clipvertex, true, false)
    } else {
        (local.clone(), false, false)
    };

    let mut report = SettingsLoadReport {
        loaded_from_legacy,
        ..Default::default()
    };

    let mut had_follow_prop = false;
    let mut parsed_ok = false;
    let mut should_save = true;

    let mut settings = if target.exists() {
        match fs::read(&target) {
            Ok(bytes) => match parse_settings_bytes_with_meta(&bytes) {
                Some((mut parsed, has_follow)) => {
                    parsed.window_opacity = normalize_window_opacity(parsed.window_opacity);
                    parsed.portable_mode = true;
                    had_follow_prop = has_follow;
                    parsed_ok = true;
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
                // Do not clobber the user's file on a transient OS read failure.
                should_save = false;
                AppSettings::default()
            }
        }
    } else {
        AppSettings::default()
    };

    let default_root = default_storage_path_for(app_root, local_app_data);
    let default_root_str = default_root.to_string_lossy().into_owned();
    let app_root_str = app_root.to_string_lossy().into_owned();

    if parsed_ok {
        let original_dir = settings.storage_directory.clone();
        let norm_orig = normalize_path_str(&original_dir);
        let is_legacy_default =
            !original_dir.trim().is_empty() && norm_orig == normalize_path_str(&app_root_str);

        if !had_follow_prop {
            let is_same_root = original_dir.trim().is_empty()
                || norm_orig == normalize_path_str(&default_root_str);
            let orig_has_db =
                !original_dir.trim().is_empty() && dir_has_db(Path::new(&original_dir));
            let target_has_db = dir_has_db(&default_root) || dir_has_db(app_root);
            let moved_portable = !original_dir.trim().is_empty()
                && !is_legacy_default
                && !orig_has_db
                && target_has_db;
            settings.follow_app_directory = is_same_root || is_legacy_default || moved_portable;
        }

        if settings.follow_app_directory {
            if !local.exists() && !dir_has_db(&default_root) {
                if dir_has_db(app_root) {
                    if try_migrate_first_legacy_data(&[app_root], &default_root) {
                        report.migrated_storage = true;
                    }
                } else if loaded_from_legacy
                    && is_legacy_default
                    && !loaded_from_app_root
                    && try_migrate_first_legacy_data(&[Path::new(&original_dir)], &default_root)
                {
                    report.migrated_storage = true;
                }
            } else if !dir_has_db(&default_root)
                && dir_has_db(app_root)
                && try_migrate_first_legacy_data(&[app_root], &default_root)
            {
                report.migrated_storage = true;
            }
            settings.storage_directory = default_root_str;

            if !settings.custom_background_image_path.trim().is_empty()
                && !Path::new(&settings.custom_background_image_path).exists()
            {
                if let Some(fname) = Path::new(&settings.custom_background_image_path).file_name() {
                    let candidate_data = default_root.join("Wallpapers").join(fname);
                    let candidate_root = app_root.join("Wallpapers").join(fname);
                    if candidate_data.exists() {
                        settings.custom_background_image_path =
                            candidate_data.to_string_lossy().into_owned();
                    } else if candidate_root.exists() {
                        settings.custom_background_image_path =
                            candidate_root.to_string_lossy().into_owned();
                    }
                }
            }
        } else if settings.storage_directory.trim().is_empty() {
            settings.follow_app_directory = true;
            settings.storage_directory = default_root_str;
        }
    } else {
        settings.storage_directory = default_root_str;
        if !target.exists()
            && !local.exists()
            && !dir_has_db(&default_root)
            && dir_has_db(app_root)
            && try_migrate_first_legacy_data(&[app_root], &default_root)
        {
            report.migrated_storage = true;
        }
    }

    (settings, report, should_save)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn needs_follow_app_dir_migration_detects_only_cross_dir_enable() {
        let root =
            std::env::temp_dir().join(format!("clipvertex_follow_mig_{}", std::process::id()));
        let mut mgr = SettingsManager::load_with_root_no_save(root.clone());
        let default_dir = get_default_storage_path_for(&root)
            .to_string_lossy()
            .into_owned();
        mgr.settings.storage_directory = default_dir;

        assert!(!mgr.needs_follow_app_dir_migration(false));
        assert!(!mgr.needs_follow_app_dir_migration(true));

        mgr.settings.storage_directory = root.join("custom_storage").to_string_lossy().into_owned();
        assert!(!mgr.needs_follow_app_dir_migration(false));
        assert!(mgr.needs_follow_app_dir_migration(true));

        let _ = std::fs::remove_dir_all(&root);
    }
}
