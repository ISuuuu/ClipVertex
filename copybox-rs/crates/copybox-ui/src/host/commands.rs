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

use copybox_core::card_meta::{analyze_card_meta, normalize_plain_text, try_format_json};
use copybox_core::i18n::{tr, tr_fmt1, tr_fmt2};
use copybox_core::macros::{
    contains_macro, expand_macros, extract_input_prompts, has_input_prompts,
};
use copybox_core::models::{ClipboardItem, CustomActionItem, ThemeKind};
use copybox_core::profile_backup::{export_package, import_package};
use copybox_win::clipboard::{clear_system_clipboard, get_clipboard_text};
use copybox_win::media::{control_media, MediaAction};
use copybox_win::memory::trim_working_set;
use copybox_win::paste::{
    copy_item_to_clipboard, copy_multiple_items_to_clipboard, merge_items_text,
    paste_item_to_target, paste_multiple_items_to_target,
};
use copybox_win::sound::{play_copy_cue, play_paste_cue};
use copybox_win::sys_ctrl::{
    execute_custom_action, open_system_uri, set_start_with_windows, toggle_master_mute,
    toggle_mic_mute, toggle_windows_theme,
};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    PostMessageW, SendMessageW, HTCAPTION, WM_CLOSE, WM_NCLBUTTONDOWN,
};

use crate::contracts::{CardViewItem, SettingPatch, UiCommand};
use crate::host::context_menu::{
    confirm_dialog, pick_folder, pick_open_file, pick_save_file, show_card_context_menu,
    show_tag_assign_menu, show_tag_delete_menu,
};
use crate::host::state::HostState;
use crate::host::template_dialog::show_template_dialog;
use crate::host::types::{CardMenuChoice, LanFlowConfig};

/// Marks the state as "inside a modal loop" for as long as it lives.
///
/// `WM_ACTIVATE` and hover previews consult this flag so a shell dialog or
/// tracked popup menu can never make the host hide itself underneath the menu.
struct ModalScope<'a>(&'a Rc<RefCell<HostState>>);

impl Drop for ModalScope<'_> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.0.try_borrow_mut() {
            guard.in_modal = false;
        }
    }
}

fn begin_modal(host: &Rc<RefCell<HostState>>) -> ModalScope<'_> {
    if let Ok(mut guard) = host.try_borrow_mut() {
        guard.in_modal = true;
    }
    ModalScope(host)
}

/// Entry point used by the window procedure and the host tests.
pub fn dispatch(host: &Rc<RefCell<HostState>>, command: UiCommand) {
    match command {
        UiCommand::CardContextMenu(id) => return open_card_menu(host, id),
        UiCommand::CardAssignTagMenu(id) => return open_tag_menu(host, id),
        UiCommand::CardCopy(id) => return copy_card(host, id, false),
        UiCommand::DeleteCustomTag(name) => return delete_custom_tag(host, &name),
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
    ClipboardItem {
        id: card.id,
        item_type: card.item_type,
        content: card.content.clone(),
        summary: card.summary.clone(),
        source_app: card.source_app.clone(),
        source_process: String::new(),
        created_at: card.created_at.clone(),
        is_pinned: card.is_pinned,
        char_count: card.char_count,
        sha256: copybox_core::lan_crypto::sha256_hex(card.content.as_bytes()),
        custom_tag: card.custom_tag.clone(),
        ocr_text: card.ocr_text.clone(),
        ocr_status: Default::default(),
        full_image_path: card.full_image_path.clone(),
        is_ocr_keyword_matched: card.is_ocr_keyword_matched,
    }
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

/// Copies a card to the clipboard (expanding macros and template prompts).
pub(crate) fn copy_card(host: &Rc<RefCell<HostState>>, id: i64, plain: bool) {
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
        copy_item_to_clipboard(
            &item,
            &state.settings_mgr.settings,
            state.clip_flow.guard(),
            None,
            plain,
        )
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
        if plain {
            text = normalize_plain_text(&text);
        }
        state.clip_flow.copy_text(&text)
    };
    if ok {
        play_copy_cue(&state.settings_mgr.settings);
        let message = tr(&state.lang, "ToastCopied").to_string();
        state.set_toast(message);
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
    {
        let Ok(mut guard) = host.try_borrow_mut() else {
            return;
        };
        guard.hide_window();
    }
    let Ok(guard) = host.try_borrow() else {
        return;
    };
    let state = &*guard;
    let item = to_item(card);
    let ok = paste_item_to_target(
        &item,
        target,
        &state.settings_mgr.settings,
        state.clip_flow.guard(),
        input_values,
        plain,
        || {},
    );
    if ok {
        play_paste_cue(&state.settings_mgr.settings);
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
        copy_item_to_clipboard(
            &item,
            &state.settings_mgr.settings,
            state.clip_flow.guard(),
            None,
            plain,
        )
    } else {
        let prior = if contains_macro(&item.content) {
            get_clipboard_text()
        } else {
            None
        };
        let mut text = expand_macros(&item.content, prior.as_deref(), input_values, &state.lang);
        if plain {
            text = normalize_plain_text(&text);
        }
        state.clip_flow.copy_text(&text)
    };
    if ok {
        play_copy_cue(&state.settings_mgr.settings);
        let message = tr(&state.lang, "ToastCopied").to_string();
        state.set_toast(message);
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
            state.settings_mgr.settings.auto_mask_sensitive_data,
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
        CardMenuChoice::PastePlain => paste_card(host, id, true),
        other => {
            let Ok(mut guard) = host.try_borrow_mut() else {
                return;
            };
            apply_card_choice(&mut guard, id, other);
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
        if state.card(id).is_none() {
            return;
        }
        (state.hwnd, state.lang.clone(), state.custom_tags.clone())
    };
    let (hwnd, lang, tags) = snapshot;
    let Some(tag) = show_tag_assign_menu(hwnd, &lang, &tags) else {
        return;
    };
    let Ok(mut guard) = host.try_borrow_mut() else {
        return;
    };
    let state = &mut *guard;
    let _ = state.db.set_item_custom_tag(id, &tag);
    state.reload_all();
    state.invalidate();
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
    state.reload_all();
    state.invalidate();
}

fn import_backup(host: &Rc<RefCell<HostState>>) {
    let _modal = begin_modal(host);
    let (hwnd, lang) = {
        let Ok(guard) = host.try_borrow() else {
            return;
        };
        (guard.hwnd, guard.lang.clone())
    };
    let Some(path) = pick_open_file(hwnd, "CopyBox Backup", "*.json") else {
        return;
    };
    let title = tr(&lang, "BtnImportBackup").to_string();
    let message = if lang == "en-US" {
        "Merge tags, pinned/tagged items and settings from this backup?"
    } else {
        "将合并备份中的标签、置顶/标签条目与设置，是否继续？"
    };
    if !confirm_dialog(hwnd, &title, message) {
        return;
    }
    // Second confirmation is mandatory because imported custom actions can run
    // arbitrary local commands (plan §4.6, process 2-A item 2).
    let actions_message = if lang == "en-US" {
        "The backup may contain custom quick commands. Import them too?"
    } else {
        "备份可能包含自定义快捷命令（可在本机执行），是否一并导入？"
    };
    let allow_actions = confirm_dialog(hwnd, &title, actions_message);

    let Ok(mut guard) = host.try_borrow_mut() else {
        return;
    };
    let state = &mut *guard;
    match import_package(
        &path,
        &mut state.settings_mgr,
        state.db.as_ref(),
        allow_actions,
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
    let hwnd = {
        let Ok(guard) = host.try_borrow() else {
            return;
        };
        guard.hwnd
    };
    let default_name = format!(
        "CopyBox_backup_{}.json",
        chrono::Local::now().format("%Y%m%d")
    );
    let Some(path) = pick_save_file(hwnd, "CopyBox Backup", "*.json", &default_name) else {
        return;
    };
    let Ok(mut guard) = host.try_borrow_mut() else {
        return;
    };
    let state = &mut *guard;
    match export_package(&path, &state.settings_mgr, state.db.as_ref()) {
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
    let (hwnd, lang) = {
        let Ok(guard) = host.try_borrow() else {
            return;
        };
        (guard.hwnd, guard.lang.clone())
    };
    let _ = lang;
    let Some(path) = pick_open_file(hwnd, "Image", "*.png;*.jpg;*.jpeg;*.webp;*.bmp") else {
        return;
    };
    let Ok(mut guard) = host.try_borrow_mut() else {
        return;
    };
    let state = &mut *guard;
    state.settings_mgr.settings.custom_background_image_path = path.to_string_lossy().to_string();
    state.apply_settings_change();
}

fn browse_storage_dir(host: &Rc<RefCell<HostState>>) {
    let _modal = begin_modal(host);
    let (hwnd, lang) = {
        let Ok(guard) = host.try_borrow() else {
            return;
        };
        (guard.hwnd, guard.lang.clone())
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
    let HostState {
        settings_mgr, db, ..
    } = state;
    let target = path.to_string_lossy().to_string();
    match settings_mgr.update_storage_directory_with_db(&target, true, Some(db.as_ref())) {
        Ok(true) => {
            let _ = db.switch_storage_directory(&path);
            state.apply_settings_change();
            state.reload_all();
        }
        Ok(false) => {}
        Err(err) => state.set_toast(err.to_string()),
    }
}

fn clear_history(host: &Rc<RefCell<HostState>>) {
    let _modal = begin_modal(host);
    let (hwnd, lang) = {
        let Ok(guard) = host.try_borrow() else {
            return;
        };
        (guard.hwnd, guard.lang.clone())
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
    let _ = state.db.prune_old_items(0);
    state.cascade_clear_all();
    state.invalidate();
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
        UiCommand::OpenSettings => {
            if state.is_sidebar() {
                state.sidebar_view = crate::contracts::SidebarView::Settings;
                state.overlay = crate::contracts::ActiveOverlay::None;
            } else {
                state.overlay = crate::contracts::ActiveOverlay::CenteredSettings;
            }
            state.invalidate();
        }
        UiCommand::CloseSettings => {
            state.sidebar_view = crate::contracts::SidebarView::Clipboard;
            state.overlay = crate::contracts::ActiveOverlay::None;
            state.sync_hw_timer();
            state.invalidate();
        }
        UiCommand::TogglePinWindow => {
            state.is_pinned = !state.is_pinned;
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
        UiCommand::MinimizeWindow => state.hide_window(),
        UiCommand::CloseWindow => {
            if state
                .settings_mgr
                .settings
                .close_action
                .eq_ignore_ascii_case("Exit")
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
                play_copy_cue(&state.settings_mgr.settings);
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
            state.multi_select_mode = !state.multi_select_mode;
            if !state.multi_select_mode {
                state.selected_card_ids.clear();
            }
            state.invalidate();
        }
        UiCommand::ToggleCardMultiSelect(index) => {
            if let Some(id) = state.cards.get(index).map(|card| card.id) {
                toggle_multi_id(state, id);
            }
        }
        UiCommand::MultiCopyMerged => copy_multi_borrowed(state, false),
        UiCommand::MultiPasteMerged => copy_multi_borrowed(state, true),
        UiCommand::MultiAddToQueue => {
            let cards = state.selected_items();
            enqueue_cards(state, &cards, &lang);
        }
        UiCommand::MultiDeleteSelected => {
            let ids = state.selected_ids();
            if ids.is_empty() {
                return;
            }
            for id in &ids {
                let _ = state.db.delete_item(*id);
            }
            state.cascade_remove(&ids);
            let message = tr_fmt1(&lang, "MultiDeletedToast", ids.len());
            state.set_toast(message);
        }
        UiCommand::ClearMultiSelect => {
            state.selected_card_ids.clear();
            state.multi_select_mode = false;
            state.invalidate();
        }
        UiCommand::CycleMultiCopySeparator => {
            let next = match state.settings_mgr.settings.multi_copy_separator.as_str() {
                "\n" => " ",
                " " => ", ",
                ", " => "\t",
                _ => "\n",
            };
            state.settings_mgr.settings.multi_copy_separator = next.to_string();
            state.mark_settings_dirty();
            state.invalidate();
        }
        UiCommand::ToggleExternalBatch => {
            state.external_batch_active = !state.external_batch_active;
            if !state.external_batch_active {
                state.external_batch_items.clear();
            }
            let key = if state.external_batch_active {
                "ExtBatchOnToast"
            } else {
                "ExtBatchOffToast"
            };
            let message = tr(&lang, key).to_string();
            state.set_toast(message);
        }
        UiCommand::ExternalBatchCopyMerged => {
            if state.external_batch_items.is_empty() {
                return;
            }
            let items = cards_to_items(&state.external_batch_items);
            let merged = merge_items_text(&items, &state.settings_mgr.settings);
            if state.clip_flow.copy_text(&merged) {
                play_copy_cue(&state.settings_mgr.settings);
                let message = tr_fmt1(&lang, "ExtBatchMergedToast", items.len());
                state.set_toast(message);
            }
        }
        UiCommand::ExternalBatchQueue => {
            let cards = state.external_batch_items.clone();
            enqueue_cards(state, &cards, &lang);
        }
        UiCommand::ExternalBatchStop => {
            state.external_batch_active = false;
            state.external_batch_items.clear();
            state.invalidate();
        }
        UiCommand::PasteNextQueue => {
            if state.paste_queue.is_empty() {
                return;
            }
            let card = state.paste_queue.remove(0);
            let target = state.target_hwnd;
            paste_item_direct_borrowed(state, &card, target);
        }
        UiCommand::ClearQueue => {
            state.paste_queue.clear();
            state.invalidate();
        }

        UiCommand::SelectCard(index) => {
            state.selected_index = index;
            state.invalidate();
        }
        UiCommand::CardToggleMask(id) => {
            toggle_mask(state, id);
        }
        UiCommand::CardRequestOcr(id) => request_ocr(state, id),
        UiCommand::CardPinScreen(id) => pin_card(state, id),
        UiCommand::CardOpenUrl(id) => open_card_url(state, id),
        UiCommand::CardCopy(_) => {}
        UiCommand::CardTogglePin(id) => {
            let _ = state.db.toggle_pin(id);
            state.reload_all();
            state.invalidate();
        }
        UiCommand::CardAssignTagMenu(_) | UiCommand::CardContextMenu(_) => {}
        UiCommand::CardDelete(id) => {
            let _ = state.db.delete_item(id);
            state.cascade_remove(&[id]);
            state.invalidate();
        }

        UiCommand::MediaPrev => {
            control_media(MediaAction::Previous);
            state.invalidate();
        }
        UiCommand::MediaPlayPause => {
            control_media(MediaAction::TogglePlayPause);
            state.media.is_playing = !state.media.is_playing;
            state.invalidate();
        }
        UiCommand::MediaNext => {
            control_media(MediaAction::Next);
            state.invalidate();
        }
        UiCommand::OpenSystemUri(uri) => {
            open_system_uri(map_system_uri(uri));
        }
        UiCommand::SysToggleWinTheme => {
            if let Some(light) = toggle_windows_theme() {
                let key = if light {
                    "ToastThemeToggledLight"
                } else {
                    "ToastThemeToggledDark"
                };
                let message = tr(&lang, key).to_string();
                state.set_toast(message);
            }
        }
        UiCommand::SysToggleMicMute => {
            if let Some(muted) = toggle_mic_mute() {
                let key = if muted {
                    "ToastMicMuted"
                } else {
                    "ToastMicUnmuted"
                };
                let message = tr(&lang, key).to_string();
                state.set_toast(message);
            }
        }
        UiCommand::SysClearClipboard => {
            if clear_system_clipboard() {
                let message = tr(&lang, "ToastClipboardCleared").to_string();
                state.set_toast(message);
            }
        }
        UiCommand::RunCustomAction(index) => {
            if let Some(action) = state
                .settings_mgr
                .settings
                .custom_actions
                .get(index)
                .cloned()
            {
                let _ = execute_custom_action(&action);
            }
        }
        UiCommand::DeleteCustomAction(index) => {
            if index < state.settings_mgr.settings.custom_actions.len() {
                state.settings_mgr.settings.custom_actions.remove(index);
                state.apply_settings_change();
            }
        }
        UiCommand::OpenAddActionOverlay => {
            state.add_action_name.clear();
            state.add_action_cmd.clear();
            state.add_action_hotkey.clear();
            state.add_action_activate = false;
            state.overlay = crate::contracts::ActiveOverlay::AddAction;
            state.focused = crate::contracts::FocusedField::AddActionName;
            state.invalidate();
        }
        UiCommand::SliderBrightness | UiCommand::SliderVolume => {}
        UiCommand::ToggleVolumeMute => {
            if let Some(muted) = toggle_master_mute() {
                state.vol_muted = muted;
                state.invalidate();
            }
        }

        UiCommand::UpdateSetting(patch) => {
            apply_patch(state, patch);
            state.apply_settings_change();
        }
        UiCommand::BrowseWallpaper
        | UiCommand::BrowseStorageDir
        | UiCommand::ImportBackup
        | UiCommand::ExportBackup
        | UiCommand::ClearHistoryConfirm => {}
        UiCommand::ExitApp => post_close(state),
        UiCommand::StartBackfillOcr => {
            state.ocr_backfill_progress = Some((0, 0));
            state.pool.request_backfill(50);
            state.invalidate();
        }

        UiCommand::LanCopyUrl => {
            let url = state.lan.url.clone();
            if !url.is_empty() && state.clip_flow.copy_text(&url) {
                let message = tr(&lang, "ToastCopied").to_string();
                state.set_toast(message);
            }
        }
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
        UiCommand::AddActionToggleActivate => {
            state.add_action_activate = !state.add_action_activate;
            state.invalidate();
        }
        UiCommand::AddActionSave => save_action(state),

        UiCommand::TrimMemoryNow => {
            trim_working_set();
            state.memory_text = copybox_win::memory::get_formatted_memory_usage();
            state.invalidate();
        }
    }
}

fn post_close(state: &HostState) {
    if state.hwnd.0.is_null() {
        return;
    }
    unsafe {
        let _ = PostMessageW(state.hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}

fn toggle_lan(state: &mut HostState) {
    if state.overlay == crate::contracts::ActiveOverlay::LanSync {
        state.overlay = crate::contracts::ActiveOverlay::None;
        state.invalidate();
        return;
    }
    if !state.lan_flow.is_running() {
        let settings = &state.settings_mgr.settings;
        let config = LanFlowConfig {
            bind_ip: copybox_win::sys_ctrl::get_best_lan_ip(),
            preferred_port: copybox_core::lan_sync::DEFAULT_HTTP_PORT,
            auto_mask: settings.auto_mask_sensitive_data,
            peer_pin: None,
            request_timeout_ms: 3_000,
        };
        if let Err(err) = state.lan_flow.start(state.db.clone(), state.hwnd, config) {
            state.set_toast(err);
            return;
        }
    }
    state.lan_flow.set_paused(state.clip_flow.is_paused());
    state.sync_lan_view();
    state.overlay = crate::contracts::ActiveOverlay::LanSync;
    state.invalidate();
}

fn toggle_multi_id(state: &mut HostState, id: i64) {
    state.multi_select_mode = true;
    if let Some(position) = state
        .selected_card_ids
        .iter()
        .position(|value| *value == id)
    {
        state.selected_card_ids.remove(position);
    } else {
        state.selected_card_ids.push(id);
    }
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
    let Some(path) = state
        .card(id)
        .filter(|card| card.is_image())
        .and_then(|card| safe_card_image_path(state, card))
    else {
        return;
    };
    state.pool.request_ocr(id, &path, true);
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

fn open_card_url(state: &mut HostState, id: i64) {
    let Some((content, is_image, is_file)) = state
        .card(id)
        .map(|card| (card.content.clone(), card.is_image(), card.is_file()))
    else {
        return;
    };
    let meta = analyze_card_meta(&content, is_image, is_file);
    if let Some(url) = meta.extracted_url {
        if copybox_win::sys_ctrl::open_external_http_url(&url) {
            let message = tr(&state.lang, "ToastUrlOpened").to_string();
            state.set_toast(message);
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
    let cards = state.selected_items();
    if cards.is_empty() {
        return;
    }
    let items = cards_to_items(&cards);
    let target = state.target_hwnd;
    if paste && !target.0.is_null() {
        state.hide_window();
        let (ok, _) = paste_multiple_items_to_target(
            &items,
            target,
            &state.settings_mgr.settings,
            state.clip_flow.guard(),
            || {},
        );
        if ok {
            play_paste_cue(&state.settings_mgr.settings);
        }
        return;
    }
    let (ok, as_files) = copy_multiple_items_to_clipboard(
        &items,
        &state.settings_mgr.settings,
        state.clip_flow.guard(),
    );
    if ok {
        play_copy_cue(&state.settings_mgr.settings);
        let lang = state.lang.clone();
        let message = if as_files {
            tr_fmt1(&lang, "MultiFilesCopiedToast", items.len())
        } else {
            tr_fmt1(&lang, "MultiCopiedToast", items.len())
        };
        state.set_toast(message);
    }
}

fn paste_item_direct_borrowed(
    state: &mut HostState,
    card: &CardViewItem,
    target: windows::Win32::Foundation::HWND,
) {
    let item = to_item(card);
    if target.0.is_null() {
        if copy_item_to_clipboard(
            &item,
            &state.settings_mgr.settings,
            state.clip_flow.guard(),
            None,
            false,
        ) {
            play_copy_cue(&state.settings_mgr.settings);
        }
        return;
    }
    state.hide_window();
    let ok = paste_item_to_target(
        &item,
        target,
        &state.settings_mgr.settings,
        state.clip_flow.guard(),
        None,
        false,
        || {},
    );
    if ok {
        play_paste_cue(&state.settings_mgr.settings);
    }
}

fn apply_card_choice(state: &mut HostState, id: i64, choice: CardMenuChoice) {
    match choice {
        CardMenuChoice::Copy | CardMenuChoice::PastePlain => {}
        CardMenuChoice::OpenUrl => open_card_url(state, id),
        CardMenuChoice::FormatJson => {
            let Some(content) = state.card(id).map(|card| card.content.clone()) else {
                return;
            };
            if let Some(pretty) = try_format_json(&content) {
                if state.clip_flow.copy_text(&pretty) {
                    play_copy_cue(&state.settings_mgr.settings);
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
            let _ = state.db.delete_item(id);
            state.cascade_remove(&[id]);
        }
    }
    state.invalidate();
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
    if name.is_empty() {
        return;
    }
    let _ = state.db.add_custom_tag(&name, &icon);
    state.add_tag_name.clear();
    state.add_tag_template.clear();
    state.overlay = crate::contracts::ActiveOverlay::None;
    state.focused = crate::contracts::FocusedField::None;
    state.reload_all();
    state.invalidate();
}

fn save_action(state: &mut HostState) {
    let name = state.add_action_name.text.trim().to_string();
    let command = state.add_action_cmd.text.trim().to_string();
    if name.is_empty() || command.is_empty() {
        return;
    }
    let action = CustomActionItem {
        name,
        command_or_path: command,
        icon: "\u{26A1}".to_string(),
        hotkey: state.add_action_hotkey.text.trim().to_string(),
        activate_existing_instance: state.add_action_activate,
        ..Default::default()
    };
    state.settings_mgr.settings.custom_actions.push(action);
    state.overlay = crate::contracts::ActiveOverlay::None;
    state.focused = crate::contracts::FocusedField::None;
    state.apply_settings_change();
}

fn map_system_uri(uri: crate::contracts::SystemUri) -> copybox_win::sys_ctrl::SystemUri {
    match uri {
        crate::contracts::SystemUri::WifiSettings => copybox_win::sys_ctrl::SystemUri::WifiSettings,
        crate::contracts::SystemUri::BluetoothSettings => {
            copybox_win::sys_ctrl::SystemUri::BluetoothSettings
        }
        crate::contracts::SystemUri::SystemSettings => {
            copybox_win::sys_ctrl::SystemUri::SystemSettings
        }
        crate::contracts::SystemUri::ScreenClip => copybox_win::sys_ctrl::SystemUri::ScreenClip,
    }
}

fn apply_patch(state: &mut HostState, patch: SettingPatch) {
    if let SettingPatch::ManualDnd(enabled) = &patch {
        state.apply_pause(*enabled);
    }
    let settings = &mut state.settings_mgr.settings;
    match patch {
        SettingPatch::Theme(value) => settings.theme_mode = value,
        SettingPatch::WindowMode(value) => settings.window_mode = value,
        SettingPatch::Backdrop(value) => settings.backdrop_material = value,
        SettingPatch::MonitorStrategy(value) => settings.monitor_strategy = value,
        SettingPatch::Language(value) => settings.language = value,
        SettingPatch::DockEdge(value) => settings.dock_edge = value,
        SettingPatch::SidebarHeight(value) => {
            settings.sidebar_height_percent = value.clamp(45, 100)
        }
        SettingPatch::SidebarVerticalAlign(value) => settings.sidebar_vertical_align = value,
        SettingPatch::HoverPreview(value) => settings.enable_hover_preview = value,
        SettingPatch::StartWithWindows(value) => {
            if set_start_with_windows(value) {
                settings.start_with_windows = value;
            }
        }
        SettingPatch::SoundEffects(value) => settings.enable_sound_effects = value,
        SettingPatch::FullscreenDnd(value) => settings.enable_fullscreen_dnd = value,
        SettingPatch::ManualDnd(value) => settings.is_manual_dnd_mode = value,
        SettingPatch::AutoMask(value) => settings.auto_mask_sensitive_data = value,
        SettingPatch::IgnorePasswordManagers(value) => settings.ignore_password_managers = value,
        SettingPatch::Deduplicate(value) => settings.deduplicate_on_copy = value,
        SettingPatch::MaxHistory(value) => settings.max_history_count = value.clamp(20, 200_000),
        SettingPatch::CloseAction(value) => settings.close_action = value,
        SettingPatch::DoubleClickAction(value) => settings.double_click_action = value,
        SettingPatch::HideOnDeactivate(value) => settings.hide_on_deactivate = value,
        SettingPatch::FollowAppDir(value) => settings.follow_app_directory = value,
        SettingPatch::Hotkey { modifiers, key } => {
            settings.hotkey_modifiers = modifiers;
            settings.hotkey_key = key;
        }
        SettingPatch::Opacity(value) => {
            settings.window_opacity = copybox_core::theme::normalize_window_opacity(value);
        }
    }
}
