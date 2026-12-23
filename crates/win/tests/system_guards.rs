//! Cross-module guard tests: COM apartment safety and URL/URI whitelists.
//!
//! None of these tests require an interactive desktop.

use domain::models::{AppSettings, CustomActionItem, MonitorStrategy};
use win::clipboard::{
    capture_clipboard, clipboard_content_is_private, clipboard_privacy_flags, ClipboardGuard,
    FORMAT_CAN_INCLUDE_IN_HISTORY, FORMAT_CAN_UPLOAD_TO_CLOUD, FORMAT_EXCLUDE_FROM_MONITORING,
};
use win::com::{run_in_mta, Apartment, ComGuard, HGlobalGuard, OleGuard};
use win::hotkey::{register_hotkey_gesture, try_parse_hotkey_gesture, HotkeyError};
use win::sys_ctrl::{
    classify_custom_action, execute_custom_action, is_allowed_http_url, is_unc_path, is_uri_like,
    open_mailto, reveal_in_explorer, split_command_args, validate_explorer_reveal_path,
    validate_mailto_address, CustomActionRoute, SystemUri,
};
use win::window_fx::get_target_monitor_bounds;
use windows::core::PCWSTR;
use windows::Storage::Streams::InMemoryRandomAccessStream;
use windows::Win32::Foundation::{SetLastError, HANDLE, HWND, NO_ERROR};
use windows::Win32::System::Com::{CoGetApartmentType, APTTYPE, APTTYPEQUALIFIER, APTTYPE_MTA};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WINDOW_STYLE,
};

#[test]
fn com_guard_survives_repeated_nesting_on_one_thread() {
    // Four nested STA initialisations: each successful call owns exactly one
    // CoUninitialize, and dropping them in reverse order must not crash.
    let first = ComGuard::sta();
    let second = ComGuard::sta();
    let third = ComGuard::sta();
    let fourth = ComGuard::sta();
    assert!(first.is_initialized());
    assert!(second.is_initialized());
    assert!(third.is_initialized());
    assert!(fourth.is_initialized());
    drop(fourth);
    drop(third);
    drop(second);
    drop(first);
}

#[test]
fn com_guard_mode_switch_does_not_uninitialize() {
    let sta = ComGuard::sta();
    let mta = ComGuard::new(Apartment::MultiThreaded);
    assert!(sta.is_initialized());
    assert!(!mta.is_initialized(), "RPC_E_CHANGED_MODE must not uninit");
    drop(mta);
    drop(sta);
}

#[test]
fn ole_guard_is_balanced_and_tolerates_existing_apartment() {
    let com = ComGuard::mta();
    // OLE needs STA; on an MTA thread OleInitialize fails with
    // RPC_E_CHANGED_MODE and the guard must not call OleUninitialize.
    let ole = OleGuard::new();
    drop(ole);
    assert!(com.is_initialized());
    drop(com);
}

#[test]
fn run_in_mta_returns_work_results_from_an_sta_thread() {
    // Simulate the UI thread: STA, then a WinRT-style worker hop.
    let sta = ComGuard::sta();
    let value = run_in_mta(|| 6 * 7);
    assert_eq!(value, Some(42));
    drop(sta);
}

#[test]
fn run_in_mta_isolates_panics_on_a_worker_thread() {
    // Hold an STA apartment so `run_in_mta` must hop to a worker; a panic
    // there is swallowed into `None` instead of unwinding into the UI thread.
    let sta = ComGuard::sta();
    let value = run_in_mta(|| -> u8 { panic!("worker panic") });
    assert_eq!(value, None);
    drop(sta);
}

#[test]
fn concurrent_apartments_are_independent() {
    let handles: Vec<_> = (0..4)
        .map(|index| {
            std::thread::spawn(move || {
                let guard = ComGuard::mta();
                assert!(guard.is_initialized(), "fresh worker is MTA");
                index
            })
        })
        .collect();
    for (index, handle) in handles.into_iter().enumerate() {
        assert_eq!(handle.join().expect("thread"), index);
    }
}

#[test]
fn external_url_whitelist_rejects_dangerous_schemes() {
    for allowed in ["http://example.com", "https://example.com/a?b=c"] {
        assert!(is_allowed_http_url(allowed), "{allowed} must be allowed");
    }
    for rejected in [
        "file:///C:/Windows/System32/calc.exe",
        r"\\attacker\share\payload.exe",
        "cmd.exe /c calc",
        "ms-settings:",
        "ms-screenclip:",
        "javascript:alert(1)",
        "data:text/html,<script>alert(1)</script>",
        "ftp://example.com",
        "http://",
        "https://",
        "http://example.com\ncalc",
    ] {
        assert!(
            !is_allowed_http_url(rejected),
            "{rejected} must be rejected"
        );
    }
}

#[test]
fn system_uri_only_accepts_the_whitelist() {
    assert_eq!(
        SystemUri::from_setting("ms-settings:network-wifi"),
        Some(SystemUri::WifiSettings)
    );
    assert_eq!(
        SystemUri::from_setting("ms-settings:bluetooth"),
        Some(SystemUri::BluetoothSettings)
    );
    assert_eq!(
        SystemUri::from_setting("ms-settings:"),
        Some(SystemUri::SystemSettings)
    );
    assert_eq!(
        SystemUri::from_setting("ms-screenclip:"),
        Some(SystemUri::ScreenClip)
    );
    for rejected in ["ms-settings:privacy", "http://example.com", "calc.exe", ""] {
        assert_eq!(SystemUri::from_setting(rejected), None);
    }
}

#[test]
fn monitor_strategy_primary_only_is_a_valid_rect() {
    for strategy in [MonitorStrategy::PrimaryOnly, MonitorStrategy::FollowCursor] {
        let bounds = get_target_monitor_bounds(strategy);
        assert!(bounds.monitor_rect.right > bounds.monitor_rect.left);
        assert!(bounds.monitor_rect.bottom > bounds.monitor_rect.top);
        assert!(bounds.dpi_scale_x >= 1.0);
        assert!(bounds.dpi_scale_y >= 1.0);
    }
}

#[test]
fn run_in_mta_executes_real_winrt_on_mta_when_called_from_sta() {
    let sta = ComGuard::sta();
    assert!(sta.is_initialized());

    let result = run_in_mta(|| {
        let mut apt_type = APTTYPE::default();
        let mut qualifier = APTTYPEQUALIFIER::default();
        let hr = unsafe { CoGetApartmentType(&mut apt_type, &mut qualifier) };
        let stream_ok = InMemoryRandomAccessStream::new().is_ok();
        hr.is_ok() && apt_type == APTTYPE_MTA && stream_ok
    });
    assert_eq!(result, Some(true));
}

#[test]
fn split_command_args_scans_forward_for_path_resolved_exe() {
    assert_eq!(
        split_command_args(r"wt.exe C:\tools\helper.exe --arg"),
        (
            "wt.exe".to_string(),
            r"C:\tools\helper.exe --arg".to_string()
        )
    );
    assert_eq!(
        split_command_args(r"C:\Missing Folder\tool.exe --flag"),
        (
            r"C:\Missing Folder\tool.exe".to_string(),
            "--flag".to_string()
        )
    );
    assert_eq!(
        split_command_args(r"C:\Missing Folder\tool.exe"),
        (r"C:\Missing Folder\tool.exe".to_string(), String::new())
    );
}

#[test]
fn uri_like_and_custom_action_routing_handles_ms_settings_and_rejects_dangerous_schemes() {
    assert!(is_uri_like("ms-settings:network-wifi"));
    assert!(is_uri_like("ms-settings:bluetooth"));
    assert!(is_uri_like("ms-settings:"));
    assert!(is_uri_like("ms-screenclip:"));
    assert!(is_uri_like("https://example.com"));
    assert!(is_uri_like("file:///C:/Windows/System32/calc.exe"));

    assert!(!is_uri_like(r"C:\Windows\notepad.exe"));
    assert!(!is_uri_like(r"wt.exe C:\tools\helper.exe --arg"));
    assert!(!is_uri_like(r"\\server\share\tool.exe"));

    assert_eq!(
        classify_custom_action("ms-settings:network-wifi"),
        CustomActionRoute::SystemUri(SystemUri::WifiSettings)
    );
    assert_eq!(
        classify_custom_action("ms-settings:bluetooth"),
        CustomActionRoute::SystemUri(SystemUri::BluetoothSettings)
    );
    assert_eq!(
        classify_custom_action("https://example.com/docs"),
        CustomActionRoute::HttpUrl("https://example.com/docs")
    );
    assert_eq!(
        classify_custom_action("file:///C:/Windows/System32/calc.exe"),
        CustomActionRoute::RejectedUri
    );

    for dangerous in [
        "file:///C:/Windows/System32/calc.exe",
        "javascript:alert(1)",
        "ftp://example.com/file",
        "ms-settings:privacy",
        r"\\attacker\share\a.exe",
        r#""\\attacker\share\a.exe" --flag"#,
        "//attacker/share/a.exe",
    ] {
        let action = CustomActionItem {
            command_or_path: dangerous.to_string(),
            ..Default::default()
        };
        assert!(
            !execute_custom_action(&action),
            "{dangerous} must be rejected by execute_custom_action"
        );
    }
}

#[test]
fn unc_paths_are_rejected_by_custom_action_guards() {
    for unc in [
        r"\\attacker\share\a.exe",
        r#""\\attacker\share\a.exe" --flag"#,
        "//attacker/share/a.exe",
        r#"  "  \\attacker\share\b.exe" /quiet"#,
    ] {
        assert!(is_unc_path(unc), "{unc} must be detected as UNC");
        assert_eq!(
            classify_custom_action(unc),
            CustomActionRoute::RejectedUri,
            "{unc} must be rejected"
        );
        let action = CustomActionItem {
            command_or_path: unc.to_string(),
            ..Default::default()
        };
        assert!(!execute_custom_action(&action));
    }

    assert!(!is_unc_path(r"C:\Windows\notepad.exe"));
    assert!(!is_unc_path(r#""C:\Program Files\App\app.exe" --arg"#));
}

#[test]
fn invalid_hotkey_modifier_tokens_are_rejected() {
    assert!(try_parse_hotkey_gesture("Ctrl+UnknownMod+S").is_none());
    assert!(try_parse_hotkey_gesture("Alt+Hyper+F5").is_none());
    assert!(try_parse_hotkey_gesture("Bogus+A").is_none());

    let err = register_hotkey_gesture(HWND::default(), 1, "Ctrl+UnknownMod+S").unwrap_err();
    assert!(matches!(err, HotkeyError::InvalidGesture(_)));
}

#[test]
fn validate_explorer_reveal_path_accepts_local_and_rejects_unsafe_inputs() {
    assert_eq!(
        validate_explorer_reveal_path(r"C:\Windows\notepad.exe"),
        Some(r"C:\Windows\notepad.exe".to_string())
    );
    assert_eq!(
        validate_explorer_reveal_path(r#"  "C:\Program Files\App\app.exe"  "#),
        Some(r"C:\Program Files\App\app.exe".to_string())
    );
    assert_eq!(
        validate_explorer_reveal_path("'D:/Work/project/file.txt'"),
        Some(r"D:\Work\project\file.txt".to_string())
    );
    assert_eq!(
        validate_explorer_reveal_path("c:/temp/a..b.txt"),
        Some(r"c:\temp\a..b.txt".to_string())
    );

    for rejected in [
        "",
        "   ",
        r#""""#,
        "''",
        r"\\server\share\file.txt",
        r#""\\server\share\file.txt""#,
        "//server/share/file.txt",
        r"\\?\C:\Windows\notepad.exe",
        r#"C:\Windows\note"pad.exe"#,
        r#""C:\Windows\notepad.exe"#,
        "C:\\Windows\\notepad.exe\n",
        "C:\\Windows\\notepad.exe\r\n",
        "C:\\Windows\\notepad.exe\0",
        "C:\\Windows\\\x07notepad.exe",
        r"C:\Windows\..\System32\cmd.exe",
        "C:/Windows/../System32/cmd.exe",
        r"C:\Windows\..",
        r"relative\file.txt",
        r".\file.txt",
        r"..\file.txt",
        r"\Windows\notepad.exe",
        "https://example.com/file.txt",
        "file:///C:/Windows/notepad.exe",
    ] {
        assert_eq!(
            validate_explorer_reveal_path(rejected),
            None,
            "{rejected:?} must be rejected"
        );
        assert!(
            !reveal_in_explorer(rejected),
            "{rejected:?} must not be revealed"
        );
    }

    assert!(!reveal_in_explorer(
        r"C:\__clipvertex_nonexistent_path_for_test__\missing.txt"
    ));
}

#[test]
fn validate_mailto_address_rejects_injection_whitespace_and_invalid_addresses() {
    assert_eq!(
        validate_mailto_address("user@example.com"),
        Some("user@example.com".to_string())
    );
    assert_eq!(
        validate_mailto_address("  user.name+tag@sub.example.com  "),
        Some("user.name+tag@sub.example.com".to_string())
    );

    let too_long = format!("{}@example.com", "a".repeat(243));
    assert!(too_long.len() > 254);

    for rejected in [
        "",
        "   ",
        "not-an-email",
        "a@b",
        "a@b.c",
        "user@example.com?subject=injected",
        "user?a=1@example.com",
        "user&cc=evil@example.com",
        "user@example.com&body=hi",
        "user#frag@example.com",
        "user@example.com#frag",
        "a@b.com;c@d.com",
        "a@b.com,c@d.com",
        "\"user\"@example.com",
        "o'brien@example.com",
        "user@example.com\n",
        "user@example.com\r\n",
        "user@example.com\nline2",
        "\nuser@example.com",
        "user@example.com\0",
        "user name@example.com",
        "user\tname@example.com",
        too_long.as_str(),
    ] {
        assert_eq!(
            validate_mailto_address(rejected),
            None,
            "{rejected:?} must be rejected"
        );
        assert!(!open_mailto(rejected), "{rejected:?} must not open mailto");
    }
}

#[test]
fn exclude_from_monitoring_presence_and_zero_byte_formats_block_capture() {
    struct TempClipboardOwner {
        hwnd: HWND,
    }
    impl Drop for TempClipboardOwner {
        fn drop(&mut self) {
            if !self.hwnd.0.is_null() {
                unsafe {
                    if OpenClipboard(self.hwnd).is_ok() {
                        let _ = EmptyClipboard();
                        let _ = CloseClipboard();
                    }
                    let _ = DestroyWindow(self.hwnd);
                }
            }
        }
    }

    let class: Vec<u16> = "STATIC".encode_utf16().chain(Some(0)).collect();
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class.as_ptr()),
            None,
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            HWND::default(),
            None,
            None,
            None,
        )
    }
    .unwrap_or_default();
    if hwnd.0.is_null() {
        return;
    }
    let owner = TempClipboardOwner { hwnd };

    let register = |name: &str| -> u32 {
        let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        unsafe { RegisterClipboardFormatW(PCWSTR(wide.as_ptr())) }
    };
    let exclude_fmt = register(FORMAT_EXCLUDE_FROM_MONITORING);
    let history_fmt = register(FORMAT_CAN_INCLUDE_IN_HISTORY);
    let cloud_fmt = register(FORMAT_CAN_UPLOAD_TO_CLOUD);
    assert!(exclude_fmt != 0 && history_fmt != 0 && cloud_fmt != 0);

    let set_bytes_data = |format: u32, bytes: &[u8]| -> bool {
        let Some(guard) = HGlobalGuard::from_bytes(bytes) else {
            return false;
        };
        if unsafe { SetClipboardData(format, HANDLE(guard.as_raw().0)) }.is_ok() {
            let _ = guard.into_raw();
            true
        } else {
            false
        }
    };

    // Retry briefly in case another desktop process holds the clipboard.
    let mut opened = false;
    for _ in 0..5 {
        if unsafe { OpenClipboard(owner.hwnd) }.is_ok() {
            opened = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    if !opened {
        return;
    }

    // Case 1: ExcludeClipboardContentFromMonitorProcessing with NULL handle alongside text.
    // Note: Win32 `SetClipboardData(fmt, NULL)` returns `NULL` on success too,
    // which `windows` 0.58 wraps as `Err(HRESULT(0))` when `GetLastError() == 0`.
    unsafe {
        let _ = EmptyClipboard();
        let text_utf16: Vec<u8> = "secret-password\0"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert!(set_bytes_data(CF_UNICODETEXT.0 as u32, &text_utf16));
        SetLastError(NO_ERROR);
        let res = SetClipboardData(exclude_fmt, HANDLE::default());
        let null_ok = match &res {
            Ok(_) => true,
            Err(err) => err.code().0 == 0,
        };
        let available = IsClipboardFormatAvailable(exclude_fmt).is_ok();
        let _ = CloseClipboard();
        assert!(
            null_ok && available,
            "NULL SetClipboardData failed: res={res:?}, available={available}"
        );
    }
    let flags = clipboard_privacy_flags();
    assert_eq!(flags.excluded_from_monitoring, Some(true));
    assert!(flags.is_blocked());
    assert!(clipboard_content_is_private());
    assert!(capture_clipboard(&AppSettings::default(), &ClipboardGuard::new()).is_none());

    // Case 2: ExcludeClipboardContentFromMonitorProcessing with 1-byte zero payload (< 4 bytes).
    assert!(unsafe { OpenClipboard(owner.hwnd) }.is_ok());
    unsafe {
        let _ = EmptyClipboard();
        assert!(set_bytes_data(exclude_fmt, &[0u8]));
        let _ = CloseClipboard();
    }
    assert_eq!(
        clipboard_privacy_flags().excluded_from_monitoring,
        Some(true)
    );
    assert!(clipboard_content_is_private());

    // Case 3: ExcludeClipboardContentFromMonitorProcessing with 4-byte 0u32 value.
    assert!(unsafe { OpenClipboard(owner.hwnd) }.is_ok());
    unsafe {
        let _ = EmptyClipboard();
        assert!(set_bytes_data(exclude_fmt, &0u32.to_le_bytes()));
        let _ = CloseClipboard();
    }
    assert_eq!(
        clipboard_privacy_flags().excluded_from_monitoring,
        Some(true)
    );
    assert!(clipboard_content_is_private());

    // Case 4: CanIncludeInClipboardHistory = 0 blocks; = 1 with cloud = 1 allows.
    assert!(unsafe { OpenClipboard(owner.hwnd) }.is_ok());
    unsafe {
        let _ = EmptyClipboard();
        assert!(set_bytes_data(history_fmt, &0u32.to_le_bytes()));
        let _ = CloseClipboard();
    }
    let flags = clipboard_privacy_flags();
    assert_eq!(flags.excluded_from_monitoring, None);
    assert_eq!(flags.can_include_in_history, Some(false));
    assert!(flags.is_blocked());

    assert!(unsafe { OpenClipboard(owner.hwnd) }.is_ok());
    unsafe {
        let _ = EmptyClipboard();
        assert!(set_bytes_data(history_fmt, &1u32.to_le_bytes()));
        assert!(set_bytes_data(cloud_fmt, &1u32.to_le_bytes()));
        let _ = CloseClipboard();
    }
    let flags = clipboard_privacy_flags();
    assert_eq!(flags.can_include_in_history, Some(true));
    assert_eq!(flags.can_upload_to_cloud, Some(true));
    assert!(!flags.is_blocked());
}
