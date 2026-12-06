//! Global hotkey registration with explicit conflict reporting.

use std::fmt;

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT, MOD_WIN,
};

pub const MAIN_HOTKEY_ID: i32 = 9001;
pub const SIDEBAR_HOTKEY_ID: i32 = 9002;
pub const EXT_BATCH_HOTKEY_ID: i32 = 9003;
pub const CUSTOM_ACTION_HOTKEY_BASE: i32 = 9100;

/// Why a hotkey could not be registered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotkeyError {
    /// The gesture string could not be parsed (no modifier or unknown key).
    InvalidGesture(String),
    /// `RegisterHotKey` failed, usually `ERROR_HOTKEY_ALREADY_REGISTERED` (1409).
    RegisterFailed { id: i32, os_error: u32 },
}

impl fmt::Display for HotkeyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HotkeyError::InvalidGesture(gesture) => {
                write!(formatter, "invalid hotkey gesture: {gesture}")
            }
            HotkeyError::RegisterFailed { id, os_error } => write!(
                formatter,
                "RegisterHotKey failed for id {id} (win32 error {os_error})"
            ),
        }
    }
}

impl std::error::Error for HotkeyError {}

/// Parses `"Ctrl+Alt+S"` into `(modifiers, virtual key)`.
pub fn try_parse_hotkey_gesture(gesture: &str) -> Option<(u32, u32)> {
    let parts: Vec<&str> = gesture
        .split('+')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    if parts.len() < 2 {
        return None;
    }

    let mut modifiers = 0u32;
    for part in &parts[..parts.len() - 1] {
        if part.eq_ignore_ascii_case("Ctrl") || part.eq_ignore_ascii_case("Control") {
            modifiers |= MOD_CONTROL.0;
        } else if part.eq_ignore_ascii_case("Alt") {
            modifiers |= MOD_ALT.0;
        } else if part.eq_ignore_ascii_case("Shift") {
            modifiers |= MOD_SHIFT.0;
        } else if part.eq_ignore_ascii_case("Win") || part.eq_ignore_ascii_case("Windows") {
            modifiers |= MOD_WIN.0;
        } else {
            return None;
        }
    }
    if modifiers == 0 {
        return None;
    }

    let virtual_key = vk_from_key_name(parts[parts.len() - 1])?;
    Some((modifiers, virtual_key))
}

/// Parses the persisted `(modifiers, key)` setting pair.
pub fn parse_main_hotkey(modifiers: &str, key: &str) -> (u32, u32) {
    let lower = modifiers.to_ascii_lowercase();
    let mut value = 0u32;
    if lower.contains("alt") {
        value |= MOD_ALT.0;
    }
    if lower.contains("ctrl") || lower.contains("control") {
        value |= MOD_CONTROL.0;
    }
    if lower.contains("shift") {
        value |= MOD_SHIFT.0;
    }
    if lower.contains("win") {
        value |= MOD_WIN.0;
    }
    if value == 0 {
        value = MOD_ALT.0;
    }
    let virtual_key = vk_from_key_name(key).unwrap_or(b'V' as u32);
    (value, virtual_key)
}

/// Maps a persisted key name (`"V"`, `"F5"`, `"Space"`, ...) to a virtual key.
pub fn vk_from_key_name(raw: &str) -> Option<u32> {
    let name = raw.trim().to_ascii_uppercase();
    if name.len() == 1 {
        let byte = name.as_bytes()[0];
        if byte.is_ascii_alphanumeric() {
            return Some(byte as u32);
        }
    }
    if name.len() == 2 && name.starts_with('D') && name.as_bytes()[1].is_ascii_digit() {
        return Some(name.as_bytes()[1] as u32);
    }
    if let Some(rest) = name.strip_prefix('F') {
        if let Ok(number) = rest.parse::<u32>() {
            if (1..=24).contains(&number) {
                // VK_F1 is 0x70.
                return Some(0x6F + number);
            }
        }
    }
    match name.as_str() {
        "SPACE" => Some(0x20),
        "TAB" => Some(0x09),
        "RETURN" | "ENTER" => Some(0x0D),
        "ESCAPE" | "ESC" => Some(0x1B),
        "BACK" | "BACKSPACE" => Some(0x08),
        "DELETE" | "DEL" => Some(0x2E),
        "INSERT" | "INS" => Some(0x2D),
        "HOME" => Some(0x24),
        "END" => Some(0x23),
        "PAGEUP" => Some(0x21),
        "PAGEDOWN" => Some(0x22),
        "UP" => Some(0x26),
        "DOWN" => Some(0x28),
        "LEFT" => Some(0x25),
        "RIGHT" => Some(0x27),
        "OEM3" | "`" | "~" => Some(0xC0),
        _ => None,
    }
}

fn extract_os_error(hresult_raw: u32) -> u32 {
    if (hresult_raw & 0xFFFF_0000) == 0x8007_0000 {
        hresult_raw & 0xFFFF
    } else {
        hresult_raw
    }
}

/// Registers a global hotkey, reporting the OS error on failure.
pub fn register_hotkey(
    hwnd: HWND,
    id: i32,
    modifiers: u32,
    virtual_key: u32,
) -> Result<(), HotkeyError> {
    let result = unsafe {
        RegisterHotKey(
            hwnd,
            id,
            HOT_KEY_MODIFIERS(modifiers | MOD_NOREPEAT.0),
            virtual_key,
        )
    };
    result.map_err(|error| HotkeyError::RegisterFailed {
        id,
        os_error: extract_os_error(error.code().0 as u32),
    })
}

/// Registers a hotkey from a `"Ctrl+Alt+S"` gesture string.
pub fn register_hotkey_gesture(hwnd: HWND, id: i32, gesture: &str) -> Result<(), HotkeyError> {
    let (modifiers, virtual_key) = try_parse_hotkey_gesture(gesture)
        .ok_or_else(|| HotkeyError::InvalidGesture(gesture.to_string()))?;
    register_hotkey(hwnd, id, modifiers, virtual_key)
}

pub fn unregister_hotkey(hwnd: HWND, id: i32) {
    unsafe {
        let _ = UnregisterHotKey(hwnd, id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gestures_parse_modifiers_and_key() {
        let (modifiers, virtual_key) = try_parse_hotkey_gesture("Ctrl+Alt+S").expect("parse");
        assert!(modifiers & MOD_CONTROL.0 != 0);
        assert!(modifiers & MOD_ALT.0 != 0);
        assert_eq!(virtual_key, b'S' as u32);

        assert!(try_parse_hotkey_gesture("S").is_none());
        assert!(try_parse_hotkey_gesture("Ctrl+UnknownKey").is_none());
        assert!(try_parse_hotkey_gesture("+").is_none());
    }

    #[test]
    fn function_and_named_keys() {
        assert_eq!(vk_from_key_name("F1"), Some(0x70));
        assert_eq!(vk_from_key_name("f12"), Some(0x7B));
        assert_eq!(vk_from_key_name("Space"), Some(0x20));
        assert_eq!(vk_from_key_name("F25"), None);
        assert_eq!(vk_from_key_name("D3"), Some(b'3' as u32));
    }

    #[test]
    fn persisted_settings_default_to_alt_v() {
        assert_eq!(parse_main_hotkey("", ""), (MOD_ALT.0, b'V' as u32));
        let (modifiers, key) = parse_main_hotkey("Ctrl+Shift", "K");
        assert!(modifiers & MOD_CONTROL.0 != 0);
        assert!(modifiers & MOD_SHIFT.0 != 0);
        assert_eq!(key, b'K' as u32);
    }

    #[test]
    fn invalid_gesture_reports_a_typed_error() {
        let error = register_hotkey_gesture(HWND::default(), 1, "nope").unwrap_err();
        assert!(matches!(error, HotkeyError::InvalidGesture(_)));
        assert!(error.to_string().contains("invalid hotkey"));
    }

    #[test]
    fn unknown_modifier_tokens_are_rejected() {
        assert!(try_parse_hotkey_gesture("Ctrl+UnknownMod+S").is_none());
        let error = register_hotkey_gesture(HWND::default(), 1, "Ctrl+UnknownMod+S").unwrap_err();
        assert!(matches!(error, HotkeyError::InvalidGesture(_)));
    }

    #[test]
    fn win32_hresult_facility_extracts_low_word_error() {
        assert_eq!(extract_os_error(0x8007_0581), 1409);
        assert_eq!(extract_os_error(0x8000_4005), 0x8000_4005);
    }
}
