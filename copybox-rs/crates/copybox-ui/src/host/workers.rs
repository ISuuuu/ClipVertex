//! Bounded background worker pool (Wave 2-B). Stub only.

use std::path::Path;

use copybox_core::models::OcrStatus;
use windows::Win32::Foundation::HWND;

use crate::host::types::{MediaSnapshot, WorkerRequest, WorkerResponse};

/// Owner of every background worker. Wave 2-B implements the real channels,
/// thread joins and `PostMessageW(WM_APP_WORKER_EVENT)` notifications.
#[derive(Debug, Default)]
pub struct WorkerPool;

impl WorkerPool {
    pub fn new(_notify_hwnd: HWND) -> Self {
        Self
    }

    pub fn notify_hwnd(&self) -> HWND {
        HWND::default()
    }

    pub fn submit(&self, _request: WorkerRequest) -> bool {
        false
    }

    /// Drains responses queued by `WM_APP_WORKER_EVENT`.
    pub fn drain_responses(&self) -> Vec<WorkerResponse> {
        Vec::new()
    }

    pub fn request_ocr(&self, _item_id: i64, _image_path: &Path, _manual: bool) -> bool {
        false
    }

    pub fn request_backfill(&self, _limit: usize) -> bool {
        false
    }

    pub fn request_gc(&self) -> bool {
        false
    }

    pub fn request_hardware_poll(&self) -> bool {
        false
    }

    pub fn shutdown(&mut self) {}

    pub fn hardware_placeholder(&self) -> Option<(i32, i32, bool, MediaSnapshot)> {
        None
    }

    pub fn ocr_placeholder(&self) -> Option<(i64, OcrStatus, String)> {
        None
    }
}
