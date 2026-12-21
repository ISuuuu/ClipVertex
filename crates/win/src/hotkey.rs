//! Global hotkey registration with explicit conflict reporting.

use std::ffi::c_void;
use std::fmt;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, RegisterHotKey, SendInput, UnregisterHotKey, HOT_KEY_MODIFIERS, INPUT,
    INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT, MOD_WIN, VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, PostMessageW, SetWindowsHookExW, UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT,
    LLKHF_ALTDOWN, LLKHF_INJECTED, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN,
    WM_SYSKEYUP,
};

pub const MAIN_HOTKEY_ID: i32 = 9001;
pub const SIDEBAR_HOTKEY_ID: i32 = 9002;
pub const EXT_BATCH_HOTKEY_ID: i32 = 9003;
pub const WIN_V_HOTKEY_ID: i32 = 9004;
pub const CUSTOM_ACTION_HOTKEY_BASE: i32 = 9100;

static WIN_V_TARGET_HWND: AtomicIsize = AtomicIsize::new(0);
static WIN_V_TOGGLE_MSG: AtomicU32 = AtomicU32::new(0);
static WIN_V_HELD: AtomicBool = AtomicBool::new(false);
static WIN_V_SUPPRESS_START: AtomicBool = AtomicBool::new(false);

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

/// Registers `Win + V` via Track 1 (`RegisterHotKey`), avoiding any keyboard
/// hook when Explorer has not claimed it.
pub fn register_win_v_hotkey(hwnd: HWND) -> Result<(), HotkeyError> {
    register_hotkey(hwnd, WIN_V_HOTKEY_ID, MOD_WIN.0, b'V' as u32)
}

/// Sends an unassigned virtual key (`0xE8`) down + up so Windows Shell cancels
/// Start Menu activation when `Win` is released after intercepting `Win + V`.
pub fn send_win_menu_mask_key() {
    unsafe {
        let vk_mask = VIRTUAL_KEY(0xE8);
        let inputs = [
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk_mask,
                        ..Default::default()
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk_mask,
                        dwFlags: KEYEVENTF_KEYUP,
                        ..Default::default()
                    },
                },
            },
        ];
        SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}

/// Pure decision returned by [`eval_win_v_hook_event`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WinVAction {
    PassThrough,
    SwallowOnly,
    SwallowAndToggle,
    PassWithMaskKey,
}

/// Pure state machine for Track 2 registry-free `Win + V` interception.
#[allow(clippy::too_many_arguments)]
pub fn eval_win_v_hook_event(
    msg: u32,
    vk: u16,
    injected: bool,
    win_down: bool,
    ctrl: bool,
    alt: bool,
    shift: bool,
    held: &AtomicBool,
    suppress_start: &AtomicBool,
) -> WinVAction {
    if injected {
        return WinVAction::PassThrough;
    }
    let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
    let is_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;

    if vk == b'V' as u16 {
        if is_down {
            if win_down && !ctrl && !alt && !shift {
                if !held.swap(true, Ordering::SeqCst) {
                    suppress_start.store(true, Ordering::SeqCst);
                    return WinVAction::SwallowAndToggle;
                }
                return WinVAction::SwallowOnly;
            }
        } else if is_up && held.swap(false, Ordering::SeqCst) {
            return WinVAction::SwallowOnly;
        }
        return WinVAction::PassThrough;
    }

    if (vk == VK_LWIN.0 || vk == VK_RWIN.0) && is_up {
        held.store(false, Ordering::SeqCst);
        if suppress_start.swap(false, Ordering::SeqCst) {
            return WinVAction::PassWithMaskKey;
        }
    }

    WinVAction::PassThrough
}

unsafe extern "system" fn win_v_ll_kb_proc(n_code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if n_code >= 0 && lparam.0 != 0 {
        let raw_hwnd = WIN_V_TARGET_HWND.load(Ordering::Relaxed);
        if raw_hwnd != 0 {
            let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
            let msg = wparam.0 as u32;
            let vk = kb.vkCode as u16;
            let injected = (kb.flags.0 & LLKHF_INJECTED.0) != 0;
            let ctrl = (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
            let shift = (GetAsyncKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;
            let alt = (GetAsyncKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0
                || (kb.flags.0 & LLKHF_ALTDOWN.0) != 0;
            let win_down = ((GetAsyncKeyState(VK_LWIN.0 as i32)
                | GetAsyncKeyState(VK_RWIN.0 as i32)) as u16
                & 0x8000)
                != 0;
            match eval_win_v_hook_event(
                msg,
                vk,
                injected,
                win_down,
                ctrl,
                alt,
                shift,
                &WIN_V_HELD,
                &WIN_V_SUPPRESS_START,
            ) {
                WinVAction::SwallowAndToggle => {
                    let hwnd = HWND(raw_hwnd as *mut c_void);
                    let toggle_msg = WIN_V_TOGGLE_MSG.load(Ordering::Relaxed);
                    let _ = PostMessageW(hwnd, toggle_msg, WPARAM(0), LPARAM(0));
                    return LRESULT(1);
                }
                WinVAction::SwallowOnly => {
                    return LRESULT(1);
                }
                WinVAction::PassWithMaskKey => {
                    send_win_menu_mask_key();
                }
                WinVAction::PassThrough => {}
            }
        }
    }
    CallNextHookEx(None, n_code, wparam, lparam)
}

/// RAII guard owning the Track 2 `WH_KEYBOARD_LL` hook used for registry-free
/// `Win + V` takeover when `RegisterHotKey` is already claimed by Explorer.
pub struct WinVHookGuard {
    hhook: HHOOK,
}

impl fmt::Debug for WinVHookGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WinVHookGuard")
            .field("active", &(!self.hhook.0.is_null()))
            .finish()
    }
}

impl WinVHookGuard {
    /// Installs the low-level keyboard hook and posts `toggle_msg` to `target_hwnd`
    /// whenever the user presses `Win + V`.
    pub fn install(target_hwnd: HWND, toggle_msg: u32) -> Option<Self> {
        if target_hwnd.0.is_null() {
            return None;
        }
        WIN_V_TARGET_HWND.store(target_hwnd.0 as isize, Ordering::SeqCst);
        WIN_V_TOGGLE_MSG.store(toggle_msg, Ordering::SeqCst);
        WIN_V_HELD.store(false, Ordering::SeqCst);
        WIN_V_SUPPRESS_START.store(false, Ordering::SeqCst);
        match unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(win_v_ll_kb_proc), None, 0) } {
            Ok(hhook) => Some(Self { hhook }),
            Err(_) => {
                WIN_V_TARGET_HWND.store(0, Ordering::SeqCst);
                WIN_V_HELD.store(false, Ordering::SeqCst);
                WIN_V_SUPPRESS_START.store(false, Ordering::SeqCst);
                None
            }
        }
    }
}

impl Drop for WinVHookGuard {
    fn drop(&mut self) {
        WIN_V_TARGET_HWND.store(0, Ordering::SeqCst);
        WIN_V_HELD.store(false, Ordering::SeqCst);
        WIN_V_SUPPRESS_START.store(false, Ordering::SeqCst);
        if !self.hhook.0.is_null() {
            unsafe {
                let _ = UnhookWindowsHookEx(self.hhook);
            }
        }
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

    #[test]
    fn win_v_state_machine_handles_inject_modifiers_repeat_and_mask() {
        let held = AtomicBool::new(false);
        let suppress = AtomicBool::new(false);

        // 1. Injected events are always passed through.
        assert_eq!(
            eval_win_v_hook_event(
                WM_KEYDOWN,
                b'V' as u16,
                true,
                true,
                false,
                false,
                false,
                &held,
                &suppress
            ),
            WinVAction::PassThrough
        );

        // 2. Extra modifiers (Ctrl/Alt/Shift + Win + V) are passed through.
        for (c, a, s) in [
            (true, false, false),
            (false, true, false),
            (false, false, true),
        ] {
            assert_eq!(
                eval_win_v_hook_event(
                    WM_KEYDOWN,
                    b'V' as u16,
                    false,
                    true,
                    c,
                    a,
                    s,
                    &held,
                    &suppress
                ),
                WinVAction::PassThrough
            );
        }

        // 3. Plain V without Win is passed through.
        assert_eq!(
            eval_win_v_hook_event(
                WM_KEYDOWN,
                b'V' as u16,
                false,
                false,
                false,
                false,
                false,
                &held,
                &suppress
            ),
            WinVAction::PassThrough
        );

        // 4. First Win+V triggers SwallowAndToggle; auto-repeat is SwallowOnly.
        assert_eq!(
            eval_win_v_hook_event(
                WM_KEYDOWN,
                b'V' as u16,
                false,
                true,
                false,
                false,
                false,
                &held,
                &suppress
            ),
            WinVAction::SwallowAndToggle
        );
        assert_eq!(
            eval_win_v_hook_event(
                WM_KEYDOWN,
                b'V' as u16,
                false,
                true,
                false,
                false,
                false,
                &held,
                &suppress
            ),
            WinVAction::SwallowOnly
        );

        // 5. Matching V keyup is swallowed cleanly.
        assert_eq!(
            eval_win_v_hook_event(
                WM_KEYUP,
                b'V' as u16,
                false,
                true,
                false,
                false,
                false,
                &held,
                &suppress
            ),
            WinVAction::SwallowOnly
        );

        // 6. Releasing LWin emits PassWithMaskKey once; subsequent Win release passes through.
        assert_eq!(
            eval_win_v_hook_event(
                WM_KEYUP, VK_LWIN.0, false, false, false, false, false, &held, &suppress
            ),
            WinVAction::PassWithMaskKey
        );
        assert_eq!(
            eval_win_v_hook_event(
                WM_KEYUP, VK_LWIN.0, false, false, false, false, false, &held, &suppress
            ),
            WinVAction::PassThrough
        );

        // 7. Works identically for RWin even if V keyup wasn't seen yet.
        assert_eq!(
            eval_win_v_hook_event(
                WM_KEYDOWN,
                b'V' as u16,
                false,
                true,
                false,
                false,
                false,
                &held,
                &suppress
            ),
            WinVAction::SwallowAndToggle
        );
        assert_eq!(
            eval_win_v_hook_event(
                WM_KEYUP, VK_RWIN.0, false, false, false, false, false, &held, &suppress
            ),
            WinVAction::PassWithMaskKey
        );
        assert!(!held.load(Ordering::SeqCst));
        assert!(!suppress.load(Ordering::SeqCst));
    }
}
