//! Context and tray menus (Wave 2-C). Stub only.

use std::path::PathBuf;

use copybox_core::models::CustomTagItem;
use windows::Win32::Foundation::HWND;

use crate::contracts::CardViewItem;
use crate::host::types::{CardMenuChoice, TrayMenuChoice};

pub type MenuOutcome = Option<CardMenuChoice>;

/// Placeholder card context menu; Wave 2-C implements `OwnedMenu` + `WM_NULL`.
pub fn show_card_context_menu(
    _hwnd: HWND,
    _lang: &str,
    _card: &CardViewItem,
    _tags: &[CustomTagItem],
    _in_queue: bool,
    _auto_mask: bool,
    _is_revealed: bool,
) -> MenuOutcome {
    None
}

pub fn show_tag_assign_menu(_hwnd: HWND, _lang: &str, _tags: &[CustomTagItem]) -> Option<String> {
    None
}

pub fn show_tag_delete_menu(_hwnd: HWND, _lang: &str, _tag_name: &str) -> bool {
    false
}

pub fn show_tray_menu(_hwnd: HWND, _lang: &str, _is_paused: bool) -> Option<TrayMenuChoice> {
    None
}

pub fn confirm_dialog(_hwnd: HWND, _title: &str, _message: &str) -> bool {
    false
}

pub fn pick_folder(_hwnd: HWND) -> Option<PathBuf> {
    None
}

pub fn pick_open_file(_hwnd: HWND, _filter_name: &str, _filter_spec: &str) -> Option<PathBuf> {
    None
}

pub fn pick_save_file(
    _hwnd: HWND,
    _filter_name: &str,
    _filter_spec: &str,
    _default_name: &str,
) -> Option<PathBuf> {
    None
}
