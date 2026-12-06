//! Runtime host state (Wave 2-A).
//!
//! One `HostState` owns every piece of mutable UI-thread data: the settings
//! manager, the database handle, the derived card list, text buffers, scroll
//! offsets and the child-window/service objects. It is always wrapped in
//! `Rc<RefCell<HostState>>` by the window host and accessed through
//! `try_borrow_mut()` so a nested message pump (menu, modal dialog, OLE drag or
//! window destruction) can never alias it (audit M-01).
//!
//! The type deliberately does **not** implement `Debug`: it owns Win32 handles
//! and live services, and printing it would be meaningless.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use domain::database::DatabaseService;
use domain::models::{AppSettings, CustomTagItem, DbStats, ThemeKind, WindowMode};
use domain::settings::SettingsManager;
use domain::theme::normalize_window_opacity;
use win::tray::TrayIcon;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::ID2D1HwndRenderTarget;
use windows::Win32::UI::WindowsAndMessaging::HICON;

use crate::contracts::{
    ActiveOverlay, CardViewItem, DraggingSlider, FocusedField, FrameLayoutOutput, LanView,
    MediaView, RectF, SensitiveView, SidebarView, TextBufferView, UiRenderModel,
};
use crate::gfx::{GfxContext, LayeredSurface, ThumbCache};
use crate::host::clipboard_flow::ClipboardFlow;
use crate::host::lan_flow::LanFlow;
use crate::host::pin_window::PinWindowManager;
use crate::host::preview_window::PreviewWindow;
use crate::host::types::{HostRuntimeConfig, LanViewState, WorkerResponse};
use crate::host::workers::WorkerPool;

/// Debounce window for `settings.json` writes (audit R-11).
pub const SETTINGS_SAVE_DEBOUNCE: Duration = Duration::from_millis(300);
/// Timer that flushes a debounced settings write.
pub const TIMER_SETTINGS_FLUSH: usize = 8;
/// Timer that expires the transient toast message.
pub const TIMER_TOAST_EXPIRE: usize = 9;
/// Hard page size of the card query (audit R-12: explicit, configurable limit).
pub const CARD_QUERY_LIMIT: usize = 150;

/// Single text input buffer with a character-indexed cursor.
#[derive(Debug, Clone, Default)]
pub struct TextBuffer {
    pub text: String,
    pub cursor: usize,
}

impl TextBuffer {
    pub fn from_text(text: impl Into<String>) -> Self {
        let text = text.into();
        let cursor = text.chars().count();
        Self { text, cursor }
    }

    pub fn view(&self) -> TextBufferView<'_> {
        TextBufferView {
            text: &self.text,
            cursor: self.cursor,
        }
    }

    pub fn set_text(&mut self, text: impl Into<String>) {
        self.text = text.into();
        self.cursor = self.text.chars().count();
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
    }

    fn byte_index(&self) -> usize {
        self.text
            .char_indices()
            .nth(self.cursor)
            .map(|(byte, _)| byte)
            .unwrap_or(self.text.len())
    }

    pub fn insert_char(&mut self, ch: char) {
        let index = self.byte_index();
        self.text.insert(index, ch);
        self.cursor += 1;
    }

    pub fn backspace(&mut self) -> bool {
        if self.cursor == 0 {
            return false;
        }
        let previous = self.cursor - 1;
        let start = self
            .text
            .char_indices()
            .nth(previous)
            .map(|(byte, _)| byte)
            .unwrap_or(0);
        let end = self.byte_index();
        self.text.replace_range(start..end, "");
        self.cursor = previous;
        true
    }

    pub fn delete_forward(&mut self) -> bool {
        let start = self.byte_index();
        if start >= self.text.len() {
            return false;
        }
        let end = self
            .text
            .char_indices()
            .nth(self.cursor + 1)
            .map(|(byte, _)| byte)
            .unwrap_or(self.text.len());
        self.text.replace_range(start..end, "");
        true
    }

    pub fn move_left(&mut self) -> bool {
        if self.cursor == 0 {
            return false;
        }
        self.cursor -= 1;
        true
    }

    pub fn move_right(&mut self) -> bool {
        if self.cursor >= self.text.chars().count() {
            return false;
        }
        self.cursor += 1;
        true
    }

    pub fn move_home(&mut self) -> bool {
        if self.cursor == 0 {
            return false;
        }
        self.cursor = 0;
        true
    }

    pub fn move_end(&mut self) -> bool {
        let end = self.text.chars().count();
        if self.cursor == end {
            return false;
        }
        self.cursor = end;
        true
    }
}

/// Media metadata snapshot rendered by the actions page.
#[derive(Debug, Clone, Default)]
pub struct MediaViewData {
    pub has_media: bool,
    pub title: String,
    pub artist: String,
    pub is_playing: bool,
    pub source_app_id: String,
}

/// Everything the UI thread owns.
pub struct HostState {
    pub config: HostRuntimeConfig,
    pub hwnd: HWND,

    pub settings_mgr: SettingsManager,
    pub db: Arc<DatabaseService>,

    // Derived clipboard data.
    pub cards: Vec<CardViewItem>,
    pub custom_tags: Vec<CustomTagItem>,
    pub stats: DbStats,
    pub paste_queue: Vec<CardViewItem>,
    pub external_batch_items: Vec<CardViewItem>,
    pub external_batch_active: bool,

    // Selection / filtering.
    pub active_category: String,
    pub selected_index: usize,
    pub multi_select_mode: bool,
    pub selected_card_ids: Vec<i64>,
    pub revealed_masks: Vec<i64>,

    // Navigation.
    pub sidebar_view: SidebarView,
    pub overlay: ActiveOverlay,
    pub focused: FocusedField,
    pub is_pinned: bool,

    // Text buffers.
    pub search: TextBuffer,
    pub scratchpad: TextBuffer,
    pub scratchpad_expanded: bool,
    pub blacklist: TextBuffer,
    pub add_tag_name: TextBuffer,
    pub add_tag_icon: TextBuffer,
    pub add_tag_template: TextBuffer,
    pub add_action_name: TextBuffer,
    pub add_action_cmd: TextBuffer,
    pub add_action_hotkey: TextBuffer,
    pub add_action_activate: bool,

    // Scroll offsets (kept per page while the window lives).
    pub list_scroll_y: f32,
    pub list_max_scroll: f32,
    pub settings_scroll_y: f32,
    pub settings_max_scroll: f32,
    pub actions_scroll_y: f32,
    pub actions_max_scroll: f32,
    pub pills_scroll_x: f32,
    pub pills_max_scroll_x: f32,

    pub dragging_slider: Option<DraggingSlider>,
    pub slider_track_rect: RectF,

    // Hardware / system readouts.
    pub brightness: i32,
    pub volume: i32,
    pub vol_muted: bool,
    pub media: MediaViewData,
    pub memory_text: String,
    pub toast: Option<String>,

    // LAN overlay.
    pub lan: LanViewState,
    pub lan_port: u16,
    pub lan_token: String,

    pub ocr_backfill_progress: Option<(usize, usize)>,

    /// Layout produced by the frozen view layer for the last painted frame.
    pub layout: FrameLayoutOutput,

    // Services and child windows.
    pub pool: WorkerPool,
    pub clip_flow: ClipboardFlow,
    pub lan_flow: LanFlow,
    pub preview: PreviewWindow,
    pub pins: PinWindowManager,
    pub tray: Option<TrayIcon>,
    pub app_icon: Option<HICON>,

    // Rendering resources (created lazily on the UI thread).
    pub gfx: Option<GfxContext>,
    pub rt: Option<ID2D1HwndRenderTarget>,
    pub layered: Option<LayeredSurface>,
    pub thumbs: ThumbCache,

    // Window / input transient state.
    /// Window mode whose Win32 layered presentation (`SLWA` vs `ULW`) is
    /// currently committed on `hwnd`.
    pub presented_window_mode: WindowMode,
    pub lang: String,
    pub visible: bool,
    pub dpi_scale: f32,
    pub hover_pt: Option<(f32, f32)>,
    pub hovered_card_idx: Option<usize>,
    pub hovered_card_rect: Option<RectF>,
    /// Hit command under the cursor last frame; used to throttle repaints.
    pub hover_command: Option<crate::contracts::UiCommand>,
    pub tracking_mouse: bool,
    pub edge_dwell_ticks: u8,
    pub outside_armed: bool,
    pub last_hide_at: Instant,
    pub pending_preview: Option<(i64, usize)>,
    pub pending_preview_generation: u64,
    pub dock_left: bool,
    pub target_hwnd: HWND,
    pub registered_custom_hotkeys: usize,
    /// `true` while a menu/dialog/modal loop owns the UI thread (audit M-01).
    pub in_modal: bool,

    /// Pending debounced settings write (audit R-11).
    pub settings_dirty_at: Option<Instant>,
    /// Monotonic animation generation token (audit R-11).
    pub anim_generation: AtomicU64,
    /// One-shot flag so `WM_CAPTURECHANGED` releases a slider drag exactly once.
    pub slider_capture_lost: bool,
}

impl HostState {
    /// Builds the host state around an already-created window handle.
    pub fn try_new(config: HostRuntimeConfig, hwnd: HWND) -> Result<Self, String> {
        let mut settings_mgr = SettingsManager::load_with_root(config.settings_root.clone());
        settings_mgr.ensure_storage_directory_ready();
        let db =
            Arc::new(DatabaseService::open(&config.database_root).map_err(|err| err.to_string())?);
        if let Err(err) = std::fs::create_dir_all(&config.image_root) {
            return Err(format!("create image dir failed: {err}"));
        }

        let lang = settings_mgr.settings.language.clone();
        let initial_window_mode = settings_mgr.settings.window_mode;
        let scratchpad = settings_mgr.settings.scratchpad_content.clone();
        let blacklist = settings_mgr.settings.custom_privacy_blacklist.clone();
        let paused_at_start = settings_mgr.settings.is_manual_dnd_mode;

        let mut clip_flow = ClipboardFlow::new();
        clip_flow.set_settings(settings_mgr.settings.clone());
        clip_flow.set_image_root(config.image_root.clone());

        let mut state = Self {
            config,
            hwnd,
            settings_mgr,
            db: db.clone(),
            cards: Vec::new(),
            custom_tags: Vec::new(),
            stats: DbStats::default(),
            paste_queue: Vec::new(),
            external_batch_items: Vec::new(),
            external_batch_active: false,
            active_category: "all".to_string(),
            selected_index: 0,
            multi_select_mode: false,
            selected_card_ids: Vec::new(),
            revealed_masks: Vec::new(),
            sidebar_view: SidebarView::Clipboard,
            overlay: ActiveOverlay::None,
            focused: FocusedField::None,
            is_pinned: false,
            search: TextBuffer::default(),
            scratchpad: TextBuffer::from_text(scratchpad),
            scratchpad_expanded: false,
            blacklist: TextBuffer::from_text(blacklist),
            add_tag_name: TextBuffer::default(),
            add_tag_icon: TextBuffer::from_text("#"),
            add_tag_template: TextBuffer::default(),
            add_action_name: TextBuffer::default(),
            add_action_cmd: TextBuffer::default(),
            add_action_hotkey: TextBuffer::default(),
            add_action_activate: false,
            list_scroll_y: 0.0,
            list_max_scroll: 0.0,
            settings_scroll_y: 0.0,
            settings_max_scroll: 0.0,
            actions_scroll_y: 0.0,
            actions_max_scroll: 0.0,
            pills_scroll_x: 0.0,
            pills_max_scroll_x: 0.0,
            dragging_slider: None,
            slider_track_rect: RectF::default(),
            brightness: 100,
            volume: 50,
            vol_muted: false,
            media: MediaViewData::default(),
            memory_text: String::new(),
            toast: None,
            lan: LanViewState::default(),
            lan_port: 0,
            lan_token: String::new(),
            ocr_backfill_progress: None,
            layout: FrameLayoutOutput::default(),
            pool: WorkerPool::with_database(hwnd, db),
            clip_flow,
            lan_flow: LanFlow::new(),
            preview: PreviewWindow::new(),
            pins: PinWindowManager::new(),
            tray: None,
            app_icon: None,
            gfx: None,
            rt: None,
            layered: None,
            thumbs: ThumbCache::new(),
            presented_window_mode: initial_window_mode,
            lang,
            visible: false,
            dpi_scale: 1.0,
            hover_pt: None,
            hovered_card_idx: None,
            hovered_card_rect: None,
            hover_command: None,
            tracking_mouse: false,
            edge_dwell_ticks: 0,
            outside_armed: false,
            last_hide_at: Instant::now() - Duration::from_secs(10),
            pending_preview: None,
            pending_preview_generation: 0,
            dock_left: false,
            target_hwnd: HWND::default(),
            registered_custom_hotkeys: 0,
            in_modal: false,
            settings_dirty_at: None,
            anim_generation: AtomicU64::new(0),
            slider_capture_lost: false,
        };
        state
            .pool
            .set_deduplicate_on_copy(state.settings_mgr.settings.deduplicate_on_copy);
        state.apply_pause(paused_at_start);
        state.reload_all();
        Ok(state)
    }

    pub fn lang(&self) -> &str {
        &self.lang
    }

    pub fn is_sidebar(&self) -> bool {
        self.settings_mgr.settings.window_mode == WindowMode::Sidebar
    }

    /// Current category filter, derived from the frozen legacy string form.
    pub fn category_filter(&self) -> domain::models::CategoryFilter {
        domain::models::CategoryFilter::from_legacy(&self.active_category)
    }

    /// Reloads cards, tags and statistics from the database.
    pub fn reload_all(&mut self) {
        self.refresh_cards();
        self.refresh_tags();
        self.refresh_stats();
    }

    pub fn refresh_cards(&mut self) {
        let search = self.search.text.clone();
        let category = self.category_filter();
        let Ok(items) = self.db.get_items(&search, &category, CARD_QUERY_LIMIT) else {
            return;
        };
        self.cards = items.iter().map(card_view_item).collect();
        self.clamp_selection();
    }

    pub fn refresh_tags(&mut self) {
        if let Ok(tags) = self.db.get_custom_tags() {
            self.custom_tags = tags;
        }
    }

    pub fn refresh_stats(&mut self) {
        self.stats = self.db.get_stats();
    }

    fn clamp_selection(&mut self) {
        if self.cards.is_empty() {
            self.selected_index = 0;
        } else if self.selected_index >= self.cards.len() {
            self.selected_index = self.cards.len() - 1;
        }
    }

    pub fn card(&self, id: i64) -> Option<&CardViewItem> {
        self.cards.iter().find(|card| card.id == id)
    }

    pub fn selected_ids(&self) -> Vec<i64> {
        self.selected_card_ids.clone()
    }

    /// Batch-loads selected cards in selection order (audit R-12: no N+1).
    pub fn selected_items(&self) -> Vec<CardViewItem> {
        if self.selected_card_ids.is_empty() {
            return Vec::new();
        }
        let Ok(items) = self.db.get_items_by_ids(&self.selected_card_ids) else {
            return Vec::new();
        };
        let mut ordered = Vec::with_capacity(items.len());
        for id in &self.selected_card_ids {
            if let Some(item) = items.iter().find(|item| item.id == *id) {
                ordered.push(card_view_item(item));
            }
        }
        ordered
    }

    /// Drops every per-card piece of state for deleted rows (audit R-11).
    pub fn cascade_remove(&mut self, removed: &[i64]) {
        if removed.is_empty() {
            return;
        }
        self.selected_card_ids.retain(|id| !removed.contains(id));
        self.revealed_masks.retain(|id| !removed.contains(id));
        self.paste_queue.retain(|card| !removed.contains(&card.id));
        self.external_batch_items
            .retain(|card| !removed.contains(&card.id));
        if self
            .hovered_card_idx
            .and_then(|idx| self.cards.get(idx))
            .is_some_and(|card| removed.contains(&card.id))
        {
            self.hovered_card_idx = None;
            self.hovered_card_rect = None;
        }
        if self
            .pending_preview
            .is_some_and(|(id, _)| removed.contains(&id))
        {
            self.pending_preview = None;
        }
        self.reload_all();
    }

    /// Clears all transient per-card state after a full history wipe.
    pub fn cascade_clear_all(&mut self) {
        self.selected_card_ids.clear();
        self.revealed_masks.clear();
        self.paste_queue.clear();
        self.external_batch_items.clear();
        self.external_batch_active = false;
        self.hovered_card_idx = None;
        self.hovered_card_rect = None;
        self.pending_preview = None;
        self.selected_index = 0;
        self.list_scroll_y = 0.0;
        self.reload_all();
    }

    pub fn set_toast(&mut self, message: impl Into<String>) {
        self.toast = Some(message.into());
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::SetTimer(
                    self.hwnd,
                    TIMER_TOAST_EXPIRE,
                    1600,
                    None,
                );
            }
        }
        self.invalidate();
    }

    pub fn clear_toast(&mut self) -> bool {
        self.toast.take().is_some()
    }

    pub fn invalidate(&self) {
        if self.hwnd.0.is_null() {
            return;
        }
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(self.hwnd, None, false);
        }
    }

    /// Marks the settings file for a debounced write.
    pub fn mark_settings_dirty(&mut self) {
        self.settings_dirty_at = Some(Instant::now());
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::SetTimer(
                    self.hwnd,
                    TIMER_SETTINGS_FLUSH,
                    SETTINGS_SAVE_DEBOUNCE.as_millis() as u32,
                    None,
                );
            }
        }
    }

    /// Writes the settings file when the debounce window has elapsed.
    pub fn flush_settings_if_due(&mut self) -> bool {
        let Some(dirty_at) = self.settings_dirty_at else {
            return false;
        };
        if dirty_at.elapsed() < SETTINGS_SAVE_DEBOUNCE {
            return false;
        }
        self.settings_dirty_at = None;
        let _ = self.settings_mgr.save();
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::KillTimer(
                    self.hwnd,
                    TIMER_SETTINGS_FLUSH,
                );
            }
        }
        true
    }

    /// Forces a settings write (used on exit).
    pub fn flush_settings_now(&mut self) {
        if self.settings_dirty_at.take().is_some() {
            let _ = self.settings_mgr.save();
        }
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::KillTimer(
                    self.hwnd,
                    TIMER_SETTINGS_FLUSH,
                );
            }
        }
    }

    /// Bumps the animation generation and returns the new token.
    pub fn bump_anim_generation(&self) -> u64 {
        self.anim_generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn anim_generation(&self) -> u64 {
        self.anim_generation.load(Ordering::SeqCst)
    }

    /// Single source of truth for "paused" (audit R-07).
    ///
    /// The clipboard monitor and the LAN receiver must never disagree: while
    /// paused, a remote text event that slipped into `drain_events()` could
    /// otherwise overwrite the local clipboard. Both services are updated
    /// together here, and every pause toggle goes through this method.
    pub fn apply_pause(&mut self, paused: bool) {
        self.clip_flow.set_paused(paused);
        self.lan_flow.set_paused(paused);
    }

    /// Applies a worker response to the UI state. Returns `true` when a repaint
    /// is required.
    pub fn apply_worker_response(&mut self, response: WorkerResponse) -> bool {
        match response {
            WorkerResponse::ClipboardStored {
                request_id: _,
                item_id: _,
                deduplicated,
            } => {
                if !deduplicated {
                    self.reload_all();
                }
                true
            }
            WorkerResponse::OcrFinished {
                item_id,
                status,
                text,
                manual: _,
            } => {
                if status != domain::models::OcrStatus::Failed {
                    let _ = self.db.update_item_ocr_text(item_id, &text);
                }
                self.reload_all();
                true
            }
            WorkerResponse::BackfillProgress { processed, total } => {
                self.ocr_backfill_progress = Some((processed, total));
                true
            }
            WorkerResponse::BackfillFinished { processed } => {
                self.ocr_backfill_progress = None;
                let key = if processed > 0 {
                    "BackfillOcrDone"
                } else {
                    "BackfillOcrNone"
                };
                let message = domain::i18n::tr_fmt1(&self.lang, key, processed);
                self.set_toast(message);
                true
            }
            WorkerResponse::ThumbnailReady { .. } => true,
            WorkerResponse::GcFinished { .. } => false,
            WorkerResponse::HardwareSynced {
                brightness,
                volume,
                muted,
                media,
            } => {
                let changed = self.brightness != brightness
                    || self.volume != volume
                    || self.vol_muted != muted
                    || self.media.has_media != media.has_media
                    || self.media.is_playing != media.is_playing;
                self.brightness = brightness;
                self.volume = volume;
                self.vol_muted = muted;
                self.media.has_media = media.has_media;
                self.media.is_playing = media.is_playing;
                changed
            }
            WorkerResponse::Failed {
                request_id: _,
                message,
            } => {
                self.set_toast(message);
                true
            }
        }
    }

    /// Builds the immutable render model for the frozen view layer.
    pub fn render_model(&self, caret_anchor_dip: (f32, f32)) -> UiRenderModel<'_> {
        let settings: &AppSettings = &self.settings_mgr.settings;
        let lan = if self.lan.running || !self.lan.url.is_empty() || self.lan.qr.is_some() {
            Some(LanView {
                port: self.lan_port,
                session_token: &self.lan_token,
                qr: self.lan.qr.as_ref(),
                status: &self.lan.status,
            })
        } else {
            None
        };
        UiRenderModel {
            settings,
            lang: &self.lang,
            cards: &self.cards,
            custom_tags: &self.custom_tags,
            stats: &self.stats,
            paste_queue: &self.paste_queue,
            external_batch_items: &self.external_batch_items,
            revealed_masks: &self.revealed_masks,
            active_category: &self.active_category,
            selected_index: self.selected_index,
            hovered_card_idx: self.hovered_card_idx,
            hovered_card_rect: self.hovered_card_rect,
            multi_select_mode: self.multi_select_mode,
            selected_card_ids: &self.selected_card_ids,
            external_batch_active: self.external_batch_active,
            sidebar_view: self.sidebar_view,
            overlay: self.overlay,
            focused: self.focused,
            is_pinned: self.is_pinned,
            search_input: self.search.view(),
            scratchpad_input: self.scratchpad.view(),
            scratchpad_expanded: self.scratchpad_expanded,
            blacklist_input: self.blacklist.view(),
            add_tag_name: self.add_tag_name.view(),
            add_tag_icon: self.add_tag_icon.view(),
            add_tag_template: self.add_tag_template.view(),
            add_action_name: self.add_action_name.view(),
            add_action_cmd: self.add_action_cmd.view(),
            add_action_hotkey: self.add_action_hotkey.view(),
            add_action_activate: self.add_action_activate,
            list_scroll_y: self.list_scroll_y,
            list_max_scroll: self.list_max_scroll,
            settings_scroll_y: self.settings_scroll_y,
            settings_max_scroll: self.settings_max_scroll,
            actions_scroll_y: self.actions_scroll_y,
            actions_max_scroll: self.actions_max_scroll,
            pills_scroll_x: self.pills_scroll_x,
            pills_max_scroll_x: self.pills_max_scroll_x,
            dragging_slider: self.dragging_slider,
            slider_track_rect: self.slider_track_rect,
            brightness: self.brightness,
            volume: self.volume,
            vol_muted: self.vol_muted,
            media: MediaView {
                has_media: self.media.has_media,
                title: &self.media.title,
                artist: &self.media.artist,
                is_playing: self.media.is_playing,
                source_app_id: &self.media.source_app_id,
            },
            memory_text: &self.memory_text,
            toast: self.toast.as_deref(),
            lan,
            ocr_backfill_progress: self.ocr_backfill_progress,
            caret_anchor_dip,
        }
    }

    /// Records the currently focused text buffer.
    pub fn focused_buffer_mut(&mut self) -> Option<&mut TextBuffer> {
        match self.focused {
            FocusedField::Search => Some(&mut self.search),
            FocusedField::Scratchpad => Some(&mut self.scratchpad),
            FocusedField::Blacklist => Some(&mut self.blacklist),
            FocusedField::AddTagName => Some(&mut self.add_tag_name),
            FocusedField::AddTagIcon => Some(&mut self.add_tag_icon),
            FocusedField::AddTagTemplate => Some(&mut self.add_tag_template),
            FocusedField::AddActionName => Some(&mut self.add_action_name),
            FocusedField::AddActionCmd => Some(&mut self.add_action_cmd),
            FocusedField::AddActionHotkey => Some(&mut self.add_action_hotkey),
            FocusedField::None => None,
        }
    }

    /// Recomputes the initial LAN presentation from a running flow.
    pub fn sync_lan_view(&mut self) {
        self.lan.running = self.lan_flow.is_running();
        if let Some(url) = self.lan_flow.pairing_url() {
            let (port, token) = parse_pairing_url(&url);
            self.lan.url = url.clone();
            self.lan.status = url;
            self.lan_port = port;
            self.lan_token = token;
        }
        self.lan.qr = self.lan_flow.qr_matrix();
    }

    /// Debounce tick; returns whether the settings file was written.
    pub fn tick(&mut self) -> bool {
        self.flush_settings_if_due()
    }

    /// Normalises opacity after a bulk change and returns the effective theme.
    pub fn normalized_theme(&mut self) -> ThemeKind {
        self.settings_mgr.settings.window_opacity =
            normalize_window_opacity(self.settings_mgr.settings.window_opacity);
        self.settings_mgr.settings.theme_mode
    }

    /// Directory image paths are validated against.
    pub fn image_root(&self) -> PathBuf {
        self.config.image_root.clone()
    }
}

impl Drop for HostState {
    fn drop(&mut self) {
        self.flush_settings_now();
        self.preview.destroy();
        self.pins.destroy_all();
        self.lan_flow.stop();
        self.clip_flow.shutdown();
        self.pool.shutdown();
        // Dropping the tray icon removes the shell notification entry.
        self.tray = None;
    }
}

/// Converts a database row into the pre-computed immutable card view.
pub fn card_view_item(item: &domain::models::ClipboardItem) -> CardViewItem {
    let inspection = domain::sensitive::inspect_and_mask(&item.content);
    let sensitive = inspection.is_sensitive.then(|| SensitiveView {
        badge_key: inspection.badge_key.to_string(),
        masked_text: inspection.masked_text,
    });
    let summary = if item.summary.trim().is_empty() {
        summarize(&item.content)
    } else {
        item.summary.clone()
    };
    CardViewItem {
        id: item.id,
        item_type: item.item_type,
        content: item.content.clone(),
        summary,
        source_app: item.source_app.clone(),
        created_at: item.created_at.clone(),
        is_pinned: item.is_pinned,
        char_count: item.char_count,
        custom_tag: item.custom_tag.clone(),
        ocr_text: item.ocr_text.clone(),
        full_image_path: item.full_image_path.clone(),
        is_ocr_keyword_matched: item.is_ocr_keyword_matched,
        sensitive,
        sha256: item.sha256.clone(),
        ocr_status: item.ocr_status,
    }
}

fn summarize(content: &str) -> String {
    let line = content
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    line.chars().take(160).collect()
}

/// Splits `http://host:port/?t=token` into its port and token parts.
pub fn parse_pairing_url(url: &str) -> (u16, String) {
    let mut port = 0u16;
    let mut token = String::new();
    if let Some((_, rest)) = url.split_once("://") {
        let authority = rest.split('/').next().unwrap_or("");
        if let Some((_, raw_port)) = authority.rsplit_once(':') {
            port = raw_port.parse().unwrap_or(0);
        }
    }
    if let Some((_, query)) = url.split_once("?t=") {
        token = query.to_string();
    }
    (port, token)
}
