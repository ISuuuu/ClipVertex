//! Extracts application icons from Windows executable paths as PNG bytes.
//!
//! Uses Win32 `SHGetFileInfoW` + WIC `CreateBitmapFromHICON` with zero external
//! image-crate dependencies.

use std::mem::size_of;
use std::path::Path;
use std::sync::Mutex;

use windows::core::PCWSTR;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom,
};
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
use windows::Win32::UI::Shell::{SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON};

use crate::clipboard::encode_bgra_to_png;
use crate::com::ComGuard;

struct OwnedHicon(HICON);

impl Drop for OwnedHicon {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DestroyIcon(self.0);
            }
        }
    }
}

/// `SHGetFileInfoW` updates process-global shell image list state and can fail
/// when invoked concurrently across threads during first-time initialization.
static SHELL_ICON_LOCK: Mutex<()> = Mutex::new(());

/// Extracts the Shell icon for an existing `.exe` file as PNG bytes.
///
/// Returns `None` when the file does not exist or icon extraction fails.
pub fn extract_exe_icon_png(exe_path: &str) -> Option<Vec<u8>> {
    let trimmed = exe_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = Path::new(trimmed);
    if !path.is_file() {
        return None;
    }

    // Shell/WIC APIs require COM on the calling thread.
    let _com = ComGuard::sta();
    let wide: Vec<u16> = trimmed.encode_utf16().chain(Some(0)).collect();
    let mut shfi = SHFILEINFOW::default();
    let ok = {
        let _guard = SHELL_ICON_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        unsafe {
            SHGetFileInfoW(
                PCWSTR(wide.as_ptr()),
                FILE_ATTRIBUTE_NORMAL,
                Some(&mut shfi),
                size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICON | SHGFI_LARGEICON,
            )
        }
    };
    if ok == 0 || shfi.hIcon.is_invalid() {
        return None;
    }
    let hicon = OwnedHicon(shfi.hIcon);
    hicon_to_png(hicon.0)
}

fn hicon_to_png(hicon: HICON) -> Option<Vec<u8>> {
    unsafe {
        let wic: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_ALL).ok()?;
        let bitmap = wic.CreateBitmapFromHICON(hicon).ok()?;
        let (mut width, mut height) = (0u32, 0u32);
        bitmap.GetSize(&mut width, &mut height).ok()?;
        if width == 0 || height == 0 || width > 512 || height > 512 {
            return None;
        }

        let converter = wic.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &bitmap,
                &GUID_WICPixelFormat32bppBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;

        let stride = width.checked_mul(4)?;
        let len = usize::try_from(stride.checked_mul(height)?).ok()?;
        let mut bgra = vec![0u8; len];
        converter
            .CopyPixels(std::ptr::null(), stride, &mut bgra)
            .ok()?;

        encode_bgra_to_png(width, height, &bgra)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_or_empty_exe_returns_none() {
        assert!(extract_exe_icon_png("").is_none());
        assert!(extract_exe_icon_png("   ").is_none());
        assert!(extract_exe_icon_png(r"C:\__nonexistent__\missing_app.exe").is_none());
    }

    #[test]
    fn extracts_png_icon_for_existing_windows_exe() {
        let candidates = [
            r"C:\Windows\System32\notepad.exe",
            r"C:\Windows\System32\cmd.exe",
        ];
        let existing = candidates
            .into_iter()
            .find(|p| Path::new(p).is_file())
            .expect("expected standard Windows system executable");
        let png = extract_exe_icon_png(existing).expect("icon png bytes");
        assert!(png.len() > 8);
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    }
}
