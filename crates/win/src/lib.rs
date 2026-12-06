//! ClipVertex Win32 system layer (Wave 1-B).
//!
//! Every module is independent of `domain::database` and
//! `domain::lan_crypto`; only frozen domain models and pure helpers from
//! `domain::models` are used. The Wave 2 host owns all persistence and
//! background scheduling.

pub mod app_icon;
pub mod clipboard;
pub mod com;
pub mod dialogs;
pub mod dpapi;
pub mod hotkey;
pub mod media;
pub mod memory;
pub mod ocr;
pub mod ole_dnd;
pub mod paste;
pub mod sound;
pub mod sys_ctrl;
pub mod tray;
pub mod updater;
pub mod window_fx;

/// Crate-level version marker used by tests to verify workspace wiring.
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");
