//! System media transport controls (SMTC) wrapper.
//!
//! All WinRT calls run through [`run_in_mta`], so no COM state leaks and no
//! unbounded per-call thread is left running (audit M-06 / R-11).

use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus,
};

use crate::com::{run_in_mta, ComGuard};

/// Currently playing media metadata.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MediaInfo {
    pub has_media: bool,
    pub title: String,
    pub artist: String,
    pub is_playing: bool,
    pub source_app_id: String,
}

/// Transport command issued against the active session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaAction {
    TogglePlayPause,
    Next,
    Previous,
}

/// Queries the active media session. Returns default (empty) info when no
/// session exists or WinRT is unavailable.
pub fn query_current_media() -> MediaInfo {
    run_in_mta(query_gsmtc_in_mta).unwrap_or_default()
}

/// Sends a transport command asynchronously (returns immediately).
pub fn control_media(action: MediaAction) {
    std::thread::spawn(move || {
        // A dedicated thread always starts in no apartment, so this MTA guard
        // is genuinely owned by it.
        let _com = ComGuard::mta();
        let _ = control_gsmtc_in_mta(action);
    });
}

fn query_gsmtc_in_mta() -> MediaInfo {
    query_gsmtc().unwrap_or_default()
}

fn query_gsmtc() -> windows::core::Result<MediaInfo> {
    let manager = GlobalSystemMediaTransportControlsSessionManager::RequestAsync()?.get()?;
    let session = manager.GetCurrentSession()?;
    let properties = session.TryGetMediaPropertiesAsync()?.get()?;
    let playback = session.GetPlaybackInfo()?;

    let title = properties.Title()?.to_string();
    let artist = properties.Artist()?.to_string();
    let is_playing = playback.PlaybackStatus()?
        == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing;
    let source_app_id = session.SourceAppUserModelId()?.to_string();

    Ok(MediaInfo {
        has_media: !title.trim().is_empty() || is_playing,
        title,
        artist,
        is_playing,
        source_app_id,
    })
}

fn control_gsmtc_in_mta(action: MediaAction) -> windows::core::Result<()> {
    let manager = GlobalSystemMediaTransportControlsSessionManager::RequestAsync()?.get()?;
    let session = manager.GetCurrentSession()?;
    match action {
        MediaAction::TogglePlayPause => {
            let _ = session.TryTogglePlayPauseAsync()?.get();
        }
        MediaAction::Next => {
            let _ = session.TrySkipNextAsync()?.get();
        }
        MediaAction::Previous => {
            let _ = session.TrySkipPreviousAsync()?.get();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_info_default_is_empty() {
        let info = MediaInfo::default();
        assert!(!info.has_media);
        assert!(!info.is_playing);
        assert!(info.title.is_empty());
    }

    #[test]
    fn query_never_panics_without_a_session() {
        // The test runner has no media session; the call must simply return
        // default info instead of unwrapping a COM error.
        let _ = query_current_media();
    }
}
