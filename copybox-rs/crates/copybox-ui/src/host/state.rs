//! Host state machine (Wave 2-A). Stub only.

use crate::host::types::HostRuntimeConfig;

#[derive(Debug, Default)]
pub struct HostState {
    pub config: HostRuntimeConfig,
}

impl HostState {
    pub fn new(config: HostRuntimeConfig) -> Self {
        Self { config }
    }
}
