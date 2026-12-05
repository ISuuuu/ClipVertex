//! ClipVertex UI layer.
//!
//! Wave 0 freezes [`contracts`]; Wave 1-C adds `gfx` and `views`, Wave 2 adds
//! `host`.

pub mod contracts;
pub mod gfx;
pub mod host;
pub mod views;

pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");
