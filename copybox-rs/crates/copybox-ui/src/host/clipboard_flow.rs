//! Clipboard capture flow (Wave 2-B). Stub only.

use crate::host::types::ClipboardCapturePayload;
use crate::host::workers::WorkerPool;

#[derive(Debug, Default)]
pub struct ClipboardFlow;

impl ClipboardFlow {
    pub fn new() -> Self {
        Self
    }

    /// Called from `WM_CLIPBOARDUPDATE`; must filter privacy formats and
    /// suppress self-write loops before queueing a persistence job.
    pub fn on_clipboard_update(&mut self, _pool: &WorkerPool) {}

    pub fn poll_and_capture(&mut self) -> Option<ClipboardCapturePayload> {
        None
    }

    pub fn copy_text(&mut self, _text: &str) -> bool {
        false
    }

    pub fn paste_plain(&mut self, _text: &str) -> bool {
        false
    }

    pub fn shutdown(&mut self) {}
}
