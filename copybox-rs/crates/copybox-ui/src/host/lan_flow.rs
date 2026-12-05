//! LAN sync bridge (Wave 2-B). Stub only.

use std::sync::Arc;

use copybox_core::database::DatabaseService;
use copybox_core::models::QrMatrix;
use windows::Win32::Foundation::HWND;

use crate::host::types::{LanFlowConfig, LanInboundEvent, LanViewState};

#[derive(Debug, Default)]
pub struct LanFlow;

impl LanFlow {
    pub fn new() -> Self {
        Self
    }

    pub fn start(
        &mut self,
        _db: Arc<DatabaseService>,
        _notify_hwnd: HWND,
        _config: LanFlowConfig,
    ) -> Result<(), String> {
        Ok(())
    }

    pub fn stop(&mut self) {}

    pub fn is_running(&self) -> bool {
        false
    }

    pub fn set_paused(&mut self, _paused: bool) {}

    pub fn pairing_url(&self) -> Option<String> {
        None
    }

    pub fn qr_matrix(&self) -> Option<QrMatrix> {
        None
    }

    /// Called on `WM_APP_LAN_EVENT` to drain events raised by the server thread.
    pub fn drain_events(&mut self) -> Vec<LanInboundEvent> {
        Vec::new()
    }

    pub fn view_state(&self) -> LanViewState {
        LanViewState::default()
    }
}
