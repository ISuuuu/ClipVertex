//! WinRT `Windows.Media.Ocr` wrapper.
//!
//! Deliberately free of any database dependency: the OCR queue/backfill logic
//! lives in the Wave 2 host workers. The global `OCR_GATE` mutex that the old
//! implementation held across a cross-thread `join` (audit R-09) is gone; calls
//! are safe to issue from a bounded worker pool.

use std::path::Path;

use windows::Globalization::Language;
use windows::Graphics::Imaging::BitmapDecoder;
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream};

use crate::com::run_in_mta;

fn is_cjk(character: char) -> bool {
    matches!(character as u32, 0x4E00..=0x9FFF | 0x3000..=0x303F | 0xFF00..=0xFFEF)
}

/// Removes the spaces Windows OCR inserts between adjacent CJK glyphs while
/// preserving spaces between Latin words.
pub fn clean_cjk_ocr_spaces(raw: &str) -> String {
    let characters: Vec<char> = raw.chars().collect();
    let mut out = String::with_capacity(raw.len());
    let mut index = 0;
    while index < characters.len() {
        let character = characters[index];
        if character.is_whitespace() && character != '\n' && character != '\r' {
            let previous_cjk = out.chars().next_back().is_some_and(is_cjk);
            let mut next = index;
            while next < characters.len()
                && characters[next].is_whitespace()
                && characters[next] != '\n'
                && characters[next] != '\r'
            {
                next += 1;
            }
            let next_cjk = next < characters.len() && is_cjk(characters[next]);
            if previous_cjk && next_cjk {
                index = next;
                continue;
            }
            out.push(' ');
            index = next;
        } else {
            out.push(character);
            index += 1;
        }
    }
    out.trim().to_string()
}

/// Recognises text in an encoded image (PNG/JPEG/BMP/GIF/TIFF), returning an
/// error on empty input, decoder failure or WinRT failure.
///
/// This call blocks; run it on a worker thread, never on the UI thread.
pub fn try_recognize_image_bytes(bytes: &[u8]) -> Result<String, String> {
    if bytes.is_empty() {
        return Err("image bytes are empty".to_string());
    }
    let data = bytes.to_vec();
    match run_in_mta(move || {
        recognize_in_mta(&data).map_err(|err| format!("winrt ocr failed: {err}"))
    }) {
        Some(result) => result,
        None => Err("ocr worker thread panicked".to_string()),
    }
}

/// Recognises text in an image file, returning an error on IO/decoder/WinRT failures.
pub fn try_recognize_image_file(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path)
        .map_err(|err| format!("failed to read image {}: {err}", path.display()))?;
    try_recognize_image_bytes(&bytes)
}

/// Recognises text in an encoded image (PNG/JPEG/BMP/GIF/TIFF).
///
/// Returns an empty string when OCR is unavailable or nothing was recognised.
/// This call blocks; run it on a worker thread, never on the UI thread.
pub fn recognize_image_bytes(bytes: &[u8]) -> String {
    try_recognize_image_bytes(bytes).unwrap_or_default()
}

/// Recognises text in an image file.
pub fn recognize_image_file(path: &Path) -> String {
    try_recognize_image_file(path).unwrap_or_default()
}

fn recognize_in_mta(bytes: &[u8]) -> windows::core::Result<String> {
    let stream = InMemoryRandomAccessStream::new()?;
    let output = stream.GetOutputStreamAt(0)?;
    let writer = DataWriter::CreateDataWriter(&output)?;
    writer.WriteBytes(bytes)?;
    writer.StoreAsync()?.get()?;
    writer.FlushAsync()?.get()?;
    stream.Seek(0)?;

    let decoder = BitmapDecoder::CreateAsync(&stream)?.get()?;
    let max_dimension = OcrEngine::MaxImageDimension()?;
    if decoder.PixelWidth()? > max_dimension || decoder.PixelHeight()? > max_dimension {
        return Ok(String::new());
    }
    let bitmap = decoder.GetSoftwareBitmapAsync()?.get()?;

    let engine = match OcrEngine::TryCreateFromUserProfileLanguages() {
        Ok(engine) => engine,
        Err(_) => {
            let languages = OcrEngine::AvailableRecognizerLanguages()?;
            let mut chosen: Option<Language> = None;
            let count = languages.Size()?;
            for index in 0..count {
                if let Ok(language) = languages.GetAt(index) {
                    if language
                        .LanguageTag()?
                        .to_string()
                        .to_ascii_lowercase()
                        .starts_with("zh")
                    {
                        chosen = Some(language);
                        break;
                    }
                    if chosen.is_none() {
                        chosen = Some(language);
                    }
                }
            }
            match chosen {
                Some(language) => OcrEngine::TryCreateFromLanguage(&language)?,
                None => return Ok(String::new()),
            }
        }
    };

    let result = engine.RecognizeAsync(&bitmap)?.get()?;
    let ocr_lines = result.Lines()?;
    let mut lines = Vec::new();
    for index in 0..ocr_lines.Size()? {
        if let Ok(line) = ocr_lines.GetAt(index) {
            let cleaned = clean_cjk_ocr_spaces(&line.Text()?.to_string());
            if !cleaned.is_empty() {
                lines.push(cleaned);
            }
        }
    }
    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cjk_spaces_are_removed_but_latin_spaces_kept() {
        assert_eq!(
            clean_cjk_ocr_spaces("你 好 世 界 ClipVertex v4.0 测 试"),
            "你好世界 ClipVertex v4.0 测试"
        );
        assert_eq!(clean_cjk_ocr_spaces("Hello World"), "Hello World");
        assert_eq!(clean_cjk_ocr_spaces("   "), "");
    }

    #[test]
    fn newlines_are_preserved() {
        assert_eq!(clean_cjk_ocr_spaces("第一 行\n第二 行"), "第一行\n第二行");
    }

    #[test]
    fn empty_input_returns_empty_without_touching_winrt() {
        assert_eq!(recognize_image_bytes(&[]), "");
    }

    #[test]
    fn invalid_image_data_returns_empty() {
        // Garbage bytes must degrade to "" rather than panic.
        assert_eq!(recognize_image_bytes(b"not an image"), "");
    }

    #[test]
    fn missing_file_returns_empty() {
        assert_eq!(
            recognize_image_file(Path::new(r"Z:\definitely\missing\image.png")),
            ""
        );
    }

    #[test]
    fn try_recognize_surfaces_io_and_decoder_errors() {
        assert!(try_recognize_image_bytes(&[]).is_err());
        assert!(try_recognize_image_bytes(b"not an image").is_err());
        assert!(try_recognize_image_file(Path::new(r"Z:\definitely\missing\image.png")).is_err());
    }
}
