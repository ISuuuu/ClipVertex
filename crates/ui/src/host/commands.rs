//! Command dispatch (Wave 2-A).
//!
//! Every command originates from the frozen view layer as a [`UiCommand`].
//! Commands that can open a menu, a shell dialog or a modal template prompt are
//! handled by dedicated functions that snapshot the state, **release** the
//! `RefCell` borrow and only then call into user32 (audit M-01). Everything else
//! runs through [`simple_dispatch`] on one short-lived mutable borrow.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;

use domain::card_meta::{
    analyze_card_meta, normalize_plain_text, normalize_single_line_text, try_format_json,
};
use domain::cvbak::FullBackupInfo;
use domain::diagnostics::{build_diagnostic_report, format_diagnostic_report_json};
use domain::i18n::{tr, tr_fmt1, tr_fmt2, tr_fmt3};
use domain::macros::{contains_macro, expand_macros, extract_input_prompts, has_input_prompts};
use domain::models::{
    AppPolicyFlags, AppPolicyOrigin, AppPolicyRule, ClipboardItem, ItemType, SensitiveHandling,
    ThemeKind,
};
use domain::profile_backup::{
    export_full_backup, export_package_with_options, import_package_with_secret_protector,
    inspect_backup_custom_actions, inspect_full_backup, inspect_full_backup_custom_actions,
    is_cvbak_file, merge_full_backup, stage_overwrite_backup,
};
use win::clipboard::{convert_image_file_to_png_bytes, get_clipboard_text};
use win::memory::trim_working_set;
use win::paste::{
    copy_item_to_clipboard, copy_multiple_items_to_clipboard, copy_text_with_rich,
    paste_item_to_target, paste_multiple_items_to_target_with_policy, should_force_plain_paste,
};
use win::sound::{import_custom_wav, play_copy_cue_in, play_pop_cue, SoundCueKind};
use win::sys_ctrl::set_start_with_windows;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
use windows::Win32::UI::WindowsAndMessaging::{
    PostMessageW, SendMessageW, ShowWindow, HTCAPTION, SW_MINIMIZE, WM_CLOSE, WM_NCLBUTTONDOWN,
};

use crate::contracts::{
    ActiveOverlay, BoolSetting, CardViewItem, FocusedField, SettingPatch, SettingsTab, UiCommand,
};
use crate::host::context_menu::{
    confirm_dialog, confirm_yes_no_cancel, pick_folder, pick_open_file, pick_save_file,
    show_card_context_menu, show_tag_assign_menu_for_card, show_tag_delete_menu,
};
use crate::host::state::{card_to_clipboard_item, HostState};
use crate::host::template_dialog::{show_input_dialog, show_template_dialog, InputDialogOptions};
use crate::host::types::{CardMenuChoice, LanFlowConfig, WorkerRequest};

/// Marks the state as "inside a modal loop" for as long as it lives.
///
/// `WM_ACTIVATE` and hover previews consult this flag so a shell dialog or
/// tracked popup menu can never make the host hide itself underneath the menu.
struct ModalScope<'a>(&'a Rc<RefCell<HostState>>);

impl Drop for ModalScope<'_> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.0.try_borrow_mut() {
            guard.leave_modal();
        }
    }
}

fn begin_modal(host: &Rc<RefCell<HostState>>) -> ModalScope<'_> {
    if let Ok(mut guard) = host.try_borrow_mut() {
        guard.enter_modal();
    }
    ModalScope(host)
}

/// Entry point used by the window procedure and the host tests.
pub fn dispatch(host: &Rc<RefCell<HostState>>, command: UiCommand) {
    match command {
        UiCommand::CardContextMenu(id) => return open_card_menu(host, id),
        UiCommand::CardEditNote(id) => return edit_card_note(host, id),
        UiCommand::CardAssignTagMenu(id) => return open_tag_menu(host, id),
        UiCommand::CardOpenUrl(id) => return open_card_url_host(host, id),
        UiCommand::CardRevealInExplorer(id) => return reveal_card_in_explorer_host(host, id),
        UiCommand::CardSendEmail(id) => return send_card_email_host(host, id),
        UiCommand::CardSaveImageAsPng(id) => return save_card_image_as_png(host, id),
        UiCommand::CardCopy(id) => return copy_card(host, id, false),
        UiCommand::DeleteCustomTag(name) => return delete_custom_tag(host, &name),
        UiCommand::PasteNextQueue => return paste_next_queue(host),
        UiCommand::MinimizeWindow => return minimize_window(host),
        UiCommand::OpenSettings => return crate::host::settings_window::open_settings_window(host),
        UiCommand::CloseSettings => {
            return crate::host::settings_window::close_settings_window(host)
        }
        UiCommand::OpenUpdateOverlay => return open_update_in_settings(host),
        UiCommand::OpenUpdateInBrowser => return open_update_in_browser_host(host),
        UiCommand::AddAppPolicyManual => return add_app_policy_manual(host),
        UiCommand::ImportCustomSoundWav => return import_custom_sound_wav(host),
        UiCommand::ImportBackup => return import_backup(host),
        UiCommand::ExportBackup => return export_backup(host),
        UiCommand::BrowseWallpaper => return browse_wallpaper(host),
        UiCommand::BrowseStorageDir => return browse_storage_dir(host),
        UiCommand::ClearHistoryConfirm => return clear_history(host),
        UiCommand::DragWindowHeader => return drag_window(host),
        _ => {}
    }
    let Ok(mut guard) = host.try_borrow_mut() else {
        return;
    };
    simple_dispatch(&mut guard, command);
}

// ---------------------------------------------------------------------------
// Clipboard helpers
// ---------------------------------------------------------------------------

fn to_item(card: &CardViewItem) -> ClipboardItem {
    card_to_clipboard_item(card)
}

fn cards_to_items(cards: &[CardViewItem]) -> Vec<ClipboardItem> {
    cards.iter().map(to_item).collect()
}

/// Shows the template prompt dialog when a card contains `{{input:...}}`.
fn prompt_values(
    card: &CardViewItem,
    theme: ThemeKind,
    lang: &str,
) -> Option<Option<HashMap<String, String>>> {
    if card.is_image() || card.is_file() || !has_input_prompts(&card.content) {
        return Some(None);
    }
    let prompts = extract_input_prompts(&card.content);
    if prompts.is_empty() {
        return Some(None);
    }
    let result = show_template_dialog(&prompts, theme, lang);
    result.confirmed.then_some(Some(result.values))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TextCopyMode {
    Default,
    PlainText,
    SingleLine,
}

/// Copies a card to the clipboard (expanding macros and template prompts).
pub(crate) fn copy_card(host: &Rc<RefCell<HostState>>, id: i64, plain: bool) {
    let mode = if plain {
        TextCopyMode::PlainText
    } else {
        TextCopyMode::Default
    };
    copy_card_with_mode(host, id, mode);
}

fn copy_card_with_mode(host: &Rc<RefCell<HostState>>, id: i64, mode: TextCopyMode) {
    let _modal = begin_modal(host);
    let snapshot = {
        let Ok(guard) = host.try_borrow() else {
            return;
        };
        let state = &*guard;
        let Some(card) = state.card(id).cloned() else {
            return;
        };
        let theme = state.settings_mgr.settings.theme_mode;
        let lang = state.lang.clone();
        (card, theme, lang)
    };
    let (card, theme, lang) = snapshot;
    let Some(input_values) = prompt_values(&card, theme, &lang) else {
        return;
    };

    let Ok(mut guard) = host.try_borrow_mut() else {
        return;
    };
    let state = &mut *guard;
    let item = to_item(&card);
    let ok = if item.is_image() || item.is_file() {
        copy_item_to_clipboard_synced(state, &item, mode != TextCopyMode::Default)
    } else {
        let prior = if contains_macro(&item.content) {
            get_clipboard_text()
        } else {
            None
        };
        let mut text = expand_macros(
            &item.content,
            prior.as_deref(),
            input_values.as_ref(),
            &state.lang,
        );
        match mode {
            TextCopyMode::SingleLine => {
                text = normalize_single_line_text(&text);
                state.clip_flow.copy_text(&text)
            }
            TextCopyMode::PlainText => {
                text = normalize_plain_text(&text);
                state.clip_flow.copy_text(&text)
            }
            TextCopyMode::Default => {
                if let Some((rich_fmt, rich_content)) = load_rich_payload(state, item.id) {
                    let copied = copy_text_with_rich(
                        &text,
                        &rich_fmt,
                        &rich_content,
                        false,
                        state.clip_flow.guard(),
                    );
                    if copied {
                        state.clip_flow.sync_clipboard_sequence();
                    }
                    copied
                } else {
                    state.clip_flow.copy_text(&text)
                }
            }
        }
    };
    if ok {
        let _ = state.db.record_item_used(item.id);
        state.refresh_cards();
        play_copy_cue_in(&state.settings_mgr.settings, Some(&state.db.storage_dir()));
        if state.settings_mgr.settings.copy_then_hide && !state.is_pinned {
            state.hide_window_immediate();
        } else {
            let key = match mode {
                TextCopyMode::SingleLine => "ToastSingleLineCopied",
                TextCopyMode::PlainText | TextCopyMode::Default => "ToastCopied",
            };
            let message = tr(&state.lang, key).to_string();
            state.set_toast(message);
        }
    }
}

/// Pastes a card into the previously recorded foreground window.
pub(crate) fn paste_card(host: &Rc<RefCell<HostState>>, id: i64, plain: bool) {
    let _modal = begin_modal(host);
    let snapshot = {
        let Ok(guard) = host.try_borrow() else {
            return;
        };
        let state = &*guard;
        let Some(card) = state.card(id).cloned() else {
            return;
        };
        let theme = state.settings_mgr.settings.theme_mode;
        let lang = state.lang.clone();
        let target = state.target_hwnd;
        (card, theme, lang, target)
    };
    let (card, theme, lang, target) = snapshot;
    let Some(input_values) = prompt_values(&card, theme, &lang) else {
        return;
    };
    paste_item_direct(host, &card, plain, input_values.as_ref(), target);
}

fn paste_item_direct(
    host: &Rc<RefCell<HostState>>,
    card: &CardViewItem,
    plain: bool,
    input_values: Option<&HashMap<String, String>>,
    target: windows::Win32::Foundation::HWND,
) {
    if target.0.is_null() {
        copy_card_snapshot(host, card, plain, input_values);
        return;
    }
    let keep_open = {
        let Ok(mut guard) = host.try_borrow_mut() else {
            return;
        };
        let keep = guard.is_pinned;
        if !keep {
            guard.hide_window_immediate();
        }
        keep
    };
    let ok = {
        let Ok(guard) = host.try_borrow() else {
            return;
        };
        let state = &*guard;
        let effective_plain = plain || should_force_plain_paste(target, Some(&state.app_policies));
        let mut item = to_item(card);
        if !effective_plain && !item.is_image() && !item.is_file() {
            if let Some((rich_fmt, rich_content)) = load_rich_payload(state, card.id) {
                item.rich_format = rich_fmt;
                item.rich_content = rich_content;
            }
        }
        (
            effective_plain,
            paste_item_to_target(
                &item,
                target,
                &state.settings_mgr.settings,
                state.clip_flow.guard(),
                input_values,
                effective_plain,
                || {},
            ),
        )
    };
    let (effective_plain, ok) = ok;
    if ok {
        if let Ok(mut guard) = host.try_borrow_mut() {
            let _ = guard.db.record_item_used(card.id);
            guard.refresh_cards();
            guard.clip_flow.sync_clipboard_sequence();
            if keep_open {
                let key = if effective_plain {
                    "ToastPlainPasted"
                } else {
                    "ToastPasted"
                };
                let message = tr(&guard.lang, key).to_string();
                guard.set_toast(message);
            }
        }
    }
}

fn paste_next_queue(host: &Rc<RefCell<HostState>>) {
    let _modal = begin_modal(host);
    let snapshot = {
        let Ok(guard) = host.try_borrow() else {
            return;
        };
        let Some(card) = guard.paste_queue.first().cloned() else {
            return;
        };
        (
            card,
            guard.settings_mgr.settings.theme_mode,
            guard.lang.clone(),
            guard.target_hwnd,
        )
    };
    let (card, theme, lang, target) = snapshot;
    let Some(input_values) = prompt_values(&card, theme, &lang) else {
        return;
    };
    {
        let Ok(mut guard) = host.try_borrow_mut() else {
            return;
        };
        if !guard.paste_queue.is_empty() {
            guard.paste_queue.remove(0);
            guard.invalidate();
        }
    }
    paste_item_direct(host, &card, false, input_values.as_ref(), target);
}

fn minimize_window(host: &Rc<RefCell<HostState>>) {
    let hwnd = {
        let Ok(mut guard) = host.try_borrow_mut() else {
            return;
        };
        if guard.is_sidebar()
            || guard.settings_mgr.settings.hide_tray_and_taskbar
            || guard.hwnd.0.is_null()
        {
            guard.hide_window();
            return;
        }
        guard.hwnd
    };
    let _modal = begin_modal(host);
    unsafe {
        let _ = ShowWindow(hwnd, SW_MINIMIZE);
    }
}

fn copy_item_to_clipboard_synced(
    state: &mut HostState,
    item: &domain::models::ClipboardItem,
    plain: bool,
) -> bool {
    let copied = copy_item_to_clipboard(
        item,
        &state.settings_mgr.settings,
        state.clip_flow.guard(),
        None,
        plain,
    );
    if copied {
        state.clip_flow.sync_clipboard_sequence();
    }
    copied
}

fn load_rich_payload(state: &HostState, item_id: i64) -> Option<(String, String)> {
    let db_item = state.db.get_item_by_id(item_id).ok().flatten()?;
    if db_item.rich_content.is_empty() {
        None
    } else {
        Some((db_item.rich_format, db_item.rich_content))
    }
}

fn copy_card_snapshot(
    host: &Rc<RefCell<HostState>>,
    card: &CardViewItem,
    plain: bool,
    input_values: Option<&HashMap<String, String>>,
) {
    let Ok(mut guard) = host.try_borrow_mut() else {
        return;
    };
    let state = &mut *guard;
    let item = to_item(card);
    let ok = if item.is_image() || item.is_file() {
        copy_item_to_clipboard_synced(state, &item, plain)
    } else {
        let prior = if contains_macro(&item.content) {
            get_clipboard_text()
        } else {
            None
        };
        let mut text = expand_macros(&item.content, prior.as_deref(), input_values, &state.lang);
        if plain {
            text = normalize_plain_text(&text);
            state.clip_flow.copy_text(&text)
        } else if let Some((rich_fmt, rich_content)) = load_rich_payload(state, item.id) {
            let copied = copy_text_with_rich(
                &text,
                &rich_fmt,
                &rich_content,
                false,
                state.clip_flow.guard(),
            );
            if copied {
                state.clip_flow.sync_clipboard_sequence();
            }
            copied
        } else {
            state.clip_flow.copy_text(&text)
        }
    };
    if ok {
        let _ = state.db.record_item_used(item.id);
        state.refresh_cards();
        play_copy_cue_in(&state.settings_mgr.settings, Some(&state.db.storage_dir()));
        if state.settings_mgr.settings.copy_then_hide && !state.is_pinned {
            state.hide_window_immediate();
        } else {
            let message = tr(&state.lang, "ToastCopied").to_string();
            state.set_toast(message);
        }
    }
}

// ---------------------------------------------------------------------------
// Modal commands (borrow released before user32)
// ---------------------------------------------------------------------------

fn drag_window(host: &Rc<RefCell<HostState>>) {
    let _modal = begin_modal(host);
    let hwnd = {
        let Ok(guard) = host.try_borrow() else {
            return;
        };
        guard.hwnd
    };
    unsafe {
        let _ = ReleaseCapture();
        let _ = SendMessageW(
            hwnd,
            WM_NCLBUTTONDOWN,
            WPARAM(HTCAPTION as usize),
            LPARAM(0),
        );
    }
}

fn open_card_menu(host: &Rc<RefCell<HostState>>, id: i64) {
    let _modal = begin_modal(host);
    let snapshot = {
        let Ok(guard) = host.try_borrow() else {
            return;
        };
        let state = &*guard;
        let Some(card) = state.card(id).cloned() else {
            return;
        };
        (
            state.hwnd,
            state.lang.clone(),
            card,
            state.custom_tags.clone(),
            state.paste_queue.iter().any(|queued| queued.id == id),
            state.settings_mgr.settings.masks_sensitive(),
            state.revealed_masks.contains(&id),
        )
    };
    let (hwnd, lang, card, tags, in_queue, auto_mask, revealed) = snapshot;
    let Some(choice) =
        show_card_context_menu(hwnd, &lang, &card, &tags, in_queue, auto_mask, revealed)
    else {
        return;
    };
    match choice {
        CardMenuChoice::Copy => copy_card(host, id, false),
        CardMenuChoice::CopySingleLine => copy_card_with_mode(host, id, TextCopyMode::SingleLine),
        CardMenuChoice::PastePlain => paste_card(host, id, true),
        CardMenuChoice::EditNote => edit_card_note(host, id),
        CardMenuChoice::SaveImageAsPng => save_card_image_as_png(host, id),
        CardMenuChoice::OpenUrl => open_card_url_host(host, id),
        CardMenuChoice::RevealInExplorer => reveal_card_in_explorer_host(host, id),
        CardMenuChoice::SendEmail => send_card_email_host(host, id),
        other => {
            let Ok(mut guard) = host.try_borrow_mut() else {
                return;
            };
            apply_card_choice(&mut guard, id, other);
        }
    }
}

fn save_card_image_as_png(host: &Rc<RefCell<HostState>>, id: i64) {
    let _modal = begin_modal(host);
    let snapshot = {
        let Ok(guard) = host.try_borrow() else {
            return;
        };
        let state = &*guard;
        let Some(card) = state.card(id).filter(|c| c.is_image()).cloned() else {
            return;
        };
        let Some(src_path) = safe_card_image_path(state, &card) else {
            return;
        };
        (state.hwnd, state.lang.clone(), src_path)
    };
    let (hwnd, lang, src_path) = snapshot;
    if !src_path.is_file() {
        if let Ok(mut guard) = host.try_borrow_mut() {
            let message = tr(&lang, "ToastFileNotFound").to_string();
            guard.set_toast(message);
        }
        return;
    }
    let default_name = src_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.trim().is_empty())
        .map(|s| format!("{s}.png"))
        .unwrap_or_else(|| "clipvertex_image.png".to_string());
    let Some(dest_path) = pick_save_file(hwnd, "PNG Image", "*.png", &default_name) else {
        return;
    };
    let result = match convert_image_file_to_png_bytes(&src_path) {
        Some(png_bytes) => std::fs::write(&dest_path, png_bytes),
        None => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "failed to encode image as PNG",
        )),
    };
    if let Ok(mut guard) = host.try_borrow_mut() {
        let message = match result {
            Ok(_) => tr(&lang, "ToastImageSaved").to_string(),
            Err(_) => tr(&lang, "ToastImageSaveFailed").to_string(),
        };
        guard.set_toast(message);
    }
}

fn edit_card_note(host: &Rc<RefCell<HostState>>, id: i64) {
    let _modal = begin_modal(host);
    let snapshot = {
        let Ok(guard) = host.try_borrow() else {
            return;
        };
        let state = &*guard;
        let Some(card) = state.card(id).cloned() else {
            return;
        };
        (
            card,
            state.settings_mgr.settings.theme_mode,
            state.lang.clone(),
        )
    };
    let (card, theme, lang) = snapshot;
    let prompts = vec![domain::macros::TemplateInputPrompt {
        key: "note".to_string(),
        label: tr(&lang, "NoteDialogPlaceholder").to_string(),
        default_value: card.note,
    }];
    let result = show_input_dialog(
        &prompts,
        theme,
        &lang,
        InputDialogOptions {
            title: Some(tr(&lang, "NoteDialogTitle").to_string()),
            masked_fields: vec![false],
        },
    );
    if !result.confirmed {
        return;
    }
    let next_note = result
        .values
        .get("note")
        .map(String::as_str)
        .unwrap_or("")
        .trim()
        .to_string();

    let Ok(mut guard) = host.try_borrow_mut() else {
        return;
    };
    let state = &mut *guard;
    match state.db.update_item_note(id, &next_note) {
        Ok(()) => {
            state.refresh_cards();
            let toast_key = if next_note.is_empty() {
                "ToastNoteCleared"
            } else {
                "ToastNoteSaved"
            };
            let message = tr(&state.lang, toast_key).to_string();
            state.set_toast(message);
        }
        Err(err) => {
            state.set_toast(err.to_string());
        }
    }
}

fn open_tag_menu(host: &Rc<RefCell<HostState>>, id: i64) {
    let _modal = begin_modal(host);
    let snapshot = {
        let Ok(guard) = host.try_borrow() else {
            return;
        };
        let state = &*guard;
        let Some(card) = state.card(id).cloned() else {
            return;
        };
        (
            state.hwnd,
            state.lang.clone(),
            card,
            state.custom_tags.clone(),
        )
    };
    let (hwnd, lang, card, tags) = snapshot;
    let Some(choice) = show_tag_assign_menu_for_card(hwnd, &lang, &card, &tags) else {
        return;
    };
    let Ok(mut guard) = host.try_borrow_mut() else {
        return;
    };
    apply_card_choice(&mut guard, id, choice);
}

fn delete_custom_tag(host: &Rc<RefCell<HostState>>, name: &str) {
    let _modal = begin_modal(host);
    let (hwnd, lang) = {
        let Ok(guard) = host.try_borrow() else {
            return;
        };
        (guard.hwnd, guard.lang.clone())
    };
    if !show_tag_delete_menu(hwnd, &lang, name) {
        return;
    }
    let Ok(mut guard) = host.try_borrow_mut() else {
        return;
    };
    let state = &mut *guard;
    let _ = state.db.delete_custom_tag(name);
    if state
        .active_category
        .eq_ignore_ascii_case(&format!("tag:{name}"))
    {
        state.active_category = "all".to_string();
        state.selected_index = 0;
        state.list_scroll_y = 0.0;
    }
    state.reload_all();
    state.invalidate();
}

fn format_byte_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.2} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

fn format_full_backup_preview(lang: &str, info: &FullBackupInfo) -> String {
    let manifest = &info.header.manifest;
    let enc_key = if info.encrypted {
        "FullBackupEncPassword"
    } else {
        "FullBackupEncNone"
    };
    let meta = tr_fmt3(
        lang,
        "FullBackupPreviewMeta",
        info.header.format_version,
        &manifest.app_version,
        tr(lang, enc_key),
    );
    let counts = tr_fmt3(
        lang,
        "FullBackupPreviewCounts",
        manifest.total_count,
        manifest.text_count,
        manifest.image_count,
    );
    let resources = tr_fmt3(
        lang,
        "FullBackupPreviewResources",
        manifest.file_count,
        format_byte_size(manifest.resource_bytes),
        &manifest.exported_at,
    );
    format!(
        "{meta}\n{counts}\n{resources}\n\n{}",
        tr(lang, "FullBackupPreviewContinue")
    )
}

fn prompt_backup_password(theme: ThemeKind, lang: &str) -> Option<String> {
    let prompts = vec![domain::macros::TemplateInputPrompt {
        key: "password".to_string(),
        label: tr(lang, "FullBackupPasswordPrompt").to_string(),
        default_value: String::new(),
    }];
    let result = show_input_dialog(
        &prompts,
        theme,
        lang,
        InputDialogOptions {
            title: Some(tr(lang, "FullBackupPasswordTitle").to_string()),
            masked_fields: vec![true],
        },
    );
    if !result.confirmed {
        return None;
    }
    let password = result
        .values
        .get("password")
        .map(String::as_str)
        .unwrap_or("");
    if password.trim().is_empty() {
        return None;
    }
    Some(password.to_string())
}

fn prompt_backup_password_with_confirm(
    theme: ThemeKind,
    lang: &str,
) -> Result<String, &'static str> {
    let prompts = vec![
        domain::macros::TemplateInputPrompt {
            key: "password".to_string(),
            label: tr(lang, "FullBackupPasswordPrompt").to_string(),
            default_value: String::new(),
        },
        domain::macros::TemplateInputPrompt {
            key: "confirm".to_string(),
            label: tr(lang, "FullBackupPasswordConfirm").to_string(),
            default_value: String::new(),
        },
    ];
    let result = show_input_dialog(
        &prompts,
        theme,
        lang,
        InputDialogOptions {
            title: Some(tr(lang, "FullBackupPasswordTitle").to_string()),
            masked_fields: vec![true, true],
        },
    );
    if !result.confirmed {
        return Err("FullBackupPasswordAborted");
    }
    let pw = result
        .values
        .get("password")
        .map(String::as_str)
        .unwrap_or("");
    let confirm = result
        .values
        .get("confirm")
        .map(String::as_str)
        .unwrap_or("");
    if pw.trim().is_empty() {
        return Err("FullBackupPasswordAborted");
    }
    if pw != confirm {
        return Err("FullBackupPasswordMismatch");
    }
    Ok(pw.to_string())
}

fn confirm_backup_custom_actions(
    hwnd: windows::Win32::Foundation::HWND,
    title: &str,
    lang: &str,
    actions: &[domain::models::CustomActionItem],
) -> bool {
    if actions.is_empty() {
        return false;
    }
    let preview_lines: Vec<String> = actions
        .iter()
        .take(8)
        .map(|a| format!("• {} -> {}", a.name.trim(), a.command_or_path.trim()))
        .collect();
    let extra = if actions.len() > 8 {
        if lang == "en-US" {
            format!("\n... ({} commands total)", actions.len())
        } else {
            format!("\n... 等共 {} 条命令", actions.len())
        }
    } else {
        String::new()
    };
    let actions_message = if lang == "en-US" {
        format!(
            "This backup contains custom quick commands (executable on this PC). Import them?\n\n{}{}",
            preview_lines.join("\n"),
            extra
        )
    } else {
        format!(
            "备份包含以下自定义快捷命令（可在本机执行），请确认是否导入：\n\n{}{}",
            preview_lines.join("\n"),
            extra
        )
    };
    confirm_dialog(hwnd, title, &actions_message)
}

fn import_backup(host: &Rc<RefCell<HostState>>) {
    let _modal = begin_modal(host);
    let (hwnd, lang, theme) = {
        let Ok(guard) = host.try_borrow() else {
            return;
        };
        (
            guard.settings_dialog_owner_hwnd(),
            guard.lang.clone(),
            guard.settings_mgr.settings.theme_mode,
        )
    };
    let Some(path) = pick_open_file(hwnd, "ClipVertex Backup", "*.cvbak;*.json") else {
        return;
    };
    let title = tr(&lang, "BtnImportBackup").to_string();

    if is_cvbak_file(&path) {
        let info = match inspect_full_backup(&path) {
            Ok(info) => info,
            Err(err) => {
                if let Ok(mut guard) = host.try_borrow_mut() {
                    guard.set_toast(err.to_string());
                }
                return;
            }
        };
        let preview = format_full_backup_preview(&lang, &info);
        if !confirm_dialog(hwnd, &title, &preview) {
            return;
        }
        let password = if info.encrypted {
            match prompt_backup_password(theme, &lang) {
                Some(pw) => Some(pw),
                None => {
                    if let Ok(mut guard) = host.try_borrow_mut() {
                        let message = tr(&guard.lang, "FullBackupPasswordAborted").to_string();
                        guard.set_toast(message);
                    }
                    return;
                }
            }
        } else {
            None
        };
        let Some(merge_mode) = confirm_yes_no_cancel(hwnd, &title, tr(&lang, "FullBackupModeAsk"))
        else {
            return;
        };
        if merge_mode {
            let allow_actions = match inspect_full_backup_custom_actions(&path, password.as_deref())
            {
                Ok(actions) => confirm_backup_custom_actions(hwnd, &title, &lang, &actions),
                Err(err) => {
                    if let Ok(mut guard) = host.try_borrow_mut() {
                        guard.set_toast(err.to_string());
                    }
                    return;
                }
            };
            let Ok(mut guard) = host.try_borrow_mut() else {
                return;
            };
            let state = &mut *guard;
            match merge_full_backup(
                &path,
                password.as_deref(),
                &mut state.settings_mgr,
                state.db.as_ref(),
                allow_actions,
                HostState::protect_lan_pin,
            ) {
                Ok(res) => {
                    state.apply_settings_change();
                    state.refresh_app_policies();
                    state.reload_all();
                    state.thumbs.clear();
                    let message = tr_fmt3(
                        &state.lang,
                        "FullBackupImportMergeDone",
                        res.items_added,
                        res.tags_added,
                        res.images_restored,
                    );
                    state.set_toast(message);
                }
                Err(err) => state.set_toast(err.to_string()),
            }
        } else {
            if !confirm_dialog(hwnd, &title, tr(&lang, "FullBackupOverwriteConfirm")) {
                return;
            }
            let Ok(mut guard) = host.try_borrow_mut() else {
                return;
            };
            let state = &mut *guard;
            let storage_dir = state.db.storage_dir();
            match stage_overwrite_backup(&path, password.as_deref(), &storage_dir) {
                Ok(_) => {
                    let message = tr(&state.lang, "FullBackupStagedRestart").to_string();
                    state.set_toast(message);
                }
                Err(err) => state.set_toast(err.to_string()),
            }
        }
        return;
    }

    let message = if lang == "en-US" {
        "Merge tags, pinned/tagged items and settings from this backup?"
    } else {
        "将合并备份中的标签、置顶/标签条目与设置，是否继续？"
    };
    if !confirm_dialog(hwnd, &title, message) {
        return;
    }
    // Second confirmation is mandatory because imported custom actions can run
    // arbitrary local commands (plan §4.6, process 2-A item 2 / SEC-08).
    let actions = match inspect_backup_custom_actions(&path) {
        Ok(list) => list,
        Err(err) => {
            if let Ok(mut guard) = host.try_borrow_mut() {
                guard.set_toast(err.to_string());
            }
            return;
        }
    };
    let allow_actions = confirm_backup_custom_actions(hwnd, &title, &lang, &actions);

    let Ok(mut guard) = host.try_borrow_mut() else {
        return;
    };
    let state = &mut *guard;
    match import_package_with_secret_protector(
        &path,
        &mut state.settings_mgr,
        state.db.as_ref(),
        allow_actions,
        HostState::protect_lan_pin,
    ) {
        Ok(counts) => {
            state.apply_settings_change();
            state.reload_all();
            let message = tr_fmt2(
                &state.lang,
                "BackupImportDone",
                counts.tags_added,
                counts.snippets_added,
            );
            state.set_toast(message);
        }
        Err(err) => state.set_toast(err.to_string()),
    }
}

fn export_backup(host: &Rc<RefCell<HostState>>) {
    let _modal = begin_modal(host);
    let (hwnd, lang, theme) = {
        let Ok(guard) = host.try_borrow() else {
            return;
        };
        (
            guard.settings_dialog_owner_hwnd(),
            guard.lang.clone(),
            guard.settings_mgr.settings.theme_mode,
        )
    };
    let title = tr(&lang, "BtnExportBackup").to_string();
    let Some(export_full) = confirm_yes_no_cancel(hwnd, &title, tr(&lang, "FullBackupFormatAsk"))
    else {
        return;
    };
    if export_full {
        let default_name = format!(
            "ClipVertex_full_{}.cvbak",
            chrono::Local::now().format("%Y%m%d")
        );
        let Some(path) = pick_save_file(hwnd, "ClipVertex Full Backup", "*.cvbak", &default_name)
        else {
            return;
        };
        let Some(encrypt) = confirm_yes_no_cancel(hwnd, &title, tr(&lang, "FullBackupEncryptAsk"))
        else {
            return;
        };
        let password = if encrypt {
            match prompt_backup_password_with_confirm(theme, &lang) {
                Ok(pw) => Some(pw),
                Err(msg_key) => {
                    if let Ok(mut guard) = host.try_borrow_mut() {
                        let message = tr(&guard.lang, msg_key).to_string();
                        guard.set_toast(message);
                    }
                    return;
                }
            }
        } else {
            None
        };
        let Ok(mut guard) = host.try_borrow_mut() else {
            return;
        };
        let state = &mut *guard;
        match export_full_backup(
            &path,
            &state.settings_mgr,
            state.db.as_ref(),
            password.as_deref(),
        ) {
            Ok(summary) => {
                let message = tr_fmt2(
                    &state.lang,
                    "FullBackupExportDone",
                    summary.manifest.total_count,
                    format_byte_size(summary.output_bytes),
                );
                state.set_toast(message);
            }
            Err(err) => state.set_toast(err.to_string()),
        }
        return;
    }

    let default_name = format!(
        "ClipVertex_backup_{}.json",
        chrono::Local::now().format("%Y%m%d")
    );
    let Some(path) = pick_save_file(hwnd, "ClipVertex Backup", "*.json", &default_name) else {
        return;
    };
    let message = if lang == "en-US" {
        "Mask sensitive items (API keys, passwords, IDs) in the exported backup?"
    } else {
        "是否在导出备份中遮罩敏感信息（密钥、密码、身份证等）？"
    };
    let mask_sensitive = confirm_dialog(hwnd, &title, message);
    let Ok(mut guard) = host.try_borrow_mut() else {
        return;
    };
    let state = &mut *guard;
    match export_package_with_options(
        &path,
        &state.settings_mgr,
        state.db.as_ref(),
        mask_sensitive,
    ) {
        Ok(counts) => {
            let message = tr_fmt2(
                &state.lang,
                "BackupExportDone",
                counts.tags,
                counts.snippets,
            );
            state.set_toast(message);
        }
        Err(err) => state.set_toast(err.to_string()),
    }
}

fn browse_wallpaper(host: &Rc<RefCell<HostState>>) {
    let _modal = begin_modal(host);
    let hwnd = {
        let Ok(guard) = host.try_borrow() else {
            return;
        };
        guard.settings_dialog_owner_hwnd()
    };
    let Some(path) = pick_open_file(hwnd, "Image", "*.png;*.jpg;*.jpeg;*.webp;*.bmp") else {
        return;
    };
    let Ok(mut guard) = host.try_borrow_mut() else {
        return;
    };
    let state = &mut *guard;
    state.settings_mgr.settings.custom_background_image_path = path.to_string_lossy().to_string();
    state.settings_mgr.settings.theme_mode = ThemeKind::Custom;
    state.thumbs.clear();
    state.apply_settings_change();
}

fn browse_storage_dir(host: &Rc<RefCell<HostState>>) {
    let _modal = begin_modal(host);
    let (hwnd, lang) = {
        let Ok(guard) = host.try_borrow() else {
            return;
        };
        (guard.settings_dialog_owner_hwnd(), guard.lang.clone())
    };
    let Some(path) = pick_folder(hwnd) else {
        return;
    };
    let title = tr(&lang, "StoragePathTitle").to_string();
    let message = if lang == "en-US" {
        "Move the data directory to this folder?"
    } else {
        "将数据目录迁移到该文件夹？"
    };
    if !confirm_dialog(hwnd, &title, message) {
        return;
    }
    let Ok(mut guard) = host.try_borrow_mut() else {
        return;
    };
    let state = &mut *guard;
    let prev_follow = state.settings_mgr.settings.follow_app_directory;
    state.settings_mgr.settings.follow_app_directory = false;
    let target = path.to_string_lossy().to_string();
    let result = state
        .settings_mgr
        .update_storage_directory_with_db_and_protector(
            &target,
            true,
            Some(state.db.as_ref()),
            HostState::protect_lan_pin,
        );
    match result {
        Ok(true) => {
            if let Err(err) = state.db.switch_storage_directory(&path) {
                state.set_toast(err.to_string());
            } else {
                state.config.database_root = path.clone();
                state.config.image_root = path.join("images");
                state.thumbs.clear();
                state.apply_settings_change();
                state.reload_all();
            }
        }
        Ok(false) => {
            if let Err(err) = state.save_settings_protected() {
                state.set_toast(format!("{}: {err}", tr(&state.lang, "SettingsSaveFailed")));
            }
            state.apply_settings_change();
        }
        Err(err) => {
            state.settings_mgr.settings.follow_app_directory = prev_follow;
            state.set_toast(err.to_string());
        }
    }
}

fn clear_history(host: &Rc<RefCell<HostState>>) {
    let _modal = begin_modal(host);
    let (hwnd, lang) = {
        let Ok(guard) = host.try_borrow() else {
            return;
        };
        (guard.settings_dialog_owner_hwnd(), guard.lang.clone())
    };
    let title = tr(&lang, "ConfirmClearTitle").to_string();
    let message = tr(&lang, "ConfirmClearMsg").to_string();
    if !confirm_dialog(hwnd, &title, &message) {
        return;
    }
    let Ok(mut guard) = host.try_borrow_mut() else {
        return;
    };
    let state = &mut *guard;
    let _ = state.db.clear_all();
    state.pool.request_gc();
    state.cascade_clear_all();
    state.invalidate();
}

fn open_update_in_settings(host: &Rc<RefCell<HostState>>) {
    {
        let Ok(mut guard) = host.try_borrow_mut() else {
            return;
        };
        guard.settings_tab = SettingsTab::About;
        guard.settings_scroll_y = 0.0;
        if guard.overlay == ActiveOverlay::Update {
            guard.overlay = ActiveOverlay::None;
        }
        if guard.update.release.is_none()
            && !guard.update.check_in_flight
            && !guard.update.download_in_flight
            && guard.update.ready_path.is_none()
        {
            guard.start_update_check(true);
        }
        guard.invalidate();
    }
    crate::host::settings_window::open_settings_window(host);
}

// ---------------------------------------------------------------------------
// Non-modal dispatch
// ---------------------------------------------------------------------------

fn simple_dispatch(state: &mut HostState, command: UiCommand) {
    let lang = state.lang.clone();
    match command {
        UiCommand::None => {}

        UiCommand::SwitchTab(view) => {
            state.sidebar_view = view;
            state.focused = crate::contracts::FocusedField::None;
            state.hover_pt = None;
            state.overlay = crate::contracts::ActiveOverlay::None;
            state.sync_hw_timer();
            state.invalidate();
        }
        UiCommand::SelectSettingsTab(tab) => {
            if state.settings_tab != tab {
                state.settings_tab = tab;
                state.settings_scroll_y = 0.0;
                state.focused = FocusedField::None;
                state.invalidate();
            }
        }
        UiCommand::OpenSettings | UiCommand::CloseSettings => {}
        UiCommand::ToggleSetting(setting) => toggle_bool_setting(state, setting),
        UiCommand::TogglePinWindow => {
            state.is_pinned = !state.is_pinned;
            if state.is_sidebar() {
                state.sync_edge_timer();
            } else {
                state.apply_centered_topmost();
            }
            state.invalidate();
        }
        UiCommand::ToggleLanOverlay => toggle_lan(state),
        UiCommand::QuickToggleTheme => {
            let next = match state.settings_mgr.settings.theme_mode {
                ThemeKind::Light => ThemeKind::Dark,
                _ => ThemeKind::Light,
            };
            state.settings_mgr.settings.theme_mode = next;
            state.apply_settings_change();
            let key = if next == ThemeKind::Light {
                "ToastThemeToggledLight"
            } else {
                "ToastThemeToggledDark"
            };
            let message = tr(&lang, key).to_string();
            state.set_toast(message);
        }
        UiCommand::MinimizeWindow => {}
        UiCommand::CloseWindow => {
            let close_action = &state.settings_mgr.settings.close_action;
            if close_action.eq_ignore_ascii_case("Exit")
                || close_action.eq_ignore_ascii_case("ExitApp")
            {
                post_close(state);
            } else {
                state.hide_window();
            }
        }
        UiCommand::DragWindowHeader => {}

        UiCommand::FocusField(field) => {
            state.focused = field;
            state.invalidate();
        }
        UiCommand::ClearSearch => {
            state.search.clear();
            state.selected_index = 0;
            state.list_scroll_y = 0.0;
            state.refresh_cards();
            state.invalidate();
        }
        UiCommand::SelectCategory(category) => {
            state.active_category = category;
            state.selected_index = 0;
            state.list_scroll_y = 0.0;
            state.refresh_cards();
            state.invalidate();
        }
        UiCommand::DeleteCustomTag(_) => {}
        UiCommand::OpenAddTagOverlay => {
            state.add_tag_name.clear();
            state.add_tag_icon.set_text("#");
            state.add_tag_template.clear();
            state.overlay = crate::contracts::ActiveOverlay::AddTag;
            state.focused = crate::contracts::FocusedField::AddTagName;
            state.invalidate();
        }

        UiCommand::ToggleScratchpad => {
            state.scratchpad_expanded = !state.scratchpad_expanded;
            if state.scratchpad_expanded {
                state.focused = crate::contracts::FocusedField::Scratchpad;
            }
            state.invalidate();
        }
        UiCommand::CopyScratchpad => {
            let text = state.scratchpad.text.clone();
            if !text.is_empty() && state.clip_flow.copy_text(&text) {
                play_copy_cue_in(&state.settings_mgr.settings, Some(&state.db.storage_dir()));
                let message = tr(&lang, "ToastCopied").to_string();
                state.set_toast(message);
            }
        }
        UiCommand::ClearScratchpad => {
            state.scratchpad.clear();
            state.settings_mgr.settings.scratchpad_content.clear();
            state.mark_settings_dirty();
            state.invalidate();
        }
        UiCommand::ToggleMultiSelectMode => {
            if state.multi_select_mode || !state.selected_card_ids.is_empty() {
                state.clear_multi_select();
            } else {
                state.multi_select_mode = true;
            }
            state.invalidate();
        }
        UiCommand::ToggleCardMultiSelect(index) => {
            state.toggle_multi_select_card(index);
            state.invalidate();
        }
        UiCommand::MultiCopyMerged => copy_multi_borrowed(state, false),
        UiCommand::MultiPasteMerged => copy_multi_borrowed(state, true),
        UiCommand::MultiAddToQueue => {
            let cards = state.selected_items();
            enqueue_cards(state, &cards, &lang);
            state.clear_multi_select();
            state.invalidate();
        }
        UiCommand::MultiDeleteSelected => {
            let ids = state.selected_ids();
            if ids.is_empty() {
                return;
            }
            delete_cards_with_undo(state, &ids);
        }
        UiCommand::ClearMultiSelect => {
            state.clear_multi_select();
            state.invalidate();
        }
        UiCommand::CycleMultiCopySeparator => {
            let next = match state.settings_mgr.settings.multi_copy_separator.as_str() {
                "\n" => " ",
                " " => ", ",
                _ => "\n",
            };
            state.settings_mgr.settings.multi_copy_separator = next.to_string();
            state.mark_settings_dirty();
            state.invalidate();
        }
        UiCommand::ToggleExternalBatch => toggle_external_batch(state),
        UiCommand::ExternalBatchCopyMerged => {
            if state.external_batch_items.is_empty() {
                return;
            }
            let ids: Vec<i64> = state.external_batch_items.iter().map(|c| c.id).collect();
            let full_items = state
                .db
                .get_items_by_ids(&ids)
                .unwrap_or_else(|_| cards_to_items(&state.external_batch_items));
            let items: Vec<ClipboardItem> = ids
                .iter()
                .filter_map(|id| full_items.iter().find(|it| it.id == *id).cloned())
                .collect();
            if items.is_empty() {
                return;
            }
            let (ok, as_files) = copy_multiple_items_to_clipboard(
                &items,
                &state.settings_mgr.settings,
                state.clip_flow.guard(),
            );
            if ok {
                for item in &items {
                    let _ = state.db.record_item_used(item.id);
                }
                state.refresh_cards();
                state.clip_flow.sync_clipboard_sequence();
                play_copy_cue_in(&state.settings_mgr.settings, Some(&state.db.storage_dir()));
                let key = if as_files {
                    "MultiFilesCopiedToast"
                } else {
                    "MultiCopiedToast"
                };
                let message = tr_fmt1(&lang, key, items.len());
                state.set_toast(message);
            }
        }
        UiCommand::ExternalBatchQueue => {
            let cards = state.external_batch_items.clone();
            enqueue_cards(state, &cards, &lang);
            state.external_batch_active = false;
            state.external_batch_items.clear();
            state.update_tray_tooltip();
            state.invalidate();
        }
        UiCommand::ExternalBatchStop => {
            state.external_batch_active = false;
            state.external_batch_items.clear();
            state.update_tray_tooltip();
            let message = tr(&lang, "ExtBatchOffToast").to_string();
            state.set_toast(message);
        }
        UiCommand::PasteNextQueue => {}
        UiCommand::ClearQueue => {
            state.paste_queue.clear();
            state.invalidate();
        }

        UiCommand::SelectCard(index) => {
            state.selected_index = index;
            state.focused = FocusedField::None;
            state.invalidate();
        }
        UiCommand::CardToggleMask(id) => {
            toggle_mask(state, id);
            state.invalidate();
        }
        UiCommand::CardRequestOcr(id) => request_ocr(state, id),
        UiCommand::CardPinScreen(id) => pin_card(state, id),
        UiCommand::CardOpenUrl(_)
        | UiCommand::CardRevealInExplorer(_)
        | UiCommand::CardSaveImageAsPng(_)
        | UiCommand::CardSendEmail(_)
        | UiCommand::CardCopy(_) => {}
        UiCommand::CardTogglePin(id) => {
            let _ = state.db.toggle_pin(id);
            state.reload_all();
            state.invalidate();
        }
        UiCommand::CardToggleFavorite(id) => {
            let _ = state.db.toggle_favorite(id);
            state.reload_all();
            state.invalidate();
        }
        UiCommand::CardEditNote(_)
        | UiCommand::CardAssignTagMenu(_)
        | UiCommand::CardContextMenu(_) => {}
        UiCommand::CardDelete(id) => {
            delete_cards_with_undo(state, &[id]);
            state.invalidate();
        }

        UiCommand::SliderSidebarHeight | UiCommand::SliderOpacity => {}

        UiCommand::UpdateSetting(patch) => {
            apply_setting_patch(state, patch);
            state.apply_settings_change();
        }
        UiCommand::UpsertAppPolicy(rule) => {
            let res = if rule.flags.is_empty() {
                state.db.delete_app_policy(&rule.process_name)
            } else {
                state.db.upsert_app_policy(&rule)
            };
            if let Err(err) = res {
                state.set_toast(err.to_string());
            } else {
                state.refresh_app_policies();
                state.invalidate();
            }
        }
        UiCommand::DeleteAppPolicy(process_name) => {
            if let Err(err) = state.db.delete_app_policy(&process_name) {
                state.set_toast(err.to_string());
            } else {
                state.refresh_app_policies();
                state.invalidate();
            }
        }
        UiCommand::AddAppPolicyManual | UiCommand::ImportCustomSoundWav => {}
        UiCommand::BrowseWallpaper
        | UiCommand::BrowseStorageDir
        | UiCommand::ImportBackup
        | UiCommand::ExportBackup
        | UiCommand::ClearHistoryConfirm => {}
        UiCommand::CopyDiagnostics => copy_diagnostics(state),
        UiCommand::ExitApp => post_close(state),
        UiCommand::OpenUpdateOverlay => {}
        UiCommand::CheckForUpdates => state.start_update_check(true),
        UiCommand::StartUpdateDownload => state.start_update_download(),
        UiCommand::CancelUpdateDownload => state.cancel_update_download(),
        UiCommand::InstallUpdateAndRestart => state.install_downloaded_update(),
        UiCommand::OpenUpdateInBrowser => {}
        UiCommand::StartBackfillOcr => {
            if state.ocr_backfill_progress.is_some() {
                state.pool.cancel_backfill();
                return;
            }
            let missing = state.db.count_images_missing_ocr();
            if missing <= 0 {
                let message = tr(&lang, "BackfillOcrNone").to_string();
                state.set_toast(message);
            } else {
                let total = missing as usize;
                state.ocr_backfill_progress = Some((0, total));
                if !state.pool.request_backfill(total) {
                    state.ocr_backfill_progress = None;
                }
                state.invalidate();
            }
        }

        UiCommand::LanCopyUrl => {
            let url = state.lan.url.clone();
            if !url.is_empty() && state.clip_flow.copy_text(&url) {
                let message = tr(&lang, "ToastCopied").to_string();
                state.set_toast(message);
            }
        }
        UiCommand::LanSelectAdapter(target_ip) => select_lan_adapter(state, target_ip),
        UiCommand::LanHideOverlay => {
            state.overlay = crate::contracts::ActiveOverlay::None;
            state.invalidate();
        }
        UiCommand::LanStopService => {
            state.lan_flow.stop();
            state.lan = crate::host::types::LanViewState::default();
            state.lan_port = 0;
            state.lan_token.clear();
            state.overlay = crate::contracts::ActiveOverlay::None;
            state.invalidate();
        }
        UiCommand::OverlayCancel => {
            state.overlay = crate::contracts::ActiveOverlay::None;
            state.focused = crate::contracts::FocusedField::None;
            state.invalidate();
        }
        UiCommand::AddTagSave => save_tag(state),

        UiCommand::TrimMemoryNow => {
            state.thumbs.clear();
            trim_working_set();
            state.memory_text = win::memory::get_formatted_memory_usage();
            let message = state.memory_text.clone();
            state.set_toast(message);
        }
    }
}

pub(crate) fn toggle_external_batch(state: &mut HostState) {
    let lang = state.lang.clone();
    if state.external_batch_active {
        state.external_batch_active = false;
        state.external_batch_items.clear();
        play_copy_cue_in(&state.settings_mgr.settings, Some(&state.db.storage_dir()));
        let message = tr(&lang, "ExtBatchOffToast").to_string();
        state.set_toast(message);
    } else {
        state.external_batch_items.clear();
        state.external_batch_active = true;
        play_pop_cue(&state.settings_mgr.settings);
        let message = tr(&lang, "ExtBatchOnToast").to_string();
        state.set_toast(message);
    }
    state.update_tray_tooltip();
}

fn post_close(state: &HostState) {
    if state.hwnd.0.is_null() {
        return;
    }
    unsafe {
        let _ = PostMessageW(state.hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}

fn refresh_lan_adapters() -> Vec<crate::contracts::LanAdapterView> {
    win::sys_ctrl::list_lan_adapters()
        .into_iter()
        .map(|a| crate::contracts::LanAdapterView {
            label: a.label,
            ip: a.ip,
            is_overlay_vpn: a.is_overlay_vpn,
        })
        .collect()
}

fn start_lan_on_ip(state: &mut HostState, target_ip: String, show_risk_toast: bool) -> bool {
    let settings = &state.settings_mgr.settings;
    let trimmed = settings.lan_peer_pin.trim();
    let (peer_pin, legacy_pin_skipped) = if trimmed.is_empty() {
        (None, false)
    } else if let Ok(valid) = domain::lan_crypto::validate_peer_pin(trimmed) {
        (Some(valid.to_string()), false)
    } else {
        // Keep HTTP QR sync available for users upgrading from a legacy 6-digit PIN.
        (None, true)
    };
    let bind_ip = if !target_ip.trim().is_empty() && target_ip != "127.0.0.1" {
        target_ip.clone()
    } else {
        "0.0.0.0".to_string()
    };
    let allow_cgnat_peers = target_ip
        .parse::<std::net::IpAddr>()
        .is_ok_and(domain::lan_sync::is_cgnat_ip);
    let config = LanFlowConfig {
        bind_ip,
        advertise_ip: target_ip.clone(),
        preferred_port: domain::lan_sync::DEFAULT_HTTP_PORT,
        auto_mask: settings.masks_sensitive(),
        allow_cgnat_peers,
        peer_pin,
        request_timeout_ms: 3_000,
        lang: state.lang.clone(),
    };
    if let Err(err) = state.lan_flow.start(state.db.clone(), state.hwnd, config) {
        state.set_toast(err);
        return false;
    }
    state.lan.active_ip = target_ip;
    state.lan_flow.set_paused(state.clip_flow.is_paused());
    state.sync_lan_view();
    if show_risk_toast {
        let risk = tr(&state.lang, "LanSyncHttpRiskNotice");
        let notice = if legacy_pin_skipped {
            format!("{} · {risk}", tr(&state.lang, "LanLegacyPinSkippedNotice"))
        } else {
            risk.to_string()
        };
        state.set_toast(notice);
    }
    true
}

fn select_lan_adapter(state: &mut HostState, target_ip: String) {
    if target_ip.trim().is_empty()
        || (state.lan_flow.is_running() && state.lan.active_ip == target_ip)
    {
        return;
    }
    let prev_ip = state.lan.active_ip.clone();
    let was_running = state.lan_flow.is_running();
    state.lan_flow.stop();
    if start_lan_on_ip(state, target_ip.clone(), false) {
        let label = state
            .lan
            .adapters
            .iter()
            .find(|a| a.ip == target_ip)
            .map(|a| a.label.clone())
            .unwrap_or_else(|| target_ip.clone());
        let msg = tr_fmt2(&state.lang, "LanSyncAdapterSwitched", &label, &target_ip);
        state.set_toast(msg);
        state.overlay = crate::contracts::ActiveOverlay::LanSync;
        state.invalidate();
    } else {
        if was_running && !prev_ip.is_empty() && prev_ip != target_ip {
            let err_toast = state.toast.clone();
            let _ = start_lan_on_ip(state, prev_ip, false);
            state.toast = err_toast;
        }
        state.invalidate();
    }
}

fn toggle_lan(state: &mut HostState) {
    if state.overlay == crate::contracts::ActiveOverlay::LanSync {
        state.overlay = crate::contracts::ActiveOverlay::None;
        state.invalidate();
        return;
    }
    state.lan.adapters = refresh_lan_adapters();
    if !state.lan_flow.is_running() {
        let initial_ip = state
            .lan
            .adapters
            .first()
            .map(|a| a.ip.clone())
            .unwrap_or_else(win::sys_ctrl::get_best_lan_ip);
        if !start_lan_on_ip(state, initial_ip, true) {
            return;
        }
    }
    state.lan_flow.set_paused(state.clip_flow.is_paused());
    state.sync_lan_view();
    state.overlay = crate::contracts::ActiveOverlay::LanSync;
    state.invalidate();
}

fn toggle_mask(state: &mut HostState, id: i64) {
    if let Some(position) = state.revealed_masks.iter().position(|value| *value == id) {
        state.revealed_masks.remove(position);
    } else {
        state.revealed_masks.push(id);
    }
}

/// Validates a card image path against `images/<safe_name>`.
fn safe_card_image_path(state: &HostState, card: &CardViewItem) -> Option<std::path::PathBuf> {
    let name = Path::new(&card.full_image_path)
        .file_name()
        .and_then(|name| name.to_str())?;
    crate::host::types::safe_image_path(&state.image_root(), name)
}

fn request_ocr(state: &mut HostState, id: i64) {
    let Some(card) = state.card(id).filter(|card| card.is_image()).cloned() else {
        return;
    };
    if !card.ocr_text.trim().is_empty() {
        let _ = state.clip_flow.copy_text(&card.ocr_text);
        play_copy_cue_in(&state.settings_mgr.settings, Some(&state.db.storage_dir()));
        let message = tr_fmt1(
            &state.lang,
            "OcrCopiedToast",
            card.ocr_text.trim().chars().count(),
        );
        state.set_toast(message);
        return;
    }
    if let Some(path) = safe_card_image_path(state, &card) {
        state.pool.request_ocr(id, &path, true);
    }
}

fn pin_card(state: &mut HostState, id: i64) {
    let Some(card) = state.card(id).cloned() else {
        return;
    };
    if !card.is_image() {
        return;
    }
    let Some(path) = safe_card_image_path(state, &card) else {
        return;
    };
    if state.pins.spawn_image(&path).is_some() {
        let message = tr(&state.lang, "ToastPinOpened").to_string();
        state.set_toast(message);
    }
}

fn open_card_url_host(host: &Rc<RefCell<HostState>>, id: i64) {
    let snapshot = {
        let Ok(guard) = host.try_borrow() else {
            return;
        };
        let Some(card) = guard.card(id) else {
            return;
        };
        let meta = analyze_card_meta(&card.content, card.is_image(), card.is_file());
        meta.extracted_url.map(|url| (url, guard.lang.clone()))
    };
    let Some((url, lang)) = snapshot else {
        return;
    };
    if win::sys_ctrl::open_external_http_url(&url) {
        if let Ok(mut guard) = host.try_borrow_mut() {
            let message = tr(&lang, "ToastUrlOpened").to_string();
            guard.set_toast(message);
        }
    }
}

fn reveal_card_in_explorer_host(host: &Rc<RefCell<HostState>>, id: i64) {
    let snapshot = {
        let Ok(guard) = host.try_borrow() else {
            return;
        };
        let Some(card) = guard.card(id) else {
            return;
        };
        (
            card.content.clone(),
            card.is_image(),
            card.is_file(),
            guard.lang.clone(),
        )
    };
    let (content, is_image, is_file, lang) = snapshot;
    let target = if is_file {
        content
            .lines()
            .map(str::trim)
            .filter(|line| {
                !line.is_empty() && win::sys_ctrl::validate_explorer_reveal_path(line).is_some()
            })
            .find(|line| Path::new(line).exists())
            .map(str::to_string)
    } else {
        analyze_card_meta(&content, is_image, is_file).extracted_local_path
    };
    let key = if let Some(path) = target {
        if win::sys_ctrl::reveal_in_explorer(&path) {
            "ToastRevealed"
        } else {
            "ToastFileNotFound"
        }
    } else {
        "ToastFileNotFound"
    };
    if let Ok(mut guard) = host.try_borrow_mut() {
        let message = tr(&lang, key).to_string();
        guard.set_toast(message);
    }
}

fn send_card_email_host(host: &Rc<RefCell<HostState>>, id: i64) {
    let snapshot = {
        let Ok(guard) = host.try_borrow() else {
            return;
        };
        let Some(card) = guard.card(id) else {
            return;
        };
        let meta = analyze_card_meta(&card.content, card.is_image(), card.is_file());
        meta.extracted_email
            .map(|email| (email, guard.lang.clone()))
    };
    let Some((email, lang)) = snapshot else {
        return;
    };
    let key = if win::sys_ctrl::open_mailto(&email) {
        "ToastEmailOpened"
    } else {
        "ToastEmailOpenFailed"
    };
    if let Ok(mut guard) = host.try_borrow_mut() {
        let message = tr(&lang, key).to_string();
        guard.set_toast(message);
    }
}

fn open_update_in_browser_host(host: &Rc<RefCell<HostState>>) {
    let url = {
        let Ok(guard) = host.try_borrow() else {
            return;
        };
        let fallback = format!("https://github.com/{}/releases", win::updater::GITHUB_REPO);
        let candidate = guard
            .update
            .release
            .as_ref()
            .map(|r| r.html_url.as_str())
            .filter(|u| !u.trim().is_empty())
            .unwrap_or(&fallback);
        if win::updater::validate_update_url(candidate, win::updater::UpdateUrlPolicy::StrictGitHub)
            .is_ok()
        {
            candidate.to_string()
        } else {
            fallback
        }
    };
    win::sys_ctrl::open_external_http_url(&url);
}

fn add_app_policy_manual(host: &Rc<RefCell<HostState>>) {
    let _modal = begin_modal(host);
    let (theme, lang) = {
        let Ok(guard) = host.try_borrow() else {
            return;
        };
        (guard.settings_mgr.settings.theme_mode, guard.lang.clone())
    };
    let prompts = vec![domain::macros::TemplateInputPrompt {
        key: "process".to_string(),
        label: tr(&lang, "AppPolicyAddPrompt").to_string(),
        default_value: String::new(),
    }];
    let result = show_input_dialog(
        &prompts,
        theme,
        &lang,
        InputDialogOptions {
            title: Some(tr(&lang, "AppPolicyAddTitle").to_string()),
            masked_fields: vec![false],
        },
    );
    if !result.confirmed {
        return;
    }
    let raw = result
        .values
        .get("process")
        .map(String::as_str)
        .unwrap_or("");
    let normalized = domain::app_policy::normalize_process_name(raw);
    let Ok(mut guard) = host.try_borrow_mut() else {
        return;
    };
    if normalized.is_empty() {
        let message = tr(&guard.lang, "ToastAppPolicyInvalid").to_string();
        guard.set_toast(message);
        return;
    }
    let rule = AppPolicyRule {
        process_name: normalized.clone(),
        display_name: domain::app_policy::friendly_app_name(&normalized, ""),
        flags: AppPolicyFlags::NONE,
        origin: AppPolicyOrigin::User,
        updated_at: domain::models::now_iso_string(),
    };
    if let Err(err) = guard.db.upsert_app_policy(&rule) {
        guard.set_toast(err.to_string());
    } else {
        guard.refresh_app_policies();
        let message = tr_fmt1(&guard.lang, "ToastAppPolicyAdded", &normalized);
        guard.set_toast(message);
    }
}

fn import_custom_sound_wav(host: &Rc<RefCell<HostState>>) {
    let _modal = begin_modal(host);
    let (hwnd, lang, storage_dir) = {
        let Ok(guard) = host.try_borrow() else {
            return;
        };
        (
            guard.settings_dialog_owner_hwnd(),
            guard.lang.clone(),
            guard.db.storage_dir(),
        )
    };
    let Some(picked) = pick_open_file(hwnd, "WAV Audio", "*.wav") else {
        return;
    };
    let res = import_custom_wav(&picked, &storage_dir.join("sounds"));
    let Ok(mut guard) = host.try_borrow_mut() else {
        return;
    };
    match res {
        Ok(file_name) => {
            guard.settings_mgr.settings.custom_sound_path = format!("sounds/{file_name}");
            guard.settings_mgr.settings.sound_preset = domain::models::SoundPreset::Custom;
            if !guard.settings_mgr.settings.effective_copy_sound_enabled()
                && !guard.settings_mgr.settings.effective_paste_sound_enabled()
            {
                guard.settings_mgr.settings.copy_sound_enabled = Some(true);
                guard.settings_mgr.settings.paste_sound_enabled = Some(true);
                guard.settings_mgr.settings.enable_sound_effects = true;
            }
            guard.apply_settings_change();
            play_copy_cue_in(&guard.settings_mgr.settings, Some(&storage_dir));
            let message = tr(&lang, "ToastWavImported").to_string();
            guard.set_toast(message);
        }
        Err(_) => {
            let message = tr(&lang, "ToastWavImportFailed").to_string();
            guard.set_toast(message);
        }
    }
}

fn enqueue_cards(state: &mut HostState, cards: &[CardViewItem], lang: &str) {
    let mut added = 0usize;
    for card in cards {
        if !state.paste_queue.iter().any(|queued| queued.id == card.id) {
            state.paste_queue.push(card.clone());
            added += 1;
        }
    }
    if added > 0 {
        let message = tr_fmt1(lang, "MultiQueuedToast", added);
        state.set_toast(message);
    }
    state.invalidate();
}

fn copy_multi_borrowed(state: &mut HostState, paste: bool) {
    let ids = state.selected_ids();
    if ids.is_empty() {
        return;
    }
    let Ok(full_items) = state.db.get_items_by_ids(&ids) else {
        return;
    };
    let items: Vec<ClipboardItem> = ids
        .iter()
        .filter_map(|id| full_items.iter().find(|it| it.id == *id).cloned())
        .collect();
    if items.is_empty() {
        return;
    }
    let target = state.target_hwnd;
    if paste && !target.0.is_null() {
        let keep_open = state.is_sidebar() && state.is_pinned;
        if !keep_open {
            state.hide_window_immediate();
        }
        let (ok, as_files) = paste_multiple_items_to_target_with_policy(
            &items,
            target,
            &state.settings_mgr.settings,
            state.clip_flow.guard(),
            Some(&state.app_policies),
            || {},
        );
        if ok {
            for item in &items {
                let _ = state.db.record_item_used(item.id);
            }
            state.refresh_cards();
            state.clip_flow.sync_clipboard_sequence();
            state.clear_multi_select();
            if keep_open {
                let lang = state.lang.clone();
                let message = if as_files {
                    tr_fmt1(&lang, "MultiFilesCopiedToast", items.len())
                } else {
                    tr_fmt1(&lang, "MultiCopiedToast", items.len())
                };
                state.set_toast(message);
            } else {
                state.invalidate();
            }
        }
        return;
    }
    let (ok, as_files) = copy_multiple_items_to_clipboard(
        &items,
        &state.settings_mgr.settings,
        state.clip_flow.guard(),
    );
    if ok {
        for item in &items {
            let _ = state.db.record_item_used(item.id);
        }
        state.refresh_cards();
        state.clip_flow.sync_clipboard_sequence();
        if paste {
            state.clear_multi_select();
        }
        play_copy_cue_in(&state.settings_mgr.settings, Some(&state.db.storage_dir()));
        let lang = state.lang.clone();
        let message = if as_files {
            tr_fmt1(&lang, "MultiFilesCopiedToast", items.len())
        } else {
            tr_fmt1(&lang, "MultiCopiedToast", items.len())
        };
        state.set_toast(message);
    }
}

fn apply_card_choice(state: &mut HostState, id: i64, choice: CardMenuChoice) {
    match choice {
        CardMenuChoice::Copy
        | CardMenuChoice::CopySingleLine
        | CardMenuChoice::PastePlain
        | CardMenuChoice::EditNote
        | CardMenuChoice::SaveImageAsPng
        | CardMenuChoice::OpenUrl
        | CardMenuChoice::RevealInExplorer
        | CardMenuChoice::SendEmail => {}
        CardMenuChoice::FormatJson => {
            let Some(content) = state.card(id).map(|card| card.content.clone()) else {
                return;
            };
            if let Some(pretty) = try_format_json(&content) {
                if state.clip_flow.copy_text(&pretty) {
                    play_copy_cue_in(&state.settings_mgr.settings, Some(&state.db.storage_dir()));
                    let message = tr(&state.lang, "ToastJsonFormatted").to_string();
                    state.set_toast(message);
                }
            }
        }
        CardMenuChoice::PinScreen => pin_card(state, id),
        CardMenuChoice::ExtractOcr => request_ocr(state, id),
        CardMenuChoice::ToggleMask => toggle_mask(state, id),
        CardMenuChoice::ToggleQueue => toggle_queue(state, id),
        CardMenuChoice::TogglePin => {
            let _ = state.db.toggle_pin(id);
            state.reload_all();
        }
        CardMenuChoice::ToggleFavorite => {
            let _ = state.db.toggle_favorite(id);
            state.reload_all();
        }
        CardMenuChoice::AssignTag(tag) => {
            let _ = state.db.set_item_custom_tag(id, &tag);
            state.reload_all();
        }
        CardMenuChoice::ClearTag => {
            let _ = state.db.set_item_custom_tag(id, "");
            state.reload_all();
        }
        CardMenuChoice::CreateNewTag => {
            state.add_tag_name.clear();
            state.add_tag_icon.set_text("#");
            state.add_tag_template.clear();
            state.overlay = crate::contracts::ActiveOverlay::AddTag;
            state.focused = crate::contracts::FocusedField::AddTagName;
        }
        CardMenuChoice::Delete => {
            delete_cards_with_undo(state, &[id]);
        }
    }
    state.invalidate();
}

fn delete_cards_with_undo(state: &mut HostState, ids: &[i64]) {
    if ids.is_empty() {
        return;
    }
    let snapshots = state.db.get_items_by_ids(ids).unwrap_or_default();
    let mut deleted_items = Vec::new();
    let mut removed_ids = Vec::new();
    let mut has_image = false;
    for id in ids {
        if state.db.delete_item(*id).is_ok() {
            removed_ids.push(*id);
            if let Some(item) = snapshots.iter().find(|it| it.id == *id) {
                if item.is_image() {
                    has_image = true;
                }
                deleted_items.push(item.clone());
            }
        }
    }
    if removed_ids.is_empty() {
        return;
    }
    state.cascade_remove(&removed_ids);
    if !deleted_items.is_empty() {
        let count = deleted_items.len();
        state.record_undo_delete(deleted_items);
        let message = if state.lang == "en-US" {
            format!("Deleted {count} item(s) — press Ctrl+Z within 5s to undo")
        } else {
            format!("已删除 {count} 条，5 秒内按 Ctrl+Z 撤销")
        };
        state.set_toast(message);
    }
    // Keep image files around during the 5s undo window (orphan GC also enforces
    // a 15s minimum age); immediately schedule GC only for non-image deletions.
    if !has_image {
        state.pool.request_gc();
    }
}

/// Restores the most recently deleted card batch if still within the 5s undo window.
pub fn undo_last_delete(state: &mut HostState) -> bool {
    let Some(items) = state.take_valid_undo_delete() else {
        return false;
    };
    let count = items.len();
    match state.db.restore_items(&items) {
        Ok(restored) if restored > 0 => {
            state.reload_all();
            let message = if state.lang == "en-US" {
                format!("Restored {restored} deleted item(s)")
            } else {
                format!("已撤销删除，恢复 {restored} 条记录")
            };
            state.set_toast(message);
            true
        }
        Ok(_) => false,
        Err(err) => {
            let message = if state.lang == "en-US" {
                format!("Failed to restore {count} item(s): {err}")
            } else {
                format!("撤销删除失败：{err}")
            };
            state.set_toast(message);
            false
        }
    }
}

fn toggle_queue(state: &mut HostState, id: i64) {
    if let Some(position) = state.paste_queue.iter().position(|card| card.id == id) {
        state.paste_queue.remove(position);
        return;
    }
    if let Some(card) = state.card(id).cloned() {
        state.paste_queue.push(card);
    }
}

fn save_tag(state: &mut HostState) {
    let name = state.add_tag_name.text.trim().to_string();
    let icon = state.add_tag_icon.text.trim().to_string();
    let template = state.add_tag_template.text.trim().to_string();
    if name.is_empty() {
        return;
    }
    let _ = state.db.add_custom_tag(&name, &icon);
    if !template.is_empty() {
        let summary = template
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or(&template)
            .chars()
            .take(60)
            .collect();
        let mut item = ClipboardItem {
            item_type: ItemType::Text,
            content: template.clone(),
            summary,
            source_app: "Template".to_string(),
            custom_tag: name.clone(),
            char_count: template.chars().count() as i64,
            sha256: domain::models::sha256_hex(template.as_bytes()),
            ..Default::default()
        };
        let _ = state.db.insert_item(&mut item);
    }
    state.add_tag_name.clear();
    state.add_tag_template.clear();
    state.overlay = crate::contracts::ActiveOverlay::None;
    state.focused = crate::contracts::FocusedField::None;
    state.reload_all();
    state.invalidate();
}

fn apply_setting_patch(state: &mut HostState, patch: SettingPatch) {
    match patch {
        SettingPatch::Theme(value) => state.settings_mgr.settings.theme_mode = value,
        SettingPatch::WindowMode(value) => state.settings_mgr.settings.window_mode = value,
        SettingPatch::Backdrop(value) => state.settings_mgr.settings.backdrop_material = value,
        SettingPatch::MonitorStrategy(value) => {
            state.settings_mgr.settings.monitor_strategy = value
        }
        SettingPatch::Language(value) => state.settings_mgr.settings.language = value,
        SettingPatch::DockEdge(value) => state.settings_mgr.settings.dock_edge = value,
        SettingPatch::SidebarHeight(value) => {
            state.settings_mgr.settings.sidebar_height_percent = value.clamp(45, 100);
        }
        SettingPatch::SidebarVerticalAlign(value) => {
            state.settings_mgr.settings.sidebar_vertical_align = value;
        }
        SettingPatch::HoverPreview(value) => {
            state.settings_mgr.settings.enable_hover_preview = value
        }
        SettingPatch::StartWithWindows(value) => {
            state.cancel_pending_autostart_sync();
            if set_start_with_windows(value) {
                state.settings_mgr.settings.start_with_windows = value;
            }
        }
        SettingPatch::SoundEffects(value) => {
            state.settings_mgr.settings.enable_sound_effects = value;
            state.settings_mgr.settings.copy_sound_enabled = Some(value);
            state.settings_mgr.settings.paste_sound_enabled = Some(value);
        }
        SettingPatch::CopySoundEnabled(value) => {
            state.settings_mgr.settings.copy_sound_enabled = Some(value);
            state.settings_mgr.settings.enable_sound_effects =
                value || state.settings_mgr.settings.effective_paste_sound_enabled();
        }
        SettingPatch::PasteSoundEnabled(value) => {
            state.settings_mgr.settings.paste_sound_enabled = Some(value);
            state.settings_mgr.settings.enable_sound_effects =
                value || state.settings_mgr.settings.effective_copy_sound_enabled();
        }
        SettingPatch::SoundPreset(preset) => {
            state.settings_mgr.settings.sound_preset = preset;
            let custom = if preset == domain::models::SoundPreset::Custom
                && !state
                    .settings_mgr
                    .settings
                    .custom_sound_path
                    .trim()
                    .is_empty()
            {
                let p = state
                    .db
                    .storage_dir()
                    .join(state.settings_mgr.settings.custom_sound_path.trim());
                std::fs::read(p).ok()
            } else {
                None
            };
            win::sound::play_cue_with_preset(
                &state.settings_mgr.settings,
                true,
                SoundCueKind::Copy,
                preset,
                custom.as_deref(),
            );
        }
        SettingPatch::FullscreenDnd(value) => {
            state.settings_mgr.settings.enable_fullscreen_dnd = value;
        }
        SettingPatch::ManualDnd(value) => state.settings_mgr.settings.is_manual_dnd_mode = value,
        SettingPatch::AutoMask(value) => {
            state.settings_mgr.settings.auto_mask_sensitive_data = value;
            state.settings_mgr.settings.sensitive_handling = Some(if value {
                SensitiveHandling::Mask
            } else {
                SensitiveHandling::Show
            });
        }
        SettingPatch::SensitiveHandling(mode) => {
            state.settings_mgr.settings.sensitive_handling = Some(mode);
            state.settings_mgr.settings.auto_mask_sensitive_data = mode != SensitiveHandling::Show;
        }
        SettingPatch::SortMode(mode) => {
            state.settings_mgr.settings.sort_mode = mode;
            state.selected_index = 0;
            state.list_scroll_y = 0.0;
            state.refresh_cards();
        }
        SettingPatch::CardDensity(value) => {
            state.settings_mgr.settings.card_density = value;
        }
        SettingPatch::CopyThenHide(value) => {
            state.settings_mgr.settings.copy_then_hide = value;
        }
        SettingPatch::ClearFiltersOnOpen(value) => {
            state.settings_mgr.settings.clear_filters_on_open = value;
        }
        SettingPatch::ScrollToTopOnOpen(value) => {
            state.settings_mgr.settings.scroll_to_top_on_open = value;
        }
        SettingPatch::IgnorePasswordManagers(value) => {
            state.settings_mgr.settings.ignore_password_managers = value;
        }
        SettingPatch::Deduplicate(value) => state.settings_mgr.settings.deduplicate_on_copy = value,
        SettingPatch::MaxHistory(value) => {
            let normalized = if value <= 0 {
                0
            } else {
                value.clamp(20, 200_000)
            };
            state.settings_mgr.settings.max_history_count = normalized;
            if normalized > 0 {
                let _ = state.db.prune_old_items(normalized);
                state.pool.request_gc();
                state.reload_all();
            }
        }
        SettingPatch::MaxStorageMb(mb) => {
            let prev = state.settings_mgr.settings.max_storage_mb;
            let normalized = match mb {
                0 | 512 | 1024 | 2048 | 4096 | 8192 => mb,
                other => other.min(1_048_576),
            };
            state.settings_mgr.settings.max_storage_mb = normalized;
            state.pool.set_max_storage_mb(normalized);
            let lowered = normalized > 0 && (prev == 0 || normalized < prev);
            if lowered {
                let _ = state.pool.submit(WorkerRequest::PruneExpired {
                    retention_days: state.settings_mgr.settings.history_retention_days,
                });
            }
        }
        SettingPatch::MaxTextMb(mb) => {
            let normalized = match mb {
                2 | 8 | 16 => mb,
                0 => 8,
                other => other.clamp(1, 64),
            };
            state.settings_mgr.settings.max_text_mb = normalized;
            state
                .clip_flow
                .set_settings(state.settings_mgr.settings.clone());
        }
        SettingPatch::MaxImageMb(mb) => {
            let normalized = match mb {
                0 | 4 | 8 | 16 | 32 => mb,
                other => other.min(1024),
            };
            state.settings_mgr.settings.max_image_mb = normalized;
            state
                .clip_flow
                .set_settings(state.settings_mgr.settings.clone());
        }
        SettingPatch::CloseAction(value) => state.settings_mgr.settings.close_action = value,
        SettingPatch::DoubleClickAction(value) => {
            state.settings_mgr.settings.double_click_action = value;
        }
        SettingPatch::HideOnDeactivate(value) => {
            state.settings_mgr.settings.hide_on_deactivate = value;
        }
        SettingPatch::FollowAppDir(follow) => {
            match state
                .settings_mgr
                .set_follow_app_directory_with_db_and_protector(
                    follow,
                    true,
                    Some(state.db.as_ref()),
                    HostState::protect_lan_pin,
                ) {
                Ok(true) => {
                    let dir = state.settings_mgr.storage_dir();
                    if let Err(err) = state.db.switch_storage_directory(&dir) {
                        state.set_toast(err.to_string());
                    } else {
                        state.config.database_root = dir.clone();
                        state.config.image_root = dir.join("images");
                        state.thumbs.clear();
                        state.reload_all();
                    }
                }
                Ok(false) => {}
                Err(err) => state.set_toast(err.to_string()),
            }
        }
        SettingPatch::HideTrayAndTaskbar(value) => {
            if state.settings_mgr.settings.hide_tray_and_taskbar != value
                || state.pending_tray_taskbar_sync
            {
                state.cancel_pending_tray_taskbar_sync();
                state.settings_mgr.settings.hide_tray_and_taskbar = value;
                state.sync_tray_visibility();
                state.apply_taskbar_visibility_change();
            }
        }
        SettingPatch::HistoryRetentionDays(days) => {
            let prev = state.settings_mgr.settings.history_retention_days;
            let normalized = match days {
                30 | 90 | 180 => days,
                d if d <= 0 => 0,
                other => other.clamp(1, 3650),
            };
            state.settings_mgr.settings.history_retention_days = normalized;
            let shortened = normalized > 0 && (prev <= 0 || normalized < prev);
            if shortened {
                let _ = state.pool.submit(WorkerRequest::PruneExpired {
                    retention_days: normalized,
                });
            }
        }
        SettingPatch::AutoCheckUpdate(value) => {
            state.settings_mgr.settings.auto_check_update = value;
        }
        SettingPatch::Hotkey { modifiers, key } => {
            state.settings_mgr.settings.hotkey_modifiers = modifiers;
            state.settings_mgr.settings.hotkey_key = key;
        }
        SettingPatch::Opacity(value) => {
            state.settings_mgr.settings.window_opacity =
                domain::theme::normalize_window_opacity(value);
        }
    }
}

fn copy_diagnostics(state: &mut HostState) {
    let install_kind = match state.update.install_kind {
        win::updater::InstallKind::Installer => "installed",
        win::updater::InstallKind::Portable => "portable",
    };
    let stats = state.db.get_stats();
    let local_app_data = domain::settings::get_local_app_data_dir();
    let report = build_diagnostic_report(
        &state.settings_mgr.settings,
        stats,
        install_kind,
        win::sys_ctrl::windows_version_string(),
        state.settings_mgr.app_root(),
        &local_app_data,
    );
    let json = format_diagnostic_report_json(&report);
    // Must go through clip_flow.copy_text so self-write suppression prevents
    // the diagnostic report from being re-captured into clipboard history.
    if state.clip_flow.copy_text(&json) {
        play_copy_cue_in(&state.settings_mgr.settings, Some(&state.db.storage_dir()));
        let message = tr(&state.lang, "ToastDiagnosticsCopied").to_string();
        state.set_toast(message);
    }
}

fn toggle_bool_setting(state: &mut HostState, setting: BoolSetting) {
    let next = !setting.get(&state.settings_mgr.settings);
    state.settings_win.start_switch_anim(setting, next);
    match setting {
        BoolSetting::HoverPreview => {
            setting.set(&mut state.settings_mgr.settings, next);
            state.sync_hover_preview();
            state.mark_settings_dirty();
            state.invalidate_settings_only();
        }
        BoolSetting::HideOnDeactivate
        | BoolSetting::FullscreenDnd
        | BoolSetting::ManualDnd
        | BoolSetting::AutoCheckUpdate => {
            setting.set(&mut state.settings_mgr.settings, next);
            state.mark_settings_dirty();
            state.invalidate_settings_only();
        }
        BoolSetting::SoundEffects | BoolSetting::IgnorePasswordManagers => {
            setting.set(&mut state.settings_mgr.settings, next);
            state
                .clip_flow
                .set_settings(state.settings_mgr.settings.clone());
            state.mark_settings_dirty();
            state.invalidate_settings_only();
        }
        BoolSetting::Deduplicate => {
            setting.set(&mut state.settings_mgr.settings, next);
            state.pool.set_deduplicate_on_copy(next);
            state.mark_settings_dirty();
            state.invalidate_settings_only();
        }
        BoolSetting::AutoMask => {
            setting.set(&mut state.settings_mgr.settings, next);
            state.lan_flow.set_auto_mask(next);
            state.mark_settings_dirty();
            state.invalidate();
        }
        BoolSetting::StartWithWindows => {
            setting.set(&mut state.settings_mgr.settings, next);
            state.mark_settings_dirty();
            state.invalidate_settings_only();
            if !state.config.self_test {
                state.schedule_autostart_sync(next);
            }
        }
        BoolSetting::TakeoverWinV => {
            setting.set(&mut state.settings_mgr.settings, next);
            state.sync_win_v_takeover();
            state.sync_tray_visibility();
            state.mark_settings_dirty();
            state.invalidate_settings_only();
            let message = if state.lang == "en-US" {
                if next {
                    "Win + V takeover enabled (registry-free; turn off to restore Windows clipboard)"
                } else {
                    "Restored native Windows Win + V"
                }
            } else if next {
                "已接管 Win + V（免改注册表，关闭即恢复系统剪贴板）"
            } else {
                "已恢复系统原生 Win + V"
            };
            state.set_toast(message);
        }
        BoolSetting::HideTrayAndTaskbar => {
            setting.set(&mut state.settings_mgr.settings, next);
            state.apply_taskbar_ex_style();
            state.mark_settings_dirty();
            state.invalidate_settings_only();
            if state.config.self_test {
                state.pending_tray_taskbar_sync = false;
                state.sync_tray_visibility();
                state.sync_taskbar_button_ipc();
            } else {
                state.schedule_tray_taskbar_sync();
            }
        }
        BoolSetting::FollowAppDir => {
            if !state.settings_mgr.needs_follow_app_dir_migration(next) {
                setting.set(&mut state.settings_mgr.settings, next);
                state.mark_settings_dirty();
                state.invalidate_settings_only();
            } else {
                match state
                    .settings_mgr
                    .set_follow_app_directory_with_db_and_protector(
                        next,
                        true,
                        Some(state.db.as_ref()),
                        HostState::protect_lan_pin,
                    ) {
                    Ok(true) => {
                        let dir = state.settings_mgr.storage_dir();
                        if let Err(err) = state.db.switch_storage_directory(&dir) {
                            state.set_toast(err.to_string());
                        } else {
                            state.config.database_root = dir.clone();
                            state.config.image_root = dir.join("images");
                            state.thumbs.clear();
                            state.apply_settings_change();
                            state.reload_all();
                        }
                    }
                    Ok(false) => {
                        state.apply_settings_change();
                    }
                    Err(err) => {
                        setting.set(&mut state.settings_mgr.settings, !next);
                        state.settings_win.start_switch_anim(setting, !next);
                        state.set_toast(err.to_string());
                        state.invalidate_settings_only();
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::cvbak::{CvbakHeader, FullBackupManifest};

    #[test]
    fn format_byte_size_scales_units() {
        assert_eq!(format_byte_size(0), "0 B");
        assert_eq!(format_byte_size(512), "512 B");
        assert_eq!(format_byte_size(1536), "1.5 KB");
        assert_eq!(format_byte_size(2 * 1024 * 1024), "2.00 MB");
        assert_eq!(format_byte_size(3 * 1024 * 1024 * 1024), "3.00 GB");
    }

    #[test]
    fn format_full_backup_preview_includes_metadata_in_zh_and_en() {
        let info = FullBackupInfo {
            encrypted: true,
            header: CvbakHeader {
                format_version: 2,
                encryption: "password".to_string(),
                salt: String::new(),
                nonce: String::new(),
                pbkdf2_rounds: 210_000,
                manifest: FullBackupManifest {
                    format_version: 2,
                    app_version: "4.2.0".to_string(),
                    exported_at: "2026-12-23T03:00:00Z".to_string(),
                    encryption: "password".to_string(),
                    total_count: 120,
                    text_count: 90,
                    image_count: 25,
                    file_count: 5,
                    resource_bytes: 2 * 1024 * 1024,
                },
            },
        };
        let zh = format_full_backup_preview("zh-CN", &info);
        assert!(zh.contains("v2"));
        assert!(zh.contains("v4.2.0"));
        assert!(zh.contains("AES-256-GCM"));
        assert!(zh.contains("120"));
        assert!(zh.contains("90"));
        assert!(zh.contains("25"));
        assert!(zh.contains("5"));
        assert!(zh.contains("2.00 MB"));

        let mut plain_info = info;
        plain_info.encrypted = false;
        plain_info.header.encryption = "none".to_string();
        let en = format_full_backup_preview("en-US", &plain_info);
        assert!(en.contains("Unencrypted"));
        assert!(en.contains("Items: 120"));
        assert!(en.contains("2.00 MB"));
    }
}
