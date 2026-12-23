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
use std::net::{Ipv4Addr, UdpSocket};
use std::path::{Path, PathBuf};
use std::ptr;

use domain::card_meta::{extract_candidate_local_path, extract_email};
use domain::models::CustomActionItem;
use windows::core::{w, GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, LocalFree, BOOL, ERROR_BUFFER_OVERFLOW, HWND, LPARAM, NO_ERROR, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    eCapture, eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator,
};
use windows::Win32::NetworkManagement::IpHelper::{
    GetAdaptersAddresses, GAA_FLAG_INCLUDE_GATEWAYS, IF_TYPE_ETHERNET_CSMACD, IF_TYPE_IEEE80211,
    IF_TYPE_PPP, IF_TYPE_PROP_VIRTUAL, IF_TYPE_SOFTWARE_LOOPBACK, IF_TYPE_TUNNEL,
    IP_ADAPTER_ADDRESSES_LH,
};
use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
use windows::Win32::System::Power::{
    GetSystemPowerStatus, PowerGetActiveScheme, PowerReadACValueIndex, PowerReadDCValueIndex,
    PowerSetActiveScheme, PowerWriteACValueIndex, PowerWriteDCValueIndex, SYSTEM_POWER_STATUS,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE, REG_DWORD,
    REG_OPTION_NON_VOLATILE, REG_SZ,
};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindow, GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, SendMessageTimeoutW,
    SystemParametersInfoW, GWL_EXSTYLE, GW_OWNER, HWND_BROADCAST, SMTO_ABORTIFHUNG,
    SPI_GETWHEELSCROLLLINES, SW_SHOWNORMAL, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WM_SETTINGCHANGE,
    WS_EX_TOOLWINDOW,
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
    endpoint: IAudioEndpointVolume,
    _com: ComGuard,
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
            endpoint,
            _com: com,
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

fn toggle_endpoint_mute(capture: bool) -> Option<bool> {
    let session = open_endpoint_volume(capture)?;
    unsafe {
        let muted = session.endpoint.GetMute().ok()?.as_bool();
        let next = !muted;
        session.endpoint.SetMute(next, ptr::null()).ok()?;
        Some(next)
    }
}

/// Toggles output mute and returns the new state, or `None` on failure.
pub fn toggle_master_mute() -> Option<bool> {
    toggle_endpoint_mute(false)
}

/// Toggles microphone mute and returns the new state, or `None` on failure.
pub fn toggle_mic_mute() -> Option<bool> {
    toggle_endpoint_mute(true)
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
        let active_written = match power_source() {
            PowerSource::Battery => dc,
            PowerSource::Ac | PowerSource::Unknown => ac,
        };
        active_written && activated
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
        match raw.trim().to_ascii_lowercase().as_str() {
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

/// Validates and normalizes a local Windows drive-letter path suitable for
/// `explorer.exe /select,"<path>"`.
///
/// Reuses [`extract_candidate_local_path`] to strip paired outer quotes and
/// reject empty strings, control characters/NUL, quotes, illegal filename
/// characters, and UNC network prefixes (`\\` or `//`). Additionally
/// normalizes `/` to `\` and rejects `..` parent-directory components.
pub fn validate_explorer_reveal_path(raw: &str) -> Option<String> {
    if raw.chars().any(char::is_control) {
        return None;
    }
    let unquoted = extract_candidate_local_path(raw)?;
    let normalized = unquoted.replace('/', "\\");
    if normalized.split('\\').any(|segment| segment == "..") {
        return None;
    }
    Some(normalized)
}

/// Reveals a validated local file or directory in Windows Explorer without
/// invoking `cmd.exe`. Rejects UNC paths and non-existent targets to avoid
/// blocking shell calls.
pub fn reveal_in_explorer(path: &str) -> bool {
    let Some(clean) = validate_explorer_reveal_path(path) else {
        return false;
    };
    if !Path::new(&clean).exists() {
        return false;
    }
    let args = format!("/select,\"{clean}\"");
    let wide_args: Vec<u16> = args.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let result = ShellExecuteW(
            HWND::default(),
            w!("open"),
            w!("explorer.exe"),
            PCWSTR(wide_args.as_ptr()),
            None,
            SW_SHOWNORMAL,
        );
        result.0 as isize > 32
    }
}

/// Validates a plain email address suitable for a `mailto:` URI.
///
/// Aligns with [`extract_email`] (single-line, `local@domain.tld`, total length
/// `<= 254`) while also rejecting any control characters in the raw input and
/// characters that could inject `mailto:` parameters or delimiters
/// (`?`, `&`, `#`, `;`, `,`, `"`, `'`).
pub fn validate_mailto_address(raw: &str) -> Option<String> {
    if raw.chars().any(char::is_control) {
        return None;
    }
    let email = extract_email(raw)?;
    if email.chars().any(|ch| {
        ch.is_whitespace()
            || ch.is_control()
            || matches!(ch, '?' | '&' | '#' | ';' | ',' | '"' | '\'')
    }) {
        return None;
    }
    Some(email)
}

/// Opens the default mail client for a strictly validated `mailto:` address.
pub fn open_mailto(email: &str) -> bool {
    let Some(clean) = validate_mailto_address(email) else {
        return false;
    };
    let uri = format!("mailto:{clean}");
    let wide: Vec<u16> = uri.encode_utf16().chain(Some(0)).collect();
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

fn uri_scheme(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let (scheme, _) = trimmed.split_once(':')?;
    if scheme.len() < 2 {
        return None;
    }
    let bytes = scheme.as_bytes();
    if !bytes[0].is_ascii_alphabetic() {
        return None;
    }
    if bytes
        .iter()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
    {
        Some(scheme)
    } else {
        None
    }
}

/// Returns `true` when `raw` starts with a URI scheme prefix (`>= 2` chars of
/// `[A-Za-z0-9+.-]` followed by `:`, never a Windows drive letter like `C:\`).
pub fn is_uri_like(raw: &str) -> bool {
    uri_scheme(raw).is_some()
}

/// Returns `true` when `raw` starts with a UNC network path prefix (`\\` or
/// `//`), including when wrapped in leading quotes.
pub fn is_unc_path(raw: &str) -> bool {
    let unquoted = raw.trim().trim_start_matches('"').trim_start();
    unquoted.starts_with(r"\\") || unquoted.starts_with("//")
}

/// Resolved routing target for [`execute_custom_action`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CustomActionRoute<'a> {
    HttpUrl(&'a str),
    SystemUri(SystemUri),
    RejectedUri,
    Command(&'a str),
}

/// Classifies a custom-action string into an allowed URI handler, a rejected
/// URI scheme, or a local command/executable.
pub fn classify_custom_action(raw: &str) -> CustomActionRoute<'_> {
    let trimmed = raw.trim();
    if is_unc_path(trimmed) {
        return CustomActionRoute::RejectedUri;
    }
    if let Some(scheme) = uri_scheme(trimmed) {
        if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") {
            return CustomActionRoute::HttpUrl(trimmed);
        }
        if let Some(uri) = SystemUri::from_setting(trimmed) {
            return CustomActionRoute::SystemUri(uri);
        }
        return CustomActionRoute::RejectedUri;
    }
    CustomActionRoute::Command(trimmed)
}

/// Runs a user-configured action and reports the real launch result.
pub fn execute_custom_action(action: &CustomActionItem) -> bool {
    let raw = action.command_or_path.trim();
    if raw.is_empty() {
        return false;
    }

    match classify_custom_action(raw) {
        CustomActionRoute::HttpUrl(url) => return open_external_http_url(url),
        CustomActionRoute::SystemUri(uri) => return open_system_uri(uri),
        CustomActionRoute::RejectedUri => return false,
        CustomActionRoute::Command(_) => {}
    }

    if action.activate_existing_instance && try_activate_existing_window(raw) {
        return true;
    }

    let (target, args) = split_command_args(raw);
    if target.is_empty() || is_unc_path(&target) {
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

    let spaces: Vec<usize> = trimmed.match_indices(' ').map(|(index, _)| index).collect();

    // Longest existing file prefix on disk first.
    for &index in spaces.iter().rev() {
        if index == 0 || index + 1 >= trimmed.len() {
            continue;
        }
        let candidate = trimmed[..index].trim_end();
        if !candidate.is_empty() && Path::new(candidate).is_file() {
            return (
                candidate.to_string(),
                trimmed[index + 1..].trim().to_string(),
            );
        }
    }

    // No prefix exists on disk (e.g. PATH-resolved `wt.exe C:\tools\helper.exe --arg`):
    // scan forward for the first `.exe` token boundary (followed by whitespace or end).
    for &index in &spaces {
        if index == 0 || index + 1 >= trimmed.len() {
            continue;
        }
        let candidate = trimmed[..index].trim_end();
        if candidate.to_ascii_lowercase().ends_with(".exe") {
            return (
                candidate.to_string(),
                trimmed[index + 1..].trim().to_string(),
            );
        }
    }
    if trimmed.to_ascii_lowercase().ends_with(".exe") {
        return (trimmed.to_string(), String::new());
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
        return bring_window_to_front(context.found);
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

/// Queries Windows' configured mouse wheel scroll lines (`SPI_GETWHEELSCROLLLINES`).
///
/// Returns `3` if the query fails, or `u32::MAX` (`WHEEL_PAGESCROLL`) when
/// configured to scroll one full screen at a time.
pub fn get_wheel_scroll_lines() -> u32 {
    let mut lines: u32 = 3;
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETWHEELSCROLLLINES,
            0,
            Some((&mut lines as *mut u32).cast::<c_void>()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
    };
    if !ok || lines == 0 {
        3
    } else {
        lines
    }
}

/// Extracts the executable path from a `HKCU\...\Run` command line.
fn parse_run_command_exe(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        let exe = rest[..end].trim();
        return (!exe.is_empty()).then(|| PathBuf::from(exe));
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(pos) = lower.find(".exe") {
        let end = pos + 4;
        if end == trimmed.len() || trimmed.as_bytes()[end].is_ascii_whitespace() {
            return Some(PathBuf::from(trimmed[..end].trim()));
        }
    }
    let first = trimmed.split_whitespace().next()?;
    (!first.is_empty()).then(|| PathBuf::from(first))
}

/// Auto-heals the `HKCU\...\Run\ClipVertex` entry when the portable folder was
/// moved to a new location and the previously registered executable no longer
/// exists. Never hijacks a different working copy whose file still exists.
pub fn repair_autostart_path_if_needed() -> bool {
    let Ok(current_exe) = std::env::current_exe() else {
        return false;
    };
    let registered_raw = unsafe {
        let subkey = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey, 0, KEY_READ, &mut hkey).0 != 0 {
            return false;
        }
        let mut buf = vec![0u16; 1024];
        let mut byte_len = (buf.len() * 2) as u32;
        let mut value_type = REG_SZ;
        let status = RegQueryValueExW(
            hkey,
            w!("ClipVertex"),
            None,
            Some(&mut value_type),
            Some(buf.as_mut_ptr().cast::<u8>()),
            Some(&mut byte_len),
        );
        let _ = RegCloseKey(hkey);
        if status.0 != 0 || value_type != REG_SZ {
            return false;
        }
        let u16_len = (byte_len as usize / 2).min(buf.len());
        let slice = &buf[..u16_len];
        let nul = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
        String::from_utf16_lossy(&slice[..nul])
    };

    let Some(registered_exe) = parse_run_command_exe(&registered_raw) else {
        return false;
    };
    let reg_norm = registered_exe.to_string_lossy().to_ascii_lowercase();
    let cur_norm = current_exe.to_string_lossy().to_ascii_lowercase();
    if reg_norm == cur_norm || registered_exe.exists() {
        return false;
    }
    set_start_with_windows(true)
}

#[derive(Debug, Clone)]
struct AdapterCandidate {
    ip: Ipv4Addr,
    if_type: u32,
    oper_up: bool,
    has_gateway: bool,
    has_real_mac: bool,
    metric: u32,
    name: String,
    description: String,
}

/// Selectable LAN/overlay-VPN IPv4 adapter shown in the LAN Drop dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanAdapterOption {
    pub label: String,
    pub ip: String,
    pub is_overlay_vpn: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OverlayVpnKind {
    Tailscale,
    ZeroTier,
}

fn is_cgnat_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    octets[0] == 100 && (octets[1] & 0xC0) == 64
}

fn is_non_routable_or_fake_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_link_local()
        || (octets[0] == 198 && (octets[1] == 18 || octets[1] == 19))
}

/// Returns `true` for loopback, link-local, Fake-IP/TUN (`198.18.0.0/15`),
/// CGNAT/Tailscale (`100.64.0.0/10`), and unspecified IPv4 addresses.
fn is_virtual_or_proxy_ipv4(ip: Ipv4Addr) -> bool {
    is_non_routable_or_fake_ipv4(ip) || is_cgnat_ipv4(ip)
}

fn detect_overlay_vpn(name: &str, desc: &str) -> Option<OverlayVpnKind> {
    let n = name.to_ascii_lowercase();
    let d = desc.to_ascii_lowercase();
    if n.contains("tailscale") || d.contains("tailscale") {
        Some(OverlayVpnKind::Tailscale)
    } else if n.contains("zerotier") || d.contains("zerotier") {
        Some(OverlayVpnKind::ZeroTier)
    } else {
        None
    }
}

fn is_virtual_adapter_name(name: &str, desc: &str) -> bool {
    const KEYWORDS: &[&str] = &[
        "mihomo",
        "meta",
        "clash",
        "flclash",
        "sing-box",
        "wintun",
        "wireguard",
        "tailscale",
        "zerotier",
        "wsl",
        "hyper-v",
        "vethernet",
        "vmware",
        "virtualbox",
        "docker",
        "bluetooth",
        "tap-windows",
        "npcap",
        "vpn",
        "tun",
        "loopback",
    ];
    let n = name.to_ascii_lowercase();
    let d = desc.to_ascii_lowercase();
    KEYWORDS.iter().any(|kw| n.contains(kw) || d.contains(kw))
}

fn score_physical_adapter(c: &AdapterCandidate) -> (i32, std::cmp::Reverse<u32>) {
    let mut score: i32 = 0;
    let o = c.ip.octets();
    if c.ip.is_private() {
        score += 400;
        if o[0] == 192 && o[1] == 168 {
            score += 30;
        } else if o[0] == 10 {
            score += 20;
        } else if o[0] == 172 && (16..=31).contains(&o[1]) {
            score += 10;
        }
    }
    if c.has_gateway {
        score += 200;
    }
    if c.has_real_mac {
        score += 100;
    }
    if c.if_type == IF_TYPE_IEEE80211 || c.if_type == IF_TYPE_ETHERNET_CSMACD {
        score += 80;
    }
    (score, std::cmp::Reverse(c.metric))
}

const IF_TYPE_OPER_BLOCKLIST: [u32; 4] = [
    IF_TYPE_SOFTWARE_LOOPBACK,
    IF_TYPE_TUNNEL,
    IF_TYPE_PROP_VIRTUAL,
    IF_TYPE_PPP,
];

fn select_best_lan_ip(candidates: &[AdapterCandidate]) -> Option<String> {
    candidates
        .iter()
        .filter(|c| {
            c.oper_up
                && !IF_TYPE_OPER_BLOCKLIST.contains(&c.if_type)
                && !is_virtual_or_proxy_ipv4(c.ip)
                && !is_virtual_adapter_name(&c.name, &c.description)
        })
        .max_by_key(|c| score_physical_adapter(c))
        .map(|c| c.ip.to_string())
}

fn collect_lan_adapters(candidates: &[AdapterCandidate]) -> Vec<LanAdapterOption> {
    let mut physical: Vec<&AdapterCandidate> = candidates
        .iter()
        .filter(|c| {
            c.oper_up
                && !IF_TYPE_OPER_BLOCKLIST.contains(&c.if_type)
                && !is_virtual_or_proxy_ipv4(c.ip)
                && !is_virtual_adapter_name(&c.name, &c.description)
        })
        .collect();
    physical.sort_by_key(|c| std::cmp::Reverse(score_physical_adapter(c)));

    let mut overlay: Vec<(u8, u32, OverlayVpnKind, &AdapterCandidate)> = candidates
        .iter()
        .filter_map(|c| {
            if !c.oper_up
                || c.if_type == IF_TYPE_SOFTWARE_LOOPBACK
                || is_non_routable_or_fake_ipv4(c.ip)
                || !(c.ip.is_private() || is_cgnat_ipv4(c.ip))
            {
                return None;
            }
            let kind = detect_overlay_vpn(&c.name, &c.description)?;
            let kind_rank = match kind {
                OverlayVpnKind::Tailscale => 0,
                OverlayVpnKind::ZeroTier => 1,
            };
            Some((kind_rank, c.metric, kind, c))
        })
        .collect();
    overlay.sort_by_key(|(rank, metric, _, _)| (*rank, *metric));

    let mut seen_ips = HashSet::new();
    let mut result = Vec::new();

    for c in physical {
        let ip = c.ip.to_string();
        if seen_ips.insert(ip.clone()) {
            let trimmed = c.name.trim();
            let label = if trimmed.is_empty() {
                "LAN".to_string()
            } else {
                trimmed.to_string()
            };
            result.push(LanAdapterOption {
                label,
                ip,
                is_overlay_vpn: false,
            });
        }
    }

    for (_, _, kind, c) in overlay {
        let ip = c.ip.to_string();
        if seen_ips.insert(ip.clone()) {
            let label = match kind {
                OverlayVpnKind::Tailscale => "Tailscale",
                OverlayVpnKind::ZeroTier => "ZeroTier",
            }
            .to_string();
            result.push(LanAdapterOption {
                label,
                ip,
                is_overlay_vpn: true,
            });
        }
    }

    let mut label_counts: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    for item in &result {
        *label_counts.entry(item.label.clone()).or_insert(0) += 1;
    }
    for item in &mut result {
        if label_counts.get(&item.label).copied().unwrap_or(0) > 1 {
            if let Some(last_octet) = item.ip.rsplit('.').next() {
                item.label = format!("{} .{last_octet}", item.label);
            }
        }
    }

    result
}

fn pwstr_to_string(ptr: PWSTR) -> String {
    if ptr.0.is_null() {
        return String::new();
    }
    unsafe { ptr.to_string().unwrap_or_default() }
}

fn enumerate_ipv4_adapters() -> Vec<AdapterCandidate> {
    let mut size: u32 = 16_384;
    let mut buf: Vec<u8> = vec![0u8; size as usize];

    let ok = unsafe {
        let mut status = GetAdaptersAddresses(
            AF_INET.0 as u32,
            GAA_FLAG_INCLUDE_GATEWAYS,
            None,
            Some(buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>()),
            &mut size,
        );
        if status == ERROR_BUFFER_OVERFLOW.0 && size > 0 {
            buf.resize(size as usize, 0);
            status = GetAdaptersAddresses(
                AF_INET.0 as u32,
                GAA_FLAG_INCLUDE_GATEWAYS,
                None,
                Some(buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>()),
                &mut size,
            );
        }
        status == NO_ERROR.0
    };

    if !ok {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut adapter_ptr = buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    while !adapter_ptr.is_null() {
        let adapter = unsafe { &*adapter_ptr };
        let oper_up = adapter.OperStatus.0 == 1; // IfOperStatusUp
        let has_gateway = !adapter.FirstGatewayAddress.is_null();
        let mac_len = (adapter.PhysicalAddressLength as usize).min(adapter.PhysicalAddress.len());
        let has_real_mac = mac_len == 6 && adapter.PhysicalAddress[..6].iter().any(|&b| b != 0);
        let name = pwstr_to_string(adapter.FriendlyName);
        let description = pwstr_to_string(adapter.Description);
        let metric = adapter.Ipv4Metric;
        let if_type = adapter.IfType;

        let mut unicast_ptr = adapter.FirstUnicastAddress;
        while !unicast_ptr.is_null() {
            let unicast = unsafe { &*unicast_ptr };
            let sa_ptr = unicast.Address.lpSockaddr;
            if !sa_ptr.is_null() {
                let family = unsafe { (*sa_ptr).sa_family };
                if family == AF_INET {
                    let sin = unsafe { &*sa_ptr.cast::<SOCKADDR_IN>() };
                    let bytes = unsafe { sin.sin_addr.S_un.S_addr.to_ne_bytes() };
                    let ip = Ipv4Addr::from(bytes);
                    out.push(AdapterCandidate {
                        ip,
                        if_type,
                        oper_up,
                        has_gateway,
                        has_real_mac,
                        metric,
                        name: name.clone(),
                        description: description.clone(),
                    });
                }
            }
            unicast_ptr = unicast.Next;
        }
        adapter_ptr = adapter.Next;
    }
    out
}

/// Lists selectable physical LAN IPv4 adapters followed by active
/// Tailscale/ZeroTier overlay VPN adapters.
pub fn list_lan_adapters() -> Vec<LanAdapterOption> {
    collect_lan_adapters(&enumerate_ipv4_adapters())
}

/// Physical LAN IPv4 address of the active adapter, skipping virtual/TUN
/// adapters (mihomo/Clash/Tailscale/WSL/VMware, etc.); `127.0.0.1` as fallback.
pub fn get_best_lan_ip() -> String {
    if let Some(ip) = select_best_lan_ip(&enumerate_ipv4_adapters()) {
        return ip;
    }
    for probe in ["192.168.1.1:80", "10.0.0.1:80", "8.8.8.8:80"] {
        if let Ok(socket) = UdpSocket::bind("0.0.0.0:0") {
            if socket.connect(probe).is_ok() {
                if let Ok(address) = socket.local_addr() {
                    if let std::net::IpAddr::V4(v4) = address.ip() {
                        if !is_virtual_or_proxy_ipv4(v4) {
                            return v4.to_string();
                        }
                    }
                }
            }
        }
    }
    "127.0.0.1".to_string()
}

fn reg_query_sz(key: HKEY, name: PCWSTR) -> Option<String> {
    let mut byte_len: u32 = 0;
    let status = unsafe { RegQueryValueExW(key, name, None, None, None, Some(&mut byte_len)) };
    if status.0 != 0 || byte_len < 2 {
        return None;
    }
    let mut buf = vec![0u16; (byte_len as usize).div_ceil(2)];
    let status = unsafe {
        RegQueryValueExW(
            key,
            name,
            None,
            None,
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut byte_len),
        )
    };
    if status.0 != 0 {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let text = String::from_utf16_lossy(&buf[..len]).trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// Returns a concise Windows version string from the registry without spawning
/// subprocesses (e.g. `"Windows 11 24H2 (26100)"`), or empty string on failure.
pub fn windows_version_string() -> String {
    let mut key = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"),
            0,
            KEY_READ,
            &mut key,
        )
    };
    if status.0 != 0 || key.is_invalid() {
        return String::new();
    }
    let display = reg_query_sz(key, w!("DisplayVersion"));
    let build = reg_query_sz(key, w!("CurrentBuildNumber"));
    unsafe {
        let _ = RegCloseKey(key);
    }
    let build_num: u32 = build.as_deref().and_then(|s| s.parse().ok()).unwrap_or(0);
    let os_name = if build_num >= 22000 {
        "Windows 11"
    } else if build_num > 0 {
        "Windows 10"
    } else {
        "Windows"
    };
    match (display, build) {
        (Some(d), Some(b)) => format!("{os_name} {d} ({b})"),
        (None, Some(b)) => format!("{os_name} ({b})"),
        (Some(d), None) => format!("{os_name} {d}"),
        (None, None) => os_name.to_string(),
    }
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
        struct TempDirGuard(std::path::PathBuf);
        impl Drop for TempDirGuard {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let dir = TempDirGuard(
            std::env::temp_dir().join(format!("clipvertex wt split test {}", std::process::id())),
        );
        std::fs::create_dir_all(&dir.0).expect("create temp dir");
        let exe = dir.0.join("tool.exe");
        std::fs::write(&exe, b"stub").expect("write stub exe");
        let raw = format!("{} --run", exe.display());
        let (target, args) = split_command_args(&raw);
        assert_eq!(target, exe.display().to_string());
        assert_eq!(args, "--run");
    }

    #[test]
    fn power_source_is_defined() {
        // Must not panic in a headless test session.
        let _ = power_source();
    }

    #[test]
    fn volume_query_never_panics() {
        // `None` is a valid result (no audio endpoint in CI); the point is that
        // the COM guard keeps the read-only query safe without altering host audio.
        let _ = get_master_volume();
    }

    #[test]
    fn select_best_lan_ip_skips_virtual_and_tun_adapters() {
        let candidates = vec![
            AdapterCandidate {
                ip: Ipv4Addr::new(198, 18, 0, 1),
                if_type: IF_TYPE_ETHERNET_CSMACD,
                oper_up: true,
                has_gateway: true,
                has_real_mac: false,
                metric: 1,
                name: "Meta".to_string(),
                description: "Mihomo Meta Tunnel".to_string(),
            },
            AdapterCandidate {
                ip: Ipv4Addr::new(100, 64, 1, 2),
                if_type: IF_TYPE_ETHERNET_CSMACD,
                oper_up: true,
                has_gateway: false,
                has_real_mac: false,
                metric: 5,
                name: "Tailscale".to_string(),
                description: "Tailscale Tunnel".to_string(),
            },
            AdapterCandidate {
                ip: Ipv4Addr::new(172, 24, 128, 1),
                if_type: IF_TYPE_ETHERNET_CSMACD,
                oper_up: true,
                has_gateway: false,
                has_real_mac: true,
                metric: 15,
                name: "vEthernet (WSL)".to_string(),
                description: "Hyper-V Virtual Ethernet Adapter".to_string(),
            },
            AdapterCandidate {
                ip: Ipv4Addr::new(192, 168, 31, 88),
                if_type: IF_TYPE_IEEE80211,
                oper_up: true,
                has_gateway: true,
                has_real_mac: true,
                metric: 35,
                name: "WLAN".to_string(),
                description: "Intel(R) Wi-Fi 6E AX211".to_string(),
            },
        ];
        assert_eq!(
            select_best_lan_ip(&candidates).as_deref(),
            Some("192.168.31.88")
        );
    }

    #[test]
    fn collect_lan_adapters_includes_physical_tailscale_and_zerotier() {
        let candidates = vec![
            AdapterCandidate {
                ip: Ipv4Addr::new(198, 18, 0, 1),
                if_type: IF_TYPE_ETHERNET_CSMACD,
                oper_up: true,
                has_gateway: true,
                has_real_mac: false,
                metric: 1,
                name: "Meta".to_string(),
                description: "Mihomo Meta Tunnel".to_string(),
            },
            AdapterCandidate {
                ip: Ipv4Addr::new(172, 24, 128, 1),
                if_type: IF_TYPE_ETHERNET_CSMACD,
                oper_up: true,
                has_gateway: false,
                has_real_mac: true,
                metric: 15,
                name: "vEthernet (WSL)".to_string(),
                description: "Hyper-V Virtual Ethernet Adapter".to_string(),
            },
            AdapterCandidate {
                ip: Ipv4Addr::new(100, 64, 1, 2),
                if_type: IF_TYPE_PROP_VIRTUAL,
                oper_up: true,
                has_gateway: false,
                has_real_mac: false,
                metric: 5,
                name: "Tailscale".to_string(),
                description: "Tailscale Tunnel".to_string(),
            },
            AdapterCandidate {
                ip: Ipv4Addr::new(10, 147, 20, 5),
                if_type: IF_TYPE_ETHERNET_CSMACD,
                oper_up: true,
                has_gateway: false,
                has_real_mac: true,
                metric: 10,
                name: "ZeroTier One [abc]".to_string(),
                description: "ZeroTier Virtual Port".to_string(),
            },
            AdapterCandidate {
                ip: Ipv4Addr::new(192, 168, 31, 88),
                if_type: IF_TYPE_IEEE80211,
                oper_up: true,
                has_gateway: true,
                has_real_mac: true,
                metric: 35,
                name: "WLAN".to_string(),
                description: "Intel(R) Wi-Fi 6E AX211".to_string(),
            },
        ];
        assert_eq!(
            collect_lan_adapters(&candidates),
            vec![
                LanAdapterOption {
                    label: "WLAN".to_string(),
                    ip: "192.168.31.88".to_string(),
                    is_overlay_vpn: false,
                },
                LanAdapterOption {
                    label: "Tailscale".to_string(),
                    ip: "100.64.1.2".to_string(),
                    is_overlay_vpn: true,
                },
                LanAdapterOption {
                    label: "ZeroTier".to_string(),
                    ip: "10.147.20.5".to_string(),
                    is_overlay_vpn: true,
                },
            ]
        );
    }

    #[test]
    fn collect_lan_adapters_filters_invalid_overlays_dedups_and_disambiguates() {
        let candidates = vec![
            // Down overlay adapter must be excluded.
            AdapterCandidate {
                ip: Ipv4Addr::new(100, 64, 9, 9),
                if_type: IF_TYPE_PROP_VIRTUAL,
                oper_up: false,
                has_gateway: false,
                has_real_mac: false,
                metric: 1,
                name: "Tailscale".to_string(),
                description: "Tailscale Tunnel".to_string(),
            },
            // Link-local overlay adapter must be excluded.
            AdapterCandidate {
                ip: Ipv4Addr::new(169, 254, 1, 2),
                if_type: IF_TYPE_ETHERNET_CSMACD,
                oper_up: true,
                has_gateway: false,
                has_real_mac: false,
                metric: 1,
                name: "ZeroTier One".to_string(),
                description: "ZeroTier Virtual Port".to_string(),
            },
            // Fake-IP overlay adapter must be excluded.
            AdapterCandidate {
                ip: Ipv4Addr::new(198, 18, 0, 2),
                if_type: IF_TYPE_TUNNEL,
                oper_up: true,
                has_gateway: false,
                has_real_mac: false,
                metric: 1,
                name: "Tailscale".to_string(),
                description: "Tailscale Tunnel".to_string(),
            },
            // Two active ZeroTier adapters with duplicate IP entry.
            AdapterCandidate {
                ip: Ipv4Addr::new(10, 147, 20, 5),
                if_type: IF_TYPE_ETHERNET_CSMACD,
                oper_up: true,
                has_gateway: false,
                has_real_mac: true,
                metric: 10,
                name: "ZeroTier A".to_string(),
                description: "ZeroTier Virtual Port".to_string(),
            },
            AdapterCandidate {
                ip: Ipv4Addr::new(10, 147, 20, 5),
                if_type: IF_TYPE_ETHERNET_CSMACD,
                oper_up: true,
                has_gateway: false,
                has_real_mac: true,
                metric: 20,
                name: "ZeroTier Dup".to_string(),
                description: "ZeroTier Virtual Port".to_string(),
            },
            AdapterCandidate {
                ip: Ipv4Addr::new(10, 147, 21, 9),
                if_type: IF_TYPE_ETHERNET_CSMACD,
                oper_up: true,
                has_gateway: false,
                has_real_mac: true,
                metric: 15,
                name: "ZeroTier B".to_string(),
                description: "ZeroTier Virtual Port".to_string(),
            },
        ];
        assert_eq!(
            collect_lan_adapters(&candidates),
            vec![
                LanAdapterOption {
                    label: "ZeroTier .5".to_string(),
                    ip: "10.147.20.5".to_string(),
                    is_overlay_vpn: true,
                },
                LanAdapterOption {
                    label: "ZeroTier .9".to_string(),
                    ip: "10.147.21.9".to_string(),
                    is_overlay_vpn: true,
                },
            ]
        );
    }

    #[test]
    fn parse_run_command_exe_handles_quotes_and_spaces() {
        assert_eq!(
            parse_run_command_exe(r#""C:\My Tools\ClipVertex.exe" --silent"#),
            Some(PathBuf::from(r"C:\My Tools\ClipVertex.exe"))
        );
        assert_eq!(
            parse_run_command_exe(r"D:\Portable\ClipVertex.exe --silent"),
            Some(PathBuf::from(r"D:\Portable\ClipVertex.exe"))
        );
        assert_eq!(parse_run_command_exe("   "), None);
    }

    #[test]
    fn wheel_scroll_lines_is_nonzero() {
        assert!(get_wheel_scroll_lines() > 0);
    }
}
