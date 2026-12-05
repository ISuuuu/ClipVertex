//! IME caret anchoring for the frozen text-input look.
//!
//! Text buffers themselves are host-owned (`contracts::TextBufferView`), so
//! only the native IMM32 helper lives here; drawing stays in `widgets`.

use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::UI::Input::Ime::{
    ImmGetContext, ImmReleaseContext, ImmSetCompositionWindow, CFS_POINT, COMPOSITIONFORM,
};

/// Positions the native Chinese IME candidate window under the focused caret.
pub fn position_ime_window(hwnd: HWND, dip_x: f32, dip_y: f32, dpi_scale: f32) {
    unsafe {
        let himc = ImmGetContext(hwnd);
        if !himc.is_invalid() {
            let cf = COMPOSITIONFORM {
                dwStyle: CFS_POINT,
                ptCurrentPos: POINT {
                    x: (dip_x * dpi_scale).round() as i32,
                    y: (dip_y * dpi_scale).round() as i32,
                },
                rcArea: RECT::default(),
            };
            let _ = ImmSetCompositionWindow(himc, &cf);
            let _ = ImmReleaseContext(hwnd, himc);
        }
    }
}
