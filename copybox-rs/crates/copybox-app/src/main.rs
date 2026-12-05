#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! CopyBox process entry point (Wave 2-A).
//!
//! Responsibilities: DPI awareness, single-instance wake-up, COM/OLE guards,
//! append-only `crash.log`, then handing control to `copybox_ui::host::run_app`.

use std::io::Write;
use std::path::PathBuf;

use copybox_core::settings::{get_app_root_directory, SettingsManager};
use copybox_ui::host::{run_app, HostRuntimeConfig};
use copybox_win::com::{ComGuard, OleGuard};
use copybox_win::tray::{broadcast_activate_existing, SingleInstanceGuard};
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

fn append_crash_log(path: &std::path::Path, entry: &str) {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default();
    let line = format!(
        "[CopyBox v{} panic ts={stamp}]\n{entry}\n----\n",
        copybox_core::APP_VERSION
    );
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all(line.as_bytes()));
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
    let title = windows::core::HSTRING::from("CopyBox Startup Error");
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

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let self_test = args.iter().any(|arg| arg == "--self-test");
    let start_silent = args.iter().any(|arg| arg == "--silent");
    let custom_dir: Option<PathBuf> = args
        .windows(2)
        .find(|pair| pair[0] == "--data-dir")
        .map(|pair| PathBuf::from(&pair[1]));

    let app_root = custom_dir.unwrap_or_else(get_app_root_directory);
    let crash_log = app_root.join("crash.log");
    install_crash_hook(crash_log.clone());

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    // The UI thread is an STA (shell dialogs, OLE drag & drop, IME).
    let _ole = OleGuard::new();
    let _com = ComGuard::sta();

    // Only one CopyBox may own the clipboard listener. A second launch wakes
    // the running instance via the registered broadcast and exits silently.
    let _single_instance = if self_test {
        None
    } else {
        match SingleInstanceGuard::try_acquire() {
            Some(guard) => Some(guard),
            None => {
                broadcast_activate_existing();
                return;
            }
        }
    };

    let settings_root = app_root.clone();
    let storage_dir = SettingsManager::load_with_root(settings_root.clone()).storage_dir();
    if let Err(err) = std::fs::create_dir_all(&storage_dir) {
        report_startup_error(
            &crash_log,
            &format!("Cannot create storage directory: {err}"),
            self_test,
        );
        return;
    }

    let config = HostRuntimeConfig {
        self_test,
        start_silent,
        image_root: storage_dir.join("images"),
        log_path: crash_log.clone(),
        database_root: storage_dir,
        settings_root,
    };

    if let Err(err) = run_app(config, load_app_icon()) {
        report_startup_error(&crash_log, &err, self_test);
    }
}
