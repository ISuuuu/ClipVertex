//! Monitor geometry, DWM backdrop and safe foreground activation.
//!
//! Audit items addressed here:
//! - **R-01** monitor strategy is the strong `MonitorStrategy` enum, so the
//!   legacy `"Primary"` / `"PrimaryOnly"` string drift cannot come back;
//! - **R-04** foreground activation never calls `AttachThreadInput`; hung
//!   windows are rejected with `IsHungAppWindow` instead of deadlocking us.

use std::ffi::c_void;
use std::mem::size_of;
use std::path::Path;
use std::time::Duration;

use domain::models::{BackdropMode, MonitorStrategy};
use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DwmSetWindowAttribute, DWMSBT_MAINWINDOW, DWMSBT_NONE,
    DWMSBT_TRANSIENTWINDOW, DWMWA_CLOAKED, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DEFAULT,
    DWMWCP_DONOTROUND, DWMWCP_ROUND, DWMWINDOWATTRIBUTE,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromRect, MonitorFromWindow, HMONITOR, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP,
    VK_MENU,
};
use windows::Win32::UI::Shell::{
    ITaskbarList, SHQueryUserNotificationState, TaskbarList, QUNS_PRESENTATION_MODE,
    QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumChildWindows, GetClassNameW, GetCursorPos, GetForegroundWindow,
    GetWindowLongPtrW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsHungAppWindow,
    IsIconic, IsWindow, SetForegroundWindow, SetWindowLongPtrW, ShowWindow, SwitchToThisWindow,
    GWL_EXSTYLE, SW_RESTORE, SW_SHOW, WS_EX_NOACTIVATE,
};

/// Monitor rectangle plus its effective DPI scaling.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MonitorBounds {
    pub monitor_rect: RECT,
    pub work_rect: RECT,
    pub dpi_scale_x: f64,
    pub dpi_scale_y: f64,
}

/// Foreground window title plus owning process information.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForegroundAppInfo {
    pub title: String,
    /// Executable stem, e.g. `"Code"`, or `"Unknown"` when unavailable.
    pub process_name: String,
    /// Full executable path, e.g. `"C:\\...\\Code.exe"`, or empty when unavailable.
    pub exe_path: String,
    /// `false` when `OpenProcess` failed (typically an elevated window).
    pub process_known: bool,
}

pub fn get_cursor_pos() -> Option<POINT> {
    let mut point = POINT::default();
    unsafe { GetCursorPos(&mut point) }.is_ok().then_some(point)
}

pub fn get_window_rect(hwnd: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect) }
        .is_ok()
        .then_some(rect)
}

fn monitor_bounds_from_handle(monitor: HMONITOR) -> MonitorBounds {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !monitor.is_invalid() && unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        let (mut dpi_x, mut dpi_y) = (96u32, 96u32);
        let _ = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
        return MonitorBounds {
            monitor_rect: info.rcMonitor,
            work_rect: info.rcWork,
            dpi_scale_x: if dpi_x > 0 { dpi_x as f64 / 96.0 } else { 1.0 },
            dpi_scale_y: if dpi_y > 0 { dpi_y as f64 / 96.0 } else { 1.0 },
        };
    }

    // Headless/service fallback: a deterministic 1920x1040 primary surface.
    let fallback = RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };
    MonitorBounds {
        monitor_rect: fallback,
        work_rect: fallback,
        dpi_scale_x: 1.0,
        dpi_scale_y: 1.0,
    }
}

/// Resolves the monitor used for positioning, honouring the strongly typed
/// strategy (audit R-01).
pub fn get_target_monitor_bounds(strategy: MonitorStrategy) -> MonitorBounds {
    let monitor = match strategy {
        MonitorStrategy::PrimaryOnly => unsafe {
            MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY)
        },
        MonitorStrategy::FollowCursor => match get_cursor_pos() {
            Some(point) => unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) },
            None => unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) },
        },
    };
    monitor_bounds_from_handle(monitor)
}

/// Resolves the monitor nearest to an existing virtual-desktop rectangle.
pub fn get_monitor_bounds_for_rect(rect: RECT) -> MonitorBounds {
    let monitor = unsafe { MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST) };
    monitor_bounds_from_handle(monitor)
}

/// Resolves the monitor nearest to the given window handle.
pub fn get_monitor_bounds_for_window(hwnd: HWND) -> MonitorBounds {
    if hwnd.0.is_null() {
        return get_target_monitor_bounds(MonitorStrategy::PrimaryOnly);
    }
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    monitor_bounds_from_handle(monitor)
}

/// `true` when a fullscreen game / presentation app owns the foreground.
pub fn is_foreground_fullscreen_or_game() -> bool {
    unsafe {
        if let Ok(state) = SHQueryUserNotificationState() {
            if state == QUNS_RUNNING_D3D_FULL_SCREEN || state == QUNS_PRESENTATION_MODE {
                return true;
            }
        }

        let foreground = GetForegroundWindow();
        if foreground.0.is_null() {
            return false;
        }

        let mut pid = 0u32;
        GetWindowThreadProcessId(foreground, Some(&mut pid));
        if pid == GetCurrentProcessId() {
            return false;
        }

        let mut class_buffer = [0u16; 64];
        let class_len = GetClassNameW(foreground, &mut class_buffer) as usize;
        if class_len > 0 {
            let class = String::from_utf16_lossy(&class_buffer[..class_len]);
            if class.eq_ignore_ascii_case("Progman")
                || class.eq_ignore_ascii_case("WorkerW")
                || class.eq_ignore_ascii_case("Shell_TrayWnd")
                || class.eq_ignore_ascii_case("Shell_SecondaryTrayWnd")
            {
                return false;
            }
        }

        let mut window_rect = RECT::default();
        if GetWindowRect(foreground, &mut window_rect).is_err() {
            return false;
        }
        if window_rect.right <= window_rect.left || window_rect.bottom <= window_rect.top {
            return false;
        }

        let monitor = MonitorFromWindow(foreground, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !monitor.is_invalid() && GetMonitorInfoW(monitor, &mut info).as_bool() {
            let screen = info.rcMonitor;
            if window_rect.left <= screen.left
                && window_rect.top <= screen.top
                && window_rect.right >= screen.right
                && window_rect.bottom >= screen.bottom
            {
                return true;
            }
        }
        false
    }
}

fn backdrop_type(mode: BackdropMode) -> windows::Win32::Graphics::Dwm::DWM_SYSTEMBACKDROP_TYPE {
    match mode {
        BackdropMode::Mica => DWMSBT_MAINWINDOW,
        BackdropMode::Acrylic => DWMSBT_TRANSIENTWINDOW,
        BackdropMode::Default | BackdropMode::Solid => DWMSBT_NONE,
    }
}

fn set_u32_attribute(hwnd: HWND, attribute: DWMWINDOWATTRIBUTE, value: u32) {
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            attribute,
            &value as *const u32 as *const c_void,
            size_of::<u32>() as u32,
        );
    }
}

/// Applies dark mode, corner rounding and the requested system backdrop.
pub fn apply_window_backdrop(hwnd: HWND, mode: BackdropMode, is_dark: bool, rounded: bool) {
    if hwnd.0.is_null() {
        return;
    }
    set_u32_attribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, u32::from(is_dark));
    let corner = if rounded {
        DWMWCP_ROUND
    } else {
        DWMWCP_DONOTROUND
    };
    set_u32_attribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, corner.0 as u32);
    let backdrop = backdrop_type(mode);
    set_u32_attribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, backdrop.0 as u32);
}

/// Fully resets every DWM attribute this module can touch.
///
/// Called when the window switches to the `Solid`/`Default` material so a
/// previous Mica/Acrylic backdrop cannot linger (audit R-02 companion issue:
/// incomplete DWM state reset).
pub fn reset_window_backdrop(hwnd: HWND) {
    if hwnd.0.is_null() {
        return;
    }
    set_u32_attribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, DWMSBT_NONE.0 as u32);
    set_u32_attribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, 0);
    set_u32_attribute(
        hwnd,
        DWMWA_WINDOW_CORNER_PREFERENCE,
        DWMWCP_DEFAULT.0 as u32,
    );
}

pub fn set_no_activate(hwnd: HWND) {
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style | WS_EX_NOACTIVATE.0 as isize);
    }
}

fn process_image_path(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buffer = [0u16; 512];
        let mut len = buffer.len() as u32;
        let result = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(handle);
        if result.is_err() || len == 0 {
            return None;
        }
        Some(String::from_utf16_lossy(&buffer[..len as usize]))
    }
}

fn exe_stem(path: &str) -> Option<String> {
    Path::new(path)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
}

struct UwpChildSearch {
    host_pid: u32,
    core_pid: u32,
    fallback_pid: u32,
}

unsafe extern "system" fn enum_uwp_child_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let state = &mut *(lparam.0 as *mut UwpChildSearch);
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid != 0 && pid != state.host_pid {
        let mut class_buf = [0u16; 64];
        let len = GetClassNameW(hwnd, &mut class_buf) as usize;
        if len > 0 && String::from_utf16_lossy(&class_buf[..len]) == "Windows.UI.Core.CoreWindow" {
            state.core_pid = pid;
            return BOOL(0);
        }
        if state.fallback_pid == 0 {
            state.fallback_pid = pid;
        }
    }
    BOOL(1)
}

fn resolve_uwp_child_exe(foreground: HWND, host_pid: u32) -> Option<String> {
    let mut state = UwpChildSearch {
        host_pid,
        core_pid: 0,
        fallback_pid: 0,
    };
    unsafe {
        let _ = EnumChildWindows(
            foreground,
            Some(enum_uwp_child_proc),
            LPARAM(&mut state as *mut UwpChildSearch as isize),
        );
    }
    let child_pid = if state.core_pid != 0 {
        state.core_pid
    } else {
        state.fallback_pid
    };
    process_image_path(child_pid)
}

/// Title + process name of a specific window handle.
pub fn get_window_app_info(hwnd: HWND) -> ForegroundAppInfo {
    unsafe {
        if hwnd.0.is_null() {
            return ForegroundAppInfo {
                title: "Unknown".to_string(),
                process_name: "Unknown".to_string(),
                exe_path: String::new(),
                process_known: false,
            };
        }

        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let mut exe_path = process_image_path(pid).unwrap_or_default();
        if exe_stem(&exe_path)
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("ApplicationFrameHost"))
        {
            if let Some(real_exe) = resolve_uwp_child_exe(hwnd, pid) {
                exe_path = real_exe;
            }
        }
        let stem = if exe_path.is_empty() {
            None
        } else {
            exe_stem(&exe_path)
        };
        let process_known = stem.is_some();
        let process_name = stem.unwrap_or_else(|| "Unknown".to_string());

        let mut title_buffer = [0u16; 256];
        let title_len = GetWindowTextW(hwnd, &mut title_buffer) as usize;
        let title = if title_len > 0 {
            String::from_utf16_lossy(&title_buffer[..title_len])
        } else {
            process_name.clone()
        };

        ForegroundAppInfo {
            title,
            process_name,
            exe_path,
            process_known,
        }
    }
}

/// Title + process name of the foreground window.
pub fn get_foreground_app_info() -> ForegroundAppInfo {
    let foreground = unsafe { GetForegroundWindow() };
    get_window_app_info(foreground)
}

/// Title + process name tuple kept for parity with the legacy host code.
pub fn get_foreground_window_info() -> (String, String) {
    let info = get_foreground_app_info();
    (info.title, info.process_name)
}

/// `true` when `hwnd` is a real, visible, non-hung window.
pub fn is_window_alive(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    unsafe { IsWindow(hwnd).as_bool() && !IsHungAppWindow(hwnd).as_bool() }
}

/// Last-resort foreground activation: wraps `SetForegroundWindow` in a
/// synthetic Alt press so the shell treats this process as the source of the
/// latest input event (the unlock condition documented for
/// `SetForegroundWindow`). The Alt keyup is sent *after* the switch so the
/// target never sees a complete press/release pair — a full tap would
/// otherwise activate its menu bar and could swallow the paste keystroke.
fn set_foreground_with_alt_unlock(target: HWND) -> bool {
    let key = |flags: KEYBD_EVENT_FLAGS| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VK_MENU,
                dwFlags: flags,
                ..Default::default()
            },
        },
    };
    unsafe {
        let _ = SendInput(&[key(KEYBD_EVENT_FLAGS(0))], size_of::<INPUT>() as i32);
        let _ = SetForegroundWindow(target);
        let _ = SendInput(&[key(KEYEVENTF_KEYUP)], size_of::<INPUT>() as i32);
        GetForegroundWindow() == target
    }
}

/// Brings a window to the foreground without attaching input queues.
///
/// Attaching to a hung process would block ClipVertex forever (audit R-04), so a
/// hung target is rejected up front. When Windows refuses `SetForegroundWindow`
/// for a background caller (common right after a global hotkey or tray
/// callback), the window would otherwise stay visible but inactive and keep
/// receiving neither keyboard focus nor mouse wheel messages; fall back to the
/// shell's own window switch and finally to an Alt-sandwiched unlock instead.
pub fn bring_window_to_front(target: HWND) -> bool {
    if target.0.is_null() || !unsafe { IsWindow(target).as_bool() } {
        return false;
    }
    if unsafe { IsHungAppWindow(target) }.as_bool() {
        return false;
    }
    unsafe {
        if IsIconic(target).as_bool() {
            let _ = ShowWindow(target, SW_RESTORE);
        } else {
            let _ = ShowWindow(target, SW_SHOW);
        }
        let _ = BringWindowToTop(target);
        let _ = SetForegroundWindow(target);
        if GetForegroundWindow() == target {
            return true;
        }
        // The foreground change can lag briefly behind the call; give it a
        // moment to settle before escalating so a successful activation is not
        // misread as a failure and needlessly followed by an Alt injection.
        std::thread::sleep(Duration::from_millis(15));
        if GetForegroundWindow() == target {
            return true;
        }
        SwitchToThisWindow(target, true);
        if GetForegroundWindow() == target {
            return true;
        }
        set_foreground_with_alt_unlock(target)
    }
}

/// `true` when the window is cloaked by DWM (virtual desktop / suspended UWP).
pub fn is_window_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0i32;
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut i32 as *mut c_void,
            size_of::<i32>() as u32,
        )
    }
    .is_ok()
        && cloaked != 0
}

/// Shows or hides a visible window's Explorer taskbar button in-place via
/// `ITaskbarList` without hiding or recreating the window surface.
pub fn set_taskbar_button_visible(hwnd: HWND, visible: bool) -> bool {
    if hwnd.0.is_null() || !unsafe { IsWindow(hwnd).as_bool() } {
        return false;
    }
    let _com = crate::com::ComGuard::sta();
    let Ok(taskbar) =
        (unsafe { CoCreateInstance::<_, ITaskbarList>(&TaskbarList, None, CLSCTX_INPROC_SERVER) })
    else {
        return false;
    };
    if unsafe { taskbar.HrInit() }.is_err() {
        return false;
    }
    let result = if visible {
        unsafe { taskbar.AddTab(hwnd) }
    } else {
        unsafe { taskbar.DeleteTab(hwnd) }
    };
    result.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primary_only_strategy_returns_a_valid_surface() {
        let bounds = get_target_monitor_bounds(MonitorStrategy::PrimaryOnly);
        assert!(bounds.monitor_rect.right > bounds.monitor_rect.left);
        assert!(bounds.monitor_rect.bottom > bounds.monitor_rect.top);
        assert!(bounds.work_rect.right > bounds.work_rect.left);
        assert!(bounds.work_rect.bottom > bounds.work_rect.top);
        assert!(bounds.dpi_scale_x >= 1.0 && bounds.dpi_scale_y >= 1.0);
        // The primary monitor always contains the virtual origin.
        assert!(bounds.monitor_rect.left <= 0 && bounds.monitor_rect.top <= 0);
        assert!(bounds.monitor_rect.right >= 0 && bounds.monitor_rect.bottom >= 0);
    }

    #[test]
    fn follow_cursor_strategy_returns_a_valid_surface() {
        let bounds = get_target_monitor_bounds(MonitorStrategy::FollowCursor);
        assert!(bounds.monitor_rect.right > bounds.monitor_rect.left);
        assert!(bounds.dpi_scale_x >= 1.0);
    }

    #[test]
    fn null_windows_are_rejected() {
        assert!(!is_window_alive(HWND::default()));
        assert!(!bring_window_to_front(HWND::default()));
        assert!(!set_taskbar_button_visible(HWND::default(), true));
        assert!(!set_taskbar_button_visible(HWND::default(), false));
        // Must not panic on a null handle.
        reset_window_backdrop(HWND::default());
        apply_window_backdrop(HWND::default(), BackdropMode::Mica, true, true);
    }

    #[test]
    fn backdrop_reset_is_safe_without_a_real_window() {
        reset_window_backdrop(HWND::default());
    }
}
