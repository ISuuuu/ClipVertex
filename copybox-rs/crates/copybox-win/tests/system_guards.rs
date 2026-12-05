//! Cross-module guard tests: COM apartment safety and URL/URI whitelists.
//!
//! None of these tests require an interactive desktop.

use copybox_core::models::MonitorStrategy;
use copybox_win::com::{run_in_mta, Apartment, ComGuard, OleGuard};
use copybox_win::sys_ctrl::{is_allowed_http_url, SystemUri};
use copybox_win::window_fx::get_target_monitor_bounds;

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
