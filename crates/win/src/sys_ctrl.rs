//! System controls: WASAPI volume, AC/DC brightness, URL/URI launching and
//! custom actions.
//!
//! Audit items addressed here:
//! - **M-06** every COM call is wrapped in a [`ComGuard`];
//! - **R-02** brightness follows the current AC/DC power source and every
//!   hardware query returns `Option` instead of a fabricated value;
//! - **R-03** `execute_custom_action` returns the real `ShellExecuteW` result;
//! - **S-06** URL launching is split into an http(s)-only entry point and a
//!   strongly typed system-URI whitelist.

use std::collections::HashSet;
use std::ffi::c_void;
use std::mem::size_of;
use std::net::UdpSocket;
use std::path::Path;
use std::ptr;

use domain::models::CustomActionItem;
use windows::core::{w, GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, LocalFree, BOOL, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    eCapture, eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
use windows::Win32::System::Power::{
    GetSystemPowerStatus, PowerGetActiveScheme, PowerReadACValueIndex, PowerReadDCValueIndex,
    PowerSetActiveScheme, PowerWriteACValueIndex, PowerWriteDCValueIndex, SYSTEM_POWER_STATUS,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ,
};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindow, GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, SendMessageTimeoutW, GWL_EXSTYLE,
    GW_OWNER, HWND_BROADCAST, SMTO_ABORTIFHUNG, SW_SHOWNORMAL, WM_SETTINGCHANGE, WS_EX_TOOLWINDOW,
};

use crate::com::ComGuard;
use crate::window_fx::bring_window_to_front;

const GUID_SUB_VIDEO: GUID = GUID::from_u128(0x7516b95f_f776_4464_8c53_06167f40cc99);
const GUID_VIDEO_BRIGHTNESS: GUID = GUID::from_u128(0xaded5e82_b909_4619_9949_f5d71dac0bcb);

/// Power source reported by `GetSystemPowerStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerSource {
    Ac,
    Battery,
    Unknown,
}

/// Current AC/battery state.
pub fn power_source() -> PowerSource {
    let mut status = SYSTEM_POWER_STATUS::default();
    if unsafe { GetSystemPowerStatus(&mut status) }.is_err() {
        return PowerSource::Unknown;
    }
    match status.ACLineStatus {
        0 => PowerSource::Battery,
        1 => PowerSource::Ac,
        _ => PowerSource::Unknown,
    }
}

// ---------------------------------------------------------------------------
// WASAPI (M-06 / R-02)
// ---------------------------------------------------------------------------

struct EndpointVolume {
    _com: ComGuard,
    endpoint: IAudioEndpointVolume,
}

fn open_endpoint_volume(capture: bool) -> Option<EndpointVolume> {
    let com = ComGuard::mta();
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let role = if capture { eCapture } else { eRender };
        let device = enumerator.GetDefaultAudioEndpoint(role, eConsole).ok()?;
        let endpoint: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None).ok()?;
        Some(EndpointVolume {
            _com: com,
            endpoint,
        })
    }
}

/// Master output volume and mute state, or `None` when WASAPI is unavailable.
pub fn get_master_volume() -> Option<(i32, bool)> {
    let session = open_endpoint_volume(false)?;
    unsafe {
        let scalar = session.endpoint.GetMasterVolumeLevelScalar().ok()?;
        let muted = session
            .endpoint
            .GetMute()
            .map(|value| value.as_bool())
            .unwrap_or(false);
        let percent = (scalar * 100.0).round().clamp(0.0, 100.0) as i32;
        Some((percent, muted))
    }
}

/// Sets the master volume; unmutes when `percent > 0`.
pub fn set_master_volume(percent: i32) -> bool {
    let Some(session) = open_endpoint_volume(false) else {
        return false;
    };
    let value = (percent.clamp(0, 100) as f32) / 100.0;
    unsafe {
        if session
            .endpoint
            .SetMasterVolumeLevelScalar(value, ptr::null())
            .is_err()
        {
            return false;
        }
        if percent > 0 {
            let _ = session.endpoint.SetMute(false, ptr::null());
        }
        true
    }
}

pub fn set_master_mute(muted: bool) -> bool {
    let Some(session) = open_endpoint_volume(false) else {
        return false;
    };
    unsafe { session.endpoint.SetMute(muted, ptr::null()).is_ok() }
}

/// Toggles output mute and returns the new state, or `None` on failure.
pub fn toggle_master_mute() -> Option<bool> {
    let session = open_endpoint_volume(false)?;
    unsafe {
        let next = !session
            .endpoint
            .GetMute()
            .map(|value| value.as_bool())
            .unwrap_or(false);
        session.endpoint.SetMute(next, ptr::null()).ok()?;
        Some(next)
    }
}

/// Toggles microphone mute and returns the new state, or `None` on failure.
pub fn toggle_mic_mute() -> Option<bool> {
    let session = open_endpoint_volume(true)?;
    unsafe {
        let next = !session
            .endpoint
            .GetMute()
            .map(|value| value.as_bool())
            .unwrap_or(false);
        session.endpoint.SetMute(next, ptr::null()).ok()?;
        Some(next)
    }
}

// ---------------------------------------------------------------------------
// Brightness (R-02)
// ---------------------------------------------------------------------------

fn active_power_scheme() -> Option<GUID> {
    unsafe {
        let mut scheme: *mut GUID = ptr::null_mut();
        if PowerGetActiveScheme(HKEY::default(), &mut scheme).0 != 0 || scheme.is_null() {
            return None;
        }
        let value = *scheme;
        let _ = LocalFree(windows::Win32::Foundation::HLOCAL(scheme as *mut c_void));
        Some(value)
    }
}

/// Current display brightness (0-100) for the active power source.
pub fn get_screen_brightness() -> Option<i32> {
    let scheme = active_power_scheme()?;
    let mut value = 0u32;
    let read_ok = match power_source() {
        // The DC accessor returns a raw error code, the AC one a WIN32_ERROR;
        // normalise both to a boolean.
        PowerSource::Battery => unsafe {
            PowerReadDCValueIndex(
                HKEY::default(),
                Some(ptr::from_ref(&scheme)),
                Some(ptr::from_ref(&GUID_SUB_VIDEO)),
                Some(ptr::from_ref(&GUID_VIDEO_BRIGHTNESS)),
                &mut value,
            ) == 0
        },
        PowerSource::Ac | PowerSource::Unknown => unsafe {
            PowerReadACValueIndex(
                HKEY::default(),
                Some(ptr::from_ref(&scheme)),
                Some(ptr::from_ref(&GUID_SUB_VIDEO)),
                Some(ptr::from_ref(&GUID_VIDEO_BRIGHTNESS)),
                &mut value,
            )
            .0 == 0
        },
    };
    read_ok.then_some(value.min(100) as i32)
}

/// Writes both AC and DC brightness indices so the value survives a power
/// source switch, then re-activates the scheme.
pub fn set_screen_brightness(percent: i32) -> bool {
    let Some(scheme) = active_power_scheme() else {
        return false;
    };
    let value = percent.clamp(0, 100) as u32;
    unsafe {
        let ac = PowerWriteACValueIndex(
            HKEY::default(),
            ptr::from_ref(&scheme),
            Some(ptr::from_ref(&GUID_SUB_VIDEO)),
            Some(ptr::from_ref(&GUID_VIDEO_BRIGHTNESS)),
            value,
        )
        .0 == 0;
        let dc = PowerWriteDCValueIndex(
            HKEY::default(),
            ptr::from_ref(&scheme),
            Some(ptr::from_ref(&GUID_SUB_VIDEO)),
            Some(ptr::from_ref(&GUID_VIDEO_BRIGHTNESS)),
            value,
        ) == 0;
        let activated = PowerSetActiveScheme(HKEY::default(), Some(ptr::from_ref(&scheme))).0 == 0;
        ac && dc && activated
    }
}

// ---------------------------------------------------------------------------
// URL / URI launching (S-06)
// ---------------------------------------------------------------------------

/// `true` only for absolute `http://` or `https://` URLs without whitespace or
/// control characters. Everything else (`file://`, UNC paths, `cmd.exe`,
/// `ms-settings:` ...) is rejected.
pub fn is_allowed_http_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.len() != url.len() {
        return false;
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    let rest = if let Some(rest) = lower.strip_prefix("https://") {
        rest
    } else if let Some(rest) = lower.strip_prefix("http://") {
        rest
    } else {
        return false;
    };
    !rest.is_empty() && !rest.starts_with('/') && !rest.starts_with('\\')
}

/// Opens an http(s) URL in the user's default browser.
pub fn open_external_http_url(url: &str) -> bool {
    if !is_allowed_http_url(url) {
        return false;
    }
    let wide: Vec<u16> = url.trim().encode_utf16().chain(Some(0)).collect();
    unsafe {
        let result = ShellExecuteW(
            HWND::default(),
            w!("open"),
            PCWSTR(wide.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        );
        result.0 as isize > 32
    }
}

/// Closed whitelist of system settings URIs the UI may open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemUri {
    WifiSettings,
    BluetoothSettings,
    SystemSettings,
    ScreenClip,
}

impl SystemUri {
    pub fn as_str(self) -> &'static str {
        match self {
            SystemUri::WifiSettings => "ms-settings:network-wifi",
            SystemUri::BluetoothSettings => "ms-settings:bluetooth",
            SystemUri::SystemSettings => "ms-settings:",
            SystemUri::ScreenClip => "ms-screenclip:",
        }
    }

    /// Parses a persisted setting value, rejecting anything outside the list.
    pub fn from_setting(raw: &str) -> Option<Self> {
        match raw.trim() {
            "ms-settings:network-wifi" => Some(SystemUri::WifiSettings),
            "ms-settings:bluetooth" => Some(SystemUri::BluetoothSettings),
            "ms-settings:" => Some(SystemUri::SystemSettings),
            "ms-screenclip:" => Some(SystemUri::ScreenClip),
            _ => None,
        }
    }
}

/// Opens one of the whitelisted Windows settings pages.
pub fn open_system_uri(uri: SystemUri) -> bool {
    let wide: Vec<u16> = uri.as_str().encode_utf16().chain(Some(0)).collect();
    unsafe {
        let result = ShellExecuteW(
            HWND::default(),
            w!("open"),
            PCWSTR(wide.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        );
        result.0 as isize > 32
    }
}

// ---------------------------------------------------------------------------
// Custom actions (R-03 / S-06)
// ---------------------------------------------------------------------------

fn is_uri_like(raw: &str) -> bool {
    if raw.contains("://") {
        return true;
    }
    raw.ends_with(':') && !raw.contains(['\\', '/'])
}

/// Runs a user-configured action and reports the real launch result.
pub fn execute_custom_action(action: &CustomActionItem) -> bool {
    let raw = action.command_or_path.trim();
    if raw.is_empty() {
        return false;
    }

    if is_uri_like(raw) {
        let lower = raw.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            return open_external_http_url(raw);
        }
        if let Some(uri) = SystemUri::from_setting(raw) {
            return open_system_uri(uri);
        }
        // Unknown scheme: allow only the shell's own handlers via ShellExecute,
        // never arbitrary executables with arguments.
        let wide: Vec<u16> = raw.encode_utf16().chain(Some(0)).collect();
        return unsafe {
            let result = ShellExecuteW(
                HWND::default(),
                w!("open"),
                PCWSTR(wide.as_ptr()),
                None,
                None,
                SW_SHOWNORMAL,
            );
            result.0 as isize > 32
        };
    }

    if action.activate_existing_instance && try_activate_existing_window(raw) {
        return true;
    }

    let (target, args) = split_command_args(raw);
    if target.is_empty() {
        return false;
    }
    let wide_target: Vec<u16> = target.encode_utf16().chain(Some(0)).collect();
    let wide_args: Vec<u16> = args.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let args_ptr = if args.is_empty() {
            PCWSTR::null()
        } else {
            PCWSTR(wide_args.as_ptr())
        };
        let result = ShellExecuteW(
            HWND::default(),
            w!("open"),
            PCWSTR(wide_target.as_ptr()),
            args_ptr,
            None,
            SW_SHOWNORMAL,
        );
        result.0 as isize > 32
    }
}

/// Splits a command line into executable and arguments.
///
/// - a leading quoted segment is always the executable;
/// - otherwise the longest prefix that exists on disk wins, so
///   `C:\Program Files\App\app.exe -x` is not split at the first space;
/// - the final fallback splits at the first space.
pub fn split_command_args(raw: &str) -> (String, String) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (String::new(), String::new());
    }

    if let Some(rest) = trimmed.strip_prefix('"') {
        if let Some(end) = rest.find('"') {
            let target = rest[..end].trim().to_string();
            let args = rest[end + 1..].trim().to_string();
            return (target, args);
        }
        // Unterminated quote: treat the remainder as the executable.
        return (rest.trim().trim_end_matches('"').to_string(), String::new());
    }

    if Path::new(trimmed).exists() {
        return (trimmed.to_string(), String::new());
    }

    // Longest existing path prefix first.
    let bytes = trimmed.as_bytes();
    let mut candidates: Vec<usize> = trimmed.match_indices(' ').map(|(index, _)| index).collect();
    candidates.reverse();
    for index in candidates {
        if index == 0 || index + 1 >= bytes.len() {
            continue;
        }
        let candidate = &trimmed[..index];
        if Path::new(candidate).exists() {
            return (
                candidate.to_string(),
                trimmed[index + 1..].trim().to_string(),
            );
        }
        // `"...path with space.exe"`-style unquoted path ending in an extension
        // is accepted when it looks like an executable.
        if candidate.to_ascii_lowercase().ends_with(".exe") {
            return (
                candidate.to_string(),
                trimmed[index + 1..].trim().to_string(),
            );
        }
    }

    match trimmed.find(' ') {
        Some(index) => (
            trimmed[..index].trim().to_string(),
            trimmed[index + 1..].trim().to_string(),
        ),
        None => (trimmed.to_string(), String::new()),
    }
}

fn try_activate_existing_window(raw: &str) -> bool {
    let (executable, _) = split_command_args(raw);
    let base = Path::new(&executable)
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if base.is_empty() {
        return false;
    }

    let mut targets: HashSet<String> = HashSet::new();
    targets.insert(base.clone());
    match base.as_str() {
        "calc" => {
            targets.insert("calculatorapp".to_string());
            targets.insert("win32calc".to_string());
        }
        "wt" => {
            targets.insert("windowsterminal".to_string());
        }
        "edge" => {
            targets.insert("msedge".to_string());
        }
        "vscode" => {
            targets.insert("code".to_string());
        }
        _ => {}
    }

    struct SearchContext {
        targets: HashSet<String>,
        self_pid: u32,
        found: HWND,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let context = &mut *(lparam.0 as *mut SearchContext);
        if !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        if GetWindow(hwnd, GW_OWNER)
            .map(|owner| !owner.0.is_null())
            .unwrap_or(false)
        {
            return BOOL(1);
        }
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        if (ex_style & (WS_EX_TOOLWINDOW.0 as isize)) != 0 {
            return BOOL(1);
        }
        let mut cloaked = 0i32;
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut i32 as *mut c_void,
            size_of::<i32>() as u32,
        )
        .is_ok()
            && cloaked != 0
        {
            return BOOL(1);
        }

        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == context.self_pid {
            return BOOL(1);
        }

        let mut process_stem = String::new();
        if let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            let mut buffer = [0u16; 512];
            let mut len = buffer.len() as u32;
            if QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                PWSTR(buffer.as_mut_ptr()),
                &mut len,
            )
            .is_ok()
                && len > 0
            {
                let full = String::from_utf16_lossy(&buffer[..len as usize]);
                if let Some(stem) = Path::new(&full).file_stem() {
                    process_stem = stem.to_string_lossy().to_ascii_lowercase();
                }
            }
            let _ = CloseHandle(handle);
        }

        if !context.targets.contains(&process_stem) {
            return BOOL(1);
        }

        let mut class_buffer = [0u16; 64];
        let class_len = GetClassNameW(hwnd, &mut class_buffer) as usize;
        if class_len > 0 {
            let class = String::from_utf16_lossy(&class_buffer[..class_len]);
            if class.eq_ignore_ascii_case("Progman")
                || class.eq_ignore_ascii_case("WorkerW")
                || class.eq_ignore_ascii_case("Shell_TrayWnd")
            {
                return BOOL(1);
            }
        }

        if !IsIconic(hwnd).as_bool() {
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_ok()
                && (rect.right - rect.left < 40 || rect.bottom - rect.top < 40)
            {
                return BOOL(1);
            }
        }

        if GetWindowTextLengthW(hwnd) > 0 {
            context.found = hwnd;
            return BOOL(0);
        }
        BOOL(1)
    }

    let mut context = SearchContext {
        targets,
        self_pid: unsafe { GetCurrentProcessId() },
        found: HWND::default(),
    };
    unsafe {
        let _ = EnumWindows(
            Some(enum_proc),
            LPARAM(&mut context as *mut SearchContext as isize),
        );
    }
    if !context.found.0.is_null() {
        bring_window_to_front(context.found);
        return true;
    }
    false
}

// ---------------------------------------------------------------------------
// OS integration
// ---------------------------------------------------------------------------

/// Toggles Windows light/dark mode; returns `Some(true)` when switched to dark.
pub fn toggle_windows_theme() -> Option<bool> {
    unsafe {
        let subkey = w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey,
            0,
            KEY_READ | KEY_WRITE,
            &mut hkey,
        )
        .0 != 0
        {
            return None;
        }

        let mut current_light: u32 = 1;
        let mut size = size_of::<u32>() as u32;
        let _ = RegQueryValueExW(
            hkey,
            w!("AppsUseLightTheme"),
            None,
            None,
            Some(&mut current_light as *mut u32 as *mut u8),
            Some(&mut size),
        );
        let next_light: u32 = if current_light == 0 { 1 } else { 0 };
        let bytes = next_light.to_le_bytes();
        let _ = RegSetValueExW(hkey, w!("AppsUseLightTheme"), 0, REG_DWORD, Some(&bytes));
        let _ = RegSetValueExW(hkey, w!("SystemUsesLightTheme"), 0, REG_DWORD, Some(&bytes));
        let _ = RegCloseKey(hkey);

        let parameter = w!("ImmersiveColorSet");
        let _ = SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(parameter.as_ptr() as isize),
            SMTO_ABORTIFHUNG,
            200,
            None,
        );
        Some(next_light == 0)
    }
}

/// Enables/disables auto-start via `HKCU\...\Run`.
pub fn set_start_with_windows(enable: bool) -> bool {
    unsafe {
        let subkey = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
        let mut hkey = HKEY::default();
        if RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey,
            0,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        )
        .0 != 0
        {
            return false;
        }
        let ok = if enable {
            match std::env::current_exe() {
                Ok(exe) => {
                    let value = format!("\"{}\" --silent", exe.to_string_lossy());
                    let wide: Vec<u16> = value.encode_utf16().chain(Some(0)).collect();
                    let bytes =
                        std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
                    RegSetValueExW(hkey, w!("ClipVertex"), 0, REG_SZ, Some(bytes)).0 == 0
                }
                Err(_) => false,
            }
        } else {
            let _ = RegDeleteValueW(hkey, w!("ClipVertex"));
            true
        };
        let _ = RegCloseKey(hkey);
        ok
    }
}

/// Physical LAN IPv4 address of the active adapter, `127.0.0.1` as fallback.
pub fn get_best_lan_ip() -> String {
    for probe in ["192.168.1.1:80", "10.0.0.1:80", "8.8.8.8:80"] {
        if let Ok(socket) = UdpSocket::bind("0.0.0.0:0") {
            if socket.connect(probe).is_ok() {
                if let Ok(address) = socket.local_addr() {
                    let ip = address.ip().to_string();
                    if !ip.starts_with("127.") && !ip.starts_with("169.254.") {
                        return ip;
                    }
                }
            }
        }
    }
    "127.0.0.1".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_url_whitelist() {
        assert!(is_allowed_http_url("http://example.com/a?b=1"));
        assert!(is_allowed_http_url("https://example.com"));
        assert!(is_allowed_http_url("HTTPS://Example.com/x"));

        assert!(!is_allowed_http_url("file:///C:/secret.txt"));
        assert!(!is_allowed_http_url(r"\\server\share\file.txt"));
        assert!(!is_allowed_http_url("cmd.exe /c calc"));
        assert!(!is_allowed_http_url("ms-settings:network-wifi"));
        assert!(!is_allowed_http_url("javascript:alert(1)"));
        assert!(!is_allowed_http_url("ftp://example.com"));
        assert!(!is_allowed_http_url("http://"));
        assert!(!is_allowed_http_url("https:///path"));
        assert!(!is_allowed_http_url(" http://example.com"));
        assert!(!is_allowed_http_url("http://example.com/\nrm -rf"));
        assert!(!is_allowed_http_url(""));
    }

    #[test]
    fn system_uri_whitelist() {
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
        assert_eq!(SystemUri::from_setting("ms-settings:privacy"), None);
        assert_eq!(SystemUri::from_setting("calc.exe"), None);
        assert_eq!(SystemUri::ScreenClip.as_str(), "ms-screenclip:");
    }

    #[test]
    fn split_command_args_quoted_path() {
        assert_eq!(
            split_command_args(r#""C:\Program Files\App\app.exe" --flag"#),
            (
                r"C:\Program Files\App\app.exe".to_string(),
                "--flag".to_string()
            )
        );
        assert_eq!(
            split_command_args(r#""C:\Program Files\App\app.exe""#),
            (r"C:\Program Files\App\app.exe".to_string(), String::new())
        );
    }

    #[test]
    fn split_command_args_simple() {
        assert_eq!(
            split_command_args("calc.exe"),
            ("calc.exe".to_string(), String::new())
        );
        assert_eq!(
            split_command_args("calc.exe -x"),
            ("calc.exe".to_string(), "-x".to_string())
        );
        assert_eq!(split_command_args("   "), (String::new(), String::new()));
    }

    #[test]
    fn split_command_args_prefers_existing_prefix() {
        let base = std::env::temp_dir().join("clipvertex wt split test");
        let _ = std::fs::create_dir_all(&base);
        let exe = base.join("tool.exe");
        let _ = std::fs::write(&exe, b"stub");
        let raw = format!("{} --run", exe.display());
        let (target, args) = split_command_args(&raw);
        assert_eq!(target, exe.display().to_string());
        assert_eq!(args, "--run");
        let _ = std::fs::remove_file(&exe);
        let _ = std::fs::remove_dir(&base);
    }

    #[test]
    fn power_source_is_defined() {
        // Must not panic in a headless test session.
        let _ = power_source();
    }

    #[test]
    fn volume_query_never_panics() {
        // `None` is a valid result (no audio endpoint in CI); the point is that
        // the COM guard keeps the call safe.
        let _ = get_master_volume();
        let _ = toggle_master_mute();
    }
}
