//! Clipboard access with privacy filtering, self-write suppression and a fully
//! in-memory DIB <-> PNG pipeline.
//!
//! Audit items addressed here:
//! - **M-04** every `GlobalAlloc` goes through [`HGlobalGuard`];
//! - **M-05** DIB parsing is overflow-checked and validates the header,
//!   compression and bit depth before touching pixels;
//! - **S-04** PNG encoding uses `CreateStreamOnHGlobal` + WIC, never `%TEMP%`;
//! - **S-05** the Windows clipboard privacy formats are honoured;
//! - **R-07** self-writes are suppressed by clipboard sequence number **and**
//!   content SHA-256 instead of a blind timeout.

use std::mem::size_of;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use domain::app_policy::AppPolicyCache;
use domain::card_meta::detect_is_code;
use domain::models::{sha256_hex, AppSettings};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{BOOL, HANDLE, HGLOBAL, HWND};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppBGRA,
    IWICImagingFactory, WICBitmapCacheOnLoad, WICBitmapDitherTypeNone, WICBitmapEncoderNoCache,
    WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnLoad,
};
use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
use windows::Win32::System::Com::{
    CoCreateInstance, CLSCTX_ALL, STATFLAG_NONAME, STATSTG, STREAM_SEEK_SET,
};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData,
    GetClipboardOwner, GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, RemoveClipboardFormatListener, SetClipboardData,
};
use windows::Win32::System::Ole::{CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT};
use windows::Win32::UI::Shell::{DragQueryFileW, DROPFILES, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
};

use crate::com::{ComGuard, HGlobalGuard};
use crate::window_fx::{get_foreground_app_info, get_window_app_info};

/// Maximum width/height accepted from a clipboard DIB.
pub const MAX_DIB_DIMENSION: i32 = 16_384;

/// Maximum UTF-16 byte size accepted when reading `CF_UNICODETEXT` (64 MiB hard OOM guard).
pub const MAX_CLIPBOARD_TEXT_BYTES: usize = 64 * 1024 * 1024;

/// Maximum byte size accepted when reading `"HTML Format"` / `"Rich Text Format"` (4 MiB).
pub const MAX_CLIPBOARD_RICH_BYTES: usize = 4 * 1024 * 1024;

/// `BI_RGB` compression tag.
const BI_RGB: u32 = 0;
/// `BI_BITFIELDS` compression tag.
const BI_BITFIELDS: u32 = 3;

/// Clipboard format name registered by password managers and Windows itself:
/// when present at all (even NULL/0-byte/0-value) the content must not be monitored.
pub const FORMAT_EXCLUDE_FROM_MONITORING: &str = "ExcludeClipboardContentFromMonitorProcessing";
/// Clipboard format: `0` forbids adding the content to the Windows clipboard history.
pub const FORMAT_CAN_INCLUDE_IN_HISTORY: &str = "CanIncludeInClipboardHistory";
/// Clipboard format: `0` forbids uploading the content to cloud clipboard.
pub const FORMAT_CAN_UPLOAD_TO_CLOUD: &str = "CanUploadToCloudClipboard";
/// Registered Windows clipboard format name for HTML fragments.
pub const FORMAT_HTML: &str = "HTML Format";
/// Registered Windows clipboard format name for RTF documents.
pub const FORMAT_RTF: &str = "Rich Text Format";
/// Registered Windows clipboard format name for raw PNG images.
pub const FORMAT_PNG: &str = "PNG";

/// Standard 8-byte PNG file signature.
const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

static CF_HTML_FORMAT: OnceLock<u32> = OnceLock::new();
static CF_RTF_FORMAT: OnceLock<u32> = OnceLock::new();
static CF_PNG_FORMAT: OnceLock<u32> = OnceLock::new();

/// Privacy flags read from the clipboard, `None` means the format was absent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClipboardPrivacyFlags {
    pub excluded_from_monitoring: Option<bool>,
    pub can_include_in_history: Option<bool>,
    pub can_upload_to_cloud: Option<bool>,
}

impl ClipboardPrivacyFlags {
    /// `true` when the content must never be captured.
    pub fn is_blocked(self) -> bool {
        privacy_blocks_capture(
            self.excluded_from_monitoring,
            self.can_include_in_history,
            self.can_upload_to_cloud,
        )
    }
}

/// Pure privacy decision helper (unit-tested without a clipboard).
pub fn privacy_blocks_capture(
    excluded_from_monitoring: Option<bool>,
    can_include_in_history: Option<bool>,
    can_upload_to_cloud: Option<bool>,
) -> bool {
    if excluded_from_monitoring == Some(true) {
        return true;
    }
    if can_include_in_history == Some(false) {
        return true;
    }
    can_upload_to_cloud == Some(false)
}

/// Errors returned by the DIB parser (audit M-05).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DibError {
    /// Buffer smaller than `BITMAPINFOHEADER`.
    TooSmall,
    /// `biSize`, `biPlanes` or palette metadata are inconsistent.
    InvalidHeader,
    /// `biCompression` is neither `BI_RGB` nor `BI_BITFIELDS`.
    UnsupportedCompression,
    /// Unsupported bit depth for the given compression.
    UnsupportedBitDepth,
    /// Zero, negative or absurdly large dimensions.
    InvalidDimensions,
    /// Size arithmetic overflowed `usize`.
    SizeOverflow,
    /// Header/pixel data does not fit in the supplied buffer.
    Truncated,
    /// `GlobalLock` returned a null pointer.
    LockFailed,
}

impl std::fmt::Display for DibError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            DibError::TooSmall => "DIB buffer smaller than BITMAPINFOHEADER",
            DibError::InvalidHeader => "DIB header is inconsistent",
            DibError::UnsupportedCompression => "unsupported DIB compression",
            DibError::UnsupportedBitDepth => "unsupported DIB bit depth",
            DibError::InvalidDimensions => "invalid DIB dimensions",
            DibError::SizeOverflow => "DIB size arithmetic overflow",
            DibError::Truncated => "DIB pixel data is truncated",
            DibError::LockFailed => "GlobalLock failed",
        };
        f.write_str(text)
    }
}

impl std::error::Error for DibError {}

/// Decoded bitmap in top-down BGRA order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DibImage {
    pub width: i32,
    pub height: i32,
    pub bgra: Vec<u8>,
}

impl DibImage {
    pub fn stride(&self) -> usize {
        self.width.max(0) as usize * 4
    }
}

/// Clipboard payload kind produced by [`capture_clipboard`].
#[derive(Debug, Clone)]
pub enum ClipboardPayload {
    Text {
        text: String,
        is_code: bool,
        sha256: String,
    },
    Image {
        width: i32,
        height: i32,
        /// PNG bytes encoded in memory (no `%TEMP%` file).
        png: Vec<u8>,
        sha256: String,
    },
    Files {
        paths: Vec<String>,
        sha256: String,
    },
}

impl ClipboardPayload {
    /// Content fingerprint used for self-write suppression and deduplication.
    pub fn sha256(&self) -> &str {
        match self {
            ClipboardPayload::Text { sha256, .. }
            | ClipboardPayload::Image { sha256, .. }
            | ClipboardPayload::Files { sha256, .. } => sha256,
        }
    }
}

/// A captured clipboard payload together with its provenance.
#[derive(Debug, Clone)]
pub struct ClipboardCapture {
    pub payload: ClipboardPayload,
    pub source_app: String,
    pub source_process: String,
    pub source_exe_path: String,
    /// `false` when the foreground process could not be queried (e.g. elevated
    /// window); the caller must then treat the content as sensitive.
    pub source_process_known: bool,
    /// Set when the source is unknown and password-manager protection is on.
    pub force_mask: bool,
}

/// Extended capture result carrying optional rich format bytes and policy hints.
#[derive(Debug, Clone)]
pub struct RichClipboardCapture {
    pub capture: ClipboardCapture,
    pub rich_format: String,
    pub rich_content: String,
    pub skip_sensitive: bool,
}

// ---------------------------------------------------------------------------
// Clipboard guard (R-07)
// ---------------------------------------------------------------------------

struct SelfWrite {
    sha256: Option<String>,
    sequence: u32,
    expires: Instant,
}

/// Tracks pause state and expected self-writes for the clipboard monitor.
pub struct ClipboardGuard {
    paused: AtomicBool,
    expected: Mutex<Vec<SelfWrite>>,
}

impl Default for ClipboardGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl ClipboardGuard {
    /// Default fallback window for a self-write; the hash check is the primary
    /// signal, the timeout only prevents a stale entry from lingering.
    pub const DEFAULT_SELF_WRITE_TTL: Duration = Duration::from_millis(800);
    /// Maximum number of concurrent pending self-write expectations retained.
    const MAX_SELF_WRITES: usize = 8;

    pub fn new() -> Self {
        Self {
            paused: AtomicBool::new(false),
            expected: Mutex::new(Vec::new()),
        }
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::SeqCst);
    }

    pub fn pause(&self) {
        self.set_paused(true);
    }

    pub fn resume(&self) {
        self.set_paused(false);
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    fn push_expectation(&self, entry: SelfWrite) {
        let Ok(mut entries) = self.expected.lock() else {
            return;
        };
        let now = Instant::now();
        entries.retain(|item| now < item.expires);
        while entries.len() >= Self::MAX_SELF_WRITES {
            entries.remove(0);
        }
        entries.push(entry);
    }

    /// Records the expected hash of a write performed by ClipVertex itself and
    /// snapshots the clipboard sequence number. Call this *after* the write.
    pub fn expect_self_write(&self, sha256: &str) -> u32 {
        self.expect_self_write_for(sha256, Self::DEFAULT_SELF_WRITE_TTL)
    }

    pub fn expect_self_write_for(&self, sha256: &str, ttl: Duration) -> u32 {
        let sequence = clipboard_sequence_number();
        self.push_expectation(SelfWrite {
            sha256: Some(sha256.to_string()),
            sequence,
            expires: Instant::now() + ttl,
        });
        sequence
    }

    /// Records an expected self-write matched by clipboard sequence number
    /// within TTL (used for image writes where WIC re-encoding may alter bytes).
    pub fn expect_self_write_sequence(&self, seq: u32) {
        self.push_expectation(SelfWrite {
            sha256: None,
            sequence: seq,
            expires: Instant::now() + Self::DEFAULT_SELF_WRITE_TTL,
        });
    }

    /// Records an expected self-write with an explicit sequence number and hash.
    pub fn expect_self_write_with_sequence(&self, sha256: &str, seq: u32) {
        self.push_expectation(SelfWrite {
            sha256: Some(sha256.to_string()),
            sequence: seq,
            expires: Instant::now() + Self::DEFAULT_SELF_WRITE_TTL,
        });
    }

    /// Returns `true` (and consumes the matching expectation) when the
    /// observation matches our own write, otherwise `false`.
    pub fn consume_self_write(&self, sha256: &str, sequence: u32) -> bool {
        let Ok(mut entries) = self.expected.lock() else {
            return false;
        };
        let now = Instant::now();
        entries.retain(|entry| now < entry.expires);

        if let Some(index) = entries.iter().position(|entry| {
            entry.sha256.as_deref().is_some_and(|expected_hash| {
                is_self_write(entry.sequence, expected_hash, sequence, sha256)
            })
        }) {
            entries.remove(index);
            return true;
        }

        if let Some(index) = entries
            .iter()
            .position(|entry| entry.sha256.is_none() && entry.sequence == sequence)
        {
            entries.remove(index);
            return true;
        }

        false
    }

    /// `true` while any self-write expectation is still pending (used as a
    /// short fallback when the payload cannot be hashed).
    pub fn is_suppressed(&self) -> bool {
        let now = Instant::now();
        match self.expected.lock() {
            Ok(entries) => entries.iter().any(|entry| now < entry.expires),
            Err(_) => false,
        }
    }

    pub fn clear(&self) {
        if let Ok(mut entries) = self.expected.lock() {
            entries.clear();
        }
    }
}

/// Pure sequence + hash comparison used for self-write suppression.
pub fn is_self_write(
    recorded_sequence: u32,
    recorded_sha256: &str,
    observed_sequence: u32,
    observed_sha256: &str,
) -> bool {
    recorded_sequence == observed_sequence && recorded_sha256 == observed_sha256
}

/// Current clipboard sequence number; increments on every clipboard change.
pub fn clipboard_sequence_number() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

// ---------------------------------------------------------------------------
// Clipboard session / format helpers
// ---------------------------------------------------------------------------

/// Thread-local message-only owner window for `OpenClipboard` so multi-format
/// `EmptyClipboard` + `SetClipboardData` writes never hit
/// `ERROR_CLIPBOARD_NOT_OPEN (1418)` (unlike `OpenClipboard(NULL)`).
struct ClipboardOwnerWindow(HWND);

impl ClipboardOwnerWindow {
    fn create() -> Self {
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("ClipVertexClipboardOwner"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                None,
                None,
                None,
            )
            .unwrap_or_default()
        };
        Self(hwnd)
    }

    fn hwnd(&self) -> HWND {
        self.0
    }
}

impl Drop for ClipboardOwnerWindow {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }
}

thread_local! {
    static CLIPBOARD_OWNER: ClipboardOwnerWindow = ClipboardOwnerWindow::create();
}

/// Clipboard open/close RAII session.
struct ClipboardSession;

impl ClipboardSession {
    fn open() -> Option<Self> {
        let owner = CLIPBOARD_OWNER.with(ClipboardOwnerWindow::hwnd);
        for _ in 0..5 {
            if unsafe { OpenClipboard(owner) }.is_ok() {
                return Some(Self);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        None
    }
}

impl Drop for ClipboardSession {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

pub fn attach_clipboard_listener(hwnd: HWND) -> bool {
    unsafe { AddClipboardFormatListener(hwnd).is_ok() }
}

pub fn detach_clipboard_listener(hwnd: HWND) {
    unsafe {
        let _ = RemoveClipboardFormatListener(hwnd);
    }
}

fn register_format(name: &str) -> Option<u32> {
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let id = unsafe { RegisterClipboardFormatW(PCWSTR(wide.as_ptr())) };
    (id != 0).then_some(id)
}

fn cached_format(slot: &OnceLock<u32>, name: &str) -> Option<u32> {
    let id = *slot.get_or_init(|| register_format(name).unwrap_or(0));
    (id != 0).then_some(id)
}

/// Returns the cached clipboard format ID for `"HTML Format"`.
pub fn cf_html_format() -> Option<u32> {
    cached_format(&CF_HTML_FORMAT, FORMAT_HTML)
}

/// Returns the cached clipboard format ID for `"Rich Text Format"`.
pub fn cf_rtf_format() -> Option<u32> {
    cached_format(&CF_RTF_FORMAT, FORMAT_RTF)
}

/// Returns the cached clipboard format ID for `"PNG"`.
pub fn cf_png_format() -> Option<u32> {
    cached_format(&CF_PNG_FORMAT, FORMAT_PNG)
}

fn read_format_presence_flag(format: u32) -> Option<bool> {
    if unsafe { IsClipboardFormatAvailable(format) }.is_ok() {
        Some(true)
    } else {
        None
    }
}

fn read_privacy_flag(format: u32) -> Option<bool> {
    if !unsafe { IsClipboardFormatAvailable(format) }.is_ok() {
        return None;
    }
    let handle = unsafe { GetClipboardData(format) }.ok()?;
    let hmem = HGLOBAL(handle.0);
    if unsafe { windows::Win32::System::Memory::GlobalSize(hmem) } < size_of::<u32>() {
        return None;
    }
    let ptr = unsafe { windows::Win32::System::Memory::GlobalLock(hmem) } as *const u8;
    if ptr.is_null() {
        return None;
    }
    let mut raw = [0u8; 4];
    unsafe {
        std::ptr::copy_nonoverlapping(ptr, raw.as_mut_ptr(), 4);
        let _ = windows::Win32::System::Memory::GlobalUnlock(hmem);
    }
    Some(u32::from_le_bytes(raw) != 0)
}

/// Reads the three privacy formats. The clipboard must already be open.
fn read_privacy_flags_locked() -> ClipboardPrivacyFlags {
    ClipboardPrivacyFlags {
        excluded_from_monitoring: register_format(FORMAT_EXCLUDE_FROM_MONITORING)
            .and_then(read_format_presence_flag),
        can_include_in_history: register_format(FORMAT_CAN_INCLUDE_IN_HISTORY)
            .and_then(read_privacy_flag),
        can_upload_to_cloud: register_format(FORMAT_CAN_UPLOAD_TO_CLOUD)
            .and_then(read_privacy_flag),
    }
}

/// Reads the Windows clipboard privacy flags (opens the clipboard itself).
pub fn clipboard_privacy_flags() -> ClipboardPrivacyFlags {
    let Some(_session) = ClipboardSession::open() else {
        return ClipboardPrivacyFlags::default();
    };
    read_privacy_flags_locked()
}

/// `true` when the current clipboard content must not be recorded.
pub fn clipboard_content_is_private() -> bool {
    clipboard_privacy_flags().is_blocked()
}

pub fn clear_system_clipboard() -> bool {
    let Some(_session) = ClipboardSession::open() else {
        return false;
    };
    unsafe { EmptyClipboard() }.is_ok()
}

// ---------------------------------------------------------------------------
// Text
// ---------------------------------------------------------------------------

/// Computes the effective maximum UTF-16 byte length allowed for `CF_UNICODETEXT`.
/// `max_text_mb == 0` still enforces the hard [`MAX_CLIPBOARD_TEXT_BYTES`] ceiling.
pub fn effective_max_text_bytes(max_text_mb: u32) -> usize {
    if max_text_mb == 0 {
        MAX_CLIPBOARD_TEXT_BYTES
    } else {
        let configured = (max_text_mb as usize).saturating_mul(1024 * 1024);
        MAX_CLIPBOARD_TEXT_BYTES.min(configured)
    }
}

/// Pure bounds check for `CF_UNICODETEXT` HGLOBAL byte size with an explicit limit.
pub fn is_valid_clipboard_text_byte_len_with_limit(byte_len: usize, max_bytes: usize) -> bool {
    let cap = max_bytes.min(MAX_CLIPBOARD_TEXT_BYTES);
    (2..=cap).contains(&byte_len)
}

/// Pure bounds check for `CF_UNICODETEXT` HGLOBAL byte size (SEC-09).
pub fn is_valid_clipboard_text_byte_len(byte_len: usize) -> bool {
    is_valid_clipboard_text_byte_len_with_limit(byte_len, MAX_CLIPBOARD_TEXT_BYTES)
}

/// Returns `true` when `max_image_mb > 0` and the PNG payload exceeds `max_image_mb` MiB.
pub fn exceeds_max_image_bytes(png_len: usize, max_image_mb: u32) -> bool {
    if max_image_mb == 0 {
        return false;
    }
    let limit = (max_image_mb as usize).saturating_mul(1024 * 1024);
    png_len > limit
}

/// Reads raw `CF_UNICODETEXT` UTF-16 code units. The clipboard must already be open.
unsafe fn read_raw_unicode_text_locked(max_bytes: usize) -> Option<Vec<u16>> {
    let handle = GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?;
    let hmem = HGLOBAL(handle.0);
    let size = windows::Win32::System::Memory::GlobalSize(hmem);
    if !is_valid_clipboard_text_byte_len_with_limit(size, max_bytes) {
        return None;
    }
    let ptr = windows::Win32::System::Memory::GlobalLock(hmem) as *const u16;
    if ptr.is_null() {
        return None;
    }
    let data = std::slice::from_raw_parts(ptr, size / 2).to_vec();
    let _ = windows::Win32::System::Memory::GlobalUnlock(hmem);
    Some(data)
}

fn decode_unicode_text(units: &[u16]) -> String {
    let len = units.iter().position(|&c| c == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..len])
}

pub fn get_clipboard_text() -> Option<String> {
    let raw = {
        let _session = ClipboardSession::open()?;
        if !unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32) }.is_ok() {
            return None;
        }
        unsafe { read_raw_unicode_text_locked(MAX_CLIPBOARD_TEXT_BYTES)? }
    };
    Some(decode_unicode_text(&raw))
}

fn alloc_unicode_text_hglobal(text: &str) -> Option<HGlobalGuard> {
    let utf16: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    let bytes = utf16.len().checked_mul(2)?;
    let mut buffer = HGlobalGuard::alloc(bytes)?;
    let copied = buffer.with_locked_bytes(|dst| {
        for (index, unit) in utf16.iter().enumerate() {
            dst[index * 2..index * 2 + 2].copy_from_slice(&unit.to_le_bytes());
        }
    });
    copied.map(|()| buffer)
}

pub fn set_clipboard_text(text: &str) -> bool {
    let Some(buffer) = alloc_unicode_text_hglobal(text) else {
        return false;
    };
    let Some(_session) = ClipboardSession::open() else {
        return false;
    };
    let _ = unsafe { EmptyClipboard() };
    if unsafe { SetClipboardData(CF_UNICODETEXT.0 as u32, HANDLE(buffer.as_raw().0)) }.is_ok() {
        let _ = buffer.into_raw();
        true
    } else {
        false
    }
}

// ---------------------------------------------------------------------------
// Rich text (CF_HTML / RTF)
// ---------------------------------------------------------------------------

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn parse_cf_html_header_offsets(bytes: &[u8]) -> (Option<usize>, Option<usize>) {
    let mut start_fragment = None;
    let mut end_fragment = None;
    for raw_line in bytes.split(|&b| b == b'\n') {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        if line.is_empty() || line.starts_with(b"<") {
            break;
        }
        let Ok(text) = std::str::from_utf8(line) else {
            break;
        };
        let Some((key, value)) = text.split_once(':') else {
            break;
        };
        let key = key.trim();
        let value = value.trim();
        if key.eq_ignore_ascii_case("StartFragment") {
            start_fragment = value.parse::<usize>().ok();
        } else if key.eq_ignore_ascii_case("EndFragment") {
            end_fragment = value.parse::<usize>().ok();
        }
    }
    (start_fragment, end_fragment)
}

/// Parses the HTML fragment from Windows `CF_HTML` bytes.
///
/// Uses `StartFragment:` / `EndFragment:` byte offsets from the header with
/// strict bounds and UTF-8 checks, falling back to `<!--StartFragment-->` /
/// `<!--EndFragment-->` markers when offsets are absent or invalid.
pub fn extract_html_fragment(cf_html_bytes: &[u8]) -> Option<String> {
    let mut bytes = cf_html_bytes;
    while let Some(0) = bytes.last() {
        bytes = &bytes[..bytes.len() - 1];
    }
    if bytes.is_empty() {
        return None;
    }

    let (start_opt, end_opt) = parse_cf_html_header_offsets(bytes);
    if let (Some(start), Some(end)) = (start_opt, end_opt) {
        if start < end && end <= bytes.len() {
            if let Ok(fragment) = std::str::from_utf8(&bytes[start..end]) {
                return Some(fragment.to_string());
            }
        }
    }

    const START_MARKER: &[u8] = b"<!--StartFragment-->";
    const END_MARKER: &[u8] = b"<!--EndFragment-->";
    let start_pos = find_subslice(bytes, START_MARKER)?;
    let content_start = start_pos.checked_add(START_MARKER.len())?;
    let rel_end = find_subslice(&bytes[content_start..], END_MARKER)?;
    let content_end = content_start.checked_add(rel_end)?;
    if content_start >= content_end {
        return None;
    }
    std::str::from_utf8(&bytes[content_start..content_end])
        .ok()
        .map(str::to_string)
}

/// Wraps an HTML fragment in a standard Windows `CF_HTML` (`Version:0.9`)
/// UTF-8 payload with fixed 10-digit decimal byte offsets and a trailing NUL.
pub fn build_cf_html_bytes(fragment: &str) -> Vec<u8> {
    const PREFIX: &str = "<html><body><!--StartFragment-->";
    const SUFFIX: &str = "<!--EndFragment--></body></html>";
    const HEADER_TEMPLATE: &str = "Version:0.9\r\n\
StartHTML:0000000000\r\n\
EndHTML:0000000000\r\n\
StartFragment:0000000000\r\n\
EndFragment:0000000000\r\n";

    let start_html = HEADER_TEMPLATE.len();
    let start_fragment = start_html + PREFIX.len();
    let end_fragment = start_fragment + fragment.len();
    let end_html = end_fragment + SUFFIX.len();

    let header = format!(
        "Version:0.9\r\n\
StartHTML:{start_html:010}\r\n\
EndHTML:{end_html:010}\r\n\
StartFragment:{start_fragment:010}\r\n\
EndFragment:{end_fragment:010}\r\n"
    );

    let mut out = Vec::with_capacity(end_html + 1);
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(PREFIX.as_bytes());
    out.extend_from_slice(fragment.as_bytes());
    out.extend_from_slice(SUFFIX.as_bytes());
    out.push(0);
    out
}

/// Writes `CF_UNICODETEXT` together with an optional rich format
/// (`"HTML Format"` or `"Rich Text Format"`) in a single clipboard session.
///
/// When `rich_content` is empty or `rich_format` is unrecognized, only
/// `CF_UNICODETEXT` is written.
pub fn set_clipboard_rich_text(plain: &str, rich_format: &str, rich_content: &str) -> bool {
    let Some(plain_buffer) = alloc_unicode_text_hglobal(plain) else {
        return false;
    };

    let rich_entry = if !rich_content.is_empty() {
        match rich_format.trim().to_ascii_lowercase().as_str() {
            "html" | "html format" => cf_html_format().and_then(|fmt| {
                let bytes = build_cf_html_bytes(rich_content);
                HGlobalGuard::from_bytes(&bytes).map(|buf| (fmt, buf))
            }),
            "rtf" | "rich text format" => cf_rtf_format().and_then(|fmt| {
                let mut bytes = rich_content.as_bytes().to_vec();
                if !bytes.ends_with(&[0]) {
                    bytes.push(0);
                }
                HGlobalGuard::from_bytes(&bytes).map(|buf| (fmt, buf))
            }),
            _ => None,
        }
    } else {
        None
    };

    let Some(_session) = ClipboardSession::open() else {
        return false;
    };
    let _ = unsafe { EmptyClipboard() };
    let plain_ok =
        unsafe { SetClipboardData(CF_UNICODETEXT.0 as u32, HANDLE(plain_buffer.as_raw().0)) }
            .is_ok();
    if !plain_ok {
        return false;
    }
    let _ = plain_buffer.into_raw();

    if let Some((fmt, rich_buffer)) = rich_entry {
        if unsafe { SetClipboardData(fmt, HANDLE(rich_buffer.as_raw().0)) }.is_ok() {
            let _ = rich_buffer.into_raw();
        }
    }

    true
}

// ---------------------------------------------------------------------------
// File drop
// ---------------------------------------------------------------------------

unsafe fn read_hdrop_locked() -> Vec<String> {
    let mut paths = Vec::new();
    let Ok(handle) = GetClipboardData(CF_HDROP.0 as u32) else {
        return paths;
    };
    let hdrop = HDROP(handle.0);
    let count = DragQueryFileW(hdrop, 0xFFFF_FFFF, None);
    for index in 0..count {
        let len = DragQueryFileW(hdrop, index, None) as usize;
        if len == 0 {
            continue;
        }
        let mut buffer = vec![0u16; len + 1];
        DragQueryFileW(hdrop, index, Some(&mut buffer));
        paths.push(String::from_utf16_lossy(&buffer[..len]));
    }
    paths
}

/// Builds the `DROPFILES` payload for a list of paths.
pub fn build_hdrop_bytes(paths: &[String]) -> Option<Vec<u8>> {
    if paths.is_empty() {
        return None;
    }
    let mut wide: Vec<u16> = Vec::new();
    for path in paths {
        wide.extend(path.encode_utf16());
        wide.push(0);
    }
    wide.push(0);

    let wide_bytes = wide.len().checked_mul(2)?;
    let total = size_of::<DROPFILES>().checked_add(wide_bytes)?;
    let mut buffer = vec![0u8; total];

    let dropfiles = DROPFILES {
        pFiles: size_of::<DROPFILES>() as u32,
        pt: Default::default(),
        fNC: BOOL(0),
        fWide: BOOL(1),
    };
    let header = unsafe {
        std::slice::from_raw_parts(
            (&dropfiles as *const DROPFILES).cast::<u8>(),
            size_of::<DROPFILES>(),
        )
    };
    buffer[..size_of::<DROPFILES>()].copy_from_slice(header);
    for (index, unit) in wide.iter().enumerate() {
        let offset = size_of::<DROPFILES>() + index * 2;
        buffer[offset..offset + 2].copy_from_slice(&unit.to_le_bytes());
    }
    Some(buffer)
}

pub fn set_clipboard_file_drop(paths: &[String]) -> bool {
    let Some(bytes) = build_hdrop_bytes(paths) else {
        return false;
    };
    let Some(buffer) = HGlobalGuard::from_bytes(&bytes) else {
        return false;
    };
    let Some(_session) = ClipboardSession::open() else {
        return false;
    };
    let _ = unsafe { EmptyClipboard() };
    if unsafe { SetClipboardData(CF_HDROP.0 as u32, HANDLE(buffer.as_raw().0)) }.is_ok() {
        let _ = buffer.into_raw();
        true
    } else {
        false
    }
}

// ---------------------------------------------------------------------------
// DIB parsing (M-05)
// ---------------------------------------------------------------------------

fn read_u16_le(data: &[u8], offset: usize) -> Result<u16, DibError> {
    let bytes = data.get(offset..offset + 2).ok_or(DibError::Truncated)?;
    Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn read_u32_le(data: &[u8], offset: usize) -> Result<u32, DibError> {
    let bytes = data.get(offset..offset + 4).ok_or(DibError::Truncated)?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn read_i32_le(data: &[u8], offset: usize) -> Result<i32, DibError> {
    Ok(read_u32_le(data, offset)? as i32)
}

fn channel_scale(value: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let bits = mask.count_ones();
    let max = if bits >= 32 {
        u32::MAX
    } else {
        (1u32 << bits) - 1
    };
    if max == 0 {
        return 0;
    }
    let component = (value & mask) >> shift;
    ((component as u64 * 255 + (max as u64 / 2)) / max as u64) as u8
}

/// Parses a `CF_DIB` / `CF_DIBV5` payload into a top-down BGRA buffer.
///
/// This function never panics: every offset and size is validated, and only
/// `BI_RGB` (8/16/24/32 bpp) and `BI_BITFIELDS` (16/32 bpp, including the
/// `BITMAPV4/V5HEADER` in-header masks) are accepted.
pub fn parse_dib_bytes(data: &[u8]) -> Result<DibImage, DibError> {
    if data.len() < size_of::<windows::Win32::Graphics::Gdi::BITMAPINFOHEADER>() {
        return Err(DibError::TooSmall);
    }
    let header_size = read_u32_le(data, 0)? as usize;
    if header_size < size_of::<windows::Win32::Graphics::Gdi::BITMAPINFOHEADER>() {
        return Err(DibError::InvalidHeader);
    }
    if header_size > data.len() {
        return Err(DibError::Truncated);
    }

    let width = read_i32_le(data, 4)?;
    let height_raw = read_i32_le(data, 8)?;
    let planes = read_u16_le(data, 12)?;
    let bit_count = read_u16_le(data, 14)?;
    let compression = read_u32_le(data, 16)?;
    let colors_used = read_u32_le(data, 32)?;

    if width <= 0 || width > MAX_DIB_DIMENSION {
        return Err(DibError::InvalidDimensions);
    }
    // `unsigned_abs` maps `i32::MIN` to 2^31 without panicking, which then
    // fails the dimension limit below.
    let height = height_raw.unsigned_abs();
    if height == 0 || height > MAX_DIB_DIMENSION as u32 {
        return Err(DibError::InvalidDimensions);
    }
    if planes != 1 {
        return Err(DibError::InvalidHeader);
    }

    let valid_depth = match compression {
        BI_RGB => matches!(bit_count, 8 | 16 | 24 | 32),
        BI_BITFIELDS => matches!(bit_count, 16 | 32),
        _ => return Err(DibError::UnsupportedCompression),
    };
    if !valid_depth {
        return Err(DibError::UnsupportedBitDepth);
    }

    let mut pixel_offset = header_size;
    let mut red_mask = 0u32;
    let mut green_mask = 0u32;
    let mut blue_mask = 0u32;
    let mut alpha_mask = 0u32;

    if compression == BI_BITFIELDS {
        if header_size >= 52 {
            // BITMAPV2INFOHEADER (52) and later carry the masks inside the
            // header; only V4/V5 (>= 56 bytes so far) add an alpha mask.
            red_mask = read_u32_le(data, 40)?;
            green_mask = read_u32_le(data, 44)?;
            blue_mask = read_u32_le(data, 48)?;
            if header_size >= 56 {
                alpha_mask = read_u32_le(data, 52)?;
            }
        } else {
            let masks_end = header_size.checked_add(12).ok_or(DibError::SizeOverflow)?;
            if masks_end > data.len() {
                return Err(DibError::Truncated);
            }
            red_mask = read_u32_le(data, header_size)?;
            green_mask = read_u32_le(data, header_size + 4)?;
            blue_mask = read_u32_le(data, header_size + 8)?;
            pixel_offset = masks_end;
        }
    } else if bit_count == 16 {
        // `BI_RGB` at 16 bpp means X1R5G5B5.
        red_mask = 0x7C00;
        green_mask = 0x03E0;
        blue_mask = 0x001F;
    }

    let mut palette: Vec<[u8; 3]> = Vec::new();
    if bit_count <= 8 {
        let entries = if colors_used == 0 {
            1usize << bit_count
        } else {
            colors_used as usize
        };
        if entries == 0 || entries > 256 {
            return Err(DibError::InvalidHeader);
        }
        let palette_bytes = entries.checked_mul(4).ok_or(DibError::SizeOverflow)?;
        let palette_end = pixel_offset
            .checked_add(palette_bytes)
            .ok_or(DibError::SizeOverflow)?;
        if palette_end > data.len() {
            return Err(DibError::Truncated);
        }
        palette.reserve(entries);
        for index in 0..entries {
            let base = pixel_offset + index * 4;
            palette.push([data[base + 2], data[base + 1], data[base]]);
        }
        pixel_offset = palette_end;
    } else if colors_used > 0 {
        let palette_bytes = (colors_used as usize)
            .checked_mul(4)
            .ok_or(DibError::SizeOverflow)?;
        let palette_end = pixel_offset
            .checked_add(palette_bytes)
            .ok_or(DibError::SizeOverflow)?;
        if palette_end > data.len() {
            return Err(DibError::Truncated);
        }
        pixel_offset = palette_end;
    }

    let width_usize = width as usize;
    let height_usize = height as usize;
    let bpp = bit_count as usize;
    let row_bits = width_usize.checked_mul(bpp).ok_or(DibError::SizeOverflow)?;
    let stride = row_bits.checked_add(31).ok_or(DibError::SizeOverflow)? / 32 * 4;
    let pixel_bytes = stride
        .checked_mul(height_usize)
        .ok_or(DibError::SizeOverflow)?;
    let pixel_end = pixel_offset
        .checked_add(pixel_bytes)
        .ok_or(DibError::SizeOverflow)?;
    if pixel_end > data.len() {
        return Err(DibError::Truncated);
    }

    let output_len = width_usize
        .checked_mul(height_usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or(DibError::SizeOverflow)?;
    let mut bgra = vec![0u8; output_len];

    let bottom_up = height_raw > 0;
    let source = &data[pixel_offset..pixel_end];
    let row_bytes = width_usize * 4;

    for row in 0..height_usize {
        let source_row = if bottom_up {
            height_usize - 1 - row
        } else {
            row
        };
        let src = &source[source_row * stride..source_row * stride + stride];
        let dst = &mut bgra[row * row_bytes..(row + 1) * row_bytes];

        match bit_count {
            32 => {
                for (pixel_index, chunk) in
                    src.as_chunks::<4>().0.iter().take(width_usize).enumerate()
                {
                    let target = pixel_index * 4;
                    if compression == BI_BITFIELDS {
                        let value = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                        dst[target] = channel_scale(value, blue_mask);
                        dst[target + 1] = channel_scale(value, green_mask);
                        dst[target + 2] = channel_scale(value, red_mask);
                        dst[target + 3] = if alpha_mask != 0 {
                            channel_scale(value, alpha_mask)
                        } else {
                            255
                        };
                    } else {
                        dst[target] = chunk[0];
                        dst[target + 1] = chunk[1];
                        dst[target + 2] = chunk[2];
                        dst[target + 3] = chunk[3];
                    }
                }
            }
            24 => {
                for (pixel_index, chunk) in
                    src.as_chunks::<3>().0.iter().take(width_usize).enumerate()
                {
                    let target = pixel_index * 4;
                    dst[target] = chunk[0];
                    dst[target + 1] = chunk[1];
                    dst[target + 2] = chunk[2];
                    dst[target + 3] = 255;
                }
            }
            16 => {
                for (pixel_index, chunk) in
                    src.as_chunks::<2>().0.iter().take(width_usize).enumerate()
                {
                    let value = u16::from_le_bytes([chunk[0], chunk[1]]) as u32;
                    let target = pixel_index * 4;
                    dst[target] = channel_scale(value, blue_mask);
                    dst[target + 1] = channel_scale(value, green_mask);
                    dst[target + 2] = channel_scale(value, red_mask);
                    dst[target + 3] = if alpha_mask != 0 {
                        channel_scale(value, alpha_mask)
                    } else {
                        255
                    };
                }
            }
            8 => {
                for (pixel_index, index) in src.iter().take(width_usize).enumerate() {
                    let target = pixel_index * 4;
                    let [r, g, b] = palette.get(*index as usize).copied().unwrap_or([0, 0, 0]);
                    dst[target] = b;
                    dst[target + 1] = g;
                    dst[target + 2] = r;
                    dst[target + 3] = 255;
                }
            }
            _ => return Err(DibError::UnsupportedBitDepth),
        }
    }

    Ok(DibImage {
        width,
        height: height as i32,
        bgra,
    })
}

/// Replaces an all-zero alpha channel with opaque alpha (GDI/WeChat/QQ screen
/// captures store 32bpp DIBs with a zeroed alpha byte).
pub fn fix_dib_zero_alpha(bgra: &mut [u8]) {
    if bgra.len() < 4 {
        return;
    }
    let has_opaque = bgra.as_chunks::<4>().0.iter().any(|pixel| pixel[3] > 0);
    if !has_opaque {
        for pixel in bgra.as_chunks_mut::<4>().0.iter_mut() {
            pixel[3] = 255;
        }
    }
}

/// Copies raw bytes for a registered clipboard format from the open clipboard,
/// rejecting payloads outside `min_len..=max_len` before allocating.
unsafe fn extract_raw_format_bytes_bounded_locked(
    format: u32,
    min_len: usize,
    max_len: usize,
) -> Option<Vec<u8>> {
    let handle = GetClipboardData(format).ok()?;
    let hmem = HGLOBAL(handle.0);
    let size = windows::Win32::System::Memory::GlobalSize(hmem);
    if size < min_len || size > max_len {
        return None;
    }
    let ptr = windows::Win32::System::Memory::GlobalLock(hmem) as *const u8;
    if ptr.is_null() {
        return None;
    }
    let data = std::slice::from_raw_parts(ptr, size).to_vec();
    let _ = windows::Win32::System::Memory::GlobalUnlock(hmem);
    Some(data)
}

/// Walks PNG chunk framing and returns the logical byte length ending at
/// `IEND`, tolerating trailing heap padding added by `GlobalSize`.
fn png_logical_len(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < PNG_MAGIC.len() || bytes[..PNG_MAGIC.len()] != PNG_MAGIC {
        return None;
    }
    let mut offset = PNG_MAGIC.len();
    let mut saw_ihdr = false;
    while let Some(header_end) = offset.checked_add(8) {
        if header_end > bytes.len() {
            return None;
        }
        let chunk_len = u32::from_be_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]) as usize;
        let chunk_type = &bytes[offset + 4..offset + 8];
        if !saw_ihdr {
            if chunk_type != b"IHDR" || chunk_len != 13 {
                return None;
            }
            saw_ihdr = true;
        }
        let chunk_end = header_end.checked_add(chunk_len)?.checked_add(4)?;
        if chunk_end > bytes.len() {
            return None;
        }
        if chunk_type == b"IEND" {
            return (chunk_len == 0).then_some(chunk_end);
        }
        offset = chunk_end;
    }
    None
}

/// Validates PNG magic, chunk framing and WIC dimensions without re-encoding
/// pixels (preserving the original alpha channel and metadata).
pub fn validate_png_dimensions(png_bytes: &[u8]) -> Option<(u32, u32)> {
    let logical_len = png_logical_len(png_bytes)?;
    let _com = ComGuard::mta();
    unsafe {
        let hglobal = HGlobalGuard::from_bytes(&png_bytes[..logical_len])?;
        let stream = CreateStreamOnHGlobal(hglobal.as_raw(), BOOL(1)).ok()?;
        let _ = hglobal.into_raw();
        let wic: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_ALL).ok()?;
        let decoder = wic
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnLoad)
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let (mut width, mut height) = (0u32, 0u32);
        frame.GetSize(&mut width, &mut height).ok()?;
        if width == 0
            || height == 0
            || width > MAX_DIB_DIMENSION as u32
            || height > MAX_DIB_DIMENSION as u32
        {
            return None;
        }
        Some((width, height))
    }
}

/// Copies the raw `CF_DIBV5`/`CF_DIB` bytes out of the open clipboard.
unsafe fn extract_raw_dib_bytes_locked() -> Result<Vec<u8>, DibError> {
    let handle = GetClipboardData(CF_DIBV5.0 as u32)
        .or_else(|_| GetClipboardData(CF_DIB.0 as u32))
        .map_err(|_| DibError::Truncated)?;
    let hmem = HGLOBAL(handle.0);
    let size = windows::Win32::System::Memory::GlobalSize(hmem);
    if size < size_of::<windows::Win32::Graphics::Gdi::BITMAPINFOHEADER>() {
        return Err(DibError::TooSmall);
    }
    let ptr = windows::Win32::System::Memory::GlobalLock(hmem) as *const u8;
    if ptr.is_null() {
        return Err(DibError::LockFailed);
    }
    let data = std::slice::from_raw_parts(ptr, size).to_vec();
    let _ = windows::Win32::System::Memory::GlobalUnlock(hmem);
    Ok(data)
}

/// Reads the clipboard bitmap, opening the clipboard for the call.
pub fn clipboard_dib() -> Result<DibImage, DibError> {
    let session = ClipboardSession::open().ok_or(DibError::LockFailed)?;
    let raw = unsafe { extract_raw_dib_bytes_locked() };
    drop(session);
    parse_dib_bytes(&raw?)
}

// ---------------------------------------------------------------------------
// DIB writer / WIC PNG codec (S-04)
// ---------------------------------------------------------------------------

/// Serialises a top-down BGRA bitmap as a bottom-up 32bpp `CF_DIB` payload.
pub fn build_dib_bytes(width: i32, height: i32, bgra: &[u8]) -> Option<Vec<u8>> {
    if width <= 0 || height <= 0 {
        return None;
    }
    let width_usize = width as usize;
    let height_usize = height as usize;
    let stride = width_usize.checked_mul(4)?;
    let pixel_bytes = stride.checked_mul(height_usize)?;
    if bgra.len() != pixel_bytes {
        return None;
    }
    let header_size = size_of::<windows::Win32::Graphics::Gdi::BITMAPINFOHEADER>();
    let total = header_size.checked_add(pixel_bytes)?;
    let mut buffer = vec![0u8; total];

    write_u32_le(&mut buffer, 0, header_size as u32);
    write_u32_le(&mut buffer, 4, width as u32);
    write_u32_le(&mut buffer, 8, height as u32);
    buffer[12..14].copy_from_slice(&1u16.to_le_bytes());
    buffer[14..16].copy_from_slice(&32u16.to_le_bytes());
    write_u32_le(&mut buffer, 16, BI_RGB);
    write_u32_le(&mut buffer, 20, pixel_bytes as u32);

    for row in 0..height_usize {
        let source_row = height_usize - 1 - row;
        let source = &bgra[source_row * stride..(source_row + 1) * stride];
        let target = header_size + row * stride;
        buffer[target..target + stride].copy_from_slice(source);
    }
    Some(buffer)
}

fn write_u32_le(buffer: &mut [u8], offset: usize, value: u32) {
    buffer[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn bgra_size(width: u32, height: u32) -> Option<usize> {
    let pixels = (width as usize).checked_mul(height as usize)?;
    pixels.checked_mul(4)
}

/// Encodes BGRA pixels to PNG using WIC on an in-memory `IStream`.
///
/// No temporary file is created, so nothing can leak into `%TEMP%` even if the
/// process crashes mid-encode (audit S-04).
pub fn encode_bgra_to_png(width: u32, height: u32, bgra: &[u8]) -> Option<Vec<u8>> {
    if width == 0 || height == 0 {
        return None;
    }
    if bgra.len() != bgra_size(width, height)? {
        return None;
    }
    let stride = width.checked_mul(4)?;

    // WIC needs an apartment; tolerate callers that already own one.
    let _com = ComGuard::mta();
    unsafe {
        let stream = CreateStreamOnHGlobal(HGLOBAL::default(), BOOL(1)).ok()?;
        let wic: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_ALL).ok()?;
        {
            let encoder = wic
                .CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())
                .ok()?;
            encoder.Initialize(&stream, WICBitmapEncoderNoCache).ok()?;
            let mut frame = None;
            let mut properties = None;
            encoder.CreateNewFrame(&mut frame, &mut properties).ok()?;
            let frame = frame?;
            frame.Initialize(None).ok()?;
            frame.SetSize(width, height).ok()?;
            let mut pixel_format = GUID_WICPixelFormat32bppBGRA;
            frame.SetPixelFormat(&mut pixel_format).ok()?;
            frame.WritePixels(height, stride, bgra).ok()?;
            frame.Commit().ok()?;
            encoder.Commit().ok()?;
        }

        stream.Seek(0, STREAM_SEEK_SET, None).ok()?;
        let mut stat = STATSTG::default();
        stream.Stat(&mut stat, STATFLAG_NONAME).ok()?;
        let len = usize::try_from(stat.cbSize).ok()?;
        let read_len = u32::try_from(len).ok()?;
        if len == 0 {
            return None;
        }
        let mut buffer = vec![0u8; len];
        let mut read = 0u32;
        if stream
            .Read(buffer.as_mut_ptr().cast(), read_len, Some(&mut read))
            .is_err()
        {
            return None;
        }
        buffer.truncate(read as usize);
        Some(buffer)
    }
}

/// Decodes PNG/JPEG/GIF/BMP bytes from memory into BGRA (used by tests and by
/// clipboard paste of stored images).
pub fn decode_image_bytes_to_bgra(bytes: &[u8]) -> Option<DibImage> {
    if bytes.is_empty() {
        return None;
    }
    let _com = ComGuard::mta();
    unsafe {
        let hglobal = HGlobalGuard::from_bytes(bytes)?;
        let stream = CreateStreamOnHGlobal(hglobal.as_raw(), BOOL(1)).ok()?;
        let _ = hglobal.into_raw();
        let wic: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_ALL).ok()?;
        let decoder = wic
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnLoad)
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let (mut width, mut height) = (0u32, 0u32);
        frame.GetSize(&mut width, &mut height).ok()?;
        if width == 0
            || height == 0
            || width > MAX_DIB_DIMENSION as u32
            || height > MAX_DIB_DIMENSION as u32
        {
            return None;
        }
        let stride = width.checked_mul(4)?;
        let buffer_len = (stride as usize).checked_mul(height as usize)?;
        let converter = wic.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat32bppBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;
        let bitmap = wic
            .CreateBitmapFromSource(&converter, WICBitmapCacheOnLoad)
            .ok()?;
        let mut buffer = vec![0u8; buffer_len];
        bitmap
            .CopyPixels(std::ptr::null(), stride, &mut buffer)
            .ok()?;
        Some(DibImage {
            width: i32::try_from(width).ok()?,
            height: i32::try_from(height).ok()?,
            bgra: buffer,
        })
    }
}

/// Decodes an on-disk image file into BGRA.
pub fn decode_image_file_bgra(path: &Path) -> Option<DibImage> {
    if !path.is_file() {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    decode_image_bytes_to_bgra(&bytes)
}

/// Reads an on-disk image file and returns standard PNG bytes, re-encoding
/// non-PNG images (e.g. JPEG/WEBP/GIF synced over LAN) via WIC.
pub fn convert_image_file_to_png_bytes(path: &Path) -> Option<Vec<u8>> {
    if !path.is_file() {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.starts_with(&PNG_MAGIC) {
        return Some(bytes);
    }
    let image = decode_image_bytes_to_bgra(&bytes)?;
    let w = u32::try_from(image.width).ok()?;
    let h = u32::try_from(image.height).ok()?;
    encode_bgra_to_png(w, h, &image.bgra)
}

/// Replaces the clipboard with a 32bpp `CF_DIB` built from BGRA pixels.
pub fn set_clipboard_bgra_image(width: i32, height: i32, bgra: &[u8]) -> Option<(i32, i32)> {
    let dib = build_dib_bytes(width, height, bgra)?;
    let buffer = HGlobalGuard::from_bytes(&dib)?;
    let _session = ClipboardSession::open()?;
    let _ = unsafe { EmptyClipboard() };
    if unsafe { SetClipboardData(CF_DIB.0 as u32, HANDLE(buffer.as_raw().0)) }.is_err() {
        return None;
    }
    let _ = buffer.into_raw();
    Some((width, height))
}

/// Puts a stored PNG/JPG file on the clipboard as `CF_DIB`.
pub fn set_clipboard_image_file(path: &Path) -> Option<(i32, i32)> {
    let image = decode_image_file_bgra(path)?;
    set_clipboard_bgra_image(image.width, image.height, &image.bgra)
}

/// Puts in-memory image bytes (PNG/JPEG/...) on the clipboard as `CF_DIB`.
pub fn set_clipboard_image_bytes(bytes: &[u8]) -> Option<(i32, i32)> {
    let image = decode_image_bytes_to_bgra(bytes)?;
    set_clipboard_bgra_image(image.width, image.height, &image.bgra)
}

// ---------------------------------------------------------------------------
// Capture
// ---------------------------------------------------------------------------

const PASSWORD_MANAGERS: &[&str] = &[
    "1password",
    "1password-browser",
    "bitwarden",
    "keepass",
    "keepass2",
    "keepassxc",
    "lastpass",
    "dashlane",
    "enpass",
    "roboform",
    "nordpass",
    "protonpass",
    "proton pass",
];

/// Matches a process name against the built-in password-manager list and the
/// user configured blacklist (`AppSettings::custom_privacy_blacklist`).
pub fn is_process_blacklisted(process_name: &str, settings: &AppSettings) -> bool {
    let mut lower = process_name.trim().to_ascii_lowercase();
    if let Some(stripped) = lower.strip_suffix(".exe") {
        lower = stripped.to_string();
    }
    if lower.is_empty() {
        return false;
    }
    if settings.ignore_password_managers && PASSWORD_MANAGERS.iter().any(|entry| *entry == lower) {
        return true;
    }
    for token in settings
        .custom_privacy_blacklist
        .split([',', ';', '，', '；', '\r', '\n'])
    {
        let mut candidate = token.trim().to_ascii_lowercase();
        if let Some(stripped) = candidate.strip_suffix(".exe") {
            candidate = stripped.to_string();
        }
        if !candidate.is_empty() && candidate == lower {
            return true;
        }
    }
    false
}

/// Pure gate deciding whether clipboard capture must be blocked given
/// foreground and clipboard-owner blacklist results (SEC-07).
pub fn should_block_capture_by_processes(fg_blacklisted: bool, owner_blacklisted: bool) -> bool {
    fg_blacklisted || owner_blacklisted
}

/// Pure helper combining foreground and clipboard-owner process-known flags (SEC-07).
pub fn effective_process_known(fg_known: bool, owner_known: Option<bool>) -> bool {
    fg_known && owner_known.unwrap_or(true)
}

/// Normalises vertical-tab line breaks (`\u{000B}`) emitted by rich editors
/// into standard CRLF sequences so captured and self-written text hashes match.
pub fn normalize_clipboard_text(raw: &str) -> String {
    if raw.contains('\u{000B}') {
        raw.replace("\r\u{000B}", "\r\n")
            .replace('\u{000B}', "\r\n")
    } else {
        raw.to_string()
    }
}

/// Drops the placeholder text that rich editors put on the clipboard for
/// embedded images/files so the real bitmap/file is captured instead.
fn filter_text_candidate(raw: &str, source_process: &str, has_bitmap: bool) -> Option<String> {
    if raw.trim().is_empty() {
        return None;
    }
    let visible = raw.replace(['\u{FFFC}', '\u{200B}'], "").trim().to_string();
    if visible.is_empty() {
        return None;
    }

    let text = normalize_clipboard_text(raw);

    let lower = visible.to_ascii_lowercase();
    if (lower.starts_with("images\\") || lower.starts_with("images/")) && lower.ends_with(".png") {
        return None;
    }
    if source_process.eq_ignore_ascii_case("ClipVertex") && lower.starts_with("images") {
        return None;
    }

    if has_bitmap {
        if lower == "[图片]" || lower == "[image]" {
            return None;
        }
        if !visible.contains('\n')
            && (visible.starts_with("\\\\") || visible.get(1..3) == Some(":\\"))
            && [".png", ".jpg", ".jpeg", ".gif", ".bmp", ".webp", ".ico"]
                .iter()
                .any(|extension| lower.ends_with(extension))
        {
            return None;
        }
    }

    Some(text)
}

enum RawRichData {
    Html(Vec<u8>),
    Rtf(Vec<u8>),
}

enum RawClipboardData {
    Text {
        raw_utf16: Vec<u16>,
        rich: Option<RawRichData>,
    },
    TextOrImage {
        raw_utf16: Vec<u16>,
        rich: Option<RawRichData>,
        png: Option<Vec<u8>>,
        dib: Option<Vec<u8>>,
    },
    Image {
        png: Option<Vec<u8>>,
        dib: Option<Vec<u8>>,
    },
    Files(Vec<String>),
}

fn parse_raw_rich_data(raw: Option<RawRichData>) -> (String, String) {
    match raw {
        Some(RawRichData::Html(bytes)) => {
            if let Some(fragment) = extract_html_fragment(&bytes) {
                if !fragment.trim().is_empty() && fragment.len() <= MAX_CLIPBOARD_RICH_BYTES {
                    return ("html".to_string(), fragment);
                }
            }
            (String::new(), String::new())
        }
        Some(RawRichData::Rtf(mut bytes)) => {
            // `GlobalSize` may include uninitialized non-zero slack bytes after the
            // first NUL terminator of an RTF payload.
            if let Some(nul_pos) = bytes.iter().position(|&b| b == 0) {
                bytes.truncate(nul_pos);
            }
            if bytes.len() <= MAX_CLIPBOARD_RICH_BYTES && bytes.starts_with(b"{\\rtf") {
                if let Ok(rtf) = String::from_utf8(bytes) {
                    return ("rtf".to_string(), rtf);
                }
            }
            (String::new(), String::new())
        }
        None => (String::new(), String::new()),
    }
}

/// Captures the current clipboard honouring privacy formats, the pause state,
/// the process blacklist and the self-write guard.
///
/// The `OpenClipboard` lock is held only long enough to copy raw buffers;
/// text decoding, PNG validation, DIB-to-PNG encoding, SHA-256 and code
/// detection all run after the clipboard is closed.
pub fn capture_clipboard(
    settings: &AppSettings,
    guard: &ClipboardGuard,
) -> Option<ClipboardCapture> {
    capture_clipboard_with_policy(settings, guard, None).map(|rich| rich.capture)
}

/// Policy-aware variant of [`capture_clipboard`] that also enforces per-app
/// [`AppPolicyCache`] flags, captures optional `"HTML Format"` / `"Rich Text Format"`
/// payloads (up to [`MAX_CLIPBOARD_RICH_BYTES`]), and applies `max_text_mb` /
/// `max_image_mb` capture limits.
pub fn capture_clipboard_with_policy(
    settings: &AppSettings,
    guard: &ClipboardGuard,
    policy_cache: Option<&AppPolicyCache>,
) -> Option<RichClipboardCapture> {
    if guard.is_paused() {
        return None;
    }

    let source = get_foreground_app_info();
    let fg_blocked = is_process_blacklisted(&source.process_name, settings)
        || policy_cache.is_some_and(|cache| cache.blocks_capture(&source.process_name));
    if should_block_capture_by_processes(fg_blocked, false) {
        return None;
    }

    let owner_hwnd = unsafe { GetClipboardOwner().unwrap_or_default() };
    let owner_info = if !owner_hwnd.0.is_null() {
        Some(get_window_app_info(owner_hwnd))
    } else {
        None
    };
    let owner_blocked = owner_info.as_ref().is_some_and(|owner| {
        is_process_blacklisted(&owner.process_name, settings)
            || policy_cache.is_some_and(|cache| cache.blocks_capture(&owner.process_name))
    });
    if should_block_capture_by_processes(fg_blocked, owner_blocked) {
        return None;
    }

    let copy_plain = policy_cache.is_some_and(|cache| {
        cache.copy_plain(&source.process_name)
            || owner_info
                .as_ref()
                .is_some_and(|owner| cache.copy_plain(&owner.process_name))
    });
    let skip_sensitive = policy_cache.is_some_and(|cache| {
        cache.skip_sensitive(&source.process_name)
            || owner_info
                .as_ref()
                .is_some_and(|owner| cache.skip_sensitive(&owner.process_name))
    });
    let max_text_bytes = effective_max_text_bytes(settings.max_text_mb);
    let max_image_bytes = if settings.max_image_mb == 0 {
        usize::MAX
    } else {
        (settings.max_image_mb as usize).saturating_mul(1024 * 1024)
    };

    let (raw_data, sequence) = {
        let session = ClipboardSession::open()?;

        // S-05: refuse to record anything the OS/password manager marked private.
        if read_privacy_flags_locked().is_blocked() {
            return None;
        }

        let raw_data =
            unsafe { read_raw_payload_locked(max_text_bytes, max_image_bytes, !copy_plain) }?;
        let sequence = clipboard_sequence_number();
        drop(session);
        (raw_data, sequence)
    };

    let (payload, raw_rich) = match raw_data {
        RawClipboardData::Text { raw_utf16, rich } => {
            let raw = decode_unicode_text(&raw_utf16);
            let text = filter_text_candidate(&raw, &source.process_name, false)?;
            (text_payload(text), rich)
        }
        RawClipboardData::TextOrImage {
            raw_utf16,
            rich,
            png,
            dib,
        } => {
            let raw = decode_unicode_text(&raw_utf16);
            if let Some(text) = filter_text_candidate(&raw, &source.process_name, true) {
                (text_payload(text), rich)
            } else {
                (image_payload_from_raw(png, dib)?, None)
            }
        }
        RawClipboardData::Image { png, dib } => (image_payload_from_raw(png, dib)?, None),
        RawClipboardData::Files(paths) => {
            let content = paths.join("\r\n");
            (
                ClipboardPayload::Files {
                    sha256: sha256_hex(content.as_bytes()),
                    paths,
                },
                None,
            )
        }
    };

    if let ClipboardPayload::Image { png, .. } = &payload {
        if exceeds_max_image_bytes(png.len(), settings.max_image_mb) {
            return None;
        }
    }

    if guard.consume_self_write(payload.sha256(), sequence) {
        return None;
    }

    let (rich_format, rich_content) = parse_raw_rich_data(raw_rich);
    let process_known = effective_process_known(
        source.process_known,
        owner_info.as_ref().map(|owner| owner.process_known),
    );
    Some(RichClipboardCapture {
        capture: ClipboardCapture {
            payload,
            source_app: source.title,
            source_process: source.process_name,
            source_exe_path: source.exe_path,
            source_process_known: process_known,
            force_mask: !process_known && settings.ignore_password_managers,
        },
        rich_format,
        rich_content,
        skip_sensitive,
    })
}

unsafe fn read_raw_rich_locked(max_bytes: usize) -> Option<RawRichData> {
    if let Some(fmt) = cf_html_format().filter(|&fmt| IsClipboardFormatAvailable(fmt).is_ok()) {
        if let Some(bytes) = extract_raw_format_bytes_bounded_locked(fmt, 1, max_bytes) {
            return Some(RawRichData::Html(bytes));
        }
    }
    if let Some(fmt) = cf_rtf_format().filter(|&fmt| IsClipboardFormatAvailable(fmt).is_ok()) {
        if let Some(bytes) = extract_raw_format_bytes_bounded_locked(fmt, 5, max_bytes) {
            return Some(RawRichData::Rtf(bytes));
        }
    }
    None
}

unsafe fn extract_raw_image_bytes_locked(
    png_format: Option<u32>,
    has_dib: bool,
    max_image_bytes: usize,
) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
    let png = png_format
        .and_then(|fmt| extract_raw_format_bytes_bounded_locked(fmt, 24, max_image_bytes));
    let dib = if has_dib {
        extract_raw_dib_bytes_locked().ok()
    } else {
        None
    };
    (png, dib)
}

unsafe fn read_raw_payload_locked(
    max_text_bytes: usize,
    max_image_bytes: usize,
    capture_rich: bool,
) -> Option<RawClipboardData> {
    let has_text = IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_ok();
    let png_format = cf_png_format().filter(|&fmt| IsClipboardFormatAvailable(fmt).is_ok());
    let has_dib = IsClipboardFormatAvailable(CF_DIBV5.0 as u32).is_ok()
        || IsClipboardFormatAvailable(CF_DIB.0 as u32).is_ok();
    let has_image = png_format.is_some() || has_dib;
    let has_files = IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_ok();

    if has_text && !has_files {
        if let Some(raw_utf16) = read_raw_unicode_text_locked(max_text_bytes) {
            let rich = if capture_rich {
                read_raw_rich_locked(MAX_CLIPBOARD_RICH_BYTES)
            } else {
                None
            };
            if !has_image {
                return Some(RawClipboardData::Text { raw_utf16, rich });
            }
            let (png, dib) = extract_raw_image_bytes_locked(png_format, has_dib, max_image_bytes);
            return Some(RawClipboardData::TextOrImage {
                raw_utf16,
                rich,
                png,
                dib,
            });
        }
        if has_image {
            let (png, dib) = extract_raw_image_bytes_locked(png_format, has_dib, max_image_bytes);
            return (png.is_some() || dib.is_some())
                .then_some(RawClipboardData::Image { png, dib });
        }
        return None;
    }

    if has_image {
        let (png, dib) = extract_raw_image_bytes_locked(png_format, has_dib, max_image_bytes);
        return (png.is_some() || dib.is_some()).then_some(RawClipboardData::Image { png, dib });
    }

    if has_files {
        let paths = read_hdrop_locked();
        if paths.is_empty() {
            return None;
        }
        return Some(RawClipboardData::Files(paths));
    }

    if has_text {
        let raw_utf16 = read_raw_unicode_text_locked(max_text_bytes)?;
        let rich = if capture_rich {
            read_raw_rich_locked(MAX_CLIPBOARD_RICH_BYTES)
        } else {
            None
        };
        return Some(RawClipboardData::Text { raw_utf16, rich });
    }

    None
}

fn text_payload(text: String) -> ClipboardPayload {
    let is_code = detect_is_code(&text);
    ClipboardPayload::Text {
        sha256: sha256_hex(text.as_bytes()),
        text,
        is_code,
    }
}

fn image_payload_from_png(mut png_bytes: Vec<u8>) -> Option<ClipboardPayload> {
    let logical_len = png_logical_len(&png_bytes)?;
    let (width, height) = validate_png_dimensions(&png_bytes[..logical_len])?;
    png_bytes.truncate(logical_len);
    Some(ClipboardPayload::Image {
        width: i32::try_from(width).ok()?,
        height: i32::try_from(height).ok()?,
        sha256: sha256_hex(&png_bytes),
        png: png_bytes,
    })
}

fn image_payload_from_raw(png: Option<Vec<u8>>, dib: Option<Vec<u8>>) -> Option<ClipboardPayload> {
    if let Some(png_bytes) = png {
        if let Some(payload) = image_payload_from_png(png_bytes) {
            return Some(payload);
        }
    }
    let dib_bytes = dib?;
    image_payload_from_dib(&dib_bytes).ok()
}

fn image_payload_from_dib(dib_bytes: &[u8]) -> Result<ClipboardPayload, DibError> {
    let mut image = parse_dib_bytes(dib_bytes)?;
    fix_dib_zero_alpha(&mut image.bgra);
    let png = encode_bgra_to_png(image.width as u32, image.height as u32, &image.bgra)
        .ok_or(DibError::Truncated)?;
    Ok(ClipboardPayload::Image {
        width: image.width,
        height: image.height,
        sha256: sha256_hex(&png),
        png,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(width: i32, height: i32, bpp: u16, compression: u32) -> Vec<u8> {
        let mut data = vec![0u8; 40];
        data[0..4].copy_from_slice(&40u32.to_le_bytes());
        data[4..8].copy_from_slice(&(width as u32).to_le_bytes());
        data[8..12].copy_from_slice(&(height as u32).to_le_bytes());
        data[12..14].copy_from_slice(&1u16.to_le_bytes());
        data[14..16].copy_from_slice(&bpp.to_le_bytes());
        data[16..20].copy_from_slice(&compression.to_le_bytes());
        data
    }

    #[test]
    fn dib_rejects_tiny_buffer() {
        assert_eq!(parse_dib_bytes(&[]), Err(DibError::TooSmall));
        assert_eq!(parse_dib_bytes(&[0u8; 8]), Err(DibError::TooSmall));
    }

    #[test]
    fn dib_rejects_small_header_size() {
        let mut data = header(2, 2, 32, BI_RGB);
        data[0..4].copy_from_slice(&16u32.to_le_bytes());
        assert_eq!(parse_dib_bytes(&data), Err(DibError::InvalidHeader));
    }

    #[test]
    fn dib_rejects_i32_min_height_without_panic() {
        let mut data = header(2, i32::MIN, 32, BI_RGB);
        data.extend(std::iter::repeat_n(0u8, 64));
        assert_eq!(parse_dib_bytes(&data), Err(DibError::InvalidDimensions));
    }

    #[test]
    fn dib_rejects_oversized_dimensions() {
        let data = header(MAX_DIB_DIMENSION + 1, 2, 32, BI_RGB);
        assert_eq!(parse_dib_bytes(&data), Err(DibError::InvalidDimensions));
    }

    #[test]
    fn dib_rejects_unsupported_compression_and_depth() {
        let mut jpeg = header(2, 2, 32, 4);
        jpeg.extend(std::iter::repeat_n(0u8, 32));
        assert_eq!(
            parse_dib_bytes(&jpeg),
            Err(DibError::UnsupportedCompression)
        );

        let mut eight_bit_rle = header(2, 2, 8, 1);
        eight_bit_rle.extend(std::iter::repeat_n(0u8, 32));
        assert_eq!(
            parse_dib_bytes(&eight_bit_rle),
            Err(DibError::UnsupportedCompression)
        );

        let mut bitfields_24 = header(2, 2, 24, BI_BITFIELDS);
        bitfields_24.extend(std::iter::repeat_n(0u8, 32));
        assert_eq!(
            parse_dib_bytes(&bitfields_24),
            Err(DibError::UnsupportedBitDepth)
        );
    }

    #[test]
    fn dib_extreme_dimensions_fail_before_allocating() {
        // 16384 x 16384 would be a 1 GiB buffer; the size check must reject it
        // while the data is still only 40 bytes.
        let data = header(MAX_DIB_DIMENSION, MAX_DIB_DIMENSION, 32, BI_RGB);
        assert_eq!(parse_dib_bytes(&data), Err(DibError::Truncated));
    }

    #[test]
    fn dib_rejects_truncated_pixels() {
        let mut data = header(4, 4, 32, BI_RGB);
        data.extend(std::iter::repeat_n(0u8, 16)); // needs 64
        assert_eq!(parse_dib_bytes(&data), Err(DibError::Truncated));
    }

    #[test]
    fn dib_parses_bottom_up_32bpp_and_flips() {
        // 2x2, bottom-up: first row in memory is the bottom row.
        let mut data = header(2, 2, 32, BI_RGB);
        data.extend_from_slice(&[
            1, 2, 3, 4, 5, 6, 7, 8, // bottom row
            9, 10, 11, 12, 13, 14, 15, 16, // top row
        ]);
        let image = parse_dib_bytes(&data).expect("parse");
        assert_eq!(image.width, 2);
        assert_eq!(image.height, 2);
        assert_eq!(&image.bgra[0..4], &[9, 10, 11, 12]);
        assert_eq!(&image.bgra[4..8], &[13, 14, 15, 16]);
        assert_eq!(&image.bgra[8..12], &[1, 2, 3, 4]);
    }

    #[test]
    fn dib_honours_stride_padding_for_24bpp() {
        // 1x2 24bpp: each row is padded from 3 to 4 bytes.
        let mut data = header(1, 2, 24, BI_RGB);
        data.extend_from_slice(&[10, 20, 30, 0, 40, 50, 60, 0]);
        let image = parse_dib_bytes(&data).expect("parse");
        assert_eq!(image.bgra.len(), 8);
        assert_eq!(&image.bgra[0..4], &[40, 50, 60, 255]);
        assert_eq!(&image.bgra[4..8], &[10, 20, 30, 255]);
    }

    #[test]
    fn dib_parses_bitfields_16bpp_rgb555() {
        let mut data = header(1, 1, 16, BI_BITFIELDS);
        data.extend_from_slice(&0x7C00u32.to_le_bytes());
        data.extend_from_slice(&0x03E0u32.to_le_bytes());
        data.extend_from_slice(&0x001Fu32.to_le_bytes());
        // One 16bpp pixel plus stride padding to 4 bytes.
        data.extend_from_slice(&0x7FFFu16.to_le_bytes()); // white
        data.extend_from_slice(&[0u8, 0u8]);
        let image = parse_dib_bytes(&data).expect("parse");
        assert_eq!(&image.bgra[..4], &[255, 255, 255, 255]);
    }

    #[test]
    fn dib_parses_v5_header_masks() {
        // 124-byte BITMAPV5HEADER with BI_BITFIELDS and an alpha mask.
        let mut data = header(1, 1, 32, BI_BITFIELDS);
        data.resize(124, 0);
        data[0..4].copy_from_slice(&124u32.to_le_bytes());
        data[40..44].copy_from_slice(&0x00FF_0000u32.to_le_bytes());
        data[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes());
        data[48..52].copy_from_slice(&0x0000_00FFu32.to_le_bytes());
        data[52..56].copy_from_slice(&0xFF00_0000u32.to_le_bytes());
        data.extend_from_slice(&[0x10, 0x20, 0x30, 0x40]); // B,G,R,A
        let image = parse_dib_bytes(&data).expect("parse");
        assert_eq!(&image.bgra[..4], &[0x10, 0x20, 0x30, 0x40]);
    }

    #[test]
    fn dib_parses_8bpp_palette() {
        // 2x1, palette entry 0 = red, entry 1 = green (stored B,G,R,0).
        let mut data = header(2, 1, 8, BI_RGB);
        // Only two palette entries are present.
        data[32..36].copy_from_slice(&2u32.to_le_bytes());
        data.extend_from_slice(&[0, 0, 255, 0, 0, 255, 0, 0]);
        let row = [0u8, 1, 2, 3]; // stride padded to 4
        data.extend_from_slice(&row);
        let image = parse_dib_bytes(&data).expect("parse");
        assert_eq!(&image.bgra[0..4], &[0, 0, 255, 255]);
        assert_eq!(&image.bgra[4..8], &[0, 255, 0, 255]);
    }

    #[test]
    fn build_dib_roundtrips_through_parser() {
        let width = 3;
        let height = 2;
        let bgra: Vec<u8> = (0..24).collect();
        let dib = build_dib_bytes(width, height, &bgra).expect("build");
        let parsed = parse_dib_bytes(&dib).expect("parse");
        assert_eq!(parsed.width, width);
        assert_eq!(parsed.height, height);
        assert_eq!(parsed.bgra, bgra);
    }

    #[test]
    fn fix_zero_alpha_only_when_fully_transparent() {
        let mut all_zero = vec![1, 2, 3, 0, 4, 5, 6, 0];
        fix_dib_zero_alpha(&mut all_zero);
        assert_eq!(all_zero[3], 255);
        assert_eq!(all_zero[7], 255);

        let mut partial = vec![1, 2, 3, 0, 4, 5, 6, 128];
        fix_dib_zero_alpha(&mut partial);
        assert_eq!(partial[3], 0);
        assert_eq!(partial[7], 128);
    }

    #[test]
    fn privacy_matrix() {
        assert!(privacy_blocks_capture(Some(true), None, None));
        assert!(privacy_blocks_capture(None, Some(false), None));
        assert!(privacy_blocks_capture(None, None, Some(false)));
        assert!(!privacy_blocks_capture(None, None, None));
        assert!(!privacy_blocks_capture(Some(false), Some(true), Some(true)));
    }

    #[test]
    fn self_write_matching_requires_sequence_and_hash() {
        assert!(is_self_write(7, "abc", 7, "abc"));
        assert!(!is_self_write(7, "abc", 8, "abc"));
        assert!(!is_self_write(7, "abc", 7, "abd"));
    }

    #[test]
    fn clipboard_guard_consumes_matching_write() {
        let guard = ClipboardGuard::new();
        let sequence = guard.expect_self_write("hash-1");
        assert!(guard.is_suppressed());
        assert!(guard.consume_self_write("hash-1", sequence));
        assert!(!guard.is_suppressed());
        assert!(!guard.consume_self_write("hash-1", sequence));
    }

    #[test]
    fn clipboard_guard_retains_ring_of_eight_writes() {
        let guard = ClipboardGuard::new();
        for index in 0..10u32 {
            guard.expect_self_write_with_sequence(&format!("hash-{index}"), 100 + index);
        }
        // Oldest two (0 and 1) were evicted; 2..10 remain.
        assert!(!guard.consume_self_write("hash-0", 100));
        assert!(!guard.consume_self_write("hash-1", 101));
        for index in 2..10u32 {
            assert!(guard.consume_self_write(&format!("hash-{index}"), 100 + index));
        }
        assert!(!guard.is_suppressed());
    }

    #[test]
    fn clipboard_guard_sequence_only_matches_any_hash_while_hash_entry_stays_strict() {
        let guard = ClipboardGuard::new();
        guard.expect_self_write_sequence(42);
        assert!(guard.consume_self_write("reencoded-png-sha", 42));
        assert!(!guard.consume_self_write("reencoded-png-sha", 42));

        guard.expect_self_write_with_sequence("expected-sha", 55);
        assert!(!guard.consume_self_write("different-sha", 55));
        assert!(!guard.consume_self_write("expected-sha", 56));
        assert!(guard.consume_self_write("expected-sha", 55));
    }

    #[test]
    fn normalize_clipboard_text_converts_vertical_tabs_to_crlf() {
        assert_eq!(normalize_clipboard_text("a\u{000B}b"), "a\r\nb");
        assert_eq!(normalize_clipboard_text("a\r\u{000B}b"), "a\r\nb");
        assert_eq!(normalize_clipboard_text("plain"), "plain");
    }

    #[test]
    fn clipboard_guard_pause_roundtrip() {
        let guard = ClipboardGuard::new();
        assert!(!guard.is_paused());
        guard.pause();
        assert!(guard.is_paused());
        guard.resume();
        assert!(!guard.is_paused());
    }

    #[test]
    fn hdrop_payload_ends_with_double_nul() {
        let paths = vec!["C:\\a\\one.txt".to_string(), "C:\\b\\two.png".to_string()];
        let bytes = build_hdrop_bytes(&paths).expect("build hdrop");
        let wide_len = (bytes.len() - size_of::<DROPFILES>()) / 2;
        let mut wide = Vec::with_capacity(wide_len);
        for index in 0..wide_len {
            let base = size_of::<DROPFILES>() + index * 2;
            wide.push(u16::from_le_bytes([bytes[base], bytes[base + 1]]));
        }
        assert_eq!(wide[wide.len() - 1], 0);
        assert_eq!(wide[wide.len() - 2], 0);
        assert!(bytes.len() > size_of::<DROPFILES>());
    }

    #[test]
    fn blacklist_matches_expanded_password_managers_and_strips_exe() {
        let mut settings = AppSettings {
            ignore_password_managers: true,
            custom_privacy_blacklist: "MyVault.exe, secret-cli".to_string(),
            ..Default::default()
        };

        for name in [
            "1password",
            "1Password-Browser.exe",
            "keepass2",
            "KeePass2.exe",
            "protonpass",
            "ProtonPass.exe",
            "Proton Pass",
            "MyVault.exe",
            "myvault",
            "secret-cli.exe",
        ] {
            assert!(
                is_process_blacklisted(name, &settings),
                "expected {name} to be blacklisted"
            );
        }

        assert!(!is_process_blacklisted("notepad.exe", &settings));
        assert!(!is_process_blacklisted("   ", &settings));

        settings.ignore_password_managers = false;
        assert!(!is_process_blacklisted("protonpass", &settings));
        assert!(is_process_blacklisted("myvault", &settings));
    }

    #[test]
    fn dual_process_gate_and_effective_known_matrix() {
        assert!(!should_block_capture_by_processes(false, false));
        assert!(should_block_capture_by_processes(true, false));
        assert!(should_block_capture_by_processes(false, true));
        assert!(should_block_capture_by_processes(true, true));

        assert!(effective_process_known(true, None));
        assert!(effective_process_known(true, Some(true)));
        assert!(!effective_process_known(true, Some(false)));
        assert!(!effective_process_known(false, None));
        assert!(!effective_process_known(false, Some(true)));
        assert!(!effective_process_known(false, Some(false)));
    }

    #[test]
    fn clipboard_text_byte_limit_bounds() {
        assert!(!is_valid_clipboard_text_byte_len(0));
        assert!(!is_valid_clipboard_text_byte_len(1));
        assert!(is_valid_clipboard_text_byte_len(2));
        assert!(is_valid_clipboard_text_byte_len(MAX_CLIPBOARD_TEXT_BYTES));
        assert!(!is_valid_clipboard_text_byte_len(
            MAX_CLIPBOARD_TEXT_BYTES + 2
        ));
    }

    #[test]
    fn clipboard_owner_window_is_created() {
        let hwnd = CLIPBOARD_OWNER.with(ClipboardOwnerWindow::hwnd);
        assert!(!hwnd.0.is_null(), "message-only clipboard owner must exist");
    }

    #[test]
    fn size_limits_enforce_text_ceiling_and_image_cap() {
        assert_eq!(effective_max_text_bytes(0), MAX_CLIPBOARD_TEXT_BYTES);
        assert_eq!(effective_max_text_bytes(2), 2 * 1024 * 1024);
        assert_eq!(effective_max_text_bytes(64), MAX_CLIPBOARD_TEXT_BYTES);

        assert!(is_valid_clipboard_text_byte_len_with_limit(
            1024,
            2 * 1024 * 1024
        ));
        assert!(!is_valid_clipboard_text_byte_len_with_limit(
            3 * 1024 * 1024,
            2 * 1024 * 1024
        ));
        assert!(!is_valid_clipboard_text_byte_len_with_limit(
            MAX_CLIPBOARD_TEXT_BYTES + 2,
            usize::MAX
        ));

        assert!(!exceeds_max_image_bytes(100 * 1024 * 1024, 0));
        assert!(!exceeds_max_image_bytes(2 * 1024 * 1024, 2));
        assert!(exceeds_max_image_bytes(2 * 1024 * 1024 + 1, 2));
    }

    #[test]
    fn parse_raw_rich_data_extracts_html_and_validates_rtf_header() {
        let html_bytes = build_cf_html_bytes("<b>Hello</b>");
        let (fmt, content) = parse_raw_rich_data(Some(RawRichData::Html(html_bytes)));
        assert_eq!(fmt, "html");
        assert_eq!(content, "<b>Hello</b>");

        let (fmt, content) =
            parse_raw_rich_data(Some(RawRichData::Rtf(b"{\\rtf1\\ansi hi}\0".to_vec())));
        assert_eq!(fmt, "rtf");
        assert_eq!(content, r"{\rtf1\ansi hi}");

        let (fmt, content) = parse_raw_rich_data(Some(RawRichData::Rtf(
            b"{\\rtf1\\ansi hi}\0\xFF\xFE\x80".to_vec(),
        )));
        assert_eq!(fmt, "rtf");
        assert_eq!(content, r"{\rtf1\ansi hi}");

        let (fmt, content) = parse_raw_rich_data(Some(RawRichData::Rtf(b"not rtf".to_vec())));
        assert!(fmt.is_empty());
        assert!(content.is_empty());

        let (fmt, content) = parse_raw_rich_data(None);
        assert!(fmt.is_empty());
        assert!(content.is_empty());
    }
}
