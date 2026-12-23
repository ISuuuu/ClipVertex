//! Wave 0 frozen UI contracts.
//!
//! These three contracts decouple the frozen view layer (`views/`, Wave 1-C)
//! from the rewritten host/business layer (Wave 2):
//!
//! 1. [`UiRenderModel`] — read-only snapshot consumed by drawing functions.
//! 2. [`FrameLayoutOutput`] — geometry produced while drawing.
//! 3. [`UiCommand`] — strongly typed commands emitted by hit testing.
//!
//! Hard rule: `UiRenderModel` must never contain `DatabaseService`,
//! `SettingsManager`, `LanSyncServer`, `HWND` or any I/O handle.

use chrono::{DateTime, Local};
use domain::models::{AppPolicyRule, AppSettings, CustomTagItem, DbStats, ItemType, QrMatrix};

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl RectF {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SidebarView {
    #[default]
    Clipboard,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    #[default]
    General,
    Appearance,
    Privacy,
    Data,
    About,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ActiveOverlay {
    #[default]
    None,
    LanSync,
    AddTag,
    CenteredSettings,
    Update,
    ShortcutHelp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FocusedField {
    #[default]
    None,
    Search,
    Scratchpad,
    Blacklist,
    AddTagName,
    AddTagIcon,
    AddTagTemplate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DraggingSlider {
    Brightness,
    Volume,
    SidebarHeight,
    Opacity,
}

/// Boolean settings that can be toggled atomically without stale hit-zone values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BoolSetting {
    StartWithWindows,
    TakeoverWinV,
    HideTrayAndTaskbar,
    HoverPreview,
    HideOnDeactivate,
    SoundEffects,
    FullscreenDnd,
    ManualDnd,
    AutoMask,
    IgnorePasswordManagers,
    Deduplicate,
    FollowAppDir,
    AutoCheckUpdate,
}

impl BoolSetting {
    /// Reads the current boolean value from `AppSettings`.
    pub fn get(self, s: &AppSettings) -> bool {
        match self {
            BoolSetting::StartWithWindows => s.start_with_windows,
            BoolSetting::TakeoverWinV => s.takeover_win_v,
            BoolSetting::HideTrayAndTaskbar => s.hide_tray_and_taskbar,
            BoolSetting::HoverPreview => s.enable_hover_preview,
            BoolSetting::HideOnDeactivate => s.hide_on_deactivate,
            BoolSetting::SoundEffects => s.enable_sound_effects,
            BoolSetting::FullscreenDnd => s.enable_fullscreen_dnd,
            BoolSetting::ManualDnd => s.is_manual_dnd_mode,
            BoolSetting::AutoMask => s.masks_sensitive(),
            BoolSetting::IgnorePasswordManagers => s.ignore_password_managers,
            BoolSetting::Deduplicate => s.deduplicate_on_copy,
            BoolSetting::FollowAppDir => s.follow_app_directory,
            BoolSetting::AutoCheckUpdate => s.auto_check_update,
        }
    }

    /// Writes a new boolean value into `AppSettings`.
    pub fn set(self, s: &mut AppSettings, value: bool) {
        match self {
            BoolSetting::StartWithWindows => s.start_with_windows = value,
            BoolSetting::TakeoverWinV => s.takeover_win_v = value,
            BoolSetting::HideTrayAndTaskbar => s.hide_tray_and_taskbar = value,
            BoolSetting::HoverPreview => s.enable_hover_preview = value,
            BoolSetting::HideOnDeactivate => s.hide_on_deactivate = value,
            BoolSetting::SoundEffects => s.enable_sound_effects = value,
            BoolSetting::FullscreenDnd => s.enable_fullscreen_dnd = value,
            BoolSetting::ManualDnd => s.is_manual_dnd_mode = value,
            BoolSetting::AutoMask => {
                s.auto_mask_sensitive_data = value;
                s.sensitive_handling = Some(if value {
                    domain::models::SensitiveHandling::Mask
                } else {
                    domain::models::SensitiveHandling::Show
                });
            }
            BoolSetting::IgnorePasswordManagers => s.ignore_password_managers = value,
            BoolSetting::Deduplicate => s.deduplicate_on_copy = value,
            BoolSetting::FollowAppDir => s.follow_app_directory = value,
            BoolSetting::AutoCheckUpdate => s.auto_check_update = value,
        }
    }
}

/// One text input buffer snapshot. `cursor` is a character index, not a byte
/// index (same convention as the legacy `TextFieldState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TextBufferView<'a> {
    pub text: &'a str,
    pub cursor: usize,
    pub selection: Option<(usize, usize)>,
}

impl<'a> TextBufferView<'a> {
    pub fn prefix_up_to_cursor(&self) -> &'a str {
        let byte_idx = self
            .text
            .char_indices()
            .nth(self.cursor)
            .map(|(b, _)| b)
            .unwrap_or(self.text.len());
        &self.text[..byte_idx]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MediaView<'a> {
    pub has_media: bool,
    pub title: &'a str,
    pub artist: &'a str,
    pub is_playing: bool,
    pub source_app_id: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanAdapterView {
    pub label: String,
    pub ip: String,
    pub is_overlay_vpn: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct LanView<'a> {
    pub port: u16,
    pub session_token: &'a str,
    pub qr: Option<&'a QrMatrix>,
    pub status: &'a str,
    pub adapters: &'a [LanAdapterView],
    pub active_ip: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UpdateUiPhase {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available,
    Downloading,
    Reconnecting,
    Verifying,
    ReadyToInstall,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct UpdateView<'a> {
    pub phase: UpdateUiPhase,
    pub has_available: bool,
    pub blink_on: bool,
    pub version: &'a str,
    pub install_kind_key: &'a str,
    pub notes: &'a str,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub speed_bps: u64,
    pub reconnect_attempt: u32,
    pub reconnect_max: u32,
    pub status_message: &'a str,
    pub can_resume: bool,
    pub html_url: &'a str,
}

/// Pre-computed sensitive-data presentation for one card. The view layer never
/// calls `domain::sensitive` so Wave 1-C can compile without Wave 1-A.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SensitiveView {
    /// i18n key of the badge (e.g. `"MaskTagApiKey"`).
    pub badge_key: String,
    /// Text with masked spans, ready to draw.
    pub masked_text: String,
}

/// Everything the frozen card renderers need, pre-computed by the host.
#[derive(Debug, Clone)]
pub struct CardViewItem {
    pub id: i64,
    pub item_type: ItemType,
    pub content: String,
    pub summary: String,
    pub source_app: String,
    pub created_at: String,
    pub is_pinned: bool,
    pub is_favorite: bool,
    pub char_count: i64,
    pub custom_tag: String,
    pub ocr_text: String,
    pub note: String,
    pub full_image_path: String,
    pub full_source_icon_path: String,
    pub is_ocr_keyword_matched: bool,
    pub sensitive: Option<SensitiveView>,
    pub sha256: String,
    pub ocr_status: domain::models::OcrStatus,
    pub missing_files: Vec<bool>,
    pub file_icon_paths: Vec<String>,
}

impl CardViewItem {
    pub fn is_image(&self) -> bool {
        self.item_type.is_image()
    }

    pub fn is_code(&self) -> bool {
        self.item_type.is_code()
    }

    pub fn is_file(&self) -> bool {
        self.item_type.is_file()
    }

    pub fn has_custom_tag(&self) -> bool {
        !self.custom_tag.trim().is_empty()
    }

    pub fn has_ocr_text(&self) -> bool {
        self.is_image() && !self.ocr_text.trim().is_empty()
    }

    pub fn parsed_created_at(&self) -> DateTime<Local> {
        domain::models::parse_iso_datetime(&self.created_at).unwrap_or_else(Local::now)
    }
}

/// Read-only render snapshot. All fields are borrowed from the host state.
pub struct UiRenderModel<'a> {
    pub settings: &'a AppSettings,
    pub lang: &'a str,

    pub cards: &'a [CardViewItem],
    pub custom_tags: &'a [CustomTagItem],
    pub stats: &'a DbStats,
    pub paste_queue: &'a [CardViewItem],
    pub external_batch_items: &'a [CardViewItem],
    pub revealed_masks: &'a [i64],

    pub active_category: &'a str,
    pub selected_index: usize,
    pub hovered_card_idx: Option<usize>,
    pub hovered_card_rect: Option<RectF>,

    pub multi_select_mode: bool,
    pub selected_card_ids: &'a [i64],
    pub external_batch_active: bool,

    pub sidebar_view: SidebarView,
    pub settings_tab: SettingsTab,
    pub overlay: ActiveOverlay,
    pub focused: FocusedField,
    pub is_pinned: bool,

    pub search_input: TextBufferView<'a>,
    pub scratchpad_input: TextBufferView<'a>,
    pub scratchpad_expanded: bool,
    pub blacklist_input: TextBufferView<'a>,

    pub add_tag_name: TextBufferView<'a>,
    pub add_tag_icon: TextBufferView<'a>,
    pub add_tag_template: TextBufferView<'a>,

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

    pub brightness: i32,
    pub volume: i32,
    pub vol_muted: bool,
    pub media: MediaView<'a>,
    pub memory_text: &'a str,
    pub toast: Option<&'a str>,

    pub lan: Option<LanView<'a>>,

    pub ocr_backfill_progress: Option<(usize, usize)>,
    pub update: UpdateView<'a>,
    /// Active switch transition progress (`0.0 = off`, `1.0 = on`) for animated toggles.
    pub switch_anims: &'a [(BoolSetting, f32)],

    /// Caret anchor in DIP used by IME candidate positioning.
    pub caret_anchor_dip: (f32, f32),
}

impl<'a> UiRenderModel<'a> {
    pub fn lang(&self) -> &'a str {
        self.lang
    }

    /// 1-based selection order if `id` is multi-selected.
    pub fn multi_select_position(&self, id: i64) -> Option<usize> {
        self.selected_card_ids
            .iter()
            .position(|&x| x == id)
            .map(|p| p + 1)
    }

    pub fn is_masked(&self, card: &CardViewItem) -> bool {
        card.sensitive.is_some()
            && self.settings.masks_sensitive()
            && !self.revealed_masks.contains(&card.id)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct HitZone {
    pub rect: RectF,
    pub command: UiCommand,
    pub hand_cursor: bool,
    pub card_idx: Option<usize>,
}

/// Mutable per-frame layout output. Hit zones use a clip stack exactly like the
/// legacy `AppState` implementation so hit testing stays pixel-identical.
#[derive(Debug, Default)]
pub struct FrameLayoutOutput {
    pub hit_zones: Vec<HitZone>,
    pub hit_clip_stack: Vec<RectF>,
    pub hovered_card_id: Option<i64>,
    pub hovered_card_rect: Option<RectF>,
    pub caret_anchor_dip: (f32, f32),

    pub list_max_scroll: f32,
    pub settings_max_scroll: f32,
    pub actions_max_scroll: f32,
    pub pills_max_scroll_x: f32,
    pub pills_bar_rect: RectF,
}

impl FrameLayoutOutput {
    pub fn push_hit_clip(&mut self, rect: RectF) {
        self.hit_clip_stack.push(rect);
    }

    pub fn pop_hit_clip(&mut self) {
        self.hit_clip_stack.pop();
    }

    fn clip_rect_active(&self, rect: RectF) -> Option<RectF> {
        let mut r = rect;
        for c in &self.hit_clip_stack {
            let x1 = r.x.max(c.x);
            let y1 = r.y.max(c.y);
            let x2 = (r.x + r.w).min(c.x + c.w);
            let y2 = (r.y + r.h).min(c.y + c.h);
            if x2 <= x1 || y2 <= y1 {
                return None;
            }
            r = RectF::new(x1, y1, x2 - x1, y2 - y1);
        }
        Some(r)
    }

    pub fn push_hit(&mut self, rect: RectF, command: UiCommand, hand_cursor: bool) {
        let Some(clipped) = self.clip_rect_active(rect) else {
            return;
        };
        self.hit_zones.push(HitZone {
            rect: clipped,
            command,
            hand_cursor,
            card_idx: None,
        });
    }

    pub fn push_card_hit(&mut self, rect: RectF, idx: usize) {
        let Some(clipped) = self.clip_rect_active(rect) else {
            return;
        };
        self.hit_zones.push(HitZone {
            rect: clipped,
            command: UiCommand::SelectCard(idx),
            hand_cursor: true,
            card_idx: Some(idx),
        });
    }
}

/// Typed setting mutations. Replaces `UiAction::SetXxx(&'static str)`.
#[derive(Debug, Clone, PartialEq)]
pub enum SettingPatch {
    Theme(domain::models::ThemeKind),
    WindowMode(domain::models::WindowMode),
    Backdrop(domain::models::BackdropMode),
    MonitorStrategy(domain::models::MonitorStrategy),
    Language(String),
    DockEdge(String),
    SidebarHeight(i32),
    SidebarVerticalAlign(String),
    HoverPreview(bool),
    StartWithWindows(bool),
    SoundEffects(bool),
    CopySoundEnabled(bool),
    PasteSoundEnabled(bool),
    SoundPreset(domain::models::SoundPreset),
    FullscreenDnd(bool),
    ManualDnd(bool),
    AutoMask(bool),
    SensitiveHandling(domain::models::SensitiveHandling),
    SortMode(domain::models::SortMode),
    CardDensity(domain::models::CardDensity),
    CopyThenHide(bool),
    ClearFiltersOnOpen(bool),
    ScrollToTopOnOpen(bool),
    IgnorePasswordManagers(bool),
    Deduplicate(bool),
    MaxHistory(i32),
    MaxStorageMb(u32),
    MaxTextMb(u32),
    MaxImageMb(u32),
    CloseAction(String),
    DoubleClickAction(String),
    HideOnDeactivate(bool),
    FollowAppDir(bool),
    HideTrayAndTaskbar(bool),
    HistoryRetentionDays(i32),
    AutoCheckUpdate(bool),
    Hotkey { modifiers: String, key: String },
    Opacity(f64),
}

/// Strongly typed command emitted by the view/hit-test layer.
#[derive(Debug, Clone, PartialEq)]
pub enum UiCommand {
    None,

    // Navigation & window chrome
    SwitchTab(SidebarView),
    SelectSettingsTab(SettingsTab),
    OpenSettings,
    CloseSettings,
    TogglePinWindow,
    ToggleLanOverlay,
    QuickToggleTheme,
    MinimizeWindow,
    CloseWindow,
    DragWindowHeader,

    // Search & categories
    FocusField(FocusedField),
    ClearSearch,
    SelectCategory(String),
    DeleteCustomTag(String),
    OpenAddTagOverlay,

    // Scratchpad / multi-select / batch / queue
    ToggleScratchpad,
    CopyScratchpad,
    ClearScratchpad,
    ToggleMultiSelectMode,
    ToggleCardMultiSelect(usize),
    MultiCopyMerged,
    MultiPasteMerged,
    MultiAddToQueue,
    MultiDeleteSelected,
    ClearMultiSelect,
    CycleMultiCopySeparator,
    ToggleExternalBatch,
    ExternalBatchCopyMerged,
    ExternalBatchQueue,
    ExternalBatchStop,
    PasteNextQueue,
    ClearQueue,

    // Cards
    SelectCard(usize),
    CardToggleMask(i64),
    CardRequestOcr(i64),
    CardPinScreen(i64),
    CardOpenUrl(i64),
    CardRevealInExplorer(i64),
    CardSaveImageAsPng(i64),
    CardSendEmail(i64),
    CardCopy(i64),
    CardTogglePin(i64),
    CardToggleFavorite(i64),
    CardEditNote(i64),
    CardAssignTagMenu(i64),
    CardContextMenu(i64),
    CardDelete(i64),

    // Sliders (settings page)
    SliderSidebarHeight,
    SliderOpacity,

    // Settings
    UpdateSetting(SettingPatch),
    ToggleSetting(BoolSetting),
    UpsertAppPolicy(AppPolicyRule),
    DeleteAppPolicy(String),
    AddAppPolicyManual,
    ImportCustomSoundWav,
    BrowseWallpaper,
    BrowseStorageDir,
    StartBackfillOcr,
    ExportBackup,
    ImportBackup,
    ClearHistoryConfirm,
    CopyDiagnostics,
    ExitApp,

    // Updates
    OpenUpdateOverlay,
    CheckForUpdates,
    StartUpdateDownload,
    CancelUpdateDownload,
    InstallUpdateAndRestart,
    OpenUpdateInBrowser,

    // Overlays
    LanCopyUrl,
    LanSelectAdapter(String),
    LanHideOverlay,
    LanStopService,
    OverlayCancel,
    AddTagSave,

    // Footer
    TrimMemoryNow,
}
