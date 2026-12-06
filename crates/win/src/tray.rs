//! Single-instance guard, tray icon lifecycle and tray context menu.
//!
//! Audit items addressed here:
//! - **M-08** the tray menu is built with [`OwnedMenu`], which destroys the
//!   `HMENU` and posts `WM_NULL` after `TrackPopupMenuEx`;
//! - **R-10** the `TaskbarCreated` message is exposed so the host can rebuild
//!   the icon after an Explorer restart, and a registered wake-up message lets
//!   a second instance activate the running one.

use std::mem::size_of;
use std::sync::OnceLock;

use domain::i18n::tr;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, HWND, LPARAM, POINT, WPARAM};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, LoadIconW, PostMessageW, RegisterWindowMessageW, SetForegroundWindow, HICON,
    HWND_BROADCAST, IDI_APPLICATION, WM_APP,
};

use crate::com::OwnedMenu;

/// `ERROR_ALREADY_EXISTS`
const ERROR_ALREADY_EXISTS: u32 = 183;

pub const WM_TRAY_ICON: u32 = WM_APP + 101;
pub const TRAY_CMD_SHOW: u32 = 1001;
pub const TRAY_CMD_PAUSE: u32 = 1002;
pub const TRAY_CMD_DND: u32 = 1003;
pub const TRAY_CMD_CLEAR: u32 = 1004;
pub const TRAY_CMD_SETTINGS: u32 = 1005;
pub const TRAY_CMD_EXIT: u32 = 1006;
pub const TRAY_CMD_EXT_BATCH: u32 = 1007;

const ACTIVATE_MESSAGE_NAME: &str = "ClipVertex_ActivateExisting";

/// Registered message a second instance uses to wake the running one.
pub fn activate_existing_message() -> u32 {
    static MESSAGE: OnceLock<u32> = OnceLock::new();
    *MESSAGE.get_or_init(|| {
        let wide: Vec<u16> = ACTIVATE_MESSAGE_NAME
            .encode_utf16()
            .chain(Some(0))
            .collect();
        unsafe { RegisterWindowMessageW(PCWSTR(wide.as_ptr())) }
    })
}

/// Broadcasts the wake-up message to any running instance.
pub fn broadcast_activate_existing() -> bool {
    let message = activate_existing_message();
    if message == 0 {
        return false;
    }
    unsafe { PostMessageW(HWND_BROADCAST, message, WPARAM(0), LPARAM(0)) }.is_ok()
}

/// `TaskbarCreated` message id (re-sent by Explorer after a restart).
pub fn taskbar_created_message() -> u32 {
    static MESSAGE: OnceLock<u32> = OnceLock::new();
    *MESSAGE.get_or_init(|| {
        let wide: Vec<u16> = "TaskbarCreated".encode_utf16().chain(Some(0)).collect();
        unsafe { RegisterWindowMessageW(PCWSTR(wide.as_ptr())) }
    })
}

/// Keeps the single-instance mutex alive for the process lifetime.
pub struct SingleInstanceGuard {
    handle: HANDLE,
}

impl SingleInstanceGuard {
    pub fn try_acquire() -> Option<Self> {
        unsafe {
            let handle = CreateMutexW(
                None,
                true,
                w!("Local\\ClipVertex_SingleInstance_Mutex_98765"),
            )
            .ok()?;
            if GetLastError().0 == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(handle);
                return None;
            }
            Some(Self { handle })
        }
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

/// Tray icon owned by a window; adding/removing is idempotent.
pub struct TrayIcon {
    hwnd: HWND,
    id: u32,
    icon: Option<HICON>,
    active: bool,
}

impl TrayIcon {
    pub fn add(hwnd: HWND, tooltip: &str) -> Self {
        Self::add_with_icon(hwnd, None, tooltip)
    }

    pub fn add_with_icon(hwnd: HWND, icon: Option<HICON>, tooltip: &str) -> Self {
        let mut tray = Self {
            hwnd,
            id: 1,
            icon: icon.filter(|handle| !handle.0.is_null()),
            active: false,
        };
        tray.recreate(tooltip);
        tray
    }

    fn resolved_hicon(&self) -> HICON {
        self.icon
            .or_else(|| unsafe { LoadIconW(None, IDI_APPLICATION).ok() })
            .unwrap_or_default()
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn update_tooltip(&self, tooltip: &str) {
        if !self.active {
            return;
        }
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: self.id,
            uFlags: NIF_TIP,
            ..Default::default()
        };
        write_tooltip(&mut data.szTip, tooltip);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
        }
    }

    /// Re-adds the icon after `TaskbarCreated`.
    pub fn recreate(&mut self, tooltip: &str) -> bool {
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: self.id,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY_ICON,
            hIcon: self.resolved_hicon(),
            ..Default::default()
        };
        write_tooltip(&mut data.szTip, tooltip);
        self.active = unsafe { Shell_NotifyIconW(NIM_ADD, &data).as_bool() };
        self.active
    }

    pub fn remove(&mut self) {
        if !self.active {
            return;
        }
        let data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: self.id,
            ..Default::default()
        };
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &data);
        }
        self.active = false;
    }

    /// Shows the tray menu at the cursor and returns the chosen command id
    /// (`0` when dismissed).
    pub fn show_menu(
        &self,
        language: &str,
        is_paused: bool,
        is_dnd: bool,
        is_ext_batch: bool,
    ) -> u32 {
        let Some(menu) = OwnedMenu::new() else {
            return 0;
        };
        menu.append_item(TRAY_CMD_SHOW, tr(language, "TrayShow"), None);
        menu.append_separator();
        menu.append_item(
            TRAY_CMD_EXT_BATCH,
            tr(language, "TrayExtBatch"),
            Some(is_ext_batch),
        );
        let pause_label = if is_paused {
            tr(language, "TrayResume")
        } else {
            tr(language, "TrayPause")
        };
        menu.append_item(TRAY_CMD_PAUSE, pause_label, Some(is_paused));
        menu.append_item(TRAY_CMD_DND, tr(language, "TrayDndMode"), Some(is_dnd));
        menu.append_item(TRAY_CMD_CLEAR, tr(language, "TrayClear"), None);
        menu.append_item(TRAY_CMD_SETTINGS, tr(language, "TraySettings"), None);
        menu.append_separator();
        menu.append_item(TRAY_CMD_EXIT, tr(language, "TrayExit"), None);

        let mut point = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut point);
            let _ = SetForegroundWindow(self.hwnd);
        }
        menu.track(self.hwnd, point.x, point.y)
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        self.remove();
    }
}

fn write_tooltip(destination: &mut [u16; 128], text: &str) {
    destination.fill(0);
    let mut len = 0usize;
    for ch in text.chars() {
        let units = ch.len_utf16();
        if len + units > 127 {
            break;
        }
        let mut encoded = [0u16; 2];
        let slice = ch.encode_utf16(&mut encoded);
        destination[len..len + units].copy_from_slice(slice);
        len += units;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tooltip_is_truncated_and_nul_terminated() {
        let mut buffer = [0u16; 128];
        let long = "x".repeat(300);
        write_tooltip(&mut buffer, &long);
        assert_eq!(buffer[126], 'x' as u16);
        assert_eq!(buffer[127], 0);
    }

    #[test]
    fn tooltip_never_splits_utf16_surrogate_pair() {
        let mut buffer = [0u16; 128];
        let boundary = format!("{}📋", "a".repeat(126));
        write_tooltip(&mut buffer, &boundary);
        assert_eq!(buffer[125], 'a' as u16);
        assert_eq!(buffer[126], 0);
        assert_eq!(buffer[127], 0);
        assert!(String::from_utf16(&buffer[..126]).is_ok());

        let exact = format!("{}📋", "a".repeat(125));
        write_tooltip(&mut buffer, &exact);
        assert_eq!(buffer[127], 0);
        assert_eq!(
            String::from_utf16(&buffer[..127]).expect("valid utf16"),
            exact
        );
    }

    #[test]
    fn registered_messages_are_stable() {
        let first = activate_existing_message();
        let second = activate_existing_message();
        assert_eq!(first, second);
        assert!(first != 0);
        let taskbar = taskbar_created_message();
        assert_eq!(taskbar, taskbar_created_message());
    }
}
