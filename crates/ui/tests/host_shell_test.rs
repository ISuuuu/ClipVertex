//! Wave 2-A host shell tests.
//!
//! These tests cover construction/teardown, render-model mapping, debounced
//! settings persistence and command dispatch. They never create a real window
//! or enter a message loop: `HWND::default()` is used throughout and every
//! timer/Win32 call in the host is guarded against a null handle.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use domain::models::{now_iso_string, ClipboardItem, ItemType, ThemeKind, WindowMode};
use ui::contracts::{
    ActiveOverlay, BoolSetting, FocusedField, SettingPatch, SettingsTab, SidebarView, UiCommand,
};
use ui::host::commands;
use ui::host::state::{HostState, SETTINGS_SAVE_DEBOUNCE};
use ui::host::types::{ClipboardCapturePayload, WorkerRequest, WorkerResponse};
use ui::host::HostRuntimeConfig;
use windows::Win32::Foundation::HWND;

fn temp_root(tag: &str) -> std::path::PathBuf {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let sequence = SEQUENCE.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "clipvertex_host_shell_{tag}_{}_{sequence}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp root");
    dir
}

fn build_state(tag: &str) -> HostState {
    let root = temp_root(tag);
    let config = HostRuntimeConfig::new(root.clone(), root);
    HostState::try_new(config, HWND::default()).expect("host state")
}

fn insert_text(state: &HostState, content: &str) -> ClipboardItem {
    let mut item = ClipboardItem {
        item_type: ItemType::Text,
        content: content.to_string(),
        summary: String::new(),
        source_app: "UnitTest".to_string(),
        source_process: "unit.exe".to_string(),
        created_at: now_iso_string(),
        char_count: content.chars().count() as i64,
        sha256: domain::lan_crypto::sha256_hex(content.as_bytes()),
        ..Default::default()
    };
    let id = state.db.insert_item(&mut item).expect("insert item");
    item.id = id;
    item
}

#[test]
fn host_state_constructs_and_drops_without_panicking() {
    let mut state = build_state("lifecycle");
    // A fresh database ships two onboarding seed rows.
    assert!(state.cards.len() >= 2);
    assert!(state.selected_index < state.cards.len());
    assert!(state.sidebar_view == SidebarView::Clipboard);
    assert!(!state.visible);

    // A second construction over the same roots must also succeed (settings and
    // database are reopened) and must not leak a borrow.
    let config = HostRuntimeConfig::new(
        state.config.settings_root.clone(),
        state.config.database_root.clone(),
    );
    let second = HostState::try_new(config, HWND::default()).expect("reopen host state");
    drop(second);
    state.reload_all();
    drop(state);
}

#[test]
fn render_model_maps_cards_and_sensitive_fields() {
    let mut state = build_state("model");
    let item = insert_text(&state, "13800138000");
    state.reload_all();

    let card = state
        .cards
        .iter()
        .find(|card| card.id == item.id)
        .expect("card")
        .clone();
    assert_eq!(card.item_type, ItemType::Text);
    assert_eq!(card.char_count, 11);
    assert!(!card.summary.is_empty(), "summary must be pre-computed");

    let sensitive = card.sensitive.as_ref().expect("phone number is sensitive");
    assert!(!sensitive.badge_key.is_empty());
    assert_ne!(sensitive.masked_text, card.content);

    let model = state.render_model((12.0, 34.0));
    assert_eq!(model.lang, "zh-CN");
    assert_eq!(model.cards.len(), state.cards.len());
    let index = model
        .cards
        .iter()
        .position(|card| card.id == item.id)
        .expect("card in model");
    assert_eq!(model.selected_index, 0);
    assert!(model.multi_select_position(item.id).is_none());
    // Defaults enable masking, so the masked card reports as hidden.
    assert!(model.settings.auto_mask_sensitive_data);
    assert!(model.is_masked(&model.cards[index]));
    assert_eq!(model.caret_anchor_dip, (12.0, 34.0));

    // Revealing the card flips the mask state in the model.
    state.revealed_masks.push(item.id);
    let revealed = state.render_model((0.0, 0.0));
    assert!(!revealed.is_masked(&revealed.cards[index]));
}

#[test]
fn settings_save_is_debounced_then_flushed() {
    let mut state = build_state("debounce");
    let settings_path = state.settings_mgr.portable_config_path();
    let _ = std::fs::remove_file(&settings_path);

    state.mark_settings_dirty();
    assert!(!state.flush_settings_if_due(), "must wait for debounce");

    std::thread::sleep(SETTINGS_SAVE_DEBOUNCE + Duration::from_millis(60));
    assert!(state.flush_settings_if_due(), "flush after debounce");
    assert!(settings_path.exists(), "settings.json written");
    assert!(!state.flush_settings_if_due(), "nothing left to flush");

    state.mark_settings_dirty();
    state.flush_settings_now();
    assert!(state.settings_dirty_at.is_none());
}

#[test]
fn command_dispatch_does_not_panic_or_hold_a_borrow() {
    let mut state = build_state("dispatch");
    let item = insert_text(&state, "dispatch sample text");
    state.reload_all();

    let host = Rc::new(RefCell::new(state));
    let commands_to_run = vec![
        UiCommand::SwitchTab(SidebarView::Settings),
        UiCommand::OpenSettings,
        UiCommand::CloseSettings,
        UiCommand::SelectCategory("pinned".to_string()),
        UiCommand::SelectCategory("all".to_string()),
        UiCommand::FocusField(FocusedField::Search),
        UiCommand::ClearSearch,
        UiCommand::ToggleMultiSelectMode,
        UiCommand::ToggleCardMultiSelect(0),
        UiCommand::ClearMultiSelect,
        UiCommand::CycleMultiCopySeparator,
        UiCommand::ToggleScratchpad,
        UiCommand::ClearScratchpad,
        UiCommand::TrimMemoryNow,
        UiCommand::CardToggleMask(item.id),
        UiCommand::CardTogglePin(item.id),
        UiCommand::UpdateSetting(SettingPatch::AutoMask(false)),
        UiCommand::UpdateSetting(SettingPatch::Theme(ThemeKind::Light)),
        UiCommand::UpdateSetting(SettingPatch::Opacity(0.8)),
        UiCommand::OverlayCancel,
        UiCommand::ClearQueue,
        UiCommand::LanHideOverlay,
        UiCommand::CardDelete(item.id),
        UiCommand::None,
    ];
    for command in commands_to_run {
        commands::dispatch(&host, command);
        // A dispatch must never leave the state borrowed when it returns.
        assert!(
            host.try_borrow_mut().is_ok(),
            "state left borrowed after dispatch"
        );
    }

    let state = host.borrow();
    assert!(
        state.settings_dirty_at.is_some(),
        "settings edit marked dirty"
    );
    assert!(!state.settings_mgr.settings.auto_mask_sensitive_data);
    assert!(state.settings_mgr.settings.window_opacity >= 0.15);
    assert!(state.card(item.id).is_none(), "card deleted");
    assert_eq!(state.selected_index, 0);
}

#[test]
fn worker_pool_persists_and_updates_the_list() {
    let mut state = build_state("persist");
    let content = "persisted through the bounded worker pool";
    let payload = ClipboardCapturePayload {
        request_id: 7,
        item_type: ItemType::Text,
        content: content.to_string(),
        image_path: None,
        source_app: "UnitTest".to_string(),
        source_process: "unit.exe".to_string(),
        source_exe_path: String::new(),
        sha256: domain::lan_crypto::sha256_hex(content.as_bytes()),
        char_count: content.chars().count() as i64,
        captured_at: now_iso_string(),
        from_private_source: false,
        rich_format: String::new(),
        rich_content: String::new(),
        skip_sensitive: false,
    };
    assert!(
        state.pool.submit(WorkerRequest::PersistClipboard {
            payload: Box::new(payload),
        }),
        "persist request accepted"
    );

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut stored_id = None;
    while std::time::Instant::now() < deadline {
        for response in state.pool.drain_responses() {
            match response {
                WorkerResponse::ClipboardStored { item_id, .. } => stored_id = Some(item_id),
                WorkerResponse::Failed { message, .. } => panic!("worker failed: {message}"),
                _ => {}
            }
        }
        if stored_id.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let item_id = stored_id.expect("ClipboardStored response");
    assert!(state
        .db
        .get_item_by_id(item_id)
        .expect("db lookup")
        .is_some());
    state.reload_all();
    assert!(state
        .cards
        .iter()
        .any(|card| card.id == item_id && card.content == content));
}

#[test]
fn shutdown_sequences_are_idempotent_and_panic_free() {
    let mut state = build_state("shutdown");
    state.mark_settings_dirty();

    // A missing image path must be rejected by the pin manager without panicking.
    let _ = state
        .pins
        .spawn_image(std::path::Path::new("C:/nonexistent/clipvertex-pin.png"));

    state.pool.shutdown();
    state.pins.destroy_all();
    state.preview.destroy();
    state.lan_flow.stop();
    state.flush_settings_now();

    // Repeated teardown (the `Drop` impl runs it again) must be a no-op.
    state.pool.shutdown();
    state.flush_settings_now();
    drop(state);
}

#[test]
fn manual_dnd_does_not_pause_capture_while_apply_pause_pauses_both() {
    let state = build_state("pause");
    let host = Rc::new(RefCell::new(state));

    commands::dispatch(
        &host,
        UiCommand::UpdateSetting(SettingPatch::ManualDnd(true)),
    );
    {
        let state = host.borrow();
        assert!(state.settings_mgr.settings.is_manual_dnd_mode);
        assert!(
            !state.clip_flow.is_paused(),
            "manual DND must not pause clipboard monitor"
        );
        assert!(
            !state.lan_flow.is_paused(),
            "manual DND must not pause LAN receiver"
        );
    }

    host.borrow_mut().apply_pause(true);
    {
        let state = host.borrow();
        assert!(state.clip_flow.is_paused(), "apply_pause pauses clipboard");
        assert!(state.lan_flow.is_paused(), "apply_pause pauses LAN");
    }

    host.borrow_mut().apply_pause(false);
    {
        let state = host.borrow();
        assert!(!state.clip_flow.is_paused());
        assert!(!state.lan_flow.is_paused());
    }
}

#[test]
fn category_filter_supports_text_code_and_custom_tags() {
    let host = Rc::new(RefCell::new(build_state("categories")));

    commands::dispatch(&host, UiCommand::SelectCategory("text".to_string()));
    assert_eq!(
        host.borrow().category_filter(),
        domain::models::CategoryFilter::Text
    );

    commands::dispatch(&host, UiCommand::SelectCategory("code".to_string()));
    assert_eq!(
        host.borrow().category_filter(),
        domain::models::CategoryFilter::Code
    );

    commands::dispatch(&host, UiCommand::SelectCategory("tag:Work".to_string()));
    assert_eq!(
        host.borrow().category_filter(),
        domain::models::CategoryFilter::Custom("Work".to_string())
    );
}

#[test]
fn max_history_zero_is_preserved_and_nonzero_prunes() {
    let mut state = build_state("max_history");
    let initial = state.cards.len();
    for i in 0..25 {
        insert_text(&state, &format!("item-{i}"));
    }
    state.reload_all();
    assert_eq!(state.cards.len(), initial + 25);
    let before_prune = state.db.get_stats().total_count;
    assert_eq!(before_prune, initial as i64 + 25);

    let host = Rc::new(RefCell::new(state));
    commands::dispatch(&host, UiCommand::UpdateSetting(SettingPatch::MaxHistory(0)));
    assert_eq!(host.borrow().settings_mgr.settings.max_history_count, 0);
    assert_eq!(host.borrow().db.get_stats().total_count, before_prune);

    commands::dispatch(
        &host,
        UiCommand::UpdateSetting(SettingPatch::MaxHistory(20)),
    );
    assert_eq!(host.borrow().settings_mgr.settings.max_history_count, 20);
    let after_prune = host.borrow().db.get_stats().total_count;
    assert!(after_prune < before_prune && after_prune >= 20);
}

#[test]
fn cascade_clear_all_removes_all_db_rows_and_transient_state() {
    let mut state = build_state("clear_all");
    let initial = state.cards.len();
    let first = insert_text(&state, "alpha");
    let second = insert_text(&state, "beta");
    state.reload_all();
    assert_eq!(state.cards.len(), initial + 2);

    state.multi_select_mode = true;
    state.selected_card_ids.push(first.id);
    state.selected_card_ids.push(second.id);
    state.paste_queue.push(state.cards[0].clone());

    state.db.clear_all().expect("clear db");
    state.cascade_clear_all();

    assert_eq!(state.db.get_stats().total_count, 0);
    assert!(state.cards.is_empty());
    assert!(!state.multi_select_mode);
    assert!(state.selected_card_ids.is_empty());
    assert!(state.paste_queue.is_empty());
}

#[test]
fn close_window_with_exit_app_close_action_keeps_hide_path_separate() {
    let host = Rc::new(RefCell::new(build_state("close_action")));
    commands::dispatch(
        &host,
        UiCommand::UpdateSetting(SettingPatch::CloseAction("ExitApp".to_string())),
    );
    assert_eq!(host.borrow().settings_mgr.settings.close_action, "ExitApp");
    // With HWND::default(), post_close safely becomes a no-op without panicking.
    commands::dispatch(&host, UiCommand::CloseWindow);
}

#[test]
fn custom_wallpaper_setting_switches_to_custom_theme() {
    let host = Rc::new(RefCell::new(build_state("wallpaper")));
    {
        let mut state = host.borrow_mut();
        state.settings_mgr.settings.custom_background_image_path = "C:\\wall\\bg.png".to_string();
    }
    commands::dispatch(
        &host,
        UiCommand::UpdateSetting(SettingPatch::Theme(ThemeKind::Custom)),
    );
    let state = host.borrow();
    assert_eq!(state.settings_mgr.settings.theme_mode, ThemeKind::Custom);
    assert_eq!(
        state.settings_mgr.settings.custom_background_image_path,
        "C:\\wall\\bg.png"
    );
}

#[test]
fn add_tag_save_inserts_template_card() {
    let host = Rc::new(RefCell::new(build_state("add_tag")));
    {
        let mut state = host.borrow_mut();
        state.add_tag_name.set_text("Snippets");
        state.add_tag_icon.set_text("S");
        state.add_tag_template.set_text("SELECT 1;");
    }
    commands::dispatch(&host, UiCommand::AddTagSave);
    let state = host.borrow();
    assert!(state.custom_tags.iter().any(|t| t.tag_name == "Snippets"));
    assert!(state
        .cards
        .iter()
        .any(|c| c.custom_tag == "Snippets" && c.content == "SELECT 1;"));
}

#[test]
fn card_to_clipboard_item_preserves_image_sha256() {
    let mut item = ClipboardItem {
        item_type: ItemType::Image,
        content: "img/hash.png".to_string(),
        summary: "[Image]".to_string(),
        sha256: "deadbeef1234".to_string(),
        created_at: now_iso_string(),
        ..Default::default()
    };
    let mut state = build_state("card_sha");
    let id = state.db.insert_item(&mut item).expect("insert image");
    assert!(id > 0);
    state.reload_all();
    let card = state.cards.iter().find(|c| c.id == id).expect("image card");
    let roundtrip = ui::host::state::card_to_clipboard_item(card);
    assert_eq!(roundtrip.sha256, "deadbeef1234");
}

#[test]
fn hardware_synced_ignores_negative_one_and_preserves_media_metadata() {
    let mut state = build_state("hw_sync");
    state.brightness = 55;
    state.volume = 66;
    state.vol_muted = false;

    let changed = state.apply_worker_response(WorkerResponse::HardwareSynced {
        brightness: -1,
        volume: -1,
        muted: true,
        media: ui::host::types::MediaSnapshot {
            has_media: true,
            is_playing: true,
            title: "Track".to_string(),
            artist: "Artist".to_string(),
            source_app_id: "Spotify.exe".to_string(),
        },
    });
    assert!(changed);
    assert_eq!(state.brightness, 55);
    assert_eq!(state.volume, 66);
    assert!(state.vol_muted);
    assert_eq!(state.media.artist, "Artist");
    assert_eq!(state.media.source_app_id, "Spotify.exe");
}

#[test]
fn ocr_finished_respects_manual_flag_for_toast() {
    let mut state = build_state("ocr_toast");
    state.apply_worker_response(WorkerResponse::OcrFinished {
        item_id: 1,
        status: domain::models::OcrStatus::Done,
        text: "auto text".to_string(),
        manual: false,
    });
    assert!(state.toast.is_none());

    state.apply_worker_response(WorkerResponse::OcrFinished {
        item_id: 2,
        status: domain::models::OcrStatus::Done,
        text: "   ".to_string(),
        manual: true,
    });
    assert!(state.toast.is_some());

    state.clear_toast();
    state.apply_worker_response(WorkerResponse::OcrFinished {
        item_id: 3,
        status: domain::models::OcrStatus::Done,
        text: "hello ocr".to_string(),
        manual: true,
    });
    assert!(state.toast.is_some());
}

#[test]
fn text_buffer_insert_str_and_cursor_navigation() {
    let mut buf = ui::host::state::TextBuffer::from_text("ac");
    assert!(buf.move_left());
    buf.insert_str("b1");
    assert_eq!(buf.text, "ab1c");
    assert!(buf.move_home());
    assert!(buf.delete_forward());
    assert_eq!(buf.text, "b1c");
    assert!(buf.move_end());
    assert!(!buf.move_right());
}

#[test]
fn window_mode_switch_syncs_settings_view_and_clears_transient_state() {
    let _com = win::com::ComGuard::sta();
    let mut state = build_state("window_mode_sync");
    state.config.self_test = true;
    state.hover_pt = Some((20.0, 30.0));
    state.focused = FocusedField::Blacklist;
    state.outside_armed = true;

    let host = Rc::new(RefCell::new(state));
    commands::dispatch(&host, UiCommand::OpenSettings);
    {
        let state = host.borrow();
        assert!(state.is_sidebar());
        assert!(state.settings_win.is_open());
        assert_eq!(state.sidebar_view, SidebarView::Clipboard);
        assert_eq!(state.overlay, ActiveOverlay::None);
    }

    // Switching Sidebar -> Centered keeps the standalone Settings window open,
    // keeps the main window on Clipboard/None, and clears transient UI state.
    commands::dispatch(
        &host,
        UiCommand::UpdateSetting(SettingPatch::WindowMode(WindowMode::Centered)),
    );
    {
        let state = host.borrow();
        assert!(!state.is_sidebar());
        assert_eq!(state.presented_window_mode, WindowMode::Centered);
        assert!(state.settings_win.is_open());
        assert_eq!(state.sidebar_view, SidebarView::Clipboard);
        assert_eq!(state.overlay, ActiveOverlay::None);
        assert!(state.hover_pt.is_none());
        assert_eq!(state.focused, FocusedField::None);
        assert!(!state.outside_armed);
    }

    // Re-applying the same mode must be idempotent and keep the standalone window open.
    commands::dispatch(
        &host,
        UiCommand::UpdateSetting(SettingPatch::WindowMode(WindowMode::Centered)),
    );
    {
        let state = host.borrow();
        assert!(state.settings_win.is_open());
        assert_eq!(state.sidebar_view, SidebarView::Clipboard);
        assert_eq!(state.overlay, ActiveOverlay::None);
    }

    // Switching Centered -> Sidebar keeps the standalone Settings window open.
    commands::dispatch(
        &host,
        UiCommand::UpdateSetting(SettingPatch::WindowMode(WindowMode::Sidebar)),
    );
    {
        let state = host.borrow();
        assert!(state.is_sidebar());
        assert_eq!(state.presented_window_mode, WindowMode::Sidebar);
        assert!(state.settings_win.is_open());
        assert_eq!(state.sidebar_view, SidebarView::Clipboard);
        assert_eq!(state.overlay, ActiveOverlay::None);
    }

    commands::dispatch(&host, UiCommand::CloseSettings);
    assert!(!host.borrow().settings_win.is_open());
}

#[test]
fn settings_tab_is_remembered_across_close_reopen_and_resets_scroll() {
    let _com = win::com::ComGuard::sta();
    let mut state = build_state("settings_tab_memory");
    state.config.self_test = true;
    state.settings_scroll_y = 120.0;
    let host = Rc::new(RefCell::new(state));

    commands::dispatch(&host, UiCommand::OpenSettings);
    assert!(host.borrow().settings_win.is_open());
    assert_eq!(
        host.borrow().settings_tab,
        ui::contracts::SettingsTab::General
    );

    host.borrow_mut().settings_scroll_y = 85.0;
    commands::dispatch(
        &host,
        UiCommand::SelectSettingsTab(ui::contracts::SettingsTab::Appearance),
    );
    {
        let st = host.borrow();
        assert_eq!(st.settings_tab, ui::contracts::SettingsTab::Appearance);
        assert_eq!(st.settings_scroll_y, 0.0);
    }

    commands::dispatch(&host, UiCommand::CloseSettings);
    assert!(!host.borrow().settings_win.is_open());
    assert_eq!(host.borrow().sidebar_view, SidebarView::Clipboard);

    commands::dispatch(&host, UiCommand::OpenSettings);
    assert!(host.borrow().settings_win.is_open());
    assert_eq!(
        host.borrow().settings_tab,
        ui::contracts::SettingsTab::Appearance
    );

    // Clicking the version badge switches to About inside the standalone Settings
    // window without opening an ActiveOverlay::Update modal.
    host.borrow_mut().settings_scroll_y = 42.0;
    host.borrow_mut().update.check_in_flight = true;
    commands::dispatch(&host, UiCommand::OpenUpdateOverlay);
    {
        let st = host.borrow();
        assert!(st.settings_win.is_open());
        assert_eq!(st.settings_tab, ui::contracts::SettingsTab::About);
        assert_eq!(st.settings_scroll_y, 0.0);
        assert_eq!(st.overlay, ActiveOverlay::None);
    }
}

#[test]
fn centered_toggle_pin_window_updates_flag_and_topmost_style() {
    use windows::core::w;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GetWindowLongPtrW, GWL_EXSTYLE, HMENU, WS_EX_TOOLWINDOW,
        WS_EX_TOPMOST, WS_POPUP,
    };

    struct DummyHwndGuard(HWND);
    impl Drop for DummyHwndGuard {
        fn drop(&mut self) {
            if !self.0 .0.is_null() {
                unsafe {
                    let _ = DestroyWindow(self.0);
                }
            }
        }
    }

    let hwnd = unsafe {
        let instance = GetModuleHandleW(None).expect("module");
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("STATIC"),
            w!("ClipVertexPinShellTest"),
            WS_POPUP,
            -32000,
            0,
            240,
            180,
            HWND::default(),
            HMENU::default(),
            instance,
            None,
        )
        .expect("CreateWindowExW")
    };
    let _hwnd_guard = DummyHwndGuard(hwnd);

    let root = temp_root("centered_pin");
    let config = HostRuntimeConfig::new(root.clone(), root);
    let state = HostState::try_new(config, hwnd).expect("host state");
    let host = Rc::new(RefCell::new(state));

    commands::dispatch(
        &host,
        UiCommand::UpdateSetting(SettingPatch::WindowMode(WindowMode::Centered)),
    );
    {
        let state = host.borrow();
        assert!(!state.is_sidebar());
        assert!(!state.is_pinned, "is_pinned must default to false");
        let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 };
        assert_eq!(
            ex_style & WS_EX_TOPMOST.0,
            0,
            "unpinned centered window must not have WS_EX_TOPMOST"
        );
    }

    commands::dispatch(&host, UiCommand::TogglePinWindow);
    {
        let state = host.borrow();
        assert!(state.is_pinned, "first toggle must pin centered window");
        assert!(
            state.render_model((0.0, 0.0)).is_pinned,
            "render model reflects pinned state"
        );
        let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 };
        assert_ne!(
            ex_style & WS_EX_TOPMOST.0,
            0,
            "pinned centered window must synchronize WS_EX_TOPMOST"
        );
    }

    commands::dispatch(&host, UiCommand::TogglePinWindow);
    {
        let state = host.borrow();
        assert!(!state.is_pinned, "second toggle must unpin centered window");
        let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 };
        assert_eq!(
            ex_style & WS_EX_TOPMOST.0,
            0,
            "unpinned centered window must clear WS_EX_TOPMOST"
        );
    }

    drop(host);
}

#[test]
fn favorite_toggle_and_category_filter_work_end_to_end() {
    let state = build_state("favorite_filter");
    let item1 = insert_text(&state, "fav target");
    let item2 = insert_text(&state, "normal item");
    let host = Rc::new(RefCell::new(state));

    commands::dispatch(&host, UiCommand::CardToggleFavorite(item1.id));
    commands::dispatch(&host, UiCommand::SelectCategory("favorite".to_string()));
    {
        let state = host.borrow();
        assert_eq!(state.cards.len(), 1);
        assert_eq!(state.cards[0].id, item1.id);
        assert!(state.cards[0].is_favorite);
    }

    commands::dispatch(&host, UiCommand::SelectCategory("all".to_string()));
    {
        let state = host.borrow();
        assert!(state
            .cards
            .iter()
            .any(|c| c.id == item2.id && !c.is_favorite));
    }
    drop(host);
}

#[test]
fn hide_tray_and_taskbar_switches_centered_ex_style() {
    use windows::core::w;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GetWindowLongPtrW, GWL_EXSTYLE, HMENU, WS_EX_APPWINDOW,
        WS_EX_TOOLWINDOW, WS_POPUP,
    };

    struct DummyHwndGuard(HWND);
    impl Drop for DummyHwndGuard {
        fn drop(&mut self) {
            if !self.0 .0.is_null() {
                unsafe {
                    let _ = DestroyWindow(self.0);
                }
            }
        }
    }

    let hwnd = unsafe {
        let instance = GetModuleHandleW(None).expect("module");
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("STATIC"),
            w!("ClipVertexTrayTest"),
            WS_POPUP,
            -32000,
            0,
            240,
            180,
            HWND::default(),
            HMENU::default(),
            instance,
            None,
        )
        .expect("CreateWindowExW")
    };
    let _hwnd_guard = DummyHwndGuard(hwnd);

    let root = temp_root("hide_tray_taskbar");
    let mut config = HostRuntimeConfig::new(root.clone(), root);
    config.self_test = true;
    let state = HostState::try_new(config, hwnd).expect("host state");
    let host = Rc::new(RefCell::new(state));

    commands::dispatch(
        &host,
        UiCommand::UpdateSetting(SettingPatch::WindowMode(WindowMode::Centered)),
    );
    {
        let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 };
        assert_ne!(ex_style & WS_EX_APPWINDOW.0, 0);
        assert_eq!(ex_style & WS_EX_TOOLWINDOW.0, 0);
    }

    commands::dispatch(
        &host,
        UiCommand::UpdateSetting(SettingPatch::HideTrayAndTaskbar(true)),
    );
    {
        let state = host.borrow();
        assert!(state.settings_mgr.settings.hide_tray_and_taskbar);
        assert!(state.tray.is_none());
        let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 };
        assert_eq!(ex_style & WS_EX_APPWINDOW.0, 0);
        assert_ne!(ex_style & WS_EX_TOOLWINDOW.0, 0);
    }

    drop(host);
}

#[test]
fn hide_tray_and_taskbar_keeps_settings_window_in_front_of_main() {
    use windows::core::w;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GetWindow, GetWindowLongPtrW, IsWindowVisible, GWL_EXSTYLE,
        GW_HWNDNEXT, HMENU, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    };

    struct DummyHwndGuard(HWND);
    impl Drop for DummyHwndGuard {
        fn drop(&mut self) {
            if !self.0 .0.is_null() {
                unsafe {
                    let _ = DestroyWindow(self.0);
                }
            }
        }
    }

    fn is_window_above(upper: HWND, lower: HWND) -> bool {
        let mut cursor = upper;
        for _ in 0..4096 {
            let Ok(next) = (unsafe { GetWindow(cursor, GW_HWNDNEXT) }) else {
                return false;
            };
            if next.0.is_null() {
                return false;
            }
            if next == lower {
                return true;
            }
            cursor = next;
        }
        false
    }

    let _com = win::com::ComGuard::sta();
    let main_hwnd = unsafe {
        let instance = GetModuleHandleW(None).expect("module");
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("STATIC"),
            w!("ClipVertexZOrderMainTest"),
            WS_POPUP,
            -32000,
            0,
            240,
            180,
            HWND::default(),
            HMENU::default(),
            instance,
            None,
        )
        .expect("CreateWindowExW")
    };
    let _hwnd_guard = DummyHwndGuard(main_hwnd);

    let root = temp_root("hide_tray_zorder");
    let config = HostRuntimeConfig::new(root.clone(), root);
    let mut state = HostState::try_new(config, main_hwnd).expect("host state");
    state.visible = true;
    let host = Rc::new(RefCell::new(state));

    commands::dispatch(
        &host,
        UiCommand::UpdateSetting(SettingPatch::WindowMode(WindowMode::Centered)),
    );
    commands::dispatch(&host, UiCommand::OpenSettings);

    let settings_hwnd = host.borrow().settings_win.hwnd;
    assert!(!settings_hwnd.0.is_null());
    assert!(unsafe { IsWindowVisible(main_hwnd).as_bool() });
    assert!(unsafe { IsWindowVisible(settings_hwnd).as_bool() });
    assert!(
        host.borrow().layered.is_some(),
        "centered mode should have an active layered surface before toggling tray/taskbar"
    );
    assert!(
        is_window_above(settings_hwnd, main_hwnd),
        "settings window should initially be above main window"
    );

    commands::dispatch(
        &host,
        UiCommand::UpdateSetting(SettingPatch::HideTrayAndTaskbar(true)),
    );
    {
        let ex_style = unsafe { GetWindowLongPtrW(main_hwnd, GWL_EXSTYLE) as u32 };
        assert_eq!(ex_style & WS_EX_APPWINDOW.0, 0);
        assert_ne!(ex_style & WS_EX_TOOLWINDOW.0, 0);
        assert!(unsafe { IsWindowVisible(main_hwnd).as_bool() });
        assert!(
            host.borrow().layered.is_some(),
            "hiding tray/taskbar must update in-place without tearing down layered surface"
        );
        assert!(
            is_window_above(settings_hwnd, main_hwnd),
            "settings window must remain above main window after hiding tray/taskbar"
        );
    }

    commands::dispatch(
        &host,
        UiCommand::UpdateSetting(SettingPatch::HideTrayAndTaskbar(false)),
    );
    {
        let ex_style = unsafe { GetWindowLongPtrW(main_hwnd, GWL_EXSTYLE) as u32 };
        assert_ne!(ex_style & WS_EX_APPWINDOW.0, 0);
        assert_eq!(ex_style & WS_EX_TOOLWINDOW.0, 0);
        assert!(unsafe { IsWindowVisible(main_hwnd).as_bool() });
        assert!(
            host.borrow().layered.is_some(),
            "restoring tray/taskbar must update in-place without tearing down layered surface"
        );
        assert!(
            is_window_above(settings_hwnd, main_hwnd),
            "settings window must remain above main window after restoring tray/taskbar"
        );
    }

    commands::dispatch(
        &host,
        UiCommand::UpdateSetting(SettingPatch::WindowMode(WindowMode::Sidebar)),
    );
    {
        let settings_ex = unsafe { GetWindowLongPtrW(settings_hwnd, GWL_EXSTYLE) as u32 };
        assert_ne!(settings_ex & WS_EX_TOPMOST.0, 0);
        assert!(
            is_window_above(settings_hwnd, main_hwnd),
            "settings window must sync topmost band and stay above sidebar main window"
        );
    }

    commands::dispatch(
        &host,
        UiCommand::UpdateSetting(SettingPatch::WindowMode(WindowMode::Centered)),
    );
    {
        let settings_ex = unsafe { GetWindowLongPtrW(settings_hwnd, GWL_EXSTYLE) as u32 };
        assert_eq!(settings_ex & WS_EX_TOPMOST.0, 0);
        assert!(
            is_window_above(settings_hwnd, main_hwnd),
            "settings window must sync non-topmost band and stay above centered main window"
        );
    }

    commands::dispatch(&host, UiCommand::CloseSettings);
    drop(host);
}

#[test]
fn shortening_retention_days_prunes_expired_unprotected_items() {
    let state = build_state("retention_shorten");
    let old_ts = (chrono::Local::now() - chrono::Duration::days(45))
        .to_rfc3339_opts(chrono::SecondsFormat::AutoSi, false);

    let mut expired_plain = ClipboardItem {
        item_type: ItemType::Text,
        content: "expired plain".to_string(),
        summary: "expired plain".to_string(),
        created_at: old_ts.clone(),
        sha256: domain::models::sha256_hex(b"expired plain"),
        ..Default::default()
    };
    state
        .db
        .insert_item(&mut expired_plain)
        .expect("insert expired");

    let mut expired_fav = ClipboardItem {
        item_type: ItemType::Text,
        content: "expired fav".to_string(),
        summary: "expired fav".to_string(),
        created_at: old_ts,
        is_favorite: true,
        sha256: domain::models::sha256_hex(b"expired fav"),
        ..Default::default()
    };
    state.db.insert_item(&mut expired_fav).expect("insert fav");

    let host = Rc::new(RefCell::new(state));
    commands::dispatch(
        &host,
        UiCommand::UpdateSetting(SettingPatch::HistoryRetentionDays(30)),
    );

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let responses = host.borrow().pool.drain_responses();
        if !responses.is_empty() {
            let mut guard = host.borrow_mut();
            for r in responses {
                guard.apply_worker_response(r);
            }
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for PruneExpired"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    {
        let state = host.borrow();
        assert!(state.db.get_item_by_id(expired_plain.id).unwrap().is_none());
        assert!(state.db.get_item_by_id(expired_fav.id).unwrap().is_some());
    }
    drop(host);
}

#[test]
fn toggle_lan_shows_http_risk_notice_and_allows_http_with_legacy_pin() {
    let state = build_state("toggle_lan_notices");
    let host = Rc::new(RefCell::new(state));

    // Empty PIN: HTTP QR sync starts and shows plaintext HTTP risk notice.
    commands::dispatch(&host, UiCommand::ToggleLanOverlay);
    {
        let mut guard = host.borrow_mut();
        assert!(guard.lan_flow.is_running());
        assert_eq!(
            guard.toast.as_deref(),
            Some(domain::i18n::tr(&guard.lang, "LanSyncHttpRiskNotice"))
        );
        guard.lan_flow.stop();
        guard.overlay = ui::contracts::ActiveOverlay::None;
        guard.toast = None;
        guard.settings_mgr.settings.lan_peer_pin = "123456".to_string();
    }

    // Legacy 6-digit PIN: HTTP QR sync still starts, UDP is skipped with guidance + HTTP risk toast.
    commands::dispatch(&host, UiCommand::ToggleLanOverlay);
    {
        let mut guard = host.borrow_mut();
        assert!(guard.lan_flow.is_running());
        let toast = guard.toast.as_deref().expect("toast expected");
        assert!(toast.contains(domain::i18n::tr(&guard.lang, "LanLegacyPinSkippedNotice")));
        assert!(toast.contains(domain::i18n::tr(&guard.lang, "LanSyncHttpRiskNotice")));
        guard.lan_flow.stop();
    }
    drop(host);
}

#[test]
fn toggle_setting_rapid_clicks_flip_precisely_and_start_switch_anims() {
    let mut state = build_state("toggle_rapid_clicks");
    state.config.self_test = true;
    // Verify FollowAppDir starts aligned with app dir so toggling takes the 0-IO fast path.
    assert!(
        !state.settings_mgr.needs_follow_app_dir_migration(false),
        "disabling follow_app_directory must not require migration"
    );
    assert!(
        !state.settings_mgr.needs_follow_app_dir_migration(true),
        "enabling follow_app_directory on the default dir must not require migration"
    );

    let host = Rc::new(RefCell::new(state));
    let targets = [
        BoolSetting::SoundEffects,
        BoolSetting::AutoMask,
        BoolSetting::StartWithWindows,
        BoolSetting::HideTrayAndTaskbar,
        BoolSetting::FollowAppDir,
    ];

    for setting in targets {
        let initial = setting.get(&host.borrow().settings_mgr.settings);

        // 3 rapid clicks (odd) -> flipped once.
        for _ in 0..3 {
            commands::dispatch(&host, UiCommand::ToggleSetting(setting));
        }
        {
            let st = host.borrow();
            assert_eq!(
                setting.get(&st.settings_mgr.settings),
                !initial,
                "odd rapid toggles must flip {setting:?}"
            );
            assert!(
                st.settings_win
                    .switch_anims
                    .iter()
                    .any(|(s, _)| *s == setting),
                "switch_anims must track {setting:?}"
            );
            assert!(
                st.settings_win
                    .switch_anim_snapshot
                    .iter()
                    .any(|(s, _)| *s == setting),
                "switch_anim_snapshot must track {setting:?}"
            );
        }

        // 4th click (even) -> restored to initial.
        commands::dispatch(&host, UiCommand::ToggleSetting(setting));
        {
            let st = host.borrow();
            assert_eq!(
                setting.get(&st.settings_mgr.settings),
                initial,
                "even rapid toggles must restore {setting:?}"
            );
            assert!(
                st.settings_win
                    .switch_anims
                    .iter()
                    .any(|(s, _)| *s == setting),
                "switch_anims must stay active after even toggle of {setting:?}"
            );
        }
    }
    drop(host);
}

#[test]
fn open_update_in_settings_reuses_single_instance_and_switches_to_about() {
    use windows::Win32::UI::WindowsAndMessaging::{IsIconic, ShowWindow, SW_MINIMIZE};

    let _com = win::com::ComGuard::sta();
    let mut state = build_state("update_in_settings");
    state.update.check_in_flight = true;
    let host = Rc::new(RefCell::new(state));

    commands::dispatch(&host, UiCommand::OpenSettings);
    let first_hwnd = {
        let st = host.borrow();
        assert!(st.settings_win.is_open());
        st.settings_win.hwnd
    };

    commands::dispatch(&host, UiCommand::SelectSettingsTab(SettingsTab::Appearance));
    host.borrow_mut().settings_scroll_y = 75.0;
    unsafe {
        let _ = ShowWindow(first_hwnd, SW_MINIMIZE);
    }
    assert!(unsafe { IsIconic(first_hwnd).as_bool() });

    commands::dispatch(&host, UiCommand::OpenUpdateOverlay);
    {
        let st = host.borrow();
        assert!(st.settings_win.is_open());
        assert_eq!(
            st.settings_win.hwnd, first_hwnd,
            "open_update_in_settings must reuse the single settings window"
        );
        assert!(
            !unsafe { IsIconic(first_hwnd).as_bool() },
            "open_update_in_settings must restore a minimized settings window"
        );
        assert_eq!(st.settings_tab, SettingsTab::About);
        assert_eq!(st.settings_scroll_y, 0.0);
        assert_eq!(st.overlay, ActiveOverlay::None);
    }

    commands::dispatch(&host, UiCommand::CloseSettings);
    assert!(!host.borrow().settings_win.is_open());
    drop(host);
}

#[test]
fn changing_language_syncs_live_settings_window_title() {
    use windows::Win32::UI::WindowsAndMessaging::GetWindowTextW;

    fn read_window_title(hwnd: HWND) -> String {
        let mut buf = [0u16; 256];
        let len = unsafe { GetWindowTextW(hwnd, &mut buf) } as usize;
        String::from_utf16_lossy(&buf[..len])
    }

    let _com = win::com::ComGuard::sta();
    let mut state = build_state("lang_title_sync");
    state.config.self_test = true;
    let host = Rc::new(RefCell::new(state));

    commands::dispatch(&host, UiCommand::OpenSettings);
    let settings_hwnd = host.borrow().settings_win.hwnd;
    assert!(!settings_hwnd.0.is_null());
    assert_eq!(
        read_window_title(settings_hwnd),
        format!(
            "{} - {}",
            domain::i18n::tr("zh-CN", "AppTitle"),
            domain::i18n::tr("zh-CN", "SettingsTitle")
        )
    );

    commands::dispatch(
        &host,
        UiCommand::UpdateSetting(SettingPatch::Language("en-US".to_string())),
    );
    assert_eq!(
        read_window_title(settings_hwnd),
        format!(
            "{} - {}",
            domain::i18n::tr("en-US", "AppTitle"),
            domain::i18n::tr("en-US", "SettingsTitle")
        )
    );

    commands::dispatch(
        &host,
        UiCommand::UpdateSetting(SettingPatch::Language("zh-CN".to_string())),
    );
    assert_eq!(
        read_window_title(settings_hwnd),
        format!(
            "{} - {}",
            domain::i18n::tr("zh-CN", "AppTitle"),
            domain::i18n::tr("zh-CN", "SettingsTitle")
        )
    );

    commands::dispatch(&host, UiCommand::CloseSettings);
    drop(host);
}

#[test]
fn toggle_hide_tray_and_taskbar_updates_ex_style_and_coalesces_sync() {
    use windows::core::w;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GetWindowLongPtrW, GWL_EXSTYLE, HMENU, WS_EX_APPWINDOW,
        WS_EX_TOOLWINDOW, WS_POPUP,
    };

    struct DummyHwndGuard(HWND);
    impl Drop for DummyHwndGuard {
        fn drop(&mut self) {
            if !self.0 .0.is_null() {
                unsafe {
                    let _ = DestroyWindow(self.0);
                }
            }
        }
    }

    let hwnd = unsafe {
        let instance = GetModuleHandleW(None).expect("module");
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("STATIC"),
            w!("ClipVertexFastTrayTest"),
            WS_POPUP,
            -32000,
            0,
            240,
            180,
            HWND::default(),
            HMENU::default(),
            instance,
            None,
        )
        .expect("CreateWindowExW")
    };
    let _hwnd_guard = DummyHwndGuard(hwnd);

    let root = temp_root("fast_toggle_tray");
    let config = HostRuntimeConfig::new(root.clone(), root);
    let state = HostState::try_new(config, hwnd).expect("host state");
    let host = Rc::new(RefCell::new(state));

    commands::dispatch(
        &host,
        UiCommand::UpdateSetting(SettingPatch::WindowMode(WindowMode::Centered)),
    );
    {
        let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 };
        assert_ne!(ex_style & WS_EX_APPWINDOW.0, 0);
        assert_eq!(ex_style & WS_EX_TOOLWINDOW.0, 0);
        assert!(!host.borrow().pending_tray_taskbar_sync);
    }

    // Rapid toggles immediately update GWL_EXSTYLE and coalesce Explorer IPC via pending flag.
    commands::dispatch(
        &host,
        UiCommand::ToggleSetting(BoolSetting::HideTrayAndTaskbar),
    );
    {
        let st = host.borrow();
        assert!(st.settings_mgr.settings.hide_tray_and_taskbar);
        assert!(st.pending_tray_taskbar_sync);
        let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 };
        assert_eq!(ex_style & WS_EX_APPWINDOW.0, 0);
        assert_ne!(ex_style & WS_EX_TOOLWINDOW.0, 0);
    }

    commands::dispatch(
        &host,
        UiCommand::ToggleSetting(BoolSetting::HideTrayAndTaskbar),
    );
    {
        let st = host.borrow();
        assert!(!st.settings_mgr.settings.hide_tray_and_taskbar);
        assert!(st.pending_tray_taskbar_sync);
        let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 };
        assert_ne!(ex_style & WS_EX_APPWINDOW.0, 0);
        assert_eq!(ex_style & WS_EX_TOOLWINDOW.0, 0);
    }

    commands::dispatch(
        &host,
        UiCommand::ToggleSetting(BoolSetting::HideTrayAndTaskbar),
    );
    {
        let st = host.borrow();
        assert!(st.settings_mgr.settings.hide_tray_and_taskbar);
        assert!(st.pending_tray_taskbar_sync);
        let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 };
        assert_eq!(ex_style & WS_EX_APPWINDOW.0, 0);
        assert_ne!(ex_style & WS_EX_TOOLWINDOW.0, 0);
    }

    // Isolate tray-hide coalescing verification from OS-global Alt+V contention.
    host.borrow_mut().main_hotkey_registered = true;
    host.borrow_mut().flush_tray_taskbar_sync();
    {
        let st = host.borrow();
        assert!(!st.pending_tray_taskbar_sync);
        assert!(st.tray.is_none());
    }

    drop(host);
}

#[test]
fn card_delete_supports_5s_undo_even_when_list_is_empty() {
    let mut state = build_state("undo_delete");
    let _ = state.db.clear_all();
    let item = insert_text(&state, "precious snippet");
    state.reload_all();
    assert_eq!(state.cards.len(), 1);

    let host = Rc::new(RefCell::new(state));
    commands::dispatch(&host, UiCommand::CardDelete(item.id));
    assert!(host.borrow().cards.is_empty());
    assert!(host
        .borrow()
        .toast
        .as_deref()
        .is_some_and(|t| t.contains("Ctrl+Z")));

    let restored = commands::undo_last_delete(&mut host.borrow_mut());
    assert!(restored);
    assert_eq!(host.borrow().cards.len(), 1);
    assert_eq!(host.borrow().cards[0].content, "precious snippet");
}

#[test]
fn dynamic_card_query_limit_and_wheel_scroll_step() {
    let mut state = build_state("limit_and_wheel");
    state.settings_mgr.settings.max_history_count = 1000;
    assert_eq!(state.effective_card_query_limit(), 1100);

    state.settings_mgr.settings.max_history_count = 0;
    assert_eq!(state.effective_card_query_limit(), 2000);

    state.wheel_scroll_lines = 3;
    assert!((state.wheel_scroll_step(120, 400.0) - 60.0).abs() < 0.01);
    state.wheel_scroll_lines = 6;
    assert!((state.wheel_scroll_step(120, 400.0) - 120.0).abs() < 0.01);
    state.wheel_scroll_lines = u32::MAX; // WHEEL_PAGESCROLL
    assert!((state.wheel_scroll_step(120, 400.0) - 340.0).abs() < 0.01);
}

#[test]
fn hide_tray_lockout_guard_keeps_tray_when_hotkey_unavailable_in_centered_mode() {
    let mut state = build_state("tray_lockout_guard");
    state.settings_mgr.settings.hide_tray_and_taskbar = true;

    // Sidebar mode still has edge-hover wake, so hiding tray is allowed.
    state.settings_mgr.settings.window_mode = WindowMode::Sidebar;
    state.main_hotkey_registered = false;
    assert!(state.effective_hide_tray());

    // Centered mode with unavailable global hotkey must keep tray icon visible.
    state.settings_mgr.settings.window_mode = WindowMode::Centered;
    state.main_hotkey_registered = false;
    assert!(!state.effective_hide_tray());

    // Centered mode with working global hotkey allows hiding the tray icon.
    state.main_hotkey_registered = true;
    assert!(state.effective_hide_tray());
}

#[test]
fn toggle_takeover_win_v_updates_setting_and_counts_as_wake_path() {
    let state = build_state("takeover_win_v");
    let host = Rc::new(RefCell::new(state));

    commands::dispatch(&host, UiCommand::ToggleSetting(BoolSetting::TakeoverWinV));
    {
        let st = host.borrow();
        assert!(st.settings_mgr.settings.takeover_win_v);
        assert!(st.toast.as_deref().is_some_and(|t| t.contains("Win + V")));
    }

    // Even when main hotkey failed in Centered mode, active Win+V takeover
    // counts as a valid wake path so hiding the tray is allowed.
    {
        let mut st = host.borrow_mut();
        st.settings_mgr.settings.hide_tray_and_taskbar = true;
        st.settings_mgr.settings.window_mode = WindowMode::Centered;
        st.main_hotkey_registered = false;
        st.win_v_via_reg = false;
        assert!(!st.effective_hide_tray());

        st.win_v_via_reg = true;
        assert!(st.effective_hide_tray());
    }

    commands::dispatch(&host, UiCommand::ToggleSetting(BoolSetting::TakeoverWinV));
    {
        let st = host.borrow();
        assert!(!st.settings_mgr.settings.takeover_win_v);
        assert!(st.toast.as_deref().is_some_and(|t| t.contains("Win + V")));
    }
}

#[test]
fn lan_select_adapter_starts_and_ignores_redundant_selection() {
    let mut state = build_state("lan_select_adapter");
    state.lan.adapters = vec![ui::contracts::LanAdapterView {
        label: "Loopback".to_string(),
        ip: "127.0.0.1".to_string(),
        is_overlay_vpn: false,
    }];
    let host = Rc::new(RefCell::new(state));

    commands::dispatch(&host, UiCommand::LanSelectAdapter("127.0.0.1".to_string()));
    let (token_first, url_first) = {
        let st = host.borrow();
        assert!(st.lan_flow.is_running());
        assert_eq!(st.lan.active_ip, "127.0.0.1");
        assert!(st.lan.url.starts_with("http://127.0.0.1:"));
        assert!(st.lan.qr.is_some());
        (st.lan_token.clone(), st.lan.url.clone())
    };

    // Selecting the already-active adapter must not restart or rotate the token.
    commands::dispatch(&host, UiCommand::LanSelectAdapter("127.0.0.1".to_string()));
    {
        let st = host.borrow();
        assert_eq!(st.lan_token, token_first);
        assert_eq!(st.lan.url, url_first);
    }

    commands::dispatch(&host, UiCommand::LanStopService);
    assert!(!host.borrow().lan_flow.is_running());
}
