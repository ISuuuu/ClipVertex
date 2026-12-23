//! Redacted diagnostic report builder (R-12).
//!
//! Outputs stable camelCase English JSON keys for bug reports without leaking
//! any secrets, user-entered text, custom commands, blacklists or absolute
//! filesystem paths containing user names.

use std::path::Path;

use serde::Serialize;

use crate::models::{now_iso_string, AppSettings, DbStats};
use crate::settings::get_portable_data_dir;
use crate::APP_VERSION;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticReport {
    pub generated_at: String,
    pub app_version: &'static str,
    pub install_kind: &'static str,
    pub os: &'static str,
    pub arch: &'static str,
    pub windows_version: String,
    pub storage_location: &'static str,
    pub settings: DiagnosticSettingsSnapshot,
    pub history: DiagnosticHistoryStats,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticSettingsSnapshot {
    pub window_mode: String,
    pub theme_mode: String,
    pub backdrop_material: String,
    pub language: String,
    pub max_history_count: i32,
    pub history_retention_days: i32,
    pub max_storage_mb: u32,
    pub sort_mode: String,
    pub sensitive_handling: String,
    pub deduplicate_on_copy: bool,
    pub enable_hover_preview: bool,
    pub start_with_windows: bool,
    pub takeover_win_v: bool,
    pub hide_tray_and_taskbar: bool,
    pub auto_check_update: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticHistoryStats {
    pub db_size_bytes: u64,
    pub total_count: i64,
    pub pinned_count: i64,
    pub image_count: i64,
    pub images_size_bytes: u64,
}

fn normalize_dir(path: &Path) -> String {
    path.to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .replace('/', "\\")
        .to_ascii_lowercase()
}

/// Classifies the storage directory without returning any path text.
pub fn classify_storage_location(
    storage_dir: &Path,
    app_root: &Path,
    local_app_data: &Path,
) -> &'static str {
    let target = normalize_dir(storage_dir);
    if target == normalize_dir(&get_portable_data_dir(app_root)) {
        return "portable";
    }
    if target == normalize_dir(&local_app_data.join("ClipVertex").join("Data")) {
        return "appdata";
    }
    "custom"
}

/// Builds a redacted diagnostic snapshot suitable for copying into an issue.
pub fn build_diagnostic_report(
    settings: &AppSettings,
    stats: DbStats,
    install_kind: &'static str,
    windows_version: impl Into<String>,
    app_root: &Path,
    local_app_data: &Path,
) -> DiagnosticReport {
    let storage_dir = Path::new(settings.storage_directory.trim());
    let storage_location = classify_storage_location(storage_dir, app_root, local_app_data);
    let sensitive_handling = format!("{:?}", settings.effective_sensitive_handling());
    let sort_mode = format!("{:?}", settings.sort_mode);

    DiagnosticReport {
        generated_at: now_iso_string(),
        app_version: APP_VERSION,
        install_kind,
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        windows_version: windows_version.into(),
        storage_location,
        settings: DiagnosticSettingsSnapshot {
            window_mode: settings.window_mode.as_str().to_string(),
            theme_mode: settings.theme_mode.as_str().to_string(),
            backdrop_material: settings.backdrop_material.as_str().to_string(),
            language: settings.language.clone(),
            max_history_count: settings.max_history_count,
            history_retention_days: settings.history_retention_days,
            max_storage_mb: settings.max_storage_mb,
            sort_mode,
            sensitive_handling,
            deduplicate_on_copy: settings.deduplicate_on_copy,
            enable_hover_preview: settings.enable_hover_preview,
            start_with_windows: settings.start_with_windows,
            takeover_win_v: settings.takeover_win_v,
            hide_tray_and_taskbar: settings.hide_tray_and_taskbar,
            auto_check_update: settings.auto_check_update,
        },
        history: DiagnosticHistoryStats {
            db_size_bytes: stats.db_size_bytes,
            total_count: stats.total_count,
            pinned_count: stats.pinned_count,
            image_count: stats.image_count,
            images_size_bytes: stats.images_size_bytes,
        },
    }
}

/// Formats a [`DiagnosticReport`] as pretty-printed JSON.
pub fn format_diagnostic_report_json(report: &DiagnosticReport) -> String {
    serde_json::to_string_pretty(report).unwrap_or_else(|_| "{}".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{SensitiveHandling, SortMode};

    #[test]
    fn classify_storage_location_redacts_paths() {
        let app_root = Path::new(r"C:\Apps\ClipVertex");
        let local = Path::new(r"C:\Users\Alice\AppData\Local");

        assert_eq!(
            classify_storage_location(Path::new(r"c:\apps\clipvertex\data\"), app_root, local),
            "portable"
        );
        assert_eq!(
            classify_storage_location(
                Path::new(r"C:\Users\Alice\AppData\Local\ClipVertex\Data"),
                app_root,
                local
            ),
            "appdata"
        );
        assert_eq!(
            classify_storage_location(Path::new(r"D:\SecretUser\MyClips"), app_root, local),
            "custom"
        );
    }

    #[test]
    fn report_excludes_secrets_and_absolute_paths() {
        let settings = AppSettings {
            storage_directory: r"C:\Users\SecretAlice\CustomClips".to_string(),
            lan_peer_pin: "SUPER_SECRET_PIN_1234".to_string(),
            scratchpad_content: "PRIVATE_SCRATCHPAD_NOTE".to_string(),
            custom_privacy_blacklist: "my-secret-app.exe".to_string(),
            custom_background_image_path: r"C:\Users\SecretAlice\wall.png".to_string(),
            sensitive_handling: Some(SensitiveHandling::Skip),
            sort_mode: SortMode::UseCountDesc,
            max_storage_mb: 1024,
            ..Default::default()
        };
        let stats = DbStats {
            db_size_bytes: 4096,
            total_count: 12,
            pinned_count: 3,
            image_count: 2,
            images_size_bytes: 8192,
        };
        let report = build_diagnostic_report(
            &settings,
            stats,
            "portable",
            "Windows 11 24H2 (26100)",
            Path::new(r"C:\Apps\ClipVertex"),
            Path::new(r"C:\Users\SecretAlice\AppData\Local"),
        );
        let json = format_diagnostic_report_json(&report);
        assert!(!json.contains("SUPER_SECRET_PIN_1234"));
        assert!(!json.contains("PRIVATE_SCRATCHPAD_NOTE"));
        assert!(!json.contains("my-secret-app.exe"));
        assert!(!json.contains("SecretAlice"));
        assert!(!json.contains("wall.png"));
        assert!(!json.contains("ms-screenclip:"));
        assert!(json.contains("\"storageLocation\": \"custom\""));
        assert!(json.contains("\"sensitiveHandling\": \"Skip\""));
        assert!(json.contains("\"sortMode\": \"UseCountDesc\""));
        assert!(json.contains("\"maxStorageMb\": 1024"));
        assert!(json.contains("\"totalCount\": 12"));
    }
}
