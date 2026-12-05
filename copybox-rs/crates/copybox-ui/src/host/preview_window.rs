//! Hover preview popup (Wave 2-C). Stub only.

use crate::host::types::PreviewRequest;

/// Owns the preview popup window and its cached bitmap/parsed metadata.
#[derive(Debug, Default)]
pub struct PreviewWindow;

impl PreviewWindow {
    pub fn new() -> Self {
        Self
    }

    pub fn is_visible(&self) -> bool {
        false
    }

    pub fn shown_card_id(&self) -> Option<i64> {
        None
    }

    pub fn show(&mut self, _request: PreviewRequest) {}

    pub fn hide(&mut self) {}

    pub fn destroy(&mut self) {}
}
