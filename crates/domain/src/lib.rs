//! ClipVertex core domain.
//!
//! Wave 0 freezes `error`, `models`, `theme`, `i18n`, `card_meta` and `macros`.
//! Wave 1-A adds the business modules (`database`, `settings`, `sensitive`,
//! `lan_crypto`, `lan_sync`, `profile_backup`, `qrcode`).

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

pub mod app_policy;
pub mod card_meta;
pub mod cvbak;
pub mod database;
pub mod diagnostics;
pub mod error;
pub mod i18n;
pub mod lan_crypto;
pub mod lan_sync;
pub mod macros;
pub mod models;
pub mod profile_backup;
pub mod qrcode;
pub mod sensitive;
pub mod settings;
pub mod theme;

pub use error::{CoreError, CoreResult};
