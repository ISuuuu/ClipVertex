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

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use domain::app_policy::AppPolicyCache;
use domain::database::DatabaseService;
use domain::models::{AppPolicyRule, AppSettings, CustomTagItem, DbStats, ThemeKind, WindowMode};
use domain::settings::SettingsManager;
use domain::theme::normalize_window_opacity;
use win::tray::TrayIcon;
use win::updater::{detect_install_kind, InstallKind, UpdateReleaseInfo};
use windows::core::PCWSTR;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::ID2D1HwndRenderTarget;
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, IsIconic, IsWindow, SetWindowTextW, HICON,
};

use crate::contracts::{
    ActiveOverlay, BoolSetting, CardViewItem, DraggingSlider, FocusedField, FrameLayoutOutput,
    LanView, MediaView, RectF, SensitiveView, SettingsTab, SidebarView, TextBufferView,
    UiRenderModel, UpdateUiPhase, UpdateView,
};
use crate::gfx::{GfxContext, LayeredSurface, ThumbCache};
use crate::host::clipboard_flow::ClipboardFlow;
use crate::host::lan_flow::LanFlow;
use crate::host::pin_window::PinWindowManager;
use crate::host::preview_window::PreviewWindow;
use crate::host::types::{
    HostRuntimeConfig, LanViewState, UpdateWorkerEvent, WorkerRequest, WorkerResponse,
    SWITCH_ANIM_DURATION_MS,
};
use crate::host::workers::WorkerPool;

/// Debounce window for `settings.json` writes (audit R-11).
pub const SETTINGS_SAVE_DEBOUNCE: Duration = Duration::from_millis(300);
/// Timer that flushes a debounced settings write.
pub const TIMER_SETTINGS_FLUSH: usize = 8;
/// Timer that expires the transient toast message.
pub const TIMER_TOAST_EXPIRE: usize = 9;
/// Hard page size of the card query (audit R-12: explicit, configurable limit).
pub const CARD_QUERY_LIMIT: usize = 150;
/// Minimum dynamic query limit.
pub const CARD_QUERY_MIN_LIMIT: usize = 150;
/// Maximum dynamic query limit when users configure 500/1000/unlimited history.
pub const CARD_QUERY_MAX_LIMIT: usize = 2000;
/// Window during which a deleted card batch can be restored with `Ctrl+Z`.
pub const UNDO_DELETE_WINDOW: Duration = Duration::from_secs(5);

/// Deleted items retained briefly for `Ctrl+Z` undo.
#[derive(Debug, Clone)]
pub struct UndoDeleteBatch {
    pub items: Vec<domain::models::ClipboardItem>,
    pub expires_at: Instant,
}

/// Single text input buffer with a character-indexed cursor and optional selection.
#[derive(Debug, Clone, Default)]
pub struct TextBuffer {
    pub text: String,
    pub cursor: usize,
    pub anchor: Option<usize>,
}

impl TextBuffer {
    pub fn from_text(text: impl Into<String>) -> Self {
        let text = text.into();
        let cursor = text.chars().count();
        Self {
            text,
            cursor,
            anchor: None,
        }
    }

    pub fn view(&self) -> TextBufferView<'_> {
        TextBufferView {
            text: &self.text,
            cursor: self.cursor,
            selection: self.selection_range(),
        }
    }

    pub fn set_text(&mut self, text: impl Into<String>) {
        self.text = text.into();
        self.cursor = self.text.chars().count();
        self.anchor = None;
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
        self.anchor = None;
    }

    pub fn selection_range(&self) -> Option<(usize, usize)> {
        let anchor = self.anchor?;
        let len = self.text.chars().count();
        let a = anchor.min(len);
        let c = self.cursor.min(len);
        if a == c {
            None
        } else {
            Some((a.min(c), a.max(c)))
        }
    }

    pub fn selected_text(&self) -> Option<&str> {
        let (start, end) = self.selection_range()?;
        let s_byte = self.char_to_byte(start);
        let e_byte = self.char_to_byte(end);
        self.text.get(s_byte..e_byte)
    }

    pub fn select_all(&mut self) -> bool {
        let len = self.text.chars().count();
        if len == 0 {
            return false;
        }
        self.anchor = Some(0);
        self.cursor = len;
        true
    }

    pub fn clear_selection(&mut self) {
        self.anchor = None;
    }

    pub fn delete_selection(&mut self) -> bool {
        let Some((start, end)) = self.selection_range() else {
            self.anchor = None;
            return false;
        };
        let s_byte = self.char_to_byte(start);
        let e_byte = self.char_to_byte(end);
        self.text.replace_range(s_byte..e_byte, "");
        self.cursor = start;
        self.anchor = None;
        true
    }

    fn char_to_byte(&self, char_idx: usize) -> usize {
        self.text
            .char_indices()
            .nth(char_idx)
            .map(|(byte, _)| byte)
            .unwrap_or(self.text.len())
    }

    fn byte_index(&self) -> usize {
        self.char_to_byte(self.cursor)
    }

    pub fn insert_char(&mut self, ch: char) {
        self.delete_selection();
        let index = self.byte_index();
        self.text.insert(index, ch);
        self.cursor += 1;
    }

    pub fn insert_str(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.delete_selection();
        let index = self.byte_index();
        self.text.insert_str(index, text);
        self.cursor += text.chars().count();
    }

    pub fn backspace(&mut self) -> bool {
        if self.delete_selection() {
            return true;
        }
        if self.cursor == 0 {
            return false;
        }
        let previous = self.cursor - 1;
        let start = self.char_to_byte(previous);
        let end = self.byte_index();
        self.text.replace_range(start..end, "");
        self.cursor = previous;
        true
    }

    pub fn delete_forward(&mut self) -> bool {
        if self.delete_selection() {
            return true;
        }
        let start = self.byte_index();
        if start >= self.text.len() {
            return false;
        }
        let end = self.char_to_byte(self.cursor + 1);
        self.text.replace_range(start..end, "");
        true
    }

    pub fn move_left(&mut self) -> bool {
        self.move_left_ext(false)
    }

    pub fn move_right(&mut self) -> bool {
        self.move_right_ext(false)
    }

    pub fn move_home(&mut self) -> bool {
        self.move_home_ext(false)
    }

    pub fn move_end(&mut self) -> bool {
        self.move_end_ext(false)
    }

    pub fn move_left_ext(&mut self, extend: bool) -> bool {
        if !extend {
            if let Some((start, _)) = self.selection_range() {
                self.cursor = start;
                self.anchor = None;
                return true;
            }
            self.anchor = None;
            if self.cursor == 0 {
                return false;
            }
            self.cursor -= 1;
            return true;
        }
        if self.cursor == 0 {
            return false;
        }
        if self.anchor.is_none() {
            self.anchor = Some(self.cursor);
        }
        self.cursor -= 1;
        if self.anchor == Some(self.cursor) {
            self.anchor = None;
        }
        true
    }

    pub fn move_right_ext(&mut self, extend: bool) -> bool {
        let len = self.text.chars().count();
        if !extend {
            if let Some((_, end)) = self.selection_range() {
                self.cursor = end;
                self.anchor = None;
                return true;
            }
            self.anchor = None;
            if self.cursor >= len {
                return false;
            }
            self.cursor += 1;
            return true;
        }
        if self.cursor >= len {
            return false;
        }
        if self.anchor.is_none() {
            self.anchor = Some(self.cursor);
        }
        self.cursor += 1;
        if self.anchor == Some(self.cursor) {
            self.anchor = None;
        }
        true
    }

    pub fn move_home_ext(&mut self, extend: bool) -> bool {
        if !extend {
            let had_sel = self.selection_range().is_some();
            self.anchor = None;
            if self.cursor == 0 && !had_sel {
                return false;
            }
            self.cursor = 0;
            return true;
        }
        if self.cursor == 0 {
            return false;
        }
        if self.anchor.is_none() {
            self.anchor = Some(self.cursor);
        }
        self.cursor = 0;
        if self.anchor == Some(0) {
            self.anchor = None;
        }
        true
    }

    pub fn move_end_ext(&mut self, extend: bool) -> bool {
        let end = self.text.chars().count();
        if !extend {
            let had_sel = self.selection_range().is_some();
            self.anchor = None;
            if self.cursor == end && !had_sel {
                return false;
            }
            self.cursor = end;
            return true;
        }
        if self.cursor == end {
            return false;
        }
        if self.anchor.is_none() {
            self.anchor = Some(self.cursor);
        }
        self.cursor = end;
        if self.anchor == Some(end) {
            self.anchor = None;
        }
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

/// Active sidebar slide-in / slide-out animation state.
#[derive(Debug, Clone, Copy)]
pub struct SlideAnim {
    pub start_x: i32,
    pub target_x: i32,
    pub y: i32,
    pub started_at: Instant,
    pub duration_ms: f32,
    pub hide_on_finish: bool,
}

/// UI-thread state for in-app update checking, resumable download, and installation.
pub struct UpdateRuntimeState {
    pub phase: UpdateUiPhase,
    pub release: Option<UpdateReleaseInfo>,
    pub install_kind: InstallKind,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub speed_bps: u64,
    pub reconnect_attempt: u32,
    pub reconnect_max: u32,
    pub status_message: String,
    pub can_resume: bool,
    pub ready_path: Option<PathBuf>,
    pub blink_on: bool,
    pub cancel_flag: Option<Arc<AtomicBool>>,
    pub events: Arc<Mutex<Vec<UpdateWorkerEvent>>>,
    pub check_in_flight: bool,
    pub download_in_flight: bool,
}

impl UpdateRuntimeState {
    pub fn new(install_kind: InstallKind) -> Self {
        Self {
            phase: UpdateUiPhase::Idle,
            release: None,
            install_kind,
            downloaded_bytes: 0,
            total_bytes: None,
            speed_bps: 0,
            reconnect_attempt: 0,
            reconnect_max: win::updater::DEFAULT_RETRY_DELAYS.len() as u32,
            status_message: String::new(),
            can_resume: false,
            ready_path: None,
            blink_on: true,
            cancel_flag: None,
            events: Arc::new(Mutex::new(Vec::new())),
            check_in_flight: false,
            download_in_flight: false,
        }
    }

    pub fn has_available(&self) -> bool {
        self.release.is_some()
    }

    pub fn install_kind_key(&self) -> &'static str {
        let kind = self
            .release
            .as_ref()
            .map(|r| r.install_kind)
            .unwrap_or(self.install_kind);
        match kind {
            InstallKind::Installer => "UpdateInstallKindInstaller",
            InstallKind::Portable => "UpdateInstallKindPortable",
        }
    }

    pub fn push_event(events: &Mutex<Vec<UpdateWorkerEvent>>, event: UpdateWorkerEvent) {
        let mut guard = match events.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard.push(event);
    }

    pub fn drain_events(&self) -> Vec<UpdateWorkerEvent> {
        let mut guard = match self.events.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        std::mem::take(&mut *guard)
    }

    pub fn view(&self) -> UpdateView<'_> {
        let (version, notes, html_url) = match self.release.as_ref() {
            Some(rel) => (
                rel.version.as_str(),
                rel.notes.as_str(),
                rel.html_url.as_str(),
            ),
            None => ("", "", ""),
        };
        UpdateView {
            phase: self.phase,
            has_available: self.has_available(),
            blink_on: self.blink_on,
            version,
            install_kind_key: self.install_kind_key(),
            notes,
            downloaded_bytes: self.downloaded_bytes,
            total_bytes: self.total_bytes,
            speed_bps: self.speed_bps,
            reconnect_attempt: self.reconnect_attempt,
            reconnect_max: self.reconnect_max,
            status_message: &self.status_message,
            can_resume: self.can_resume,
            html_url,
        }
    }
}

/// Active smooth transition for one boolean toggle switch.
#[derive(Debug, Clone, Copy)]
pub struct SwitchAnimTrack {
    pub from: f32,
    pub to: f32,
    pub started_at: Instant,
}

impl SwitchAnimTrack {
    fn eval_at(&self, now: Instant) -> (f32, bool) {
        let elapsed_ms = now.saturating_duration_since(self.started_at).as_secs_f32() * 1000.0;
        let raw = (elapsed_ms / SWITCH_ANIM_DURATION_MS).clamp(0.0, 1.0);
        let eased = 1.0 - (1.0 - raw).powi(3);
        let value = self.from + (self.to - self.from) * eased;
        (value, raw >= 1.0)
    }
}

/// Coalesced background synchronization state for the Windows autostart registry entry.
#[derive(Default)]
pub struct AutostartSyncState {
    pub pending_target: Option<bool>,
    pub generation: u64,
    pub worker_pending: Arc<Mutex<Option<(u64, bool)>>>,
    pub worker_running: Arc<AtomicBool>,
    pub results: Arc<Mutex<Vec<(u64, bool, bool)>>>,
}

/// Runtime state for the standalone QQ-style two-column Settings window.
pub struct SettingsWindowState {
    pub hwnd: HWND,
    pub dpi_scale: f32,
    pub surface: Option<LayeredSurface>,
    pub layout: FrameLayoutOutput,
    pub hover_pt: Option<(f32, f32)>,
    pub tracking_mouse: bool,
    pub dragging_slider: Option<DraggingSlider>,
    pub slider_track_rect: RectF,
    pub switch_anims: Vec<(BoolSetting, SwitchAnimTrack)>,
    pub switch_anim_snapshot: Vec<(BoolSetting, f32)>,
}

impl Default for SettingsWindowState {
    fn default() -> Self {
        Self {
            hwnd: HWND::default(),
            dpi_scale: 1.0,
            surface: None,
            layout: FrameLayoutOutput::default(),
            hover_pt: None,
            tracking_mouse: false,
            dragging_slider: None,
            slider_track_rect: RectF::default(),
            switch_anims: Vec::new(),
            switch_anim_snapshot: Vec::new(),
        }
    }
}

impl SettingsWindowState {
    pub fn is_open(&self) -> bool {
        !self.hwnd.0.is_null() && unsafe { IsWindow(self.hwnd).as_bool() }
    }

    pub fn is_active(&self) -> bool {
        self.is_open() && !unsafe { IsIconic(self.hwnd).as_bool() }
    }

    pub fn current_switch_progress(&self, setting: BoolSetting, fallback_checked: bool) -> f32 {
        let now = Instant::now();
        if let Some((_, track)) = self.switch_anims.iter().find(|(s, _)| *s == setting) {
            track.eval_at(now).0
        } else if fallback_checked {
            1.0
        } else {
            0.0
        }
    }

    pub fn start_switch_anim(&mut self, setting: BoolSetting, target: bool) {
        let now = Instant::now();
        let current = self.current_switch_progress(setting, !target);
        let to = if target { 1.0 } else { 0.0 };
        let track = SwitchAnimTrack {
            from: current,
            to,
            started_at: now,
        };
        if let Some(existing) = self.switch_anims.iter_mut().find(|(s, _)| *s == setting) {
            existing.1 = track;
        } else {
            self.switch_anims.push((setting, track));
        }
        self.rebuild_switch_anim_snapshot(now);
    }

    pub fn advance_switch_anims(&mut self) -> (bool, bool) {
        if self.switch_anims.is_empty() {
            if !self.switch_anim_snapshot.is_empty() {
                self.switch_anim_snapshot.clear();
                return (true, false);
            }
            return (false, false);
        }
        let now = Instant::now();
        self.switch_anims.retain(|(_, track)| !track.eval_at(now).1);
        self.rebuild_switch_anim_snapshot(now);
        (true, !self.switch_anims.is_empty())
    }

    pub fn clear_switch_anims(&mut self) {
        self.switch_anims.clear();
        self.switch_anim_snapshot.clear();
    }

    fn rebuild_switch_anim_snapshot(&mut self, now: Instant) {
        self.switch_anim_snapshot.clear();
        for (setting, track) in &self.switch_anims {
            self.switch_anim_snapshot
                .push((*setting, track.eval_at(now).0));
        }
    }
}

/// Everything the UI thread owns.
pub struct HostState {
    pub config: HostRuntimeConfig,
    pub hwnd: HWND,

    pub settings_mgr: SettingsManager,
    pub db: Arc<DatabaseService>,
    pub app_policies: Arc<AppPolicyCache>,
    pub policy_rules: Vec<AppPolicyRule>,
    pub known_source_apps: Vec<(String, String)>,
    pub file_probe_cache: HashMap<i64, (Vec<bool>, Vec<String>)>,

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
    pub multi_select_anchor: Option<usize>,
    pub revealed_masks: Vec<i64>,

    // Navigation.
    pub sidebar_view: SidebarView,
    pub settings_tab: SettingsTab,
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
    /// Deferred startup warning shown when the window first opens (e.g. DPAPI reset).
    pub pending_startup_toast: Option<String>,

    // LAN overlay.
    pub lan: LanViewState,
    pub lan_port: u16,
    pub lan_token: String,

    pub ocr_backfill_progress: Option<(usize, usize)>,
    pub update: UpdateRuntimeState,

    /// Layout produced by the frozen view layer for the last painted frame.
    pub layout: FrameLayoutOutput,

    // Services and child windows.
    pub pool: WorkerPool,
    pub clip_flow: ClipboardFlow,
    pub lan_flow: LanFlow,
    pub preview: PreviewWindow,
    pub pins: PinWindowManager,
    pub settings_win: SettingsWindowState,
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
    pub auto_retract_ticks: u8,
    pub mouse_entered_after_show: bool,
    pub outside_armed: bool,
    pub shown_at: Instant,
    pub last_hide_at: Instant,
    pub drag_start: Option<(i32, i32, i64)>,
    pub pending_single_click: Option<(i64, u8, f32, f32)>,
    pub slide_anim: Option<SlideAnim>,
    pub slide_pacer_gen: Arc<AtomicU64>,
    pub pending_preview: Option<(i64, usize)>,
    pub pending_preview_generation: u64,
    pub dock_left: bool,
    pub target_hwnd: HWND,
    pub registered_custom_hotkeys: usize,
    pub modal_depth: u32,
    /// `true` while a menu/dialog/modal loop owns the UI thread (audit M-01).
    pub in_modal: bool,

    /// Pending debounced settings write (audit R-11).
    pub settings_dirty_at: Option<Instant>,
    /// Pending coalesced tray/taskbar Explorer IPC sync.
    pub pending_tray_taskbar_sync: bool,
    /// Coalesced background autostart registry sync.
    pub autostart_sync: AutostartSyncState,
    /// Monotonic animation generation token (audit R-11).
    pub anim_generation: AtomicU64,
    /// One-shot flag so `WM_CAPTURECHANGED` releases a slider drag exactly once.
    pub slider_capture_lost: bool,
    /// Cached Windows `SPI_GETWHEELSCROLLLINES` value (synced on `WM_SETTINGCHANGE`).
    pub wheel_scroll_lines: u32,
    /// Last deleted items available for `Ctrl+Z` undo within [`UNDO_DELETE_WINDOW`].
    pub undo_delete: Option<UndoDeleteBatch>,
    /// Tracks whether the main global hotkey (or `Alt+V` fallback) succeeded.
    pub main_hotkey_registered: bool,
    /// `true` when `Win + V` is registered via Track 1 (`RegisterHotKey`).
    pub win_v_via_reg: bool,
    /// Active Track 2 `WH_KEYBOARD_LL` hook guard for registry-free `Win + V`.
    pub win_v_hook: Option<win::hotkey::WinVHookGuard>,
    /// Debounce timestamp for Track 2 `Win + V` hook toggle messages.
    pub last_win_v_toggle_at: Instant,
}

impl HostState {
    /// Builds the host state around an already-created window handle.
    pub fn try_new(config: HostRuntimeConfig, hwnd: HWND) -> Result<Self, String> {
        let mut settings_mgr = SettingsManager::load_with_root(config.settings_root.clone());
        let mut settings_dirty_for_dpapi = false;
        let mut pending_startup_toast: Option<String> = None;
        let raw_pin = settings_mgr.settings.lan_peer_pin.trim().to_string();
        if !raw_pin.is_empty() {
            let was_plaintext = !raw_pin.starts_with("dpapi:");
            match win::dpapi::unprotect_secret(&raw_pin) {
                Some(plain) => {
                    settings_mgr.settings.lan_peer_pin = plain;
                    if was_plaintext {
                        settings_dirty_for_dpapi = true;
                    }
                }
                None => {
                    settings_mgr.settings.lan_peer_pin.clear();
                    settings_dirty_for_dpapi = true;
                    pending_startup_toast = Some(
                        domain::i18n::tr(&settings_mgr.settings.language, "DpapiPinResetNotice")
                            .to_string(),
                    );
                }
            }
        }
        settings_mgr.ensure_storage_directory_ready();
        let db =
            Arc::new(DatabaseService::open(&config.database_root).map_err(|err| err.to_string())?);
        if let Err(err) = std::fs::create_dir_all(&config.image_root) {
            return Err(format!("create image dir failed: {err}"));
        }

        let lang = settings_mgr.settings.language.clone();
        let initial_window_mode = settings_mgr.settings.window_mode;
        let initial_dock_left = settings_mgr.settings.dock_edge.eq_ignore_ascii_case("Left");
        let scratchpad = settings_mgr.settings.scratchpad_content.clone();
        let blacklist = settings_mgr.settings.custom_privacy_blacklist.clone();

        let policy_rules = db.list_app_policies().unwrap_or_default();
        let app_policies = Arc::new(AppPolicyCache::from_rules(&policy_rules));
        let known_source_apps = db.list_known_source_apps().unwrap_or_default();

        let mut clip_flow = ClipboardFlow::new();
        clip_flow.set_settings(settings_mgr.settings.clone());
        clip_flow.set_image_root(config.image_root.clone());
        clip_flow.set_policy_cache(Some(Arc::clone(&app_policies)));
        let install_kind = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(detect_install_kind))
            .unwrap_or(InstallKind::Portable);

        let mut state = Self {
            config,
            hwnd,
            settings_mgr,
            db: db.clone(),
            app_policies,
            policy_rules,
            known_source_apps,
            file_probe_cache: HashMap::new(),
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
            multi_select_anchor: None,
            revealed_masks: Vec::new(),
            sidebar_view: SidebarView::Clipboard,
            settings_tab: SettingsTab::General,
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
            memory_text: win::memory::get_formatted_memory_usage(),
            toast: None,
            pending_startup_toast,
            lan: LanViewState::default(),
            lan_port: 0,
            lan_token: String::new(),
            ocr_backfill_progress: None,
            update: UpdateRuntimeState::new(install_kind),
            layout: FrameLayoutOutput::default(),
            pool: WorkerPool::with_database(hwnd, db),
            clip_flow,
            lan_flow: LanFlow::new(),
            preview: PreviewWindow::new(),
            pins: PinWindowManager::new(),
            settings_win: SettingsWindowState::default(),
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
            auto_retract_ticks: 0,
            mouse_entered_after_show: false,
            outside_armed: false,
            shown_at: Instant::now() - Duration::from_secs(10),
            last_hide_at: Instant::now() - Duration::from_secs(10),
            drag_start: None,
            pending_single_click: None,
            slide_anim: None,
            slide_pacer_gen: Arc::new(AtomicU64::new(0)),
            pending_preview: None,
            pending_preview_generation: 0,
            dock_left: initial_dock_left,
            target_hwnd: HWND::default(),
            registered_custom_hotkeys: 0,
            modal_depth: 0,
            in_modal: false,
            settings_dirty_at: None,
            pending_tray_taskbar_sync: false,
            autostart_sync: AutostartSyncState::default(),
            anim_generation: AtomicU64::new(0),
            slider_capture_lost: false,
            wheel_scroll_lines: win::sys_ctrl::get_wheel_scroll_lines(),
            undo_delete: None,
            main_hotkey_registered: true,
            win_v_via_reg: false,
            win_v_hook: None,
            last_win_v_toggle_at: Instant::now() - Duration::from_secs(10),
        };
        state
            .pool
            .set_deduplicate_on_copy(state.settings_mgr.settings.deduplicate_on_copy);
        state
            .pool
            .set_max_history_count(state.settings_mgr.settings.max_history_count);
        state
            .pool
            .set_max_storage_mb(state.settings_mgr.settings.max_storage_mb);
        if settings_dirty_for_dpapi {
            if let Err(err) = state.save_settings_protected() {
                state.pending_startup_toast = Some(format!(
                    "{}: {err}",
                    domain::i18n::tr(&state.lang, "SettingsSaveFailed")
                ));
            }
        }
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

    /// Reloads cards, tags, statistics and per-app policies from the database.
    pub fn reload_all(&mut self) {
        self.refresh_app_policies();
        self.refresh_cards();
        self.refresh_tags();
        self.refresh_stats();
    }

    pub fn effective_card_query_limit(&self) -> usize {
        let max_count = self.settings_mgr.settings.max_history_count;
        if max_count <= 0 {
            CARD_QUERY_MAX_LIMIT
        } else {
            (max_count as usize)
                .saturating_add(100)
                .clamp(CARD_QUERY_MIN_LIMIT, CARD_QUERY_MAX_LIMIT)
        }
    }

    pub fn refresh_wheel_scroll_lines(&mut self) {
        self.wheel_scroll_lines = win::sys_ctrl::get_wheel_scroll_lines();
    }

    pub fn wheel_scroll_step(&self, delta: i32, page_dip: f32) -> f32 {
        let notches = delta as f32 / 120.0;
        if self.wheel_scroll_lines == u32::MAX {
            notches * (page_dip * 0.85).max(60.0)
        } else {
            let lines = self.wheel_scroll_lines.clamp(1, 30) as f32;
            notches * (lines * 20.0)
        }
    }

    pub fn record_undo_delete(&mut self, items: Vec<domain::models::ClipboardItem>) {
        if items.is_empty() {
            self.undo_delete = None;
            return;
        }
        self.undo_delete = Some(UndoDeleteBatch {
            items,
            expires_at: Instant::now() + UNDO_DELETE_WINDOW,
        });
    }

    pub fn take_valid_undo_delete(&mut self) -> Option<Vec<domain::models::ClipboardItem>> {
        let batch = self.undo_delete.take()?;
        if Instant::now() <= batch.expires_at {
            Some(batch.items)
        } else {
            None
        }
    }

    pub fn refresh_cards(&mut self) {
        let search = self.search.text.clone();
        let category = self.category_filter();
        let limit = self.effective_card_query_limit();
        let sort_mode = self.settings_mgr.settings.sort_mode;
        let Ok(items) = self
            .db
            .get_items_sorted(&search, &category, limit, sort_mode)
        else {
            return;
        };
        self.cards = items.iter().map(card_view_item).collect();
        let mut to_probe: Vec<(i64, Vec<String>)> = Vec::new();
        for card in &mut self.cards {
            if card.is_file() {
                if let Some((missing, icons)) = self.file_probe_cache.get(&card.id) {
                    card.missing_files = missing.clone();
                    card.file_icon_paths = icons.clone();
                }
                let paths: Vec<String> = card
                    .content
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .map(str::to_string)
                    .collect();
                if !paths.is_empty() {
                    to_probe.push((card.id, paths));
                }
            }
        }
        if !to_probe.is_empty() {
            self.pool
                .submit(WorkerRequest::ProbeFiles { items: to_probe });
        }
        self.clamp_selection();
    }

    pub fn refresh_app_policies(&mut self) {
        if let Ok(rules) = self.db.list_app_policies() {
            self.app_policies.replace_all(&rules);
            self.policy_rules = rules;
        }
        if let Ok(apps) = self.db.list_known_source_apps() {
            self.known_source_apps = apps;
        }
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

    pub fn enter_modal(&mut self) {
        self.modal_depth = self.modal_depth.saturating_add(1);
        self.in_modal = self.modal_depth > 0;
    }

    pub fn leave_modal(&mut self) {
        self.modal_depth = self.modal_depth.saturating_sub(1);
        self.in_modal = self.modal_depth > 0;
    }

    pub fn toggle_multi_select_card(&mut self, index: usize) {
        let Some(id) = self.cards.get(index).map(|card| card.id) else {
            return;
        };
        self.multi_select_mode = true;
        if let Some(pos) = self.selected_card_ids.iter().position(|&x| x == id) {
            self.selected_card_ids.remove(pos);
        } else {
            self.selected_card_ids.push(id);
        }
        self.multi_select_anchor = Some(index);
        self.selected_index = index;
    }

    pub fn range_multi_select_cards(&mut self, index: usize) {
        if index >= self.cards.len() {
            return;
        }
        self.multi_select_mode = true;
        let anchor = self
            .multi_select_anchor
            .unwrap_or(self.selected_index)
            .min(self.cards.len().saturating_sub(1));
        let (lo, hi) = if anchor <= index {
            (anchor, index)
        } else {
            (index, anchor)
        };
        for i in lo..=hi {
            let id = self.cards[i].id;
            if !self.selected_card_ids.contains(&id) {
                self.selected_card_ids.push(id);
            }
        }
        self.selected_index = index;
    }

    pub fn select_all_visible_cards(&mut self) {
        self.multi_select_mode = true;
        for card in &self.cards {
            if !self.selected_card_ids.contains(&card.id) {
                self.selected_card_ids.push(card.id);
            }
        }
    }

    pub fn clear_multi_select(&mut self) {
        self.selected_card_ids.clear();
        self.multi_select_anchor = None;
        self.multi_select_mode = false;
    }

    pub fn formatted_tray_tooltip(&self) -> String {
        if self.external_batch_active {
            format!(
                "ClipVertex · {}",
                domain::i18n::tr_fmt1(&self.lang, "ExtBatchTitle", self.external_batch_items.len(),)
            )
        } else {
            let s = &self.settings_mgr.settings;
            if s.hotkey_modifiers.trim().is_empty() || s.hotkey_key.trim().is_empty() {
                domain::i18n::tr(&self.lang, "TrayTooltip").to_string()
            } else {
                format!("ClipVertex ({}+{})", s.hotkey_modifiers, s.hotkey_key)
            }
        }
    }

    pub fn update_tray_tooltip(&self) {
        if let Some(tray) = self.tray.as_ref() {
            tray.update_tooltip(&self.formatted_tray_tooltip());
        }
    }

    /// Drops every per-card piece of state for deleted rows (audit R-11).
    pub fn cascade_remove(&mut self, removed: &[i64]) {
        if removed.is_empty() {
            return;
        }
        self.selected_card_ids.retain(|id| !removed.contains(id));
        if self.selected_card_ids.is_empty() {
            self.multi_select_anchor = None;
        }
        if self
            .drag_start
            .is_some_and(|(_, _, id)| removed.contains(&id))
        {
            self.drag_start = None;
        }
        if self
            .pending_single_click
            .is_some_and(|(id, _, _, _)| removed.contains(&id))
        {
            self.pending_single_click = None;
        }
        self.revealed_masks.retain(|id| !removed.contains(id));
        self.file_probe_cache.retain(|id, _| !removed.contains(id));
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
        self.multi_select_anchor = None;
        self.multi_select_mode = false;
        self.drag_start = None;
        self.pending_single_click = None;
        self.revealed_masks.clear();
        self.file_probe_cache.clear();
        self.paste_queue.clear();
        self.external_batch_items.clear();
        self.external_batch_active = false;
        self.update_tray_tooltip();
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

    pub fn settings_dialog_owner_hwnd(&self) -> HWND {
        if self.settings_win.is_active() {
            self.settings_win.hwnd
        } else {
            self.hwnd
        }
    }

    pub fn invalidate_settings_only(&self) {
        if self.settings_win.is_active() {
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(
                    self.settings_win.hwnd,
                    None,
                    false,
                );
            }
        }
    }

    pub fn sync_settings_window_title(&self) {
        if !self.settings_win.is_open() {
            return;
        }
        let title: Vec<u16> = format!(
            "{} - {}",
            domain::i18n::tr(&self.lang, "AppTitle"),
            domain::i18n::tr(&self.lang, "SettingsTitle")
        )
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
        unsafe {
            let _ = SetWindowTextW(self.settings_win.hwnd, PCWSTR(title.as_ptr()));
        }
    }

    pub fn invalidate(&self) {
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(self.hwnd, None, false);
            }
        }
        self.invalidate_settings_only();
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

    /// Protects `lan_peer_pin` via Windows DPAPI, failing explicitly instead of
    /// silently zeroing the secret if `CryptProtectData` is unavailable.
    pub fn protect_lan_pin(pin: &str) -> domain::error::CoreResult<String> {
        win::dpapi::protect_secret(pin).ok_or_else(|| {
            domain::error::CoreError::Crypto(
                "Windows DPAPI protection failed for LanPeerPin".to_string(),
            )
        })
    }

    /// Saves settings with DPAPI protection applied to `lan_peer_pin` (SEC-06).
    pub fn save_settings_protected(&self) -> domain::error::CoreResult<()> {
        self.settings_mgr
            .try_save_with_secret_protector(Self::protect_lan_pin)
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
        if let Err(err) = self.save_settings_protected() {
            let msg = format!(
                "{}: {err}",
                domain::i18n::tr(&self.lang, "SettingsSaveFailed")
            );
            self.set_toast(msg);
        }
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
            let _ = self.save_settings_protected();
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
                item_id,
                deduplicated,
            } => {
                self.reload_all();
                if let Ok(apps) = self.db.list_known_source_apps() {
                    self.known_source_apps = apps;
                }
                if let Ok(Some(item)) = self.db.get_item_by_id(item_id) {
                    let card = card_view_item(&item);
                    let mut played_cue = false;
                    if self.external_batch_active {
                        let is_consecutive_dup =
                            self.external_batch_items.last().is_some_and(|prev| {
                                (!prev.sha256.is_empty() && prev.sha256 == card.sha256)
                                    || prev.id == card.id
                            });
                        if !is_consecutive_dup {
                            self.external_batch_items.push(card.clone());
                            let count = self.external_batch_items.len();
                            if count >= 2 {
                                let items: Vec<domain::models::ClipboardItem> = self
                                    .external_batch_items
                                    .iter()
                                    .map(card_to_clipboard_item)
                                    .collect();
                                let (ok, _) = win::paste::copy_multiple_items_to_clipboard(
                                    &items,
                                    &self.settings_mgr.settings,
                                    self.clip_flow.guard(),
                                );
                                if ok {
                                    win::sound::play_copy_cue_in(
                                        &self.settings_mgr.settings,
                                        Some(&self.db.storage_dir()),
                                    );
                                    played_cue = true;
                                }
                            }
                            self.update_tray_tooltip();
                            let message =
                                domain::i18n::tr_fmt1(&self.lang, "ExtBatchMergedToast", count);
                            self.set_toast(message);
                        }
                    }
                    if !deduplicated {
                        if !played_cue {
                            win::sound::play_copy_cue_in(
                                &self.settings_mgr.settings,
                                Some(&self.db.storage_dir()),
                            );
                        }
                        if self.settings_mgr.settings.lan_auto_broadcast_text
                            && self.lan_flow.is_running()
                            && !item.is_image()
                            && !item.is_file()
                            && !item.content.trim().is_empty()
                            && card.sensitive.is_none()
                        {
                            self.lan_flow.broadcast_text(&item.content);
                        }
                    }
                } else if !deduplicated {
                    win::sound::play_copy_cue_in(
                        &self.settings_mgr.settings,
                        Some(&self.db.storage_dir()),
                    );
                }
                true
            }
            WorkerResponse::OcrFinished {
                item_id: _,
                status: _,
                text,
                manual,
            } => {
                self.reload_all();
                if manual {
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        let _ = self.clip_flow.copy_text(&text);
                        win::sound::play_copy_cue_in(
                            &self.settings_mgr.settings,
                            Some(&self.db.storage_dir()),
                        );
                        let message = domain::i18n::tr_fmt1(
                            &self.lang,
                            "OcrCopiedToast",
                            trimmed.chars().count(),
                        );
                        self.set_toast(message);
                    } else {
                        let message = domain::i18n::tr(&self.lang, "BackfillOcrNone").to_string();
                        self.set_toast(message);
                    }
                }
                true
            }
            WorkerResponse::BackfillProgress { processed, total } => {
                self.ocr_backfill_progress = Some((processed, total));
                true
            }
            WorkerResponse::BackfillFinished { processed } => {
                self.ocr_backfill_progress = None;
                self.reload_all();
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
            WorkerResponse::ExpiredPruned { removed } => {
                if removed > 0 {
                    self.reload_all();
                    true
                } else {
                    false
                }
            }
            WorkerResponse::FilesProbed { results } => {
                let mut changed = false;
                for (id, missing, icons) in results {
                    let entry_changed = self
                        .file_probe_cache
                        .get(&id)
                        .is_none_or(|(old_m, old_i)| *old_m != missing || *old_i != icons);
                    if entry_changed {
                        self.file_probe_cache
                            .insert(id, (missing.clone(), icons.clone()));
                        changed = true;
                    }
                    if let Some(card) = self.cards.iter_mut().find(|c| c.id == id) {
                        if card.missing_files != missing || card.file_icon_paths != icons {
                            card.missing_files = missing;
                            card.file_icon_paths = icons;
                            changed = true;
                        }
                    }
                }
                changed
            }
            WorkerResponse::HardwareSynced {
                brightness,
                volume,
                muted,
                media,
            } => {
                let next_brightness = if brightness >= 0
                    && self.dragging_slider != Some(DraggingSlider::Brightness)
                {
                    brightness
                } else {
                    self.brightness
                };
                let next_volume =
                    if volume >= 0 && self.dragging_slider != Some(DraggingSlider::Volume) {
                        volume
                    } else {
                        self.volume
                    };
                let next_muted = if self.dragging_slider != Some(DraggingSlider::Volume) {
                    muted
                } else {
                    self.vol_muted
                };
                let changed = self.brightness != next_brightness
                    || self.volume != next_volume
                    || self.vol_muted != next_muted
                    || self.media.has_media != media.has_media
                    || self.media.is_playing != media.is_playing
                    || self.media.title != media.title
                    || self.media.artist != media.artist
                    || self.media.source_app_id != media.source_app_id;
                self.brightness = next_brightness;
                self.volume = next_volume;
                self.vol_muted = next_muted;
                self.media.has_media = media.has_media;
                self.media.is_playing = media.is_playing;
                self.media.title = media.title;
                self.media.artist = media.artist;
                self.media.source_app_id = media.source_app_id;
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
                adapters: &self.lan.adapters,
                active_ip: &self.lan.active_ip,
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
            settings_tab: self.settings_tab,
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
            update: self.update.view(),
            switch_anims: &self.settings_win.switch_anim_snapshot,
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
        self.slide_pacer_gen.store(0, Ordering::SeqCst);
        self.flush_settings_now();
        self.preview.destroy();
        self.pins.destroy_all();
        if self.settings_win.is_open() {
            let hwnd = self.settings_win.hwnd;
            self.settings_win.hwnd = HWND::default();
            self.settings_win.surface = None;
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        self.lan_flow.stop();
        self.clip_flow.shutdown();
        self.pool.shutdown();
        // Dropping the tray icon removes the shell notification entry.
        self.tray = None;
    }
}

/// Converts a view card back to a `ClipboardItem` while preserving `sha256` and `ocr_status`.
pub fn card_to_clipboard_item(card: &CardViewItem) -> domain::models::ClipboardItem {
    domain::models::ClipboardItem {
        id: card.id,
        item_type: card.item_type,
        content: card.content.clone(),
        summary: card.summary.clone(),
        source_app: card.source_app.clone(),
        source_process: String::new(),
        source_icon: String::new(),
        created_at: card.created_at.clone(),
        is_pinned: card.is_pinned,
        is_favorite: card.is_favorite,
        char_count: card.char_count,
        sha256: card.sha256.clone(),
        custom_tag: card.custom_tag.clone(),
        ocr_text: card.ocr_text.clone(),
        ocr_status: card.ocr_status,
        note: card.note.clone(),
        full_image_path: card.full_image_path.clone(),
        full_source_icon_path: card.full_source_icon_path.clone(),
        is_ocr_keyword_matched: card.is_ocr_keyword_matched,
        ..Default::default()
    }
}

/// Converts a database row into the pre-computed immutable card view.
pub fn card_view_item(item: &domain::models::ClipboardItem) -> CardViewItem {
    let sensitive = if !item.is_image() && !item.is_file() {
        let inspection = domain::sensitive::inspect_and_mask(&item.content);
        inspection.is_sensitive.then(|| SensitiveView {
            badge_key: inspection.badge_key.to_string(),
            masked_text: inspection.masked_text,
        })
    } else {
        None
    };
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
        is_favorite: item.is_favorite,
        char_count: item.char_count,
        custom_tag: item.custom_tag.clone(),
        ocr_text: item.ocr_text.clone(),
        note: item.note.clone(),
        full_image_path: item.full_image_path.clone(),
        full_source_icon_path: item.full_source_icon_path.clone(),
        is_ocr_keyword_matched: item.is_ocr_keyword_matched,
        sensitive,
        sha256: item.sha256.clone(),
        ocr_status: item.ocr_status,
        missing_files: Vec::new(),
        file_icon_paths: Vec::new(),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_state_dpapi_protects_and_unprotects_lan_peer_pin() {
        let root = std::env::temp_dir().join(format!(
            "clipvertex_state_dpapi_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::create_dir_all(&root);
        let config = HostRuntimeConfig {
            settings_root: root.clone(),
            database_root: root.clone(),
            image_root: root.join("images"),
            self_test: true,
            ..Default::default()
        };

        let mut state = HostState::try_new(config.clone(), HWND::default()).expect("try_new 1");
        state.settings_mgr.settings.lan_peer_pin = "ClipVertex-Peer-99".to_string();
        state.mark_settings_dirty();
        state.flush_settings_now();
        assert_eq!(
            state.settings_mgr.settings.lan_peer_pin,
            "ClipVertex-Peer-99"
        );

        let settings_path = state.settings_mgr.portable_config_path();
        let disk_raw = std::fs::read_to_string(&settings_path).expect("read settings.json");
        assert!(!disk_raw.contains("ClipVertex-Peer-99"));
        assert!(disk_raw.contains("dpapi:"));

        let reloaded = HostState::try_new(config.clone(), HWND::default()).expect("try_new 2");
        assert_eq!(
            reloaded.settings_mgr.settings.lan_peer_pin,
            "ClipVertex-Peer-99"
        );
        drop(reloaded);
        drop(state);

        // Verify legacy plaintext PIN is transparently decrypted in memory and
        // upgraded to DPAPI ciphertext on disk during HostState::try_new.
        let mut legacy = SettingsManager::load_with_root_no_save(root.clone());
        legacy.settings.lan_peer_pin = "LegacyPlain-Pin-2026".to_string();
        legacy.save().expect("save legacy plaintext");
        let upgraded = HostState::try_new(config.clone(), HWND::default()).expect("try_new legacy");
        assert_eq!(
            upgraded.settings_mgr.settings.lan_peer_pin,
            "LegacyPlain-Pin-2026"
        );
        let upgraded_disk =
            std::fs::read_to_string(&settings_path).expect("read upgraded settings.json");
        assert!(!upgraded_disk.contains("LegacyPlain-Pin-2026"));
        assert!(upgraded_disk.contains("dpapi:"));
        drop(upgraded);

        // Verify corrupt DPAPI PIN resets cleanly and queues a one-time startup notice.
        let mut corrupt = SettingsManager::load_with_root_no_save(root.clone());
        corrupt.settings.lan_peer_pin = "dpapi:deadbeef_corrupt".to_string();
        corrupt.save().expect("save corrupt dpapi");
        let recovered = HostState::try_new(config, HWND::default()).expect("try_new corrupt");
        assert!(recovered.settings_mgr.settings.lan_peer_pin.is_empty());
        assert_eq!(
            recovered.pending_startup_toast.as_deref(),
            Some(domain::i18n::tr(&recovered.lang, "DpapiPinResetNotice"))
        );
        drop(recovered);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn text_buffer_selection_edit_and_cjk_safety() {
        let mut buf = TextBuffer::from_text("你好世界");
        assert!(buf.selection_range().is_none());
        assert!(buf.select_all());
        assert_eq!(buf.selection_range(), Some((0, 4)));
        assert_eq!(buf.selected_text(), Some("你好世界"));

        // Collapse to start with left arrow (without Shift).
        assert!(buf.move_left_ext(false));
        assert_eq!(buf.cursor, 0);
        assert!(buf.selection_range().is_none());

        // Extend forward by two CJK characters.
        assert!(buf.move_right_ext(true));
        assert!(buf.move_right_ext(true));
        assert_eq!(buf.selected_text(), Some("你好"));

        // Overwrite selection with pasted string.
        buf.insert_str("ABC");
        assert_eq!(buf.text, "ABC世界");
        assert_eq!(buf.cursor, 3);
        assert!(buf.selection_range().is_none());

        // Shift+Home selects prefix; Backspace deletes it.
        assert!(buf.move_home_ext(true));
        assert_eq!(buf.selected_text(), Some("ABC"));
        assert!(buf.backspace());
        assert_eq!(buf.text, "世界");
        assert_eq!(buf.cursor, 0);

        // Shift+End selects all remaining; delete_selection clears it.
        assert!(buf.move_end_ext(true));
        assert_eq!(buf.selected_text(), Some("世界"));
        assert!(buf.delete_selection());
        assert_eq!(buf.text, "");
        assert_eq!(buf.cursor, 0);
    }
}
