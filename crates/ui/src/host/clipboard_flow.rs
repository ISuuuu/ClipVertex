//! Clipboard capture flow (Wave 2-B).
//!
//! Audit items addressed here:
//! - **S-05** the three Windows privacy clipboard formats are honoured by
//!   `win::clipboard::capture_clipboard` before anything is recorded;
//! - **R-07** self-writes are suppressed by `GetClipboardSequenceNumber()` plus
//!   the content SHA-256, not by a blind timeout window;
//! - **R-11** the expensive part (database insert, OCR) is handed to the bounded
//!   [`WorkerPool`]; the UI thread only reads the clipboard and writes the PNG
//!   file, because the frozen `ClipboardCapturePayload` carries no pixel buffer.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use domain::app_policy::AppPolicyCache;
use domain::models::{sha256_hex, AppSettings, ItemType};
use win::clipboard::{
    capture_clipboard_with_policy, clipboard_sequence_number, privacy_blocks_capture,
    set_clipboard_text, ClipboardCapture, ClipboardGuard, ClipboardPayload, ClipboardPrivacyFlags,
    RichClipboardCapture,
};
use win::paste::{record_foreground_window, simulate_ctrl_v};
use win::window_fx::bring_window_to_front;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::IsWindow;

use crate::host::types::{ClipboardCapturePayload, WorkerRequest};
use crate::host::workers::WorkerPool;

/// Delay before the synthetic `Ctrl+V` so the target window is foreground again.
const PASTE_DELAY: Duration = Duration::from_millis(65);

/// Owns the clipboard monitor state: guard, settings snapshot, image root.
pub struct ClipboardFlow {
    guard: ClipboardGuard,
    settings: AppSettings,
    policy_cache: Option<Arc<AppPolicyCache>>,
    image_root: Option<PathBuf>,
    next_request_id: u64,
    last_sequence: u32,
    paste_target: Option<HWND>,
}

impl std::fmt::Debug for ClipboardFlow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClipboardFlow")
            .field("paused", &self.guard.is_paused())
            .field("image_root", &self.image_root)
            .field("paste_target", &self.paste_target)
            .finish_non_exhaustive()
    }
}

impl Default for ClipboardFlow {
    fn default() -> Self {
        Self::new()
    }
}

impl ClipboardFlow {
    pub fn new() -> Self {
        Self {
            guard: ClipboardGuard::new(),
            settings: AppSettings::default(),
            policy_cache: None,
            image_root: None,
            next_request_id: 1,
            last_sequence: 0,
            paste_target: None,
        }
    }

    /// Attaches the shared per-app policy cache queried on every capture.
    pub fn set_policy_cache(&mut self, cache: Option<Arc<AppPolicyCache>>) {
        self.policy_cache = cache;
    }

    /// Refreshes the settings snapshot used for the privacy blacklist and the
    /// storage fallback. Call it from `apply_settings_change`.
    pub fn set_settings(&mut self, settings: AppSettings) {
        self.settings = settings;
    }

    pub fn settings(&self) -> &AppSettings {
        &self.settings
    }

    /// Absolute `.../images` directory that receives captured PNG files.
    pub fn set_image_root(&mut self, image_root: impl Into<PathBuf>) {
        self.image_root = Some(image_root.into());
    }

    /// Shared guard so the host's own copy/paste helpers use the same
    /// self-write suppression as the clipboard monitor.
    pub fn guard(&self) -> &ClipboardGuard {
        &self.guard
    }

    pub fn guard_mut(&mut self) -> &mut ClipboardGuard {
        &mut self.guard
    }

    /// Window that receives the synthetic `Ctrl+V` for [`Self::paste_plain`].
    pub fn set_paste_target(&mut self, target: HWND) {
        self.paste_target = Some(target);
    }

    pub fn set_paused(&self, paused: bool) {
        self.guard.set_paused(paused);
    }

    pub fn is_paused(&self) -> bool {
        self.guard.is_paused()
    }

    /// Snapshots the current clipboard sequence number to suppress duplicate capture.
    pub fn sync_clipboard_sequence(&mut self) {
        self.last_sequence = clipboard_sequence_number();
    }

    /// Called from `WM_CLIPBOARDUPDATE`; must filter privacy formats and
    /// suppress self-write loops before queueing a persistence job.
    pub fn on_clipboard_update(&mut self, pool: &WorkerPool) {
        if self.guard.is_paused() {
            return;
        }
        let sequence = clipboard_sequence_number();
        // The same clipboard revision must not be captured twice (our own write
        // already bumped the sequence while we were on the stack).
        if sequence != 0 && sequence == self.last_sequence {
            return;
        }
        self.last_sequence = sequence;
        if let Some(payload) = self.poll_and_capture() {
            pool.submit(WorkerRequest::PersistClipboard {
                payload: Box::new(payload),
            });
        }
    }

    /// Reads the clipboard once and builds an owned payload for the worker.
    /// Returns `None` for a paused monitor, a privacy-blocked payload, a
    /// blacklisted source process or a self-write loop.
    pub fn poll_and_capture(&mut self) -> Option<ClipboardCapturePayload> {
        if self.guard.is_paused() {
            return None;
        }
        let capture = capture_clipboard_with_policy(
            &self.settings,
            &self.guard,
            self.policy_cache.as_deref(),
        )?;
        self.sync_clipboard_sequence();
        self.build_payload(capture)
    }

    fn build_payload(
        &mut self,
        rich_capture: RichClipboardCapture,
    ) -> Option<ClipboardCapturePayload> {
        let skip_sensitive = rich_capture.skip_sensitive;
        let rich_format = rich_capture.rich_format;
        let rich_content = rich_capture.rich_content;
        let capture: ClipboardCapture = rich_capture.capture;
        let request_id = self.next_request_id;
        let from_private_source = capture.force_mask || !capture.source_process_known;

        let (item_type, content, image_path, sha256, char_count, out_rich_fmt, out_rich_content) =
            match capture.payload {
                ClipboardPayload::Text {
                    text,
                    is_code,
                    sha256,
                } => {
                    // R-03 / R-01b: In global or per-app Skip mode, drop high-confidence
                    // credentials (plain text or rich markup such as URL userinfo in href)
                    // before persisting to SQLite or broadcasting over LAN.
                    if (self.settings.skips_sensitive() || skip_sensitive)
                        && (domain::sensitive::inspect_and_mask(&text)
                            .is_high_confidence_credential
                            || (!rich_content.is_empty()
                                && domain::sensitive::inspect_and_mask(&rich_content)
                                    .is_high_confidence_credential))
                    {
                        return None;
                    }
                    let item_type = if is_code {
                        ItemType::Code
                    } else {
                        ItemType::Text
                    };
                    let char_count = text.chars().count() as i64;
                    (
                        item_type,
                        text,
                        None,
                        sha256,
                        char_count,
                        rich_format,
                        rich_content,
                    )
                }
                ClipboardPayload::Image { png, sha256, .. } => {
                    // S-05 / SEC-01: 未知或提权来源截图严禁提前明文落盘（防止图片在 worker 丢弃前写入 images/）
                    if from_private_source {
                        return None;
                    }
                    let (relative, full) = self.persist_png(&png, &sha256)?;
                    (
                        ItemType::Image,
                        relative,
                        Some(full),
                        sha256,
                        png.len() as i64,
                        String::new(),
                        String::new(),
                    )
                }
                ClipboardPayload::Files { paths, sha256 } => {
                    let content = paths.join("\r\n");
                    let char_count = content.chars().count() as i64;
                    (
                        ItemType::File,
                        content,
                        None,
                        sha256,
                        char_count,
                        String::new(),
                        String::new(),
                    )
                }
            };

        self.next_request_id = self.next_request_id.wrapping_add(1);
        Some(ClipboardCapturePayload {
            request_id,
            item_type,
            content,
            image_path,
            source_app: capture.source_app,
            source_process: capture.source_process,
            source_exe_path: capture.source_exe_path,
            sha256,
            char_count,
            captured_at: domain::models::now_iso_string(),
            from_private_source,
            rich_format: out_rich_fmt,
            rich_content: out_rich_content,
        })
    }

    /// Writes `<images>/<sha>.png` if needed and returns `(content, full_path)`.
    fn persist_png(&self, png: &[u8], sha256: &str) -> Option<(String, PathBuf)> {
        let image_root = self.resolved_image_root()?;
        std::fs::create_dir_all(&image_root).ok()?;
        let file_name = format!("{sha256}.png");
        let full_path = image_root.join(&file_name);
        if !full_path.is_file() {
            std::fs::write(&full_path, png).ok()?;
        }
        Some((format!("images/{file_name}"), full_path))
    }

    fn resolved_image_root(&self) -> Option<PathBuf> {
        if let Some(root) = &self.image_root {
            return Some(root.clone());
        }
        let configured = self.settings.storage_directory.trim();
        if configured.is_empty() {
            None
        } else {
            Some(Path::new(configured).join("images"))
        }
    }

    /// Puts plain text on the clipboard and records the expected self-write.
    pub fn copy_text(&mut self, text: &str) -> bool {
        if !set_clipboard_text(text) {
            return false;
        }
        let hash = sha256_hex(text.as_bytes());
        self.guard.expect_self_write(&hash);
        self.sync_clipboard_sequence();
        true
    }

    /// Copies `text` and pastes it into the recorded target window.
    pub fn paste_plain(&mut self, text: &str) -> bool {
        let target = self.paste_target.unwrap_or_else(record_foreground_window);
        if target.0.is_null() || !unsafe { IsWindow(target).as_bool() } {
            return false;
        }
        if !self.copy_text(text) {
            return false;
        }
        let _ = bring_window_to_front(target);
        std::thread::spawn(move || {
            std::thread::sleep(PASTE_DELAY);
            simulate_ctrl_v();
        });
        true
    }

    pub fn shutdown(&mut self) {
        self.guard.clear();
        self.paste_target = None;
    }
}

/// Pure privacy gate kept next to the flow so the decision is unit-testable
/// without a live clipboard. Mirrors `win::clipboard` policy and adds
/// the pause and self-write dimensions owned by the host.
pub fn capture_allowed(
    paused: bool,
    privacy: ClipboardPrivacyFlags,
    source_blacklisted: bool,
    self_write: bool,
) -> bool {
    !paused
        && !source_blacklisted
        && !self_write
        && !privacy_blocks_capture(
            privacy.excluded_from_monitoring,
            privacy.can_include_in_history,
            privacy.can_upload_to_cloud,
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn privacy_flags_block_capture() {
        assert!(!capture_allowed(
            false,
            ClipboardPrivacyFlags {
                excluded_from_monitoring: Some(true),
                ..Default::default()
            },
            false,
            false,
        ));
        assert!(!capture_allowed(
            false,
            ClipboardPrivacyFlags {
                can_include_in_history: Some(false),
                ..Default::default()
            },
            false,
            false,
        ));
        assert!(!capture_allowed(
            false,
            ClipboardPrivacyFlags {
                can_upload_to_cloud: Some(false),
                ..Default::default()
            },
            false,
            false,
        ));
    }

    #[test]
    fn pause_blacklist_and_self_write_all_block_capture() {
        let clean = ClipboardPrivacyFlags::default();
        assert!(capture_allowed(false, clean, false, false));
        assert!(!capture_allowed(true, clean, false, false));
        assert!(!capture_allowed(false, clean, true, false));
        assert!(!capture_allowed(false, clean, false, true));
    }

    #[test]
    fn private_source_image_is_dropped_without_writing_png_to_disk() {
        let unique = format!(
            "clipvertex_sec01_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let image_root = std::env::temp_dir().join(unique);
        let mut flow = ClipboardFlow::new();
        flow.set_image_root(&image_root);

        let sha = "ab".repeat(32);
        let capture = ClipboardCapture {
            payload: ClipboardPayload::Image {
                width: 1,
                height: 1,
                png: vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A],
                sha256: sha.clone(),
            },
            source_app: "Unknown".to_string(),
            source_process: "Unknown".to_string(),
            source_exe_path: String::new(),
            source_process_known: false,
            force_mask: true,
        };

        assert!(flow
            .build_payload(RichClipboardCapture {
                capture,
                rich_format: String::new(),
                rich_content: String::new(),
                skip_sensitive: false,
            })
            .is_none());
        let file_count = if image_root.exists() {
            std::fs::read_dir(&image_root)
                .expect("read image_root")
                .count()
        } else {
            0
        };
        assert_eq!(file_count, 0);

        let _ = std::fs::remove_dir_all(&image_root);
    }

    #[test]
    fn skip_mode_drops_credentials_but_keeps_ordinary_pii() {
        let mut flow = ClipboardFlow::new();
        let settings = AppSettings {
            sensitive_handling: Some(domain::models::SensitiveHandling::Skip),
            ..Default::default()
        };
        flow.set_settings(settings);

        let make_text =
            |text: &str, skip_sensitive: bool, rich_format: &str, rich_content: &str| {
                RichClipboardCapture {
                    capture: ClipboardCapture {
                        payload: ClipboardPayload::Text {
                            text: text.to_string(),
                            is_code: false,
                            sha256: sha256_hex(text.as_bytes()),
                        },
                        source_app: "Notepad".to_string(),
                        source_process: "notepad.exe".to_string(),
                        source_exe_path: String::new(),
                        source_process_known: true,
                        force_mask: false,
                    },
                    rich_format: rich_format.to_string(),
                    rich_content: rich_content.to_string(),
                    skip_sensitive,
                }
            };

        assert!(flow
            .build_payload(make_text("token sk-proj1234567890abcdef", false, "", ""))
            .is_none());
        assert!(flow
            .build_payload(make_text("contact 13812345678 today", false, "", ""))
            .is_some());
        assert!(
            flow.build_payload(make_text(
                "Click here",
                false,
                "html",
                r#"<a href="https://alice:hunter2@example.com">Click here</a>"#,
            ))
            .is_none(),
            "Skip mode must inspect rich_content markup for embedded credentials"
        );

        let mask_settings = AppSettings {
            sensitive_handling: Some(domain::models::SensitiveHandling::Mask),
            ..Default::default()
        };
        flow.set_settings(mask_settings);
        let kept = flow
            .build_payload(make_text(
                "token sk-proj1234567890abcdef",
                false,
                "html",
                "<b>hi</b>",
            ))
            .expect("mask mode keeps item");
        assert_eq!(kept.rich_format, "html");
        assert_eq!(kept.rich_content, "<b>hi</b>");
        assert!(
            flow.build_payload(make_text("token sk-proj1234567890abcdef", true, "", ""))
                .is_none(),
            "per-app skip_sensitive must drop credentials even when global mode is Mask"
        );
    }
}
