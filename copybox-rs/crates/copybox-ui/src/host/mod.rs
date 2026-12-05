//! Wave 2 host module root.
//!
//! `types.rs` is frozen for the whole wave. The remaining files are stubs that
//! Wave 2-A/B/C replace in their own worktrees.

pub mod clipboard_flow;
pub mod commands;
pub mod context_menu;
pub mod lan_flow;
pub mod pin_window;
pub mod preview_window;
pub mod state;
pub mod template_dialog;
pub mod types;
pub mod wnd_proc;
pub mod workers;

pub use state::HostState;
pub use types::*;

/// Starts the native Win32 + Direct2D host. Wave 2-A replaces this stub with
/// the real window creation and message loop.
pub fn run_app(_config: HostRuntimeConfig) -> Result<(), String> {
    Ok(())
}
