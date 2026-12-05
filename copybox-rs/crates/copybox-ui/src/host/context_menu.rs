//! Card, tag and tray context menus plus the shell dialogs (Wave 2-C).
//!
//! Audit items addressed here:
//!
//! - **M-01** the menu is built and destroyed through [`OwnedMenu`] (RAII), so a
//!   dismissed command, a failed submenu attach or an early return can never
//!   leak an `HMENU`; the caller's window state is never borrowed while
//!   `TrackPopupMenuEx` runs its nested message loop;
//! - **M-08** every `TrackPopupMenuEx` is followed by `PostMessageW(WM_NULL)`
//!   so the menu-mode mouse capture is always released and the tray/context
//!   menu cannot stay sticky.
//!
//! File and folder pickers go through `copybox-win::dialogs`, which owns the
//! modern shell pickers and their COM lifetime.

use std::path::PathBuf;

use copybox_core::card_meta::analyze_card_meta;
use copybox_core::i18n::{tr, tr_fmt1};
use copybox_core::models::CustomTagItem;
use copybox_win::com::OwnedMenu;
use copybox_win::dialogs::{
    pick_open_file as shell_pick_open, pick_save_file as shell_pick_save, FileDialogFilter,
    OpenFileDialogOptions,
};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, MessageBoxW, PostMessageW, SetForegroundWindow, TrackPopupMenuEx, IDYES,
    MB_ICONQUESTION, MB_YESNO, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_TOPALIGN, WM_NULL,
};

use crate::contracts::CardViewItem;
use crate::host::types::{CardMenuChoice, TrayMenuChoice};

pub type MenuOutcome = Option<CardMenuChoice>;

const CMD_COPY: u32 = 1001;
const CMD_PASTE_PLAIN: u32 = 1002;
const CMD_OPEN_URL: u32 = 1003;
const CMD_FORMAT_JSON: u32 = 1004;
const CMD_PIN_SCREEN: u32 = 1005;
const CMD_OCR: u32 = 1006;
const CMD_TOGGLE_MASK: u32 = 1007;
const CMD_TOGGLE_QUEUE: u32 = 1008;
const CMD_TOGGLE_PIN: u32 = 1009;
const CMD_CLEAR_TAG: u32 = 1010;
const CMD_NEW_TAG: u32 = 1011;
const CMD_DELETE: u32 = 1012;
const CMD_TAG_BASE: u32 = 2000;

const CMD_TRAY_SHOW: u32 = 3001;
const CMD_TRAY_SETTINGS: u32 = 3002;
const CMD_TRAY_PAUSE: u32 = 3003;
const CMD_TRAY_LAN_URL: u32 = 3004;
const CMD_TRAY_EXIT: u32 = 3005;

const DELETE_TAG_CMD: u32 = 4001;

/// Tracks the popup at the cursor, then releases menu capture with `WM_NULL`.
fn track_at_cursor(menu: &OwnedMenu, hwnd: HWND) -> u32 {
    let mut point = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut point);
        // Required so the menu closes when the user clicks outside the app.
        let _ = SetForegroundWindow(hwnd);
    }
    let command = unsafe {
        TrackPopupMenuEx(
            menu.as_raw(),
            (TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RETURNCMD).0,
            point.x,
            point.y,
            hwnd,
            None,
        )
    };
    unsafe {
        let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
    }
    command.0 as u32
}

/// Shows the main card context menu. `None` means the user dismissed it.
pub fn show_card_context_menu(
    hwnd: HWND,
    lang: &str,
    card: &CardViewItem,
    tags: &[CustomTagItem],
    in_queue: bool,
    auto_mask: bool,
    is_revealed: bool,
) -> MenuOutcome {
    let menu = OwnedMenu::new()?;
    let meta = analyze_card_meta(&card.content, card.is_image(), card.is_file());
    // The mask toggle stays available while revealed so the user can hide it
    // again; only the label depends on the current state.
    let is_sensitive = !card.is_image() && !card.is_file() && auto_mask && card.sensitive.is_some();

    menu.append_item(CMD_COPY, tr(lang, "MenuCopy"), None);
    if !card.is_image() && !card.is_file() {
        menu.append_item(CMD_PASTE_PLAIN, tr(lang, "MenuPastePlainText"), None);
    }
    if meta.extracted_url.is_some() {
        menu.append_item(CMD_OPEN_URL, tr(lang, "MenuOpenUrl"), None);
    }
    if meta.is_json {
        menu.append_item(CMD_FORMAT_JSON, tr(lang, "MenuFormatJson"), None);
    }
    if card.is_image() {
        menu.append_item(CMD_PIN_SCREEN, tr(lang, "MenuPinScreen"), None);
        menu.append_item(CMD_OCR, tr(lang, "OcrExtractBtn"), None);
    }
    if is_sensitive {
        let key = if is_revealed {
            "MenuToggleMaskHide"
        } else {
            "MenuToggleMaskShow"
        };
        menu.append_item(CMD_TOGGLE_MASK, tr(lang, key), None);
    }

    menu.append_separator();
    let queue_key = if in_queue {
        "MenuDequeue"
    } else {
        "MenuEnqueue"
    };
    menu.append_item(CMD_TOGGLE_QUEUE, tr(lang, queue_key), Some(in_queue));
    let pin_key = if card.is_pinned {
        "MenuUnpin"
    } else {
        "MenuPin"
    };
    menu.append_item(CMD_TOGGLE_PIN, tr(lang, pin_key), Some(card.is_pinned));

    if let Some(submenu) = OwnedMenu::new() {
        for (index, tag) in tags.iter().enumerate() {
            let mark = if card.custom_tag == tag.tag_name {
                "✓ "
            } else {
                ""
            };
            let label = format!("{mark}{}", tag.tag_name);
            submenu.append_item(CMD_TAG_BASE + index as u32, &label, None);
        }
        if card.has_custom_tag() {
            submenu.append_separator();
            let remove = tr_fmt1(lang, "TagRemoveItem", &card.custom_tag);
            submenu.append_item(CMD_CLEAR_TAG, &remove, None);
        }
        submenu.append_separator();
        submenu.append_item(CMD_NEW_TAG, tr(lang, "TagCreateNewMenu"), None);
        menu.append_submenu(submenu, tr(lang, "TagAssignBtnTip"));
    }

    menu.append_separator();
    menu.append_item(CMD_DELETE, tr(lang, "MenuDelete"), None);

    match track_at_cursor(&menu, hwnd) {
        0 => None,
        CMD_COPY => Some(CardMenuChoice::Copy),
        CMD_PASTE_PLAIN => Some(CardMenuChoice::PastePlain),
        CMD_OPEN_URL => Some(CardMenuChoice::OpenUrl),
        CMD_FORMAT_JSON => Some(CardMenuChoice::FormatJson),
        CMD_PIN_SCREEN => Some(CardMenuChoice::PinScreen),
        CMD_OCR => Some(CardMenuChoice::ExtractOcr),
        CMD_TOGGLE_MASK => Some(CardMenuChoice::ToggleMask),
        CMD_TOGGLE_QUEUE => Some(CardMenuChoice::ToggleQueue),
        CMD_TOGGLE_PIN => Some(CardMenuChoice::TogglePin),
        CMD_CLEAR_TAG => Some(CardMenuChoice::ClearTag),
        CMD_NEW_TAG => Some(CardMenuChoice::CreateNewTag),
        CMD_DELETE => Some(CardMenuChoice::Delete),
        command if command >= CMD_TAG_BASE => {
            let index = (command - CMD_TAG_BASE) as usize;
            tags.get(index)
                .map(|tag| CardMenuChoice::AssignTag(tag.tag_name.clone()))
        }
        _ => None,
    }
}

/// Shows the standalone "assign tag" menu and returns the chosen tag name.
/// Tag names are user data, so `lang` is accepted only for API symmetry with
/// the other menu entry points.
pub fn show_tag_assign_menu(hwnd: HWND, _lang: &str, tags: &[CustomTagItem]) -> Option<String> {
    if tags.is_empty() {
        return None;
    }
    let menu = OwnedMenu::new()?;
    for (index, tag) in tags.iter().enumerate() {
        menu.append_item(CMD_TAG_BASE + index as u32, &tag.tag_name, None);
    }

    let command = track_at_cursor(&menu, hwnd);
    if command < CMD_TAG_BASE {
        return None;
    }
    let index = (command - CMD_TAG_BASE) as usize;
    tags.get(index).map(|tag| tag.tag_name.clone())
}

/// Shows the per-tag delete confirmation menu; `true` when confirmed.
pub fn show_tag_delete_menu(hwnd: HWND, lang: &str, tag_name: &str) -> bool {
    let Some(menu) = OwnedMenu::new() else {
        return false;
    };
    let label = tr_fmt1(lang, "TagDeleteMenu", tag_name);
    menu.append_item(DELETE_TAG_CMD, &label, None);
    track_at_cursor(&menu, hwnd) == DELETE_TAG_CMD
}

/// Shows the tray context menu.
pub fn show_tray_menu(hwnd: HWND, lang: &str, is_paused: bool) -> Option<TrayMenuChoice> {
    let menu = OwnedMenu::new()?;
    menu.append_item(CMD_TRAY_SHOW, tr(lang, "TrayShow"), None);
    menu.append_item(CMD_TRAY_SETTINGS, tr(lang, "TraySettings"), None);
    menu.append_separator();
    let pause_key = if is_paused { "TrayResume" } else { "TrayPause" };
    menu.append_item(CMD_TRAY_PAUSE, tr(lang, pause_key), Some(is_paused));
    menu.append_item(CMD_TRAY_LAN_URL, tr(lang, "LanSyncCopyUrl"), None);
    menu.append_separator();
    menu.append_item(CMD_TRAY_EXIT, tr(lang, "TrayExit"), None);

    match track_at_cursor(&menu, hwnd) {
        CMD_TRAY_SHOW => Some(TrayMenuChoice::ShowMain),
        CMD_TRAY_SETTINGS => Some(TrayMenuChoice::OpenSettings),
        CMD_TRAY_PAUSE => Some(TrayMenuChoice::TogglePause),
        CMD_TRAY_LAN_URL => Some(TrayMenuChoice::CopyLanUrl),
        CMD_TRAY_EXIT => Some(TrayMenuChoice::Exit),
        _ => None,
    }
}

/// Yes/No confirmation dialog; `false` on cancel or failure.
pub fn confirm_dialog(hwnd: HWND, title: &str, message: &str) -> bool {
    let title_wide: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
    let message_wide: Vec<u16> = message.encode_utf16().chain(Some(0)).collect();
    let answer = unsafe {
        MessageBoxW(
            hwnd,
            PCWSTR(message_wide.as_ptr()),
            PCWSTR(title_wide.as_ptr()),
            MB_YESNO | MB_ICONQUESTION,
        )
    };
    answer == IDYES
}

/// Folder picker; `None` when cancelled.
pub fn pick_folder(hwnd: HWND) -> Option<PathBuf> {
    let options = OpenFileDialogOptions {
        pick_folders: true,
        ..Default::default()
    };
    shell_pick_open(hwnd, &options)
}

/// Single-file picker with one filter pair; `None` when cancelled.
pub fn pick_open_file(hwnd: HWND, filter_name: &str, filter_spec: &str) -> Option<PathBuf> {
    let options = OpenFileDialogOptions {
        filters: vec![FileDialogFilter::new(filter_name, filter_spec)],
        ..Default::default()
    };
    shell_pick_open(hwnd, &options)
}

/// Save-file picker with one filter pair and a default name; `None` on cancel.
pub fn pick_save_file(
    hwnd: HWND,
    filter_name: &str,
    filter_spec: &str,
    default_name: &str,
) -> Option<PathBuf> {
    let options = OpenFileDialogOptions {
        filters: vec![FileDialogFilter::new(filter_name, filter_spec)],
        ..Default::default()
    };
    let default_file_name = if default_name.trim().is_empty() {
        None
    } else {
        Some(default_name)
    };
    shell_pick_save(hwnd, &options, default_file_name, None)
}
