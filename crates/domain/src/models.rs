//! Frozen cross-crate domain model.
//!
//! This module is created during Wave 0 and is read-only for all later waves.
//! It replaces the old stringly-typed settings/model fields with strong enums
//! while keeping the on-disk JSON/database representation backward compatible.

use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Local, NaiveDateTime, TimeZone};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum ItemType {
    #[default]
    Text,
    Code,
    Image,
    File,
}

impl ItemType {
    pub fn as_str(self) -> &'static str {
        match self {
            ItemType::Text => "Text",
            ItemType::Code => "Code",
            ItemType::Image => "Image",
            ItemType::File => "File",
        }
    }

    pub fn is_image(self) -> bool {
        self == ItemType::Image
    }

    pub fn is_code(self) -> bool {
        self == ItemType::Code
    }

    pub fn is_file(self) -> bool {
        self == ItemType::File
    }
}

impl fmt::Display for ItemType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ItemType {
    type Err = ();

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "text" => Ok(ItemType::Text),
            "code" => Ok(ItemType::Code),
            "image" | "png" | "picture" => Ok(ItemType::Image),
            "file" | "files" => Ok(ItemType::File),
            _ => Err(()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum WindowMode {
    #[default]
    Sidebar,
    Centered,
}

impl WindowMode {
    pub fn as_str(self) -> &'static str {
        match self {
            WindowMode::Sidebar => "Sidebar",
            WindowMode::Centered => "Centered",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum ThemeKind {
    #[default]
    Dark,
    Light,
    Aurora,
    Sunset,
    Ocean,
    Custom,
}

impl ThemeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ThemeKind::Dark => "Dark",
            ThemeKind::Light => "Light",
            ThemeKind::Aurora => "Aurora",
            ThemeKind::Sunset => "Sunset",
            ThemeKind::Ocean => "Ocean",
            ThemeKind::Custom => "Custom",
        }
    }

    pub fn is_light(self) -> bool {
        self == ThemeKind::Light
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum BackdropMode {
    #[default]
    Default,
    Mica,
    Acrylic,
    Solid,
}

impl BackdropMode {
    pub fn as_str(self) -> &'static str {
        match self {
            BackdropMode::Default => "Default",
            BackdropMode::Mica => "Mica",
            BackdropMode::Acrylic => "Acrylic",
            BackdropMode::Solid => "Solid",
        }
    }
}

/// Legacy v3.9/v4.1 settings stored `"Primary"` for the primary-only strategy
/// while the UI wrote `"PrimaryOnly"`. Both spellings must keep working.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum MonitorStrategy {
    #[default]
    #[serde(rename = "FollowCursor", alias = "FollowMouse")]
    FollowCursor,
    #[serde(rename = "PrimaryOnly", alias = "Primary")]
    PrimaryOnly,
}

impl MonitorStrategy {
    pub fn as_str(self) -> &'static str {
        match self {
            MonitorStrategy::FollowCursor => "FollowCursor",
            MonitorStrategy::PrimaryOnly => "PrimaryOnly",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum OcrStatus {
    #[default]
    Pending,
    Done,
    Empty,
    Failed,
}

impl OcrStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            OcrStatus::Pending => "Pending",
            OcrStatus::Done => "Done",
            OcrStatus::Empty => "Empty",
            OcrStatus::Failed => "Failed",
        }
    }
}

/// Strongly typed category filter. `Custom` carries an arbitrary user tag name.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum CategoryFilter {
    #[default]
    All,
    Favorite,
    Pinned,
    Text,
    Code,
    Images,
    File,
    Custom(String),
}

impl CategoryFilter {
    /// Parses the legacy `active_category` string (`"all"` / `"favorite"` /
    /// `"pinned"` / `"text"` / `"code"` / `"image"` / `"file"` / `"tag:<name>"` / `"<tag>"`).
    pub fn from_legacy(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed
            .get(..4)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("tag:"))
        {
            return CategoryFilter::Custom(trimmed[4..].trim().to_string());
        }
        match trimmed.to_ascii_lowercase().as_str() {
            "" | "all" => CategoryFilter::All,
            "favorite" | "favorites" => CategoryFilter::Favorite,
            "pinned" => CategoryFilter::Pinned,
            "text" => CategoryFilter::Text,
            "code" => CategoryFilter::Code,
            "image" | "images" => CategoryFilter::Images,
            "file" | "files" => CategoryFilter::File,
            _ => CategoryFilter::Custom(trimmed.to_string()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum SensitiveHandling {
    Skip,
    #[default]
    Mask,
    Show,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum SoundPreset {
    #[default]
    Tap,
    Drop,
    Chime,
    Custom,
}

impl SoundPreset {
    pub fn as_str(self) -> &'static str {
        match self {
            SoundPreset::Tap => "Tap",
            SoundPreset::Drop => "Drop",
            SoundPreset::Chime => "Chime",
            SoundPreset::Custom => "Custom",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum SortMode {
    #[default]
    UpdatedAtDesc,
    CreatedAtDesc,
    UseCountDesc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum CardDensity {
    Compact,
    #[default]
    Standard,
    Comfortable,
}

impl CardDensity {
    pub fn as_str(self) -> &'static str {
        match self {
            CardDensity::Compact => "Compact",
            CardDensity::Standard => "Standard",
            CardDensity::Comfortable => "Comfortable",
        }
    }
}

/// Normalized 5-way card click behavior parsed from legacy or new `double_click_action`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum CardClickBehavior {
    Disabled,
    SingleClickPaste,
    DoubleClickPaste,
    SingleClickCopy,
    #[default]
    DoubleClickCopy,
}

impl CardClickBehavior {
    pub fn as_str(self) -> &'static str {
        match self {
            CardClickBehavior::Disabled => "Disabled",
            CardClickBehavior::SingleClickPaste => "SingleClickPaste",
            CardClickBehavior::DoubleClickPaste => "DoubleClickPaste",
            CardClickBehavior::SingleClickCopy => "SingleClickCopy",
            CardClickBehavior::DoubleClickCopy => "DoubleClickCopy",
        }
    }

    /// Maps legacy (`"CopyOnly"`, `"PasteAndHide"`) and 5-way spellings into a typed value.
    pub fn parse_compat(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "disabled" | "none" => CardClickBehavior::Disabled,
            "singleclickpaste" => CardClickBehavior::SingleClickPaste,
            "doubleclickpaste" | "pasteandhide" => CardClickBehavior::DoubleClickPaste,
            "singleclickcopy" => CardClickBehavior::SingleClickCopy,
            "doubleclickcopy" | "copyonly" | "" => CardClickBehavior::DoubleClickCopy,
            _ => CardClickBehavior::DoubleClickCopy,
        }
    }
}

/// Per-application policy bit flags stored in `AppPolicies.Flags`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
pub struct AppPolicyFlags(pub u8);

impl AppPolicyFlags {
    pub const NONE: Self = Self(0);
    pub const BLOCK_CAPTURE: Self = Self(1 << 0);
    pub const BLOCK_WAKE: Self = Self(1 << 1);
    pub const COPY_PLAIN: Self = Self(1 << 2);
    pub const PASTE_PLAIN: Self = Self(1 << 3);
    pub const SKIP_SENSITIVE: Self = Self(1 << 4);

    const ALL_BITS: u8 = Self::BLOCK_CAPTURE.0
        | Self::BLOCK_WAKE.0
        | Self::COPY_PLAIN.0
        | Self::PASTE_PLAIN.0
        | Self::SKIP_SENSITIVE.0;

    pub const fn from_bits_truncate(bits: u8) -> Self {
        Self(bits & Self::ALL_BITS)
    }

    pub const fn bits(self) -> u8 {
        self.0
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    pub fn remove(&mut self, other: Self) {
        self.0 &= !other.0;
    }

    pub fn set(&mut self, other: Self, value: bool) {
        if value {
            self.insert(other);
        } else {
            self.remove(other);
        }
    }

    pub fn toggle(&mut self, other: Self) {
        self.0 ^= other.0;
    }

    /// Returns the rules shadowed when `BLOCK_CAPTURE` is enabled.
    pub const fn disabled_rules(self) -> Self {
        if self.contains(Self::BLOCK_CAPTURE) {
            Self(Self::COPY_PLAIN.0 | Self::SKIP_SENSITIVE.0)
        } else {
            Self::NONE
        }
    }

    /// Returns the active flags after masking unknown bits and any rules
    /// shadowed by `BLOCK_CAPTURE` (`COPY_PLAIN | SKIP_SENSITIVE`).
    pub const fn effective_flags(self) -> Self {
        let masked = if self.contains(Self::BLOCK_CAPTURE) {
            self.0 & !(Self::COPY_PLAIN.0 | Self::SKIP_SENSITIVE.0)
        } else {
            self.0
        };
        Self::from_bits_truncate(masked)
    }
}

impl std::ops::BitOr for AppPolicyFlags {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

impl std::ops::BitOrAssign for AppPolicyFlags {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl std::ops::BitAnd for AppPolicyFlags {
    type Output = Self;

    fn bitand(self, rhs: Self) -> Self::Output {
        Self(self.0 & rhs.0)
    }
}

impl std::ops::BitAndAssign for AppPolicyFlags {
    fn bitand_assign(&mut self, rhs: Self) {
        self.0 &= rhs.0;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AppPolicyOrigin {
    System,
    #[default]
    User,
}

impl AppPolicyOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            AppPolicyOrigin::System => "system",
            AppPolicyOrigin::User => "user",
        }
    }

    pub fn from_str_lossy(raw: &str) -> Self {
        if raw.trim().eq_ignore_ascii_case("system") {
            AppPolicyOrigin::System
        } else {
            AppPolicyOrigin::User
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct AppPolicyRule {
    pub process_name: String,
    pub display_name: String,
    pub flags: AppPolicyFlags,
    pub origin: AppPolicyOrigin,
    pub updated_at: String,
}

fn default_history_retention_days() -> i32 {
    180
}

fn default_max_text_mb() -> u32 {
    8
}

fn default_true() -> bool {
    true
}

fn default_one() -> i64 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct AppSettings {
    pub follow_app_directory: bool,
    pub storage_directory: String,

    pub hotkey_modifiers: String,
    pub hotkey_key: String,

    pub window_mode: WindowMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub centered_x: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub centered_y: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub centered_width: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub centered_height: Option<i32>,
    pub close_action: String,
    pub double_click_action: String,
    pub hide_on_deactivate: bool,

    pub theme_mode: ThemeKind,
    pub custom_background_image_path: String,
    pub background_overlay_opacity: f64,
    pub window_opacity: f64,

    pub language: String,

    pub ignore_password_managers: bool,
    pub custom_privacy_blacklist: String,
    pub deduplicate_on_copy: bool,
    pub auto_convert_image_to_web_p: bool,
    pub max_history_count: i32,
    pub start_with_windows: bool,
    pub portable_mode: bool,

    pub enable_fullscreen_dnd: bool,
    pub is_manual_dnd_mode: bool,
    pub dock_edge: String,
    pub sidebar_height_percent: i32,
    pub sidebar_vertical_align: String,
    pub monitor_strategy: MonitorStrategy,
    pub auto_mask_sensitive_data: bool,
    #[serde(default)]
    pub sensitive_handling: Option<SensitiveHandling>,
    #[serde(default)]
    pub sort_mode: SortMode,
    #[serde(default)]
    pub card_density: CardDensity,
    #[serde(default)]
    pub copy_then_hide: bool,
    #[serde(default)]
    pub clear_filters_on_open: bool,
    #[serde(default)]
    pub scroll_to_top_on_open: bool,
    pub enable_hover_preview: bool,
    pub multi_copy_separator: String,

    pub backdrop_material: BackdropMode,
    pub enable_sound_effects: bool,
    #[serde(default)]
    pub copy_sound_enabled: Option<bool>,
    #[serde(default)]
    pub paste_sound_enabled: Option<bool>,
    #[serde(default)]
    pub sound_preset: SoundPreset,
    #[serde(default)]
    pub custom_sound_path: String,
    pub scratchpad_content: String,
    #[serde(default)]
    pub lan_peer_pin: String,
    #[serde(default)]
    pub lan_auto_broadcast_text: bool,
    #[serde(default)]
    pub hide_tray_and_taskbar: bool,
    #[serde(default)]
    pub takeover_win_v: bool,
    #[serde(default = "default_history_retention_days")]
    pub history_retention_days: i32,
    #[serde(default)]
    pub max_storage_mb: u32,
    #[serde(default = "default_max_text_mb")]
    pub max_text_mb: u32,
    #[serde(default)]
    pub max_image_mb: u32,
    #[serde(default = "default_true")]
    pub auto_check_update: bool,
    #[serde(default)]
    pub last_update_check_ts: i64,

    pub custom_actions: Vec<CustomActionItem>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            follow_app_directory: true,
            storage_directory: String::new(),
            hotkey_modifiers: "Alt".to_string(),
            hotkey_key: "V".to_string(),
            window_mode: WindowMode::Sidebar,
            centered_x: None,
            centered_y: None,
            centered_width: None,
            centered_height: None,
            close_action: "MinimizeToTray".to_string(),
            double_click_action: "CopyOnly".to_string(),
            hide_on_deactivate: false,
            theme_mode: ThemeKind::Dark,
            custom_background_image_path: String::new(),
            background_overlay_opacity: 0.75,
            window_opacity: 0.92,
            language: "zh-CN".to_string(),
            ignore_password_managers: true,
            custom_privacy_blacklist: String::new(),
            deduplicate_on_copy: true,
            auto_convert_image_to_web_p: false,
            max_history_count: 1000,
            start_with_windows: false,
            portable_mode: true,
            enable_fullscreen_dnd: true,
            is_manual_dnd_mode: false,
            dock_edge: "Right".to_string(),
            sidebar_height_percent: 100,
            sidebar_vertical_align: "Center".to_string(),
            monitor_strategy: MonitorStrategy::FollowCursor,
            auto_mask_sensitive_data: true,
            sensitive_handling: None,
            sort_mode: SortMode::UpdatedAtDesc,
            card_density: CardDensity::Standard,
            copy_then_hide: false,
            clear_filters_on_open: false,
            scroll_to_top_on_open: false,
            enable_hover_preview: true,
            multi_copy_separator: "\n".to_string(),
            backdrop_material: BackdropMode::Default,
            enable_sound_effects: false,
            copy_sound_enabled: None,
            paste_sound_enabled: None,
            sound_preset: SoundPreset::Tap,
            custom_sound_path: String::new(),
            scratchpad_content: String::new(),
            lan_peer_pin: String::new(),
            lan_auto_broadcast_text: false,
            hide_tray_and_taskbar: false,
            takeover_win_v: false,
            history_retention_days: default_history_retention_days(),
            max_storage_mb: 0,
            max_text_mb: default_max_text_mb(),
            max_image_mb: 0,
            auto_check_update: true,
            last_update_check_ts: 0,
            custom_actions: vec![
                CustomActionItem {
                    id: "screenclip".to_string(),
                    name: "屏幕截图".to_string(),
                    icon: "✂️".to_string(),
                    command_or_path: "ms-screenclip:".to_string(),
                    activate_existing_instance: true,
                    hotkey: String::new(),
                },
                CustomActionItem {
                    id: "calc".to_string(),
                    name: "计算器".to_string(),
                    icon: String::new(),
                    command_or_path: "calc".to_string(),
                    activate_existing_instance: true,
                    hotkey: String::new(),
                },
                CustomActionItem {
                    id: "taskmgr".to_string(),
                    name: "任务管理".to_string(),
                    icon: String::new(),
                    command_or_path: "taskmgr".to_string(),
                    activate_existing_instance: true,
                    hotkey: String::new(),
                },
            ],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct CustomActionItem {
    pub id: String,
    pub name: String,
    pub icon: String,
    pub command_or_path: String,
    pub activate_existing_instance: bool,
    pub hotkey: String,
}

impl Default for CustomActionItem {
    fn default() -> Self {
        Self {
            id: Uuid::new_v4().simple().to_string(),
            name: String::new(),
            icon: String::new(),
            command_or_path: String::new(),
            activate_existing_instance: true,
            hotkey: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct ClipboardItem {
    pub id: i64,
    pub item_type: ItemType,
    pub content: String,
    pub summary: String,
    pub source_app: String,
    pub source_process: String,
    pub source_icon: String,
    pub created_at: String,
    pub is_pinned: bool,
    #[serde(default)]
    pub is_favorite: bool,
    pub char_count: i64,
    pub sha256: String,
    pub custom_tag: String,
    pub ocr_text: String,
    #[serde(default)]
    pub ocr_status: OcrStatus,
    #[serde(default = "default_one")]
    pub use_count: i64,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub rich_format: String, // "" / "html" / "rtf"
    #[serde(default)]
    pub rich_content: String,
    #[serde(skip)]
    pub full_image_path: String,
    #[serde(skip)]
    pub full_source_icon_path: String,
    #[serde(skip)]
    pub is_ocr_keyword_matched: bool,
}

impl Default for ClipboardItem {
    fn default() -> Self {
        Self {
            id: 0,
            item_type: ItemType::Text,
            content: String::new(),
            summary: String::new(),
            source_app: String::new(),
            source_process: String::new(),
            source_icon: String::new(),
            created_at: now_iso_string(),
            is_pinned: false,
            is_favorite: false,
            char_count: 0,
            sha256: String::new(),
            custom_tag: String::new(),
            ocr_text: String::new(),
            ocr_status: OcrStatus::Pending,
            use_count: 1,
            updated_at: String::new(),
            note: String::new(),
            rich_format: String::new(),
            rich_content: String::new(),
            full_image_path: String::new(),
            full_source_icon_path: String::new(),
            is_ocr_keyword_matched: false,
        }
    }
}

impl AppSettings {
    /// Returns the effective sensitive-data policy, falling back to the legacy
    /// `auto_mask_sensitive_data` boolean when `sensitive_handling` is unset.
    pub fn effective_sensitive_handling(&self) -> SensitiveHandling {
        match self.sensitive_handling {
            Some(mode) => mode,
            None if self.auto_mask_sensitive_data => SensitiveHandling::Mask,
            None => SensitiveHandling::Show,
        }
    }

    /// Returns true when sensitive spans should be masked in UI / previews / LAN.
    /// Both `Mask` and `Skip` keep existing historical sensitive items masked.
    pub fn masks_sensitive(&self) -> bool {
        self.effective_sensitive_handling() != SensitiveHandling::Show
    }

    /// Returns true when high-confidence credentials should be dropped before persistence.
    pub fn skips_sensitive(&self) -> bool {
        self.effective_sensitive_handling() == SensitiveHandling::Skip
    }

    /// Returns whether copy sound cue is enabled, falling back to legacy `enable_sound_effects`.
    pub fn effective_copy_sound_enabled(&self) -> bool {
        self.copy_sound_enabled.unwrap_or(self.enable_sound_effects)
    }

    /// Returns whether paste sound cue is enabled, falling back to legacy `enable_sound_effects`.
    pub fn effective_paste_sound_enabled(&self) -> bool {
        self.paste_sound_enabled
            .unwrap_or(self.enable_sound_effects)
    }

    /// Resolves legacy (`"CopyOnly"`, `"PasteAndHide"`) and 5-way `double_click_action`
    /// strings into a typed [`CardClickBehavior`].
    pub fn effective_click_behavior(&self) -> CardClickBehavior {
        CardClickBehavior::parse_compat(&self.double_click_action)
    }
}

impl ClipboardItem {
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
        parse_iso_datetime(&self.created_at).unwrap_or_else(Local::now)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct CustomTagItem {
    pub id: i64,
    pub tag_name: String,
    pub tag_icon: String,
    pub sort_order: i32,
    pub created_at: String,
}

impl Default for CustomTagItem {
    fn default() -> Self {
        Self {
            id: 0,
            tag_name: String::new(),
            tag_icon: "🏷️".to_string(),
            sort_order: 0,
            created_at: now_iso_string(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct DbStats {
    pub db_size_bytes: u64,
    pub total_count: i64,
    pub pinned_count: i64,
    pub image_count: i64,
    pub images_size_bytes: u64,
}

/// Deterministic QR matrix produced by `domain::qrcode` and consumed by
/// the frozen view layer. `modules` is row-major, `size * size` entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrMatrix {
    pub size: usize,
    pub modules: Vec<bool>,
}

impl QrMatrix {
    pub fn new(size: usize, modules: Vec<bool>) -> Self {
        Self { size, modules }
    }

    pub fn get(&self, x: usize, y: usize) -> bool {
        if x >= self.size || y >= self.size {
            return false;
        }
        y.checked_mul(self.size)
            .and_then(|row| row.checked_add(x))
            .and_then(|idx| self.modules.get(idx))
            .copied()
            .unwrap_or(false)
    }
}

pub fn now_iso_string() -> String {
    Local::now().to_rfc3339_opts(chrono::SecondsFormat::AutoSi, false)
}

pub fn parse_iso_datetime(raw: &str) -> Option<DateTime<Local>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.with_timezone(&Local));
    }
    for fmt in &[
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S",
    ] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, fmt) {
            if let Some(dt) = Local.from_local_datetime(&naive).earliest() {
                return Some(dt);
            }
        }
    }
    None
}

/// Lowercase hex SHA-256. Lives in the frozen model so `win` can hash
/// clipboard payloads without depending on `lan_crypto` (Wave 1-B boundary).
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_settings_strings_still_deserialize() {
        let raw = r#"{
            "ThemeMode": "Light",
            "WindowMode": "Centered",
            "BackdropMaterial": "Mica",
            "MonitorStrategy": "Primary",
            "Language": "en-US",
            "CustomActions": []
        }"#;
        let s: AppSettings = serde_json::from_str(raw).expect("deserialize legacy settings");
        assert_eq!(s.theme_mode, ThemeKind::Light);
        assert_eq!(s.window_mode, WindowMode::Centered);
        assert_eq!(s.backdrop_material, BackdropMode::Mica);
        assert_eq!(s.monitor_strategy, MonitorStrategy::PrimaryOnly);
        assert_eq!(s.language, "en-US");
        assert!(s.auto_mask_sensitive_data, "missing fields use defaults");
    }

    #[test]
    fn settings_roundtrip_uses_pascal_case() {
        let json = serde_json::to_string(&AppSettings::default()).expect("serialize");
        assert!(json.contains("\"ThemeMode\":\"Dark\""));
        assert!(json.contains("\"MonitorStrategy\":\"FollowCursor\""));
        let back: AppSettings = serde_json::from_str(&json).expect("roundtrip");
        assert_eq!(back.theme_mode, ThemeKind::Dark);
    }

    #[test]
    fn item_type_parsing_and_helpers() {
        assert_eq!("image".parse::<ItemType>(), Ok(ItemType::Image));
        assert_eq!(ItemType::File.as_str(), "File");
        let mut item = ClipboardItem::default();
        assert!(!item.is_image());
        item.item_type = ItemType::Image;
        item.ocr_text = "hello".into();
        assert!(item.has_ocr_text());
    }

    #[test]
    fn qr_matrix_bounds_are_safe() {
        let qr = QrMatrix::new(2, vec![true, false, true, false]);
        assert!(qr.get(0, 0));
        assert!(!qr.get(1, 0));
        assert!(qr.get(0, 1));
        assert!(!qr.get(1, 1));
        // Must never wrap x >= size into the next row.
        assert!(!qr.get(2, 0));
        assert!(!qr.get(9, 9));
        assert!(!qr.get(usize::MAX, usize::MAX));
    }

    #[test]
    fn category_filter_from_legacy_strips_tag_prefix_and_maps_builtins() {
        assert_eq!(CategoryFilter::from_legacy(""), CategoryFilter::All);
        assert_eq!(CategoryFilter::from_legacy("  ALL "), CategoryFilter::All);
        assert_eq!(
            CategoryFilter::from_legacy("pinned"),
            CategoryFilter::Pinned
        );
        assert_eq!(CategoryFilter::from_legacy("Text"), CategoryFilter::Text);
        assert_eq!(CategoryFilter::from_legacy("CODE"), CategoryFilter::Code);
        assert_eq!(CategoryFilter::from_legacy("image"), CategoryFilter::Images);
        assert_eq!(
            CategoryFilter::from_legacy("Images"),
            CategoryFilter::Images
        );
        assert_eq!(CategoryFilter::from_legacy("file"), CategoryFilter::File);
        assert_eq!(CategoryFilter::from_legacy("Files"), CategoryFilter::File);
        assert_eq!(
            CategoryFilter::from_legacy("tag:工作"),
            CategoryFilter::Custom("工作".to_string())
        );
        assert_eq!(
            CategoryFilter::from_legacy("TAG:all"),
            CategoryFilter::Custom("all".to_string())
        );
        assert_eq!(
            CategoryFilter::from_legacy("tag:"),
            CategoryFilter::Custom(String::new())
        );
        assert_eq!(
            CategoryFilter::from_legacy("custom_name"),
            CategoryFilter::Custom("custom_name".to_string())
        );
    }

    #[test]
    fn settings_lan_peer_pin_defaults_and_roundtrips() {
        let def = AppSettings::default();
        assert_eq!(def.lan_peer_pin, "");
        assert!(!def.lan_auto_broadcast_text);

        let raw = r#"{"LanPeerPin": "secret-99"}"#;
        let parsed: AppSettings = serde_json::from_str(raw).expect("parse LanPeerPin");
        assert_eq!(parsed.lan_peer_pin, "secret-99");
        assert!(!parsed.lan_auto_broadcast_text);

        let enabled: AppSettings =
            serde_json::from_str(r#"{"LanAutoBroadcastText": true}"#).expect("parse broadcast");
        assert!(enabled.lan_auto_broadcast_text);
    }

    #[test]
    fn settings_centered_geometry_defaults_and_roundtrips() {
        let def = AppSettings::default();
        assert_eq!(def.centered_x, None);
        assert_eq!(def.centered_y, None);
        assert_eq!(def.centered_width, None);
        assert_eq!(def.centered_height, None);

        let json_def = serde_json::to_string(&def).expect("serialize default");
        assert!(!json_def.contains("CenteredWidth"));

        let mut custom = def;
        custom.centered_x = Some(120);
        custom.centered_y = Some(80);
        custom.centered_width = Some(920);
        custom.centered_height = Some(640);
        let json_custom = serde_json::to_string(&custom).expect("serialize custom");
        let parsed: AppSettings = serde_json::from_str(&json_custom).expect("roundtrip");
        assert_eq!(parsed.centered_x, Some(120));
        assert_eq!(parsed.centered_y, Some(80));
        assert_eq!(parsed.centered_width, Some(920));
        assert_eq!(parsed.centered_height, Some(640));
    }

    #[test]
    fn parse_iso_datetime_handles_rfc3339_and_naive() {
        assert!(parse_iso_datetime("").is_none());
        assert!(parse_iso_datetime("2025-06-01T12:30:00Z").is_some());
        assert!(parse_iso_datetime("2025-06-01 12:30:00.123").is_some());
        assert!(parse_iso_datetime("2025-06-01T12:30:00").is_some());
    }

    #[test]
    fn sha256_hex_matches_known_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn category_filter_from_legacy_maps_favorite_variants() {
        assert_eq!(
            CategoryFilter::from_legacy("favorite"),
            CategoryFilter::Favorite
        );
        assert_eq!(
            CategoryFilter::from_legacy("Favorites"),
            CategoryFilter::Favorite
        );
        assert_eq!(
            CategoryFilter::from_legacy("  FAVORITE "),
            CategoryFilter::Favorite
        );
    }

    #[test]
    fn v02_settings_and_item_defaults_and_legacy_deserialization() {
        let item = ClipboardItem::default();
        assert!(!item.is_favorite);

        let def = AppSettings::default();
        assert!(!def.hide_tray_and_taskbar);
        assert!(!def.takeover_win_v);
        assert_eq!(def.history_retention_days, 180);
        assert!(def.auto_check_update);
        assert_eq!(def.last_update_check_ts, 0);

        let legacy_json = r#"{"ThemeMode": "Dark", "MaxHistoryCount": 500}"#;
        let parsed: AppSettings = serde_json::from_str(legacy_json).expect("deserialize legacy");
        assert!(!parsed.hide_tray_and_taskbar);
        assert!(!parsed.takeover_win_v);
        assert_eq!(parsed.history_retention_days, 180);
        assert!(parsed.auto_check_update);
        assert_eq!(parsed.last_update_check_ts, 0);

        let custom_json = r#"{
            "HideTrayAndTaskbar": true,
            "TakeoverWinV": true,
            "HistoryRetentionDays": 90,
            "AutoCheckUpdate": false,
            "LastUpdateCheckTs": 1735689600
        }"#;
        let custom: AppSettings = serde_json::from_str(custom_json).expect("deserialize custom");
        assert!(custom.hide_tray_and_taskbar);
        assert!(custom.takeover_win_v);
        assert_eq!(custom.history_retention_days, 90);
        assert!(!custom.auto_check_update);
        assert_eq!(custom.last_update_check_ts, 1_735_689_600);
    }

    #[test]
    fn sensitive_handling_and_sort_mode_backward_compat() {
        let mut legacy: AppSettings =
            serde_json::from_str(r#"{"AutoMaskSensitiveData": false}"#).expect("legacy show");
        assert_eq!(
            legacy.effective_sensitive_handling(),
            SensitiveHandling::Show
        );
        assert!(!legacy.masks_sensitive());
        assert!(!legacy.skips_sensitive());
        assert_eq!(legacy.sort_mode, SortMode::UpdatedAtDesc);

        legacy.auto_mask_sensitive_data = true;
        assert_eq!(
            legacy.effective_sensitive_handling(),
            SensitiveHandling::Mask
        );
        assert!(legacy.masks_sensitive());
        assert!(!legacy.skips_sensitive());

        legacy.sensitive_handling = Some(SensitiveHandling::Skip);
        assert_eq!(
            legacy.effective_sensitive_handling(),
            SensitiveHandling::Skip
        );
        assert!(legacy.masks_sensitive());
        assert!(legacy.skips_sensitive());
    }

    #[test]
    fn storage_and_capture_size_settings_defaults_and_legacy_json() {
        let def = AppSettings::default();
        assert_eq!(def.max_storage_mb, 0);
        assert_eq!(def.max_text_mb, 8);
        assert_eq!(def.max_image_mb, 0);

        let legacy: AppSettings =
            serde_json::from_str(r#"{"ThemeMode": "Dark"}"#).expect("deserialize legacy");
        assert_eq!(legacy.max_storage_mb, 0);
        assert_eq!(legacy.max_text_mb, 8);
        assert_eq!(legacy.max_image_mb, 0);

        let custom: AppSettings =
            serde_json::from_str(r#"{"MaxStorageMb": 512, "MaxTextMb": 16, "MaxImageMb": 10}"#)
                .expect("deserialize custom");
        assert_eq!(custom.max_storage_mb, 512);
        assert_eq!(custom.max_text_mb, 16);
        assert_eq!(custom.max_image_mb, 10);
    }

    #[test]
    fn clipboard_item_rich_fields_default_empty_and_roundtrip() {
        let def = ClipboardItem::default();
        assert_eq!(def.rich_format, "");
        assert_eq!(def.rich_content, "");

        let legacy: ClipboardItem =
            serde_json::from_str(r#"{"ItemType": "Text", "Content": "plain"}"#)
                .expect("deserialize legacy item");
        assert_eq!(legacy.rich_format, "");
        assert_eq!(legacy.rich_content, "");

        let item = ClipboardItem {
            content: "hello".to_string(),
            rich_format: "html".to_string(),
            rich_content: "<b>hello</b>".to_string(),
            ..Default::default()
        };
        let json = serde_json::to_string(&item).expect("serialize");
        let back: ClipboardItem = serde_json::from_str(&json).expect("roundtrip");
        assert_eq!(back.content, "hello");
        assert_eq!(back.rich_format, "html");
        assert_eq!(back.rich_content, "<b>hello</b>");
    }

    #[test]
    fn card_density_and_click_behavior_defaults_and_legacy_json() {
        let def = AppSettings::default();
        assert_eq!(def.card_density, CardDensity::Standard);
        assert!(!def.copy_then_hide);
        assert!(!def.clear_filters_on_open);
        assert!(!def.scroll_to_top_on_open);
        assert_eq!(
            def.effective_click_behavior(),
            CardClickBehavior::DoubleClickCopy
        );

        let legacy: AppSettings =
            serde_json::from_str(r#"{"ThemeMode": "Dark", "DoubleClickAction": "PasteAndHide"}"#)
                .expect("deserialize legacy");
        assert_eq!(legacy.card_density, CardDensity::Standard);
        assert!(!legacy.copy_then_hide);
        assert!(!legacy.clear_filters_on_open);
        assert!(!legacy.scroll_to_top_on_open);
        assert_eq!(
            legacy.effective_click_behavior(),
            CardClickBehavior::DoubleClickPaste
        );

        let legacy_copy: AppSettings = serde_json::from_str(r#"{"DoubleClickAction": "CopyOnly"}"#)
            .expect("deserialize legacy copy");
        assert_eq!(
            legacy_copy.effective_click_behavior(),
            CardClickBehavior::DoubleClickCopy
        );

        let custom: AppSettings = serde_json::from_str(
            r#"{
                "CardDensity": "Compact",
                "CopyThenHide": true,
                "ClearFiltersOnOpen": true,
                "ScrollToTopOnOpen": true,
                "DoubleClickAction": "SingleClickPaste"
            }"#,
        )
        .expect("deserialize custom");
        assert_eq!(custom.card_density, CardDensity::Compact);
        assert!(custom.copy_then_hide);
        assert!(custom.clear_filters_on_open);
        assert!(custom.scroll_to_top_on_open);
        assert_eq!(
            custom.effective_click_behavior(),
            CardClickBehavior::SingleClickPaste
        );

        for (raw, expected) in [
            ("Disabled", CardClickBehavior::Disabled),
            ("SingleClickPaste", CardClickBehavior::SingleClickPaste),
            ("DoubleClickPaste", CardClickBehavior::DoubleClickPaste),
            ("SingleClickCopy", CardClickBehavior::SingleClickCopy),
            ("DoubleClickCopy", CardClickBehavior::DoubleClickCopy),
            ("CopyOnly", CardClickBehavior::DoubleClickCopy),
            ("PasteAndHide", CardClickBehavior::DoubleClickPaste),
            ("", CardClickBehavior::DoubleClickCopy),
        ] {
            assert_eq!(CardClickBehavior::parse_compat(raw), expected, "raw={raw}");
        }
    }

    #[test]
    fn sound_settings_defaults_legacy_fallback_and_roundtrip() {
        let def = AppSettings::default();
        assert_eq!(def.copy_sound_enabled, None);
        assert_eq!(def.paste_sound_enabled, None);
        assert_eq!(def.sound_preset, SoundPreset::Tap);
        assert_eq!(def.custom_sound_path, "");
        assert!(!def.effective_copy_sound_enabled());
        assert!(!def.effective_paste_sound_enabled());

        let legacy: AppSettings = serde_json::from_str(r#"{"EnableSoundEffects": true}"#)
            .expect("deserialize legacy sound");
        assert!(legacy.effective_copy_sound_enabled());
        assert!(legacy.effective_paste_sound_enabled());
        assert_eq!(legacy.sound_preset, SoundPreset::Tap);

        let custom: AppSettings = serde_json::from_str(
            r#"{
                "EnableSoundEffects": false,
                "CopySoundEnabled": true,
                "PasteSoundEnabled": false,
                "SoundPreset": "Chime",
                "CustomSoundPath": "sounds/abc.wav"
            }"#,
        )
        .expect("deserialize custom sound");
        assert!(custom.effective_copy_sound_enabled());
        assert!(!custom.effective_paste_sound_enabled());
        assert_eq!(custom.sound_preset, SoundPreset::Chime);
        assert_eq!(custom.custom_sound_path, "sounds/abc.wav");

        let json = serde_json::to_string(&custom).expect("serialize sound");
        let back: AppSettings = serde_json::from_str(&json).expect("roundtrip sound");
        assert_eq!(back.copy_sound_enabled, Some(true));
        assert_eq!(back.paste_sound_enabled, Some(false));
        assert_eq!(back.sound_preset, SoundPreset::Chime);
        assert_eq!(back.custom_sound_path, "sounds/abc.wav");
    }
}
