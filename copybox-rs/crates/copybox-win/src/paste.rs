//! Clipboard paste helpers.
//!
//! Audit item **R-08**: before pressing `Ctrl+V` we release residual
//! `Alt`/`Shift`/`Win` modifiers, verify the target window still exists and
//! check the `SendInput` return count instead of assuming success.

use std::collections::HashMap;
use std::mem::size_of;
use std::path::Path;
use std::time::Duration;

use copybox_core::card_meta::normalize_plain_text;
use copybox_core::macros::{contains_macro, expand_macros};
use copybox_core::models::{AppSettings, ClipboardItem};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_CONTROL, VK_LMENU, VK_LWIN, VK_MENU, VK_RMENU, VK_RWIN,
    VK_SHIFT, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsWindow, SetForegroundWindow};

use crate::clipboard::{
    get_clipboard_text, set_clipboard_file_drop, set_clipboard_image_file, set_clipboard_text,
    ClipboardGuard,
};
use crate::sound::play_paste_cue;

/// Modifier keys that can hijack the synthetic `Ctrl+V` when left pressed.
const STUCK_MODIFIERS: [VIRTUAL_KEY; 6] = [VK_MENU, VK_LMENU, VK_RMENU, VK_SHIFT, VK_LWIN, VK_RWIN];

pub fn record_foreground_window() -> HWND {
    unsafe { GetForegroundWindow() }
}

fn key_input(virtual_key: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: virtual_key,
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}

fn is_key_down(virtual_key: VIRTUAL_KEY) -> bool {
    unsafe { GetAsyncKeyState(virtual_key.0 as i32) as u16 & 0x8000 != 0 }
}

/// Releases `Alt`/`Shift`/`Win` if the user is still holding them.
fn release_stuck_modifiers() {
    let mut inputs: Vec<INPUT> = Vec::new();
    for virtual_key in STUCK_MODIFIERS {
        if is_key_down(virtual_key) {
            inputs.push(key_input(virtual_key, KEYEVENTF_KEYUP));
        }
    }
    if !inputs.is_empty() {
        unsafe {
            SendInput(&inputs, size_of::<INPUT>() as i32);
        }
    }
}

/// Sends `Ctrl+V` to the foreground window and reports whether all four key
/// events were injected.
pub fn simulate_ctrl_v() -> bool {
    release_stuck_modifiers();

    let inputs = [
        key_input(VK_CONTROL, KEYBD_EVENT_FLAGS(0)),
        key_input(VK_V, KEYBD_EVENT_FLAGS(0)),
        key_input(VK_V, KEYEVENTF_KEYUP),
        key_input(VK_CONTROL, KEYEVENTF_KEYUP),
    ];
    let sent = unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
    sent == inputs.len() as u32
}

/// Puts a single item on the clipboard, expanding macros for text.
pub fn copy_item_to_clipboard(
    item: &ClipboardItem,
    settings: &AppSettings,
    guard: &ClipboardGuard,
    input_values: Option<&HashMap<String, String>>,
    plain_text_only: bool,
) -> bool {
    if item.is_image() {
        let path = Path::new(&item.full_image_path);
        if set_clipboard_image_file(path).is_some() {
            guard.expect_self_write(&item.sha256);
            return true;
        }
        return false;
    }
    if item.is_file() {
        let files: Vec<String> = item
            .content
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect();
        let ok = set_clipboard_file_drop(&files);
        if ok {
            guard.expect_self_write(&item.sha256);
        }
        return ok;
    }

    let prior = if contains_macro(&item.content) {
        get_clipboard_text()
    } else {
        None
    };
    let mut final_text = expand_macros(
        &item.content,
        prior.as_deref(),
        input_values,
        &settings.language,
    );
    if plain_text_only {
        final_text = normalize_plain_text(&final_text);
    }
    let ok = set_clipboard_text(&final_text);
    if ok {
        guard.expect_self_write(&copybox_core::models::sha256_hex(final_text.as_bytes()));
    }
    ok
}

/// Copies `item`, hides the window and pastes into `target_hwnd`.
pub fn paste_item_to_target(
    item: &ClipboardItem,
    target_hwnd: HWND,
    settings: &AppSettings,
    guard: &ClipboardGuard,
    input_values: Option<&HashMap<String, String>>,
    plain_text_only: bool,
    on_hide: impl FnOnce(),
) -> bool {
    if target_hwnd.0.is_null() || !unsafe { IsWindow(target_hwnd).as_bool() } {
        return false;
    }
    if !copy_item_to_clipboard(item, settings, guard, input_values, plain_text_only) {
        return false;
    }

    on_hide();

    unsafe {
        let _ = SetForegroundWindow(target_hwnd);
    }

    let settings_clone = settings.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(65));
        play_paste_cue(&settings_clone);
        simulate_ctrl_v();
    });
    true
}

/// If every selected item is a file or a local image, returns the combined
/// deduplicated path list (selection order preserved) for a multi-file drop.
pub fn collect_multi_file_paths(items: &[ClipboardItem]) -> Option<Vec<String>> {
    if items.is_empty() {
        return None;
    }
    let mut paths: Vec<String> = Vec::new();
    for item in items {
        if item.is_file() {
            let mut found_any = false;
            for line in item
                .content
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                found_any = true;
                if !paths.iter().any(|path| path.eq_ignore_ascii_case(line)) {
                    paths.push(line.to_string());
                }
            }
            if !found_any {
                return None;
            }
        } else if item.is_image() {
            let path = item.full_image_path.trim();
            if path.is_empty() || !Path::new(path).exists() {
                return None;
            }
            if !paths
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(path))
            {
                paths.push(path.to_string());
            }
        } else {
            return None;
        }
    }
    if paths.is_empty() {
        None
    } else {
        Some(paths)
    }
}

/// Joins multiple items into one string using `settings.multi_copy_separator`.
pub fn merge_items_text(items: &[ClipboardItem], settings: &AppSettings) -> String {
    let separator = if settings.multi_copy_separator.is_empty() {
        "\n"
    } else {
        settings.multi_copy_separator.as_str()
    };
    let mut parts: Vec<String> = Vec::with_capacity(items.len());
    for item in items {
        if item.is_image() {
            if !item.ocr_text.trim().is_empty() {
                parts.push(item.ocr_text.trim().to_string());
            } else if !item.full_image_path.trim().is_empty() {
                parts.push(item.full_image_path.trim().to_string());
            } else if !item.content.trim().is_empty() {
                parts.push(item.content.trim().to_string());
            }
        } else if item.is_file() {
            parts.push(item.content.trim().to_string());
        } else {
            parts.push(expand_macros(&item.content, None, None, &settings.language));
        }
    }
    parts.join(separator)
}

/// Copies multiple items; returns `(ok, written_as_files)`.
pub fn copy_multiple_items_to_clipboard(
    items: &[ClipboardItem],
    settings: &AppSettings,
    guard: &ClipboardGuard,
) -> (bool, bool) {
    if items.is_empty() {
        return (false, false);
    }
    if items.len() == 1 {
        let ok = copy_item_to_clipboard(&items[0], settings, guard, None, false);
        return (ok, items[0].is_file());
    }
    if let Some(paths) = collect_multi_file_paths(items) {
        let ok = set_clipboard_file_drop(&paths);
        if ok {
            guard.expect_self_write(&copybox_core::models::sha256_hex(
                paths.join("\r\n").as_bytes(),
            ));
        }
        return (ok, true);
    }
    let merged = merge_items_text(items, settings);
    let ok = set_clipboard_text(&merged);
    if ok {
        guard.expect_self_write(&copybox_core::models::sha256_hex(merged.as_bytes()));
    }
    (ok, false)
}

/// Merges and copies multiple items, hides CopyBox, restores the target and
/// sends `Ctrl+V`.
pub fn paste_multiple_items_to_target(
    items: &[ClipboardItem],
    target_hwnd: HWND,
    settings: &AppSettings,
    guard: &ClipboardGuard,
    on_hide: impl FnOnce(),
) -> (bool, bool) {
    if target_hwnd.0.is_null() || !unsafe { IsWindow(target_hwnd).as_bool() } {
        return (false, false);
    }
    let (ok, as_files) = copy_multiple_items_to_clipboard(items, settings, guard);
    if !ok {
        return (false, as_files);
    }
    on_hide();
    unsafe {
        let _ = SetForegroundWindow(target_hwnd);
    }
    let settings_clone = settings.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(65));
        play_paste_cue(&settings_clone);
        simulate_ctrl_v();
    });
    (true, as_files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use copybox_core::models::ItemType;

    fn make_item(item_type: ItemType, content: &str) -> ClipboardItem {
        ClipboardItem {
            item_type,
            content: content.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn merge_items_text_respects_order_and_separator() {
        let mut settings = AppSettings::default();
        let items = vec![
            make_item(ItemType::Text, "Alpha"),
            make_item(ItemType::Text, "Beta"),
            make_item(ItemType::Code, "Gamma"),
        ];

        settings.multi_copy_separator = "\n".to_string();
        assert_eq!(merge_items_text(&items, &settings), "Alpha\nBeta\nGamma");

        settings.multi_copy_separator = " ".to_string();
        assert_eq!(merge_items_text(&items, &settings), "Alpha Beta Gamma");

        settings.multi_copy_separator = ", ".to_string();
        assert_eq!(merge_items_text(&items, &settings), "Alpha, Beta, Gamma");
    }

    #[test]
    fn collect_multi_file_paths_merges_and_dedups_case_insensitively() {
        let first = make_item(ItemType::File, "C:\\a\\one.txt\r\nC:\\a\\two.txt");
        let second = make_item(ItemType::File, "C:\\b\\three.png\r\nc:\\a\\TWO.txt");
        let merged = collect_multi_file_paths(&[first.clone(), second]).expect("paths");
        assert_eq!(
            merged,
            vec!["C:\\a\\one.txt", "C:\\a\\two.txt", "C:\\b\\three.png"]
        );

        let mixed = vec![first, make_item(ItemType::Text, "plain text")];
        assert!(collect_multi_file_paths(&mixed).is_none());
        assert!(collect_multi_file_paths(&[]).is_none());
    }

    #[test]
    fn paste_into_invalid_window_is_rejected_before_touching_clipboard() {
        let item = make_item(ItemType::Text, "hello");
        let settings = AppSettings::default();
        let guard = ClipboardGuard::new();
        let ok = paste_item_to_target(&item, HWND::default(), &settings, &guard, None, true, || {});
        assert!(!ok);
    }
}
