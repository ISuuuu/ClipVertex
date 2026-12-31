//! Card and tag context menus plus the shell dialogs (Wave 2-C).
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
//! File and folder pickers go through `win::dialogs`, which owns the
//! modern shell pickers and their COM lifetime.

use std::path::PathBuf;

use domain::card_meta::analyze_card_meta;
use domain::i18n::{tr, tr_fmt1};
use domain::models::CustomTagItem;
use win::com::OwnedMenu;
use win::dialogs::{
    pick_open_file as shell_pick_open, pick_save_file as shell_pick_save, FileDialogFilter,
    OpenFileDialogOptions,
};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, MessageBoxW, PostMessageW, SetForegroundWindow, TrackPopupMenuEx, IDNO, IDYES,
    MB_ICONQUESTION, MB_YESNO, MB_YESNOCANCEL, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_TOPALIGN, WM_NULL,
};

use crate::contracts::CardViewItem;
use crate::host::types::CardMenuChoice;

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
const CMD_TOGGLE_FAVORITE: u32 = 1013;
const CMD_EDIT_NOTE: u32 = 1014;
const CMD_REVEAL_EXPLORER: u32 = 1015;
const CMD_SAVE_IMAGE_PNG: u32 = 1016;
const CMD_SEND_EMAIL: u32 = 1017;
const CMD_COPY_SINGLE_LINE: u32 = 1018;
const CMD_TAG_BASE: u32 = 2000;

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

/// Populates tag assignment, clear-tag and create-new items into `menu`.
fn populate_tag_menu(menu: &OwnedMenu, lang: &str, card: &CardViewItem, tags: &[CustomTagItem]) {
    for (index, tag) in tags.iter().enumerate() {
        let mark = if card.custom_tag == tag.tag_name {
            "✓ "
        } else {
            ""
        };
        let label = format!("{mark}{}", tag.tag_name);
        menu.append_item(CMD_TAG_BASE + index as u32, &label, None);
    }
    if card.has_custom_tag() {
        if !tags.is_empty() {
            menu.append_separator();
        }
        let remove = tr_fmt1(lang, "TagRemoveItem", &card.custom_tag);
        menu.append_item(CMD_CLEAR_TAG, &remove, None);
    }
    if !tags.is_empty() || card.has_custom_tag() {
        menu.append_separator();
    }
    menu.append_item(CMD_NEW_TAG, tr(lang, "TagCreateNewMenu"), None);
}

fn decode_tag_command(command: u32, tags: &[CustomTagItem]) -> Option<CardMenuChoice> {
    match command {
        CMD_CLEAR_TAG => Some(CardMenuChoice::ClearTag),
        CMD_NEW_TAG => Some(CardMenuChoice::CreateNewTag),
        n if n >= CMD_TAG_BASE => {
            let index = (n - CMD_TAG_BASE) as usize;
            tags.get(index)
                .map(|tag| CardMenuChoice::AssignTag(tag.tag_name.clone()))
        }
        _ => None,
    }
}

fn populate_card_context_menu(
    menu: &OwnedMenu,
    lang: &str,
    card: &CardViewItem,
    tags: &[CustomTagItem],
    in_queue: bool,
    auto_mask: bool,
    is_revealed: bool,
) {
    let meta = analyze_card_meta(&card.content, card.is_image(), card.is_file());
    // The mask toggle stays available while revealed so the user can hide it
    // again; only the label depends on the current state.
    let is_sensitive = !card.is_image() && !card.is_file() && auto_mask && card.sensitive.is_some();

    menu.append_item(CMD_COPY, tr(lang, "MenuCopy"), None);
    if !card.is_image() && !card.is_file() {
        menu.append_item(CMD_COPY_SINGLE_LINE, tr(lang, "MenuCopySingleLine"), None);
        menu.append_item(CMD_PASTE_PLAIN, tr(lang, "MenuPastePlainText"), None);
    }
    if meta.extracted_url.is_some() {
        menu.append_item(CMD_OPEN_URL, tr(lang, "MenuOpenUrl"), None);
    }
    if card.is_file() || meta.extracted_local_path.is_some() {
        menu.append_item(CMD_REVEAL_EXPLORER, tr(lang, "MenuRevealInExplorer"), None);
    }
    if !card.is_image() && !card.is_file() && meta.extracted_email.is_some() {
        menu.append_item(CMD_SEND_EMAIL, tr(lang, "MenuSendEmail"), None);
    }
    if meta.is_json {
        menu.append_item(CMD_FORMAT_JSON, tr(lang, "MenuFormatJson"), None);
    }
    if card.is_image() {
        menu.append_item(CMD_PIN_SCREEN, tr(lang, "MenuPinScreen"), None);
        menu.append_item(CMD_OCR, tr(lang, "OcrExtractBtn"), None);
        menu.append_item(CMD_SAVE_IMAGE_PNG, tr(lang, "MenuSaveImageAsPng"), None);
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
    let fav_key = if card.is_favorite {
        "MenuUnfavorite"
    } else {
        "MenuFavorite"
    };
    menu.append_item(
        CMD_TOGGLE_FAVORITE,
        tr(lang, fav_key),
        Some(card.is_favorite),
    );
    menu.append_item(CMD_EDIT_NOTE, tr(lang, "MenuEditNote"), None);

    if let Some(submenu) = OwnedMenu::new() {
        populate_tag_menu(&submenu, lang, card, tags);
        menu.append_submenu(submenu, tr(lang, "TagAssignBtnTip"));
    }

    menu.append_separator();
    menu.append_item(CMD_DELETE, tr(lang, "MenuDelete"), None);
}

fn decode_card_command(command: u32, tags: &[CustomTagItem]) -> MenuOutcome {
    match command {
        0 => None,
        CMD_COPY => Some(CardMenuChoice::Copy),
        CMD_COPY_SINGLE_LINE => Some(CardMenuChoice::CopySingleLine),
        CMD_PASTE_PLAIN => Some(CardMenuChoice::PastePlain),
        CMD_OPEN_URL => Some(CardMenuChoice::OpenUrl),
        CMD_REVEAL_EXPLORER => Some(CardMenuChoice::RevealInExplorer),
        CMD_SAVE_IMAGE_PNG => Some(CardMenuChoice::SaveImageAsPng),
        CMD_SEND_EMAIL => Some(CardMenuChoice::SendEmail),
        CMD_FORMAT_JSON => Some(CardMenuChoice::FormatJson),
        CMD_PIN_SCREEN => Some(CardMenuChoice::PinScreen),
        CMD_OCR => Some(CardMenuChoice::ExtractOcr),
        CMD_TOGGLE_MASK => Some(CardMenuChoice::ToggleMask),
        CMD_TOGGLE_QUEUE => Some(CardMenuChoice::ToggleQueue),
        CMD_TOGGLE_PIN => Some(CardMenuChoice::TogglePin),
        CMD_TOGGLE_FAVORITE => Some(CardMenuChoice::ToggleFavorite),
        CMD_EDIT_NOTE => Some(CardMenuChoice::EditNote),
        CMD_DELETE => Some(CardMenuChoice::Delete),
        other => decode_tag_command(other, tags),
    }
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
    populate_card_context_menu(&menu, lang, card, tags, in_queue, auto_mask, is_revealed);
    decode_card_command(track_at_cursor(&menu, hwnd), tags)
}

/// Shows the standalone "assign tag" menu for a card (with current checkmark,
/// clear-tag action when assigned, and create-new-tag entry even if `tags` is empty).
pub fn show_tag_assign_menu_for_card(
    hwnd: HWND,
    lang: &str,
    card: &CardViewItem,
    tags: &[CustomTagItem],
) -> Option<CardMenuChoice> {
    let menu = OwnedMenu::new()?;
    populate_tag_menu(&menu, lang, card, tags);
    decode_tag_command(track_at_cursor(&menu, hwnd), tags)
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

/// Yes/No/Cancel dialog: `Some(true)` for Yes, `Some(false)` for No, `None` for Cancel/Esc.
pub fn confirm_yes_no_cancel(hwnd: HWND, title: &str, message: &str) -> Option<bool> {
    let title_wide: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
    let message_wide: Vec<u16> = message.encode_utf16().chain(Some(0)).collect();
    let answer = unsafe {
        MessageBoxW(
            hwnd,
            PCWSTR(message_wide.as_ptr()),
            PCWSTR(title_wide.as_ptr()),
            MB_YESNOCANCEL | MB_ICONQUESTION,
        )
    };
    if answer == IDYES {
        Some(true)
    } else if answer == IDNO {
        Some(false)
    } else {
        None
    }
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
    let default_ext = default_file_name.and_then(|name| {
        PathBuf::from(name)
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_string)
    });
    shell_pick_save(hwnd, &options, default_file_name, default_ext.as_deref())
}

#[cfg(test)]
mod tests {
    use domain::models::{ItemType, OcrStatus};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetMenuItemCount, GetMenuItemID, GetMenuStringW, MF_BYPOSITION,
    };

    use super::*;

    fn test_card(custom_tag: &str) -> CardViewItem {
        CardViewItem {
            id: 1,
            item_type: ItemType::Text,
            content: "hello".to_string(),
            summary: "hello".to_string(),
            source_app: String::new(),
            created_at: String::new(),
            is_pinned: false,
            is_favorite: false,
            char_count: 5,
            custom_tag: custom_tag.to_string(),
            ocr_text: String::new(),
            note: String::new(),
            full_image_path: String::new(),
            full_source_icon_path: String::new(),
            is_ocr_keyword_matched: false,
            sensitive: None,
            sha256: String::new(),
            ocr_status: OcrStatus::Pending,
            missing_files: Vec::new(),
            file_icon_paths: Vec::new(),
        }
    }

    fn test_tag(name: &str) -> CustomTagItem {
        CustomTagItem {
            tag_name: name.to_string(),
            ..Default::default()
        }
    }

    fn menu_label(menu: &OwnedMenu, pos: u32) -> String {
        let mut buf = [0u16; 128];
        let len = unsafe { GetMenuStringW(menu.as_raw(), pos, Some(&mut buf), MF_BYPOSITION) };
        String::from_utf16_lossy(&buf[..len.max(0) as usize])
    }

    #[test]
    fn decode_tag_command_maps_all_tag_variants() {
        let tags = vec![test_tag("Work"), test_tag("Personal")];
        assert_eq!(decode_tag_command(0, &tags), None);
        assert_eq!(decode_tag_command(CMD_COPY, &tags), None);
        assert_eq!(
            decode_tag_command(CMD_CLEAR_TAG, &tags),
            Some(CardMenuChoice::ClearTag)
        );
        assert_eq!(
            decode_tag_command(CMD_NEW_TAG, &tags),
            Some(CardMenuChoice::CreateNewTag)
        );
        assert_eq!(
            decode_tag_command(CMD_TAG_BASE, &tags),
            Some(CardMenuChoice::AssignTag("Work".to_string()))
        );
        assert_eq!(
            decode_tag_command(CMD_TAG_BASE + 1, &tags),
            Some(CardMenuChoice::AssignTag("Personal".to_string()))
        );
        assert_eq!(decode_tag_command(CMD_TAG_BASE + 2, &tags), None);
    }

    #[test]
    fn populate_tag_menu_handles_empty_and_marked_tags() {
        let empty_menu = OwnedMenu::new().expect("popup menu");
        populate_tag_menu(&empty_menu, "en-US", &test_card(""), &[]);
        assert_eq!(unsafe { GetMenuItemCount(empty_menu.as_raw()) }, 1);
        assert_eq!(
            unsafe { GetMenuItemID(empty_menu.as_raw(), 0) },
            CMD_NEW_TAG
        );
        assert_eq!(menu_label(&empty_menu, 0), tr("en-US", "TagCreateNewMenu"));

        let orphan_menu = OwnedMenu::new().expect("popup menu");
        populate_tag_menu(&orphan_menu, "en-US", &test_card("Orphan"), &[]);
        assert_eq!(unsafe { GetMenuItemCount(orphan_menu.as_raw()) }, 3);
        assert_eq!(
            unsafe { GetMenuItemID(orphan_menu.as_raw(), 0) },
            CMD_CLEAR_TAG
        );
        assert_eq!(
            menu_label(&orphan_menu, 0),
            tr_fmt1("en-US", "TagRemoveItem", "Orphan")
        );
        assert_eq!(
            unsafe { GetMenuItemID(orphan_menu.as_raw(), 2) },
            CMD_NEW_TAG
        );

        let full_menu = OwnedMenu::new().expect("popup menu");
        let tags = vec![test_tag("Work"), test_tag("Misc")];
        populate_tag_menu(&full_menu, "zh-CN", &test_card("Work"), &tags);
        // [✓ Work, Misc, ---, Remove Work, ---, New group]
        assert_eq!(unsafe { GetMenuItemCount(full_menu.as_raw()) }, 6);
        assert_eq!(
            unsafe { GetMenuItemID(full_menu.as_raw(), 0) },
            CMD_TAG_BASE
        );
        assert_eq!(menu_label(&full_menu, 0), "✓ Work");
        assert_eq!(
            unsafe { GetMenuItemID(full_menu.as_raw(), 1) },
            CMD_TAG_BASE + 1
        );
        assert_eq!(menu_label(&full_menu, 1), "Misc");
        assert_eq!(
            unsafe { GetMenuItemID(full_menu.as_raw(), 3) },
            CMD_CLEAR_TAG
        );
        assert_eq!(unsafe { GetMenuItemID(full_menu.as_raw(), 5) }, CMD_NEW_TAG);
    }

    fn menu_ids(menu: &OwnedMenu) -> Vec<u32> {
        let count = unsafe { GetMenuItemCount(menu.as_raw()) }.max(0);
        (0..count)
            .map(|idx| unsafe { GetMenuItemID(menu.as_raw(), idx) })
            .collect()
    }

    #[test]
    fn card_context_menu_includes_copy_single_line_for_text_and_code_only() {
        for (item_type, lang) in [
            (ItemType::Text, "zh-CN"),
            (ItemType::Text, "en-US"),
            (ItemType::Code, "zh-CN"),
            (ItemType::Code, "en-US"),
        ] {
            let mut card = test_card("");
            card.item_type = item_type;
            let menu = OwnedMenu::new().expect("popup menu");
            populate_card_context_menu(&menu, lang, &card, &[], false, false, false);
            assert_eq!(
                unsafe { GetMenuItemID(menu.as_raw(), 1) },
                CMD_COPY_SINGLE_LINE
            );
            assert_eq!(menu_label(&menu, 1), tr(lang, "MenuCopySingleLine"));
            assert_eq!(unsafe { GetMenuItemID(menu.as_raw(), 2) }, CMD_PASTE_PLAIN);
        }

        for item_type in [ItemType::Image, ItemType::File] {
            let mut card = test_card("");
            card.item_type = item_type;
            let menu = OwnedMenu::new().expect("popup menu");
            populate_card_context_menu(&menu, "zh-CN", &card, &[], false, false, false);
            assert!(!menu_ids(&menu).contains(&CMD_COPY_SINGLE_LINE));
        }

        assert_eq!(
            decode_card_command(CMD_COPY_SINGLE_LINE, &[]),
            Some(CardMenuChoice::CopySingleLine)
        );
    }
}
