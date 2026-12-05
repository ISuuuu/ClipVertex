//! Pinned image windows (Wave 2-C). Stub only.

use std::path::Path;

use crate::host::types::PinWindowHandle;

/// Tracks every live pin window so the host can destroy them on exit.
#[derive(Debug, Default)]
pub struct PinWindowManager;

impl PinWindowManager {
    pub fn new() -> Self {
        Self
    }

    pub fn spawn_image(&mut self, _image_path: &Path) -> Option<PinWindowHandle> {
        None
    }

    pub fn active(&self) -> &[PinWindowHandle] {
        &[]
    }

    pub fn destroy_all(&mut self) {}
}
