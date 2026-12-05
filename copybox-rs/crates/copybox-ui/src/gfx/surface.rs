//! RAII layered rendering surface for `UpdateLayeredWindow(ULW_ALPHA)`.
//!
//! The reference implementation deleted the old `HBITMAP` before creating the
//! replacement, which could leave the surface in a broken state (and leaked
//! `HDC`s on early error paths). This rewrite always creates the replacement
//! first and only then swaps/destroys the old objects.

use std::mem::size_of;
use std::ptr;

use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1DCRenderTarget, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT,
    D2D1_RENDER_TARGET_USAGE_GDI_COMPATIBLE,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS,
    HBITMAP, HDC, HGDIOBJ,
};
use windows::Win32::UI::WindowsAndMessaging::{UpdateLayeredWindow, ULW_ALPHA};

use super::{Canvas, GfxContext, ThumbCache};

pub struct LayeredSurface {
    hdc: HDC,
    hbmp: HBITMAP,
    old_obj: HGDIOBJ,
    pub width: u32,
    pub height: u32,
    pub dc_rt: ID2D1DCRenderTarget,
}

impl LayeredSurface {
    pub fn new(gfx: &GfxContext, width: u32, height: u32) -> windows::core::Result<Self> {
        let w = width.max(1);
        let h = height.max(1);
        unsafe {
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_GDI_COMPATIBLE,
                ..Default::default()
            };
            let dc_rt = gfx.d2d.CreateDCRenderTarget(&props)?;
            dc_rt.SetAntialiasMode(
                windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            );
            dc_rt.SetTextAntialiasMode(
                windows::Win32::Graphics::Direct2D::D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
            );

            let hdc = CreateCompatibleDC(HDC::default());
            if hdc.is_invalid() {
                return Err(windows::core::Error::from_win32());
            }
            let (hbmp, old_obj) = match create_dib_32(hdc, w, h) {
                Ok(v) => v,
                Err(e) => {
                    let _ = DeleteDC(hdc);
                    return Err(e);
                }
            };
            Ok(Self {
                hdc,
                hbmp,
                old_obj,
                width: w,
                height: h,
                dc_rt,
            })
        }
    }

    /// Create-before-swap resize: on failure the existing surface stays usable.
    pub fn ensure_size(&mut self, width: u32, height: u32) -> windows::core::Result<()> {
        let w = width.max(1);
        let h = height.max(1);
        if self.width == w && self.height == h {
            return Ok(());
        }
        unsafe {
            let new_hdc = CreateCompatibleDC(HDC::default());
            if new_hdc.is_invalid() {
                return Err(windows::core::Error::from_win32());
            }
            let (new_bmp, new_old) = match create_dib_32(new_hdc, w, h) {
                Ok(v) => v,
                Err(e) => {
                    let _ = DeleteDC(new_hdc);
                    return Err(e);
                }
            };

            // Replacement is ready; now release the previous objects.
            let _ = SelectObject(self.hdc, self.old_obj);
            let _ = DeleteObject(self.hbmp);
            let _ = DeleteDC(self.hdc);

            self.hdc = new_hdc;
            self.hbmp = new_bmp;
            self.old_obj = new_old;
            self.width = w;
            self.height = h;
        }
        Ok(())
    }

    pub fn render_and_present<F>(
        &mut self,
        hwnd: HWND,
        gfx: &GfxContext,
        thumbs: &mut ThumbCache,
        dpi_scale: f32,
        draw_fn: F,
    ) -> windows::core::Result<()>
    where
        F: FnOnce(&mut Canvas<'_>),
    {
        unsafe {
            let rc = RECT {
                left: 0,
                top: 0,
                right: self.width as i32,
                bottom: self.height as i32,
            };
            self.dc_rt.BindDC(self.hdc, &rc)?;
            self.dc_rt.SetDpi(96.0 * dpi_scale, 96.0 * dpi_scale);
            self.dc_rt.BeginDraw();
            {
                let base: &windows::Win32::Graphics::Direct2D::ID2D1RenderTarget = &self.dc_rt;
                let mut canvas = Canvas::new(gfx, base, thumbs);
                draw_fn(&mut canvas);
            }
            self.dc_rt.EndDraw(None, None)?;

            let size = SIZE {
                cx: self.width as i32,
                cy: self.height as i32,
            };
            let pt_src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let screen = GetDC(HWND::default());
            let res = UpdateLayeredWindow(
                hwnd,
                screen,
                None,
                Some(&size),
                self.hdc,
                Some(&pt_src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            ReleaseDC(HWND::default(), screen);
            res?;
        }
        Ok(())
    }
}

impl Drop for LayeredSurface {
    fn drop(&mut self) {
        unsafe {
            let _ = SelectObject(self.hdc, self.old_obj);
            let _ = DeleteObject(self.hbmp);
            let _ = DeleteDC(self.hdc);
        }
    }
}

unsafe fn create_dib_32(hdc: HDC, w: u32, h: u32) -> windows::core::Result<(HBITMAP, HGDIOBJ)> {
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32), // top-down 32bpp BGRA
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = ptr::null_mut();
    let hbmp = CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)?;
    let old = SelectObject(hdc, hbmp);
    Ok((hbmp, old))
}
