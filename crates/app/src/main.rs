#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! ClipVertex process entry point (Wave 2-A).
//!
//! Responsibilities: DPI awareness, single-instance wake-up, COM/OLE guards,
//! append-only `crash.log`, then handing control to `ui::host::run_app`.

use std::io::Write;
use std::path::PathBuf;

use domain::settings::{get_app_root_directory, get_portable_data_dir, SettingsManager};
use ui::host::{run_app, HostRuntimeConfig};
use win::com::{ComGuard, OleGuard};
use win::tray::{broadcast_activate_existing, SingleInstanceGuard};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    LoadImageW, MessageBoxW, HICON, IMAGE_ICON, LR_DEFAULTSIZE, LR_SHARED, MB_ICONINFORMATION,
    MB_OK,
};

const MAX_CRASH_LOG_BYTES: u64 = 1024 * 1024;
const MAX_CRASH_ENTRY_BYTES: usize = 8192;

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn append_app_log(path: &std::path::Path, level: &str, entry: &str) {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(meta) = std::fs::metadata(path) {
        if meta.len() >= MAX_CRASH_LOG_BYTES {
            let old_path = path.with_file_name("crash.log.old");
            let _ = std::fs::remove_file(&old_path);
            let _ = std::fs::rename(path, &old_path);
        }
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default();
    let bounded_entry = truncate_utf8_bytes(entry, MAX_CRASH_ENTRY_BYTES);
    let line = format!(
        "[ClipVertex v{} {level} ts={stamp}]\n{bounded_entry}\n----\n",
        domain::APP_VERSION
    );
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all(line.as_bytes()));
}

fn append_crash_log(path: &std::path::Path, entry: &str) {
    append_app_log(path, "panic", entry);
}

fn install_crash_hook(log_path: PathBuf) {
    std::panic::set_hook(Box::new(move |info| {
        append_crash_log(&log_path, &info.to_string());
    }));
}

fn report_startup_error(log_path: &std::path::Path, message: &str, silent: bool) {
    append_crash_log(log_path, message);
    if silent {
        return;
    }
    let title = windows::core::HSTRING::from("ClipVertex Startup Error");
    let body = windows::core::HSTRING::from(message);
    unsafe {
        let _ = MessageBoxW(
            HWND::default(),
            PCWSTR(body.as_ptr()),
            PCWSTR(title.as_ptr()),
            MB_OK | MB_ICONINFORMATION,
        );
    }
}

fn apply_pending_restore_on_startup(
    storage_dir: &std::path::Path,
    settings_root: &std::path::Path,
    log_path: &std::path::Path,
    silent: bool,
) {
    match domain::profile_backup::apply_pending_restore_with_settings(storage_dir, settings_root) {
        Ok(true) => {
            append_app_log(
                log_path,
                "info",
                "Applied staged full backup from .pending_restore before opening database.",
            );
        }
        Ok(false) => {}
        Err(err) => {
            let pending_dir = storage_dir.join(".pending_restore");
            if pending_dir.exists() {
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let quarantine = storage_dir.join(format!(".pending_restore.failed.{stamp}"));
                let _ = std::fs::rename(&pending_dir, &quarantine);
            }
            let message = format!(
                "Failed to apply staged full backup from .pending_restore (original database kept, staged folder quarantined): {err}"
            );
            report_startup_error(log_path, &message, silent);
        }
    }
}

/// Loads the embedded named icon resource `APP_ICON`.
fn load_app_icon() -> Option<HICON> {
    unsafe {
        let instance = GetModuleHandleW(None).ok()?;
        let handle = LoadImageW(
            instance,
            w!("APP_ICON"),
            IMAGE_ICON,
            0,
            0,
            LR_DEFAULTSIZE | LR_SHARED,
        )
        .ok()?;
        if handle.0.is_null() {
            None
        } else {
            Some(HICON(handle.0))
        }
    }
}

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let self_test = args.iter().any(|arg| arg == "--self-test");
    let start_silent = args.iter().any(|arg| arg == "--silent");
    let custom_dir: Option<PathBuf> = args
        .windows(2)
        .find(|pair| pair[0] == "--data-dir")
        .map(|pair| PathBuf::from(&pair[1]));

    let app_root = custom_dir.unwrap_or_else(get_app_root_directory);
    let crash_log = get_portable_data_dir(&app_root).join("crash.log");
    install_crash_hook(crash_log.clone());

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    // The UI thread is an STA (shell dialogs, OLE drag & drop, IME).
    let _ole = OleGuard::new();
    let _com = ComGuard::sta();

    // Only one ClipVertex may own the clipboard listener. A second launch wakes
    // the running instance via the registered broadcast and exits silently.
    let _single_instance = if self_test {
        None
    } else {
        match SingleInstanceGuard::try_acquire() {
            Some(guard) => Some(guard),
            None => {
                broadcast_activate_existing();
                return std::process::ExitCode::SUCCESS;
            }
        }
    };

    let settings_root = app_root.clone();
    let initial_mgr = SettingsManager::load_with_root_no_save(settings_root.clone());
    let storage_dir = initial_mgr.storage_dir();
    if let Err(err) = std::fs::create_dir_all(&storage_dir) {
        report_startup_error(
            &crash_log,
            &format!("Cannot create storage directory: {err}"),
            self_test || start_silent,
        );
        return std::process::ExitCode::FAILURE;
    }

    // Runs only after acquiring the single-instance guard so a second launch or
    // `--self-test` cannot race the running instance's database files.
    if !self_test {
        apply_pending_restore_on_startup(&storage_dir, &settings_root, &crash_log, start_silent);
    }

    let config = HostRuntimeConfig {
        self_test,
        start_silent,
        image_root: storage_dir.join("images"),
        log_path: crash_log.clone(),
        database_root: storage_dir,
        settings_root,
        recovered_from_corrupt: initial_mgr.report.recovered_from_corrupt,
        corrupt_backup: initial_mgr.report.corrupt_backup.clone(),
    };

    if let Err(err) = run_app(config, load_app_icon()) {
        report_startup_error(&crash_log, &err, self_test || start_silent);
        return std::process::ExitCode::FAILURE;
    }

    std::process::ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::{
        append_crash_log, apply_pending_restore_on_startup, MAX_CRASH_ENTRY_BYTES,
        MAX_CRASH_LOG_BYTES,
    };

    fn unique_temp_dir(label: &str) -> std::path::PathBuf {
        let unique = format!(
            "clipvertex_{label}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let root = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&root).expect("create temp root");
        root
    }

    #[test]
    fn append_crash_log_creates_missing_parent_and_appends() {
        let unique = format!(
            "clipvertex_crash_log_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let root = std::env::temp_dir().join(unique);
        let log_path = root.join("nested").join("crash.log");

        append_crash_log(&log_path, "first error");
        append_crash_log(&log_path, "second error");

        let content = std::fs::read_to_string(&log_path).expect("crash.log created");
        assert!(content.contains("first error"));
        assert!(content.contains("second error"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn append_crash_log_rotates_when_exceeding_1mib_and_truncates_entry() {
        let unique = format!(
            "clipvertex_crash_log_rotate_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let root = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&root).expect("create root");
        let log_path = root.join("crash.log");
        let old_path = root.join("crash.log.old");

        // Pre-populate crash.log above 1 MiB.
        let oversized = vec![b'x'; (MAX_CRASH_LOG_BYTES as usize) + 128];
        std::fs::write(&log_path, &oversized).expect("write oversized log");

        // Entry with multi-byte UTF-8 characters exceeding MAX_CRASH_ENTRY_BYTES.
        let long_entry = "测".repeat(4000);
        assert!(long_entry.len() > MAX_CRASH_ENTRY_BYTES);

        append_crash_log(&log_path, &long_entry);

        assert!(old_path.is_file(), "crash.log.old should be created");
        assert_eq!(
            std::fs::metadata(&old_path).unwrap().len(),
            oversized.len() as u64
        );

        let rotated = std::fs::read_to_string(&log_path).expect("new crash.log readable UTF-8");
        assert!(rotated.len() < 9000);
        assert!(rotated.contains("测"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn apply_pending_restore_on_startup_is_noop_when_absent() {
        let root = unique_temp_dir("pending_restore_noop");
        let log_path = root.join("crash.log");

        apply_pending_restore_on_startup(&root, &root, &log_path, true);

        assert!(!log_path.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn apply_pending_restore_on_startup_logs_error_and_preserves_live_db() {
        let root = unique_temp_dir("pending_restore_err");
        let log_path = root.join("crash.log");
        let live_db = root.join("clipboard.db");
        let pending_dir = root.join(".pending_restore");
        std::fs::create_dir_all(&pending_dir).expect("create pending dir");
        std::fs::write(&live_db, b"existing-live-db").expect("write live db");
        std::fs::write(pending_dir.join("clipboard.db"), b"not-a-sqlite-db")
            .expect("write invalid pending db");

        apply_pending_restore_on_startup(&root, &root, &log_path, true);

        assert_eq!(
            std::fs::read(&live_db).expect("read live db"),
            b"existing-live-db"
        );
        assert!(
            !pending_dir.exists(),
            "failed .pending_restore must be quarantined to avoid retry loops"
        );
        let log = std::fs::read_to_string(&log_path).expect("error logged");
        assert!(log.contains("Failed to apply staged full backup"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn apply_pending_restore_on_startup_applies_valid_snapshot_and_logs() {
        let root = unique_temp_dir("pending_restore_ok");
        let log_path = root.join("crash.log");
        let pending_dir = root.join(".pending_restore");
        std::fs::create_dir_all(&pending_dir).expect("create pending dir");

        let pending_db_svc =
            domain::database::DatabaseService::open(&pending_dir).expect("open pending db");
        pending_db_svc
            .checkpoint_truncate()
            .expect("checkpoint pending db");
        drop(pending_db_svc);

        apply_pending_restore_on_startup(&root, &root, &log_path, true);

        assert!(root.join("clipboard.db").is_file());
        assert!(!pending_dir.exists());
        let log = std::fs::read_to_string(&log_path).expect("restore logged");
        assert!(log.contains("Applied staged full backup"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
