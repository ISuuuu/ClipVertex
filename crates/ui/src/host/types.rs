//! Frozen Wave 2 host contract shared by the three parallel host processes.
//!
//! Only data shapes live here. No behaviour, no Win32 calls, no I/O.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use domain::macros::TemplateInputPrompt;
use domain::models::{
    BackdropMode, CategoryFilter, ItemType, MonitorStrategy, OcrStatus, QrMatrix, ThemeKind,
    WindowMode,
};
use domain::settings::SettingsManager;
use windows::Win32::Foundation::HWND;

use crate::contracts::{ActiveOverlay, CardViewItem, FocusedField, RectF, SidebarView, UiCommand};

/// Registered main window class. Callers convert with `to_wide()`.
pub const MAIN_CLASS_NAME: &str = "ClipVertexMainHostWindow";
/// Message broadcast by a second instance to wake the running app.
pub const ACTIVATE_EXISTING_MESSAGE: &str = "ClipVertex_ActivateExisting";

pub const WM_APP_OCR_DONE: u32 = 0x8000 + 10;
pub const WM_APP_BACKFILL_PROGRESS: u32 = 0x8000 + 11;
pub const WM_APP_BACKFILL_DONE: u32 = 0x8000 + 12;
pub const WM_APP_LAN_EVENT: u32 = 0x8000 + 13;
pub const WM_APP_HARDWARE_SYNC: u32 = 0x8000 + 14;
pub const WM_APP_OUTSIDE_CLICK: u32 = 0x8000 + 15;
pub const WM_APP_ANIM_TICK: u32 = 0x8000 + 16;
/// Posted by the bounded worker pool when a `WorkerResponse` is ready.
pub const WM_APP_WORKER_EVENT: u32 = 0x8000 + 17;
/// Posted by the tray icon callbacks.
pub const WM_APP_TRAY_EVENT: u32 = 0x8000 + 18;
/// Posted by background update check/download threads.
pub const WM_APP_UPDATE_EVENT: u32 = 0x8000 + 19;
/// Posted by background autostart registry sync thread when a write finishes.
pub const WM_APP_AUTOSTART_RESULT: u32 = 0x8000 + 20;
/// Posted by the Track 2 `WH_KEYBOARD_LL` hook when `Win + V` is intercepted.
pub const WM_APP_WIN_V_TOGGLE: u32 = 0x8000 + 21;

pub const TIMER_EDGE_POLL: usize = 1;
pub const TIMER_MEM_REFRESH: usize = 2;
pub const TIMER_HW_SYNC: usize = 3;
pub const TIMER_IDLE_TRIM: usize = 5;
pub const TIMER_CLICK_OUTSIDE: usize = 6;
pub const TIMER_HOVER_PREVIEW: usize = 7;
pub const TIMER_EXPIRY_CLEANUP: usize = 10;
pub const TIMER_AUTO_UPDATE_CHECK: usize = 11;
pub const TIMER_UPDATE_BLINK: usize = 12;
pub const TIMER_TRAY_TASKBAR_SYNC: usize = 13;
pub const TIMER_AUTOSTART_SYNC: usize = 14;
pub const TIMER_SWITCH_ANIM: usize = 15;

pub const EXPIRY_CLEANUP_DELAY_MS: u32 = 30 * 60 * 1000;
pub const AUTO_UPDATE_CHECK_DELAY_MS: u32 = 15 * 1000;
pub const UPDATE_BLINK_INTERVAL_MS: u32 = 650;
pub const EXPLORER_SYNC_DEBOUNCE_MS: u32 = 120;
pub const AUTOSTART_SYNC_DEBOUNCE_MS: u32 = 120;
pub const SWITCH_ANIM_INTERVAL_MS: u32 = 16;
pub const SWITCH_ANIM_DURATION_MS: f32 = 105.0;

pub const SIDEBAR_DIP_W: f32 = 360.0;
pub const CENTERED_DIP_W: f32 = 860.0;
pub const CENTERED_DIP_H: f32 = 580.0;

/// Process-level startup configuration assembled by `app`.
#[derive(Debug, Clone, Default)]
pub struct HostRuntimeConfig {
    pub self_test: bool,
    pub start_silent: bool,
    pub settings_root: PathBuf,
    pub database_root: PathBuf,
    pub image_root: PathBuf,
    pub log_path: PathBuf,
    pub recovered_from_corrupt: bool,
    pub corrupt_backup: Option<PathBuf>,
}

impl HostRuntimeConfig {
    pub fn new(settings_root: impl Into<PathBuf>, database_root: impl Into<PathBuf>) -> Self {
        let settings_root = settings_root.into();
        let database_root = database_root.into();
        Self {
            image_root: database_root.join("images"),
            log_path: database_root.join("crash.log"),
            settings_root,
            database_root,
            ..Default::default()
        }
    }
}

/// Immutable settings snapshot the host needs when creating the window.
#[derive(Debug, Clone, Default)]
pub struct HostSettingsSeed {
    pub settings: domain::models::AppSettings,
    pub category: CategoryFilter,
    pub window_mode: WindowMode,
    pub monitor_strategy: MonitorStrategy,
    pub theme: ThemeKind,
    pub backdrop: BackdropMode,
}

/// Owned clipboard payload captured on the UI thread and handed to a worker.
#[derive(Debug, Clone)]
pub struct ClipboardCapturePayload {
    pub request_id: u64,
    pub item_type: ItemType,
    pub content: String,
    pub image_path: Option<PathBuf>,
    pub source_app: String,
    pub source_process: String,
    pub source_exe_path: String,
    pub sha256: String,
    pub char_count: i64,
    pub captured_at: String,
    pub from_private_source: bool,
    pub rich_format: String,
    pub rich_content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MediaSnapshot {
    pub has_media: bool,
    pub is_playing: bool,
    pub title: String,
    pub artist: String,
    pub source_app_id: String,
}

#[derive(Debug, Clone)]
pub enum WorkerRequest {
    PersistClipboard {
        payload: Box<ClipboardCapturePayload>,
    },
    Ocr {
        item_id: i64,
        image_path: PathBuf,
        manual: bool,
    },
    BackfillOcr {
        limit: usize,
    },
    Thumbnail {
        item_id: i64,
        image_path: PathBuf,
        max_edge_px: u32,
    },
    GcOrphans,
    PruneExpired {
        retention_days: i32,
    },
    ProbeFiles {
        items: Vec<(i64, Vec<String>)>,
    },
    HardwarePoll,
    SetHardware {
        brightness: Option<i32>,
        volume: Option<i32>,
    },
    Shutdown,
}

#[derive(Debug, Clone)]
pub enum WorkerResponse {
    ClipboardStored {
        request_id: u64,
        item_id: i64,
        deduplicated: bool,
    },
    OcrFinished {
        item_id: i64,
        status: OcrStatus,
        text: String,
        manual: bool,
    },
    BackfillProgress {
        processed: usize,
        total: usize,
    },
    BackfillFinished {
        processed: usize,
    },
    ThumbnailReady {
        item_id: i64,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    GcFinished {
        removed: usize,
    },
    ExpiredPruned {
        removed: usize,
    },
    FilesProbed {
        results: Vec<(i64, Vec<bool>, Vec<String>)>,
    },
    HardwareSynced {
        brightness: i32,
        volume: i32,
        muted: bool,
        media: MediaSnapshot,
    },
    Failed {
        request_id: Option<u64>,
        message: String,
    },
}

/// Event bridged from `domain::lan_sync` to the UI thread.
#[derive(Debug, Clone)]
pub enum LanInboundEvent {
    Text { text: String, peer: String },
    Image { item_id: i64, peer: String },
    PairingReady { url: String },
    StatusText { running: bool, message: String },
}

/// Minimal options needed to start the LAN bridge.
#[derive(Debug, Clone)]
pub struct LanFlowConfig {
    pub bind_ip: String,
    pub advertise_ip: String,
    pub preferred_port: u16,
    pub auto_mask: bool,
    pub allow_cgnat_peers: bool,
    pub peer_pin: Option<String>,
    pub request_timeout_ms: u64,
    pub lang: String,
}

impl Default for LanFlowConfig {
    fn default() -> Self {
        Self {
            bind_ip: "0.0.0.0".to_string(),
            advertise_ip: String::new(),
            preferred_port: 0,
            auto_mask: true,
            allow_cgnat_peers: false,
            peer_pin: None,
            request_timeout_ms: 3_000,
            lang: "zh-CN".to_string(),
        }
    }
}

/// Owned snapshot of the LAN state rendered by the overlay.
#[derive(Debug, Clone, Default)]
pub struct LanViewState {
    pub running: bool,
    pub url: String,
    pub qr: Option<QrMatrix>,
    pub status: String,
    pub adapters: Vec<crate::contracts::LanAdapterView>,
    pub active_ip: String,
}

/// Request to show the hover preview popup.
#[derive(Debug, Clone)]
pub struct PreviewRequest {
    pub card: CardViewItem,
    pub theme: ThemeKind,
    pub backdrop: BackdropMode,
    pub window_opacity: f64,
    pub lang: String,
    pub auto_mask: bool,
    pub revealed: bool,
    pub owner_rect_px: (i32, i32, i32, i32),
    pub card_rect_dip: RectF,
    pub dock_left: bool,
    pub is_centered: bool,
    pub dpi_scale: f32,
}

/// Opaque handle to one pinned image window (owned by the UI thread only).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinWindowHandle {
    pub hwnd: HWND,
}

impl PinWindowHandle {
    pub fn new(hwnd: HWND) -> Self {
        Self { hwnd }
    }
}

#[derive(Debug, Clone, Default)]
pub struct TemplateDialogResult {
    pub confirmed: bool,
    pub values: HashMap<String, String>,
}

impl TemplateDialogResult {
    pub fn cancelled() -> Self {
        Self::default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardMenuChoice {
    Copy,
    CopySingleLine,
    PastePlain,
    OpenUrl,
    RevealInExplorer,
    SaveImageAsPng,
    SendEmail,
    FormatJson,
    PinScreen,
    ExtractOcr,
    ToggleMask,
    ToggleQueue,
    TogglePin,
    ToggleFavorite,
    EditNote,
    AssignTag(String),
    ClearTag,
    CreateNewTag,
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayMenuChoice {
    ShowMain,
    OpenSettings,
    TogglePause,
    CopyLanUrl,
    Exit,
}

#[derive(Debug, Clone)]
pub enum ContextMenuOutcome {
    Card(CardMenuChoice),
    TagAssigned(String),
    TagDeleted(String),
    Tray(TrayMenuChoice),
    Confirmed(bool),
    Cancelled,
}

/// Snapshot produced from `HostState` for the frozen view layer.
#[derive(Debug, Default)]
pub struct HostRenderSnapshot {
    pub view: SidebarView,
    pub overlay: ActiveOverlay,
    pub focused: FocusedField,
}

/// UI-thread command envelope; kept type-identical to the view contract.
pub type HostCommand = UiCommand;

/// Path guard: only `images/<safe_name>` may reach the database.
pub fn safe_image_path(image_root: &Path, name: &str) -> Option<PathBuf> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.contains("..")
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || Path::new(trimmed).is_absolute()
    {
        return None;
    }
    Some(image_root.join(trimmed))
}

/// Convenience for dialogs that need a stable UTF-16 buffer.
pub fn to_wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}

/// Placeholder settings seed used by the host stub and tests.
pub fn default_settings_seed(mgr: &SettingsManager) -> HostSettingsSeed {
    let s = &mgr.settings;
    HostSettingsSeed {
        settings: s.clone(),
        category: CategoryFilter::All,
        window_mode: s.window_mode,
        monitor_strategy: s.monitor_strategy,
        theme: s.theme_mode,
        backdrop: s.backdrop_material,
    }
}

/// Events emitted from background update check/download threads to the UI thread.
#[derive(Debug, Clone)]
pub enum UpdateWorkerEvent {
    CheckFinished {
        manual: bool,
        result: Result<Option<win::updater::UpdateReleaseInfo>, win::updater::UpdateError>,
    },
    DownloadEvent(win::updater::DownloadEvent),
    DownloadFinished(Result<PathBuf, win::updater::UpdateError>),
}

/// Marker for dialogs that own a template prompt list.
pub type TemplatePrompts = Vec<TemplateInputPrompt>;
