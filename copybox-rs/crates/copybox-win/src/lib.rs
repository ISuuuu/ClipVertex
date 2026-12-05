//! CopyBox Win32 layer (greenfield rewrite, Wave 1-B).
//!
//! Wave 0 only needs a compilable placeholder so `copybox-ui` can depend on
//! this crate. Wave 1-B fills in `com`, `clipboard`, `ole_dnd`, `ocr`, `media`,
//! `memory`, `sys_ctrl`, `window_fx`, `hotkey`, `tray`, `paste`, `sound` and
//! `dialogs`.

/// Crate-level version marker used by tests to verify workspace wiring.
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");
