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
use ui::contracts::{ActiveOverlay, FocusedField, SettingPatch, SidebarView, UiCommand};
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
        sha256: domain::lan_crypto::sha256_hex(content.as_bytes()),
        char_count: content.chars().count() as i64,
        captured_at: now_iso_string(),
        from_private_source: false,
    };
    assert!(
        state
            .pool
            .submit(WorkerRequest::PersistClipboard { payload }),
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
fn manual_dnd_pauses_clipboard_and_lan_together() {
    let state = build_state("pause");
    let host = Rc::new(RefCell::new(state));

    commands::dispatch(
        &host,
        UiCommand::UpdateSetting(SettingPatch::ManualDnd(true)),
    );
    {
        let state = host.borrow();
        assert!(state.clip_flow.is_paused(), "clipboard monitor paused");
        assert!(state.lan_flow.is_paused(), "LAN receiver paused");
    }

    commands::dispatch(
        &host,
        UiCommand::UpdateSetting(SettingPatch::ManualDnd(false)),
    );
    {
        let state = host.borrow();
        assert!(!state.clip_flow.is_paused());
        assert!(!state.lan_flow.is_paused());
    }
}

#[test]
fn window_mode_switch_syncs_settings_view_and_clears_transient_state() {
    let mut state = build_state("window_mode_sync");
    state.hover_pt = Some((20.0, 30.0));
    state.focused = FocusedField::Blacklist;
    state.outside_armed = true;

    let host = Rc::new(RefCell::new(state));
    commands::dispatch(&host, UiCommand::OpenSettings);
    {
        let state = host.borrow();
        assert!(state.is_sidebar());
        assert_eq!(state.sidebar_view, SidebarView::Settings);
        assert_eq!(state.overlay, ActiveOverlay::None);
    }

    // Switching Sidebar(Settings) -> Centered must leave SidebarView on
    // Clipboard, carry settings into CenteredSettings, and clear transient UI state.
    commands::dispatch(
        &host,
        UiCommand::UpdateSetting(SettingPatch::WindowMode(WindowMode::Centered)),
    );
    {
        let state = host.borrow();
        assert!(!state.is_sidebar());
        assert_eq!(state.presented_window_mode, WindowMode::Centered);
        assert_eq!(state.sidebar_view, SidebarView::Clipboard);
        assert_eq!(state.overlay, ActiveOverlay::CenteredSettings);
        assert!(state.hover_pt.is_none());
        assert_eq!(state.focused, FocusedField::None);
        assert!(!state.outside_armed);
    }

    // Re-applying the same mode must be idempotent and keep CenteredSettings open.
    commands::dispatch(
        &host,
        UiCommand::UpdateSetting(SettingPatch::WindowMode(WindowMode::Centered)),
    );
    {
        let state = host.borrow();
        assert_eq!(state.sidebar_view, SidebarView::Clipboard);
        assert_eq!(state.overlay, ActiveOverlay::CenteredSettings);
    }

    // Switching Centered(CenteredSettings) -> Sidebar must move settings back
    // into SidebarView::Settings and clear the centered overlay.
    commands::dispatch(
        &host,
        UiCommand::UpdateSetting(SettingPatch::WindowMode(WindowMode::Sidebar)),
    );
    {
        let state = host.borrow();
        assert!(state.is_sidebar());
        assert_eq!(state.presented_window_mode, WindowMode::Sidebar);
        assert_eq!(state.sidebar_view, SidebarView::Settings);
        assert_eq!(state.overlay, ActiveOverlay::None);
    }

    // Switching from a non-settings sidebar tab (Actions) -> Centered must
    // reset sidebar_view to Clipboard without opening CenteredSettings.
    commands::dispatch(&host, UiCommand::SwitchTab(SidebarView::Actions));
    commands::dispatch(
        &host,
        UiCommand::UpdateSetting(SettingPatch::WindowMode(WindowMode::Centered)),
    );
    {
        let state = host.borrow();
        assert_eq!(state.sidebar_view, SidebarView::Clipboard);
        assert_eq!(state.overlay, ActiveOverlay::None);
    }
}
