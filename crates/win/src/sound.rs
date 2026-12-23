//! Short UI sound effects synthesised in memory (no external assets),
//! plus preset selection, action debouncing, and custom WAV validation/import.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

pub use domain::models::SoundPreset;
use domain::models::{sha256_hex, AppSettings};
use windows::core::PCWSTR;
use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};

use crate::window_fx::is_foreground_fullscreen_or_game;

/// Maximum allowed size for imported or played custom WAV files (2 MiB).
pub const MAX_CUSTOM_WAV_BYTES: usize = 2 * 1024 * 1024;

/// Minimum interval between consecutive sound cues in milliseconds.
pub const SOUND_DEBOUNCE_MS: u64 = 80;

/// Interaction event associated with a sound cue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SoundCueKind {
    Copy,
    Paste,
    Pop,
}

static MONOTONIC_EPOCH: OnceLock<Instant> = OnceLock::new();
static LAST_COPY_PLAYED_MS: AtomicU64 = AtomicU64::new(0);
static LAST_PASTE_PLAYED_MS: AtomicU64 = AtomicU64::new(0);
static LAST_POP_PLAYED_MS: AtomicU64 = AtomicU64::new(0);
static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);
type CustomWavCache = Option<(PathBuf, Vec<u8>)>;
static CUSTOM_WAV_CACHE: OnceLock<Mutex<CustomWavCache>> = OnceLock::new();

fn monotonic_now_token() -> u64 {
    let epoch = MONOTONIC_EPOCH.get_or_init(Instant::now);
    // Offset by +1 so 0 unambiguously means "no sound has been played yet".
    epoch.elapsed().as_millis().min(u64::MAX as u128 - 1) as u64 + 1
}

/// Pure debounce predicate used to avoid rapid overlapping sound cues.
///
/// A `last_played_ms` value of `0` indicates no previous playback has occurred.
pub fn should_play_debounced(last_played_ms: u64, now_ms: u64, min_interval_ms: u64) -> bool {
    last_played_ms == 0 || now_ms.saturating_sub(last_played_ms) >= min_interval_ms
}

fn try_acquire_debounce_slot(kind: SoundCueKind, now_ms: u64) -> bool {
    let slot = match kind {
        SoundCueKind::Copy => &LAST_COPY_PLAYED_MS,
        SoundCueKind::Paste => &LAST_PASTE_PLAYED_MS,
        SoundCueKind::Pop => &LAST_POP_PLAYED_MS,
    };
    loop {
        let prev = slot.load(Ordering::Relaxed);
        if !should_play_debounced(prev, now_ms, SOUND_DEBOUNCE_MS) {
            return false;
        }
        if slot
            .compare_exchange_weak(prev, now_ms, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
        {
            return true;
        }
    }
}

/// Returns the cached PCM WAV bytes for a built-in preset and cue kind.
///
/// Calling this with [`SoundPreset::Custom`] falls back to [`SoundPreset::Tap`].
pub fn builtin_wav(preset: SoundPreset, kind: SoundCueKind) -> &'static [u8] {
    match (preset, kind) {
        (SoundPreset::Tap | SoundPreset::Custom, SoundCueKind::Copy) => {
            static WAV: OnceLock<Vec<u8>> = OnceLock::new();
            WAV.get_or_init(|| synthesize_dual_tone_wav(587.33, 880.0, 42, 0.08))
        }
        (SoundPreset::Tap | SoundPreset::Custom, SoundCueKind::Paste) => {
            static WAV: OnceLock<Vec<u8>> = OnceLock::new();
            WAV.get_or_init(|| synthesize_dual_tone_wav(523.25, 1046.50, 48, 0.09))
        }
        (SoundPreset::Tap | SoundPreset::Custom, SoundCueKind::Pop) => {
            static WAV: OnceLock<Vec<u8>> = OnceLock::new();
            WAV.get_or_init(|| synthesize_dual_tone_wav(440.0, 659.25, 36, 0.06))
        }
        (SoundPreset::Drop, SoundCueKind::Copy) => {
            static WAV: OnceLock<Vec<u8>> = OnceLock::new();
            WAV.get_or_init(|| synthesize_dual_tone_wav(392.00, 659.25, 52, 0.09))
        }
        (SoundPreset::Drop, SoundCueKind::Paste) => {
            static WAV: OnceLock<Vec<u8>> = OnceLock::new();
            WAV.get_or_init(|| synthesize_dual_tone_wav(349.23, 783.99, 58, 0.09))
        }
        (SoundPreset::Drop, SoundCueKind::Pop) => {
            static WAV: OnceLock<Vec<u8>> = OnceLock::new();
            WAV.get_or_init(|| synthesize_dual_tone_wav(329.63, 523.25, 44, 0.07))
        }
        (SoundPreset::Chime, SoundCueKind::Copy) => {
            static WAV: OnceLock<Vec<u8>> = OnceLock::new();
            WAV.get_or_init(|| synthesize_dual_tone_wav(783.99, 1174.66, 70, 0.07))
        }
        (SoundPreset::Chime, SoundCueKind::Paste) => {
            static WAV: OnceLock<Vec<u8>> = OnceLock::new();
            WAV.get_or_init(|| synthesize_dual_tone_wav(659.25, 1318.51, 80, 0.07))
        }
        (SoundPreset::Chime, SoundCueKind::Pop) => {
            static WAV: OnceLock<Vec<u8>> = OnceLock::new();
            WAV.get_or_init(|| synthesize_dual_tone_wav(587.33, 880.00, 56, 0.06))
        }
    }
}

fn load_custom_wav_cached(settings: &AppSettings, storage_dir: Option<&Path>) -> Option<Vec<u8>> {
    if settings.sound_preset != SoundPreset::Custom {
        return None;
    }
    let rel = settings.custom_sound_path.trim();
    if rel.is_empty() {
        return None;
    }
    let full_path = if Path::new(rel).is_absolute() {
        PathBuf::from(rel)
    } else {
        storage_dir?.join(rel)
    };
    let cache = CUSTOM_WAV_CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock() {
        if let Some((cached_path, bytes)) = guard.as_ref() {
            if *cached_path == full_path {
                return Some(bytes.clone());
            }
        }
    }
    let meta = fs::metadata(&full_path).ok()?;
    if !meta.is_file() || meta.len() > MAX_CUSTOM_WAV_BYTES as u64 {
        return None;
    }
    let bytes = fs::read(&full_path).ok()?;
    validate_wav_bytes(&bytes).ok()?;
    if let Ok(mut guard) = cache.lock() {
        *guard = Some((full_path, bytes.clone()));
    }
    Some(bytes)
}

pub fn play_copy_cue(settings: &AppSettings) {
    play_copy_cue_in(settings, None);
}

pub fn play_copy_cue_in(settings: &AppSettings, storage_dir: Option<&Path>) {
    let custom = load_custom_wav_cached(settings, storage_dir);
    play_cue_with_preset(
        settings,
        settings.effective_copy_sound_enabled(),
        SoundCueKind::Copy,
        settings.sound_preset,
        custom.as_deref(),
    );
}

pub fn play_paste_cue(settings: &AppSettings) {
    play_paste_cue_in(settings, None);
}

pub fn play_paste_cue_in(settings: &AppSettings, storage_dir: Option<&Path>) {
    let custom = load_custom_wav_cached(settings, storage_dir);
    play_cue_with_preset(
        settings,
        settings.effective_paste_sound_enabled(),
        SoundCueKind::Paste,
        settings.sound_preset,
        custom.as_deref(),
    );
}

pub fn play_pop_cue(settings: &AppSettings) {
    let enabled = settings.enable_sound_effects
        || settings.effective_copy_sound_enabled()
        || settings.effective_paste_sound_enabled();
    play_cue_with_preset(
        settings,
        enabled,
        SoundCueKind::Pop,
        settings.sound_preset,
        None,
    );
}

/// Plays a sound cue honoring `enabled`, DND mode, and per-kind 80ms debounce.
///
/// When `preset` is [`SoundPreset::Custom`], `custom_wav` must pass
/// [`validate_wav_bytes`]; otherwise playback falls back to [`SoundPreset::Tap`].
pub fn play_cue_with_preset(
    settings: &AppSettings,
    enabled: bool,
    kind: SoundCueKind,
    preset: SoundPreset,
    custom_wav: Option<&[u8]>,
) {
    if !enabled || settings.is_manual_dnd_mode {
        return;
    }
    if !try_acquire_debounce_slot(kind, monotonic_now_token()) {
        return;
    }
    let respect_fullscreen = settings.enable_fullscreen_dnd;
    if preset == SoundPreset::Custom {
        if let Some(bytes) = custom_wav.filter(|b| validate_wav_bytes(b).is_ok()) {
            let owned = bytes.to_vec();
            std::thread::spawn(move || {
                if respect_fullscreen && is_foreground_fullscreen_or_game() {
                    return;
                }
                // Play synchronously on the worker thread so `owned` stays alive
                // until PlaySoundW finishes reading it.
                unsafe {
                    let _ = PlaySoundW(
                        PCWSTR(owned.as_ptr() as *const u16),
                        None,
                        SND_MEMORY | SND_NODEFAULT,
                    );
                }
            });
            return;
        }
    }
    let wav = builtin_wav(preset, kind);
    spawn_play_static(wav, respect_fullscreen);
}

fn spawn_play_static(wav: &'static [u8], respect_fullscreen: bool) {
    std::thread::spawn(move || {
        if respect_fullscreen && is_foreground_fullscreen_or_game() {
            return;
        }
        unsafe {
            let _ = PlaySoundW(
                PCWSTR(wav.as_ptr() as *const u16),
                None,
                SND_MEMORY | SND_ASYNC | SND_NODEFAULT,
            );
        }
    });
}

/// Validates that `bytes` is a bounded, structurally sound RIFF/WAVE payload
/// containing both `fmt ` and `data` chunks without risking out-of-bounds access.
pub fn validate_wav_bytes(bytes: &[u8]) -> Result<(), &'static str> {
    if bytes.len() < 44 {
        return Err("wav data is too small");
    }
    if bytes.len() > MAX_CUSTOM_WAV_BYTES {
        return Err("wav data exceeds maximum allowed size");
    }
    if &bytes[0..4] != b"RIFF" {
        return Err("missing RIFF header");
    }
    if &bytes[8..12] != b"WAVE" {
        return Err("missing WAVE format identifier");
    }

    let mut offset = 12usize;
    let mut has_fmt = false;
    let mut has_data = false;

    while offset < bytes.len() {
        if bytes.len() - offset < 8 {
            return Err("truncated wav chunk header");
        }
        let chunk_id = &bytes[offset..offset + 4];
        let chunk_size = u32::from_le_bytes([
            bytes[offset + 4],
            bytes[offset + 5],
            bytes[offset + 6],
            bytes[offset + 7],
        ]) as usize;
        let payload_start = offset + 8;
        let payload_end = payload_start
            .checked_add(chunk_size)
            .ok_or("wav chunk size overflow")?;
        if payload_end > bytes.len() {
            return Err("truncated wav chunk payload");
        }

        match chunk_id {
            b"fmt " => {
                if chunk_size < 16 {
                    return Err("invalid fmt chunk size");
                }
                has_fmt = true;
            }
            b"data" => {
                has_data = true;
            }
            _ => {}
        }

        let next = payload_end
            .checked_add(chunk_size & 1)
            .ok_or("wav chunk padding overflow")?;
        offset = if next > bytes.len() && payload_end == bytes.len() {
            // Tolerate a missing trailing pad byte on an odd-sized final chunk.
            payload_end
        } else {
            next
        };
    }

    if !has_fmt {
        return Err("missing fmt chunk");
    }
    if !has_data {
        return Err("missing data chunk");
    }
    Ok(())
}

/// Validates a custom WAV file (<= 2 MiB) and atomically imports it into
/// `sounds_dir/<sha256>.wav`, returning the relative file name.
pub fn import_custom_wav(source_path: &Path, sounds_dir: &Path) -> Result<String, String> {
    let meta = fs::metadata(source_path).map_err(|e| format!("failed to stat wav file: {e}"))?;
    if !meta.is_file() {
        return Err("source path is not a regular file".to_string());
    }
    if meta.len() > MAX_CUSTOM_WAV_BYTES as u64 {
        return Err(format!(
            "wav file exceeds maximum allowed size ({MAX_CUSTOM_WAV_BYTES} bytes)"
        ));
    }

    let bytes = fs::read(source_path).map_err(|e| format!("failed to read wav file: {e}"))?;
    validate_wav_bytes(&bytes).map_err(str::to_string)?;

    let hash = sha256_hex(&bytes);
    let file_name = format!("{hash}.wav");
    fs::create_dir_all(sounds_dir)
        .map_err(|e| format!("failed to create sounds directory: {e}"))?;

    let dest_path = sounds_dir.join(&file_name);
    if dest_path.exists() {
        return Ok(file_name);
    }

    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = sounds_dir.join(format!(".{hash}.{}.{seq}.tmp", std::process::id()));
    let write_result = (|| -> std::io::Result<()> {
        let mut file = File::create(&tmp_path)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp_path, &dest_path)
    })();

    if let Err(err) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("failed to write custom wav atomically: {err}"));
    }

    Ok(file_name)
}

/// Builds a mono 16-bit PCM WAV with two consecutive tones and a soft decay.
pub fn synthesize_dual_tone_wav(
    first_frequency: f64,
    second_frequency: f64,
    duration_ms: u32,
    amplitude: f64,
) -> Vec<u8> {
    const SAMPLE_RATE: u32 = 44_100;
    let total_samples = (SAMPLE_RATE as usize * duration_ms as usize) / 1000;
    let data_bytes_len = (total_samples * 2) as u32;

    let mut out = Vec::with_capacity(44 + data_bytes_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36u32 + data_bytes_len).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes_len.to_le_bytes());

    let half = total_samples / 2;
    for index in 0..total_samples {
        let time = index as f64 / SAMPLE_RATE as f64;
        let frequency = if index < half {
            first_frequency
        } else {
            second_frequency
        };
        let progress = index as f64 / total_samples.max(1) as f64;
        let attack = (index as f64 / 120.0).min(1.0);
        let decay = (-4.2 * progress).exp();
        let sample =
            (2.0 * std::f64::consts::PI * frequency * time).sin() * amplitude * attack * decay;
        let pcm = (sample * i16::MAX as f64).clamp(i16::MIN as f64, i16::MAX as f64) as i16;
        out.extend_from_slice(&pcm.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_dir(label: &str) -> PathBuf {
        static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "clipvertex-sound-test-{label}-{}-{nanos}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn build_wav(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(b"WAVE");
        for (id, payload) in chunks {
            body.extend_from_slice(*id);
            body.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            body.extend_from_slice(payload);
            if payload.len() % 2 == 1 {
                body.push(0);
            }
        }
        let mut out = Vec::with_capacity(8 + body.len());
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    fn pcm_fmt_chunk() -> [u8; 16] {
        let mut fmt = [0u8; 16];
        fmt[0..2].copy_from_slice(&1u16.to_le_bytes()); // PCM
        fmt[2..4].copy_from_slice(&1u16.to_le_bytes()); // mono
        fmt[4..8].copy_from_slice(&44_100u32.to_le_bytes());
        fmt[8..12].copy_from_slice(&(44_100u32 * 2).to_le_bytes());
        fmt[12..14].copy_from_slice(&2u16.to_le_bytes());
        fmt[14..16].copy_from_slice(&16u16.to_le_bytes());
        fmt
    }

    #[test]
    fn wav_header_is_valid() {
        let wav = synthesize_dual_tone_wav(587.33, 880.0, 42, 0.08);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert!(wav.len() > 44);
        let data_len = u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]);
        assert_eq!(wav.len(), 44 + data_len as usize);
    }

    #[test]
    fn builtin_presets_produce_valid_cached_wavs() {
        let presets = [SoundPreset::Tap, SoundPreset::Drop, SoundPreset::Chime];
        let kinds = [SoundCueKind::Copy, SoundCueKind::Paste, SoundCueKind::Pop];

        for preset in presets {
            for kind in kinds {
                let first = builtin_wav(preset, kind);
                let second = builtin_wav(preset, kind);
                assert!(validate_wav_bytes(first).is_ok());
                assert_eq!(&first[0..4], b"RIFF");
                assert_eq!(&first[8..12], b"WAVE");
                let data_len = u32::from_le_bytes([first[40], first[41], first[42], first[43]]);
                assert_eq!(first.len(), 44 + data_len as usize);
                assert_eq!(first.as_ptr(), second.as_ptr());
            }
        }

        assert_ne!(
            builtin_wav(SoundPreset::Tap, SoundCueKind::Copy),
            builtin_wav(SoundPreset::Drop, SoundCueKind::Copy)
        );
        assert_ne!(
            builtin_wav(SoundPreset::Tap, SoundCueKind::Copy),
            builtin_wav(SoundPreset::Chime, SoundCueKind::Copy)
        );
        assert_ne!(
            builtin_wav(SoundPreset::Drop, SoundCueKind::Copy),
            builtin_wav(SoundPreset::Chime, SoundCueKind::Copy)
        );
        assert_eq!(
            builtin_wav(SoundPreset::Custom, SoundCueKind::Copy).as_ptr(),
            builtin_wav(SoundPreset::Tap, SoundCueKind::Copy).as_ptr()
        );
    }

    #[test]
    fn validate_wav_bytes_checks_boundaries() {
        assert!(validate_wav_bytes(&[]).is_err());
        assert!(validate_wav_bytes(&[0u8; 43]).is_err());

        let too_large = vec![0u8; MAX_CUSTOM_WAV_BYTES + 1];
        assert!(validate_wav_bytes(&too_large).is_err());

        let fmt = pcm_fmt_chunk();
        let valid = build_wav(&[(b"fmt ", &fmt), (b"data", &[0u8; 4])]);
        assert!(validate_wav_bytes(&valid).is_ok());

        let with_extra_chunk = build_wav(&[
            (b"JUNK", &[1u8, 2, 3]), // odd-sized chunk with pad byte
            (b"fmt ", &fmt),
            (b"data", &[0u8; 4]),
        ]);
        assert!(validate_wav_bytes(&with_extra_chunk).is_ok());

        // Odd-sized final data chunk without trailing pad byte is tolerated.
        let mut odd_final = build_wav(&[(b"fmt ", &fmt), (b"data", &[0u8; 5])]);
        odd_final.pop();
        assert!(validate_wav_bytes(&odd_final).is_ok());

        let mut bad_riff = valid.clone();
        bad_riff[0..4].copy_from_slice(b"RIFX");
        assert!(validate_wav_bytes(&bad_riff).is_err());

        let mut bad_wave = valid.clone();
        bad_wave[8..12].copy_from_slice(b"AVI ");
        assert!(validate_wav_bytes(&bad_wave).is_err());

        let missing_fmt = build_wav(&[(b"JUNK", &[0u8; 16]), (b"data", &[0u8; 8])]);
        assert!(validate_wav_bytes(&missing_fmt).is_err());

        let short_fmt = build_wav(&[(b"fmt ", &[0u8; 12]), (b"data", &[0u8; 16])]);
        assert!(validate_wav_bytes(&short_fmt).is_err());

        let missing_data = build_wav(&[(b"fmt ", &fmt), (b"JUNK", &[0u8; 16])]);
        assert!(validate_wav_bytes(&missing_data).is_err());

        let truncated_payload = &valid[..valid.len() - 2];
        assert!(validate_wav_bytes(truncated_payload).is_err());

        let mut truncated_header = valid.clone();
        truncated_header.extend_from_slice(b"JUNK");
        assert!(validate_wav_bytes(&truncated_header).is_err());

        let mut overflow_size = valid.clone();
        overflow_size[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(validate_wav_bytes(&overflow_size).is_err());
    }

    #[test]
    fn import_custom_wav_imports_atomically_and_deduplicates() {
        let dir = make_temp_dir("import");
        let src = dir.join("source.wav");
        let sounds_dir = dir.join("sounds");
        let wav = synthesize_dual_tone_wav(440.0, 660.0, 30, 0.05);
        fs::write(&src, &wav).expect("write source wav");

        let expected_name = format!("{}.wav", sha256_hex(&wav));
        let first = import_custom_wav(&src, &sounds_dir).expect("first import");
        assert_eq!(first, expected_name);
        let imported_path = sounds_dir.join(&first);
        assert_eq!(fs::read(&imported_path).expect("read imported wav"), wav);

        let second = import_custom_wav(&src, &sounds_dir).expect("deduplicated import");
        assert_eq!(second, expected_name);

        let entries: Vec<_> = fs::read_dir(&sounds_dir)
            .expect("read sounds dir")
            .collect::<Result<_, _>>()
            .expect("collect dir entries");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].file_name(), expected_name.as_str());

        let invalid_src = dir.join("bad.wav");
        fs::write(&invalid_src, b"not a wav file").expect("write invalid wav");
        assert!(import_custom_wav(&invalid_src, &sounds_dir).is_err());

        let oversized_src = dir.join("huge.wav");
        fs::write(&oversized_src, vec![0u8; MAX_CUSTOM_WAV_BYTES + 1]).expect("write huge wav");
        assert!(import_custom_wav(&oversized_src, &sounds_dir).is_err());

        assert!(import_custom_wav(&dir.join("missing.wav"), &sounds_dir).is_err());
        assert!(import_custom_wav(&sounds_dir, &sounds_dir).is_err());

        let entries_after: Vec<_> = fs::read_dir(&sounds_dir)
            .expect("read sounds dir after failures")
            .collect::<Result<_, _>>()
            .expect("collect dir entries");
        assert_eq!(entries_after.len(), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn debounce_predicate_enforces_interval() {
        assert!(should_play_debounced(0, 1, SOUND_DEBOUNCE_MS));
        assert!(should_play_debounced(0, 0, SOUND_DEBOUNCE_MS));
        assert!(!should_play_debounced(100, 100, SOUND_DEBOUNCE_MS));
        assert!(!should_play_debounced(100, 179, SOUND_DEBOUNCE_MS));
        assert!(should_play_debounced(100, 180, SOUND_DEBOUNCE_MS));
        assert!(should_play_debounced(100, 260, SOUND_DEBOUNCE_MS));
        assert!(!should_play_debounced(200, 150, SOUND_DEBOUNCE_MS));
    }

    #[test]
    fn per_kind_debounce_slots_do_not_block_each_other() {
        LAST_COPY_PLAYED_MS.store(0, Ordering::Relaxed);
        LAST_PASTE_PLAYED_MS.store(0, Ordering::Relaxed);
        LAST_POP_PLAYED_MS.store(0, Ordering::Relaxed);

        assert!(try_acquire_debounce_slot(SoundCueKind::Pop, 100));
        assert!(try_acquire_debounce_slot(SoundCueKind::Copy, 105));
        assert!(try_acquire_debounce_slot(SoundCueKind::Paste, 110));
        assert!(!try_acquire_debounce_slot(SoundCueKind::Copy, 120));
        assert!(try_acquire_debounce_slot(SoundCueKind::Copy, 190));
    }
}
