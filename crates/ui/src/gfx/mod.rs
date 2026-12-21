//! Direct2D / DirectWrite / WIC drawing primitives.
//!
//! The frozen view API is kept byte-for-byte compatible. Implementation
//! details are strictly non-visual:
//!
//! * process-wide D2D / DWrite / WIC factories (lazily initialized with retry on failure),
//! * a single reusable mutable primary brush (`SetColor`) plus a per-canvas syntax-effect brush pool,
//! * a reusable `ID2D1Layer` pool for rounded geometric clips,
//! * a byte/entry-bounded LRU thumbnail cache with deterministic synchronous
//!   loading (required by the offscreen golden gate).

mod surface;
mod thumb_cache;

pub use surface::LayeredSurface;
pub use thumb_cache::ThumbCache;

use std::cell::RefCell;
use std::collections::HashMap;
use std::mem::ManuallyDrop;
use std::path::Path;
use std::ptr;
use std::sync::Mutex;

use domain::theme::Rgba;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED,
    D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT, D2D_POINT_2F, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1Factory, ID2D1Geometry, ID2D1HwndRenderTarget, ID2D1Layer,
    ID2D1RenderTarget, ID2D1SolidColorBrush, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE,
    D2D1_EXTEND_MODE_CLAMP, D2D1_FACTORY_TYPE_MULTI_THREADED, D2D1_GAMMA_2_2,
    D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_LAYER_OPTIONS_NONE, D2D1_LAYER_PARAMETERS,
    D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_PRESENT_OPTIONS_NONE,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_ROUNDED_RECT,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout,
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_REGULAR, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_LINE_SPACING_METHOD_UNIFORM, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
    DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_TRIMMING_GRANULARITY_NONE,
    DWRITE_WORD_WRAPPING_EMERGENCY_BREAK, DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppPBGRA,
    GUID_WICPixelFormat32bppRGBA, IWICImagingFactory, WICBitmapCacheOnDemand,
    WICBitmapDitherTypeNone, WICBitmapEncoderNoCache, WICBitmapInterpolationModeFant,
    WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnLoad,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};

pub use crate::contracts::RectF;

/// `RectF` extensions required by the frozen views. Implemented here (same
/// crate as the frozen contract) so the type stays identical to the one used by
/// `FrameLayoutOutput` and `HitZone`.
impl RectF {
    pub fn contains_inclusive(self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }

    pub fn to_d2d(self) -> D2D_RECT_F {
        D2D_RECT_F {
            left: self.x,
            top: self.y,
            right: self.x + self.w,
            bottom: self.y + self.h,
        }
    }

    pub fn inset(self, pad: f32) -> Self {
        Self::new(
            self.x + pad,
            self.y + pad,
            (self.w - pad * 2.0).max(0.0),
            (self.h - pad * 2.0).max(0.0),
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontRole {
    Title13Semi,
    Ui12,
    Ui12Med,
    Ui115,
    Ui115Med,
    Ui105,
    Ui105Med,
    Ui10,
    Mono13Semi,
    Mono12,
    Mono11,
    Mono10,
}

/// Process-wide factories. `D2D` and `DWrite` factories are free-threaded and
/// safe to share across apartments. The WIC factory is deliberately *not*
/// cached here: it is apartment-bound, so every `GfxContext` creates its own
/// instance inside its own COM apartment (see `GfxContext::new`).
struct SharedFactories {
    d2d: ID2D1Factory,
    dwrite: IDWriteFactory,
}

// SAFETY: read-only, process-wide free-threaded COM singletons.
unsafe impl Send for SharedFactories {}
unsafe impl Sync for SharedFactories {}

static SHARED: Mutex<Option<SharedFactories>> = Mutex::new(None);

fn get_or_init_slot<T, R, E>(
    slot: &Mutex<Option<T>>,
    create: impl FnOnce() -> Result<T, E>,
    project: impl FnOnce(&T) -> R,
) -> Result<R, E> {
    let mut guard = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if guard.is_none() {
        let created = create()?;
        *guard = Some(created);
    }
    Ok(project(guard.as_ref().expect("slot initialized")))
}

fn shared_factories() -> windows::core::Result<(ID2D1Factory, IDWriteFactory)> {
    get_or_init_slot(
        &SHARED,
        || unsafe { create_shared_factories() },
        |shared| (shared.d2d.clone(), shared.dwrite.clone()),
    )
}

unsafe fn enable_layout_wrap(layout: &IDWriteTextLayout) {
    let _ = layout.SetWordWrapping(DWRITE_WORD_WRAPPING_EMERGENCY_BREAK);
    let no_trim = DWRITE_TRIMMING {
        granularity: DWRITE_TRIMMING_GRANULARITY_NONE,
        delimiter: 0,
        delimiterCount: 0,
    };
    let _ = layout.SetTrimming(&no_trim, None);
}

unsafe fn create_shared_factories() -> windows::core::Result<SharedFactories> {
    let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_MULTI_THREADED, None)?;
    let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
    Ok(SharedFactories { d2d, dwrite })
}

unsafe fn pick_installed_font(dwrite: &IDWriteFactory, candidates: &[PCWSTR]) -> PCWSTR {
    let mut collection = None;
    if dwrite
        .GetSystemFontCollection(&mut collection, false)
        .is_ok()
    {
        if let Some(col) = collection {
            for &name in candidates {
                let mut idx = 0u32;
                let mut exists = false.into();
                if col.FindFamilyName(name, &mut idx, &mut exists).is_ok() && exists.as_bool() {
                    return name;
                }
            }
        }
    }
    candidates[candidates.len() - 1]
}

pub struct GfxContext {
    pub d2d: ID2D1Factory,
    pub dwrite: IDWriteFactory,
    pub wic: IWICImagingFactory,
    fmt_title_13: IDWriteTextFormat,
    fmt_ui_12: IDWriteTextFormat,
    fmt_ui_12_med: IDWriteTextFormat,
    fmt_ui_115: IDWriteTextFormat,
    fmt_ui_115_med: IDWriteTextFormat,
    fmt_ui_105: IDWriteTextFormat,
    fmt_ui_105_med: IDWriteTextFormat,
    fmt_ui_10: IDWriteTextFormat,
    fmt_mono_13_semi: IDWriteTextFormat,
    fmt_mono_12: IDWriteTextFormat,
    fmt_mono_11: IDWriteTextFormat,
    fmt_mono_10: IDWriteTextFormat,
    /// Declared last so it drops after the apartment-bound WIC factory above.
    _com: win::com::ComGuard,
}

impl GfxContext {
    pub fn new() -> windows::core::Result<Self> {
        // The WIC factory is apartment-bound: it must be created in, and never
        // outlive, the calling thread's COM apartment. D2D/DWrite factories are
        // free-threaded and stay process-wide.
        let com = win::com::ComGuard::sta();
        let (d2d, dwrite) = shared_factories()?;
        let wic: IWICImagingFactory =
            unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_ALL)? };

        unsafe {
            let mk = |family: PCWSTR,
                      weight,
                      size: f32,
                      wrap: bool,
                      line_spacing: Option<(f32, f32)>|
             -> windows::core::Result<IDWriteTextFormat> {
                let f = dwrite.CreateTextFormat(
                    family,
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("zh-CN"),
                )?;
                let _ = f.SetWordWrapping(if wrap {
                    DWRITE_WORD_WRAPPING_WRAP
                } else {
                    DWRITE_WORD_WRAPPING_NO_WRAP
                });
                let trim = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                };
                if let Ok(ellipsis) = dwrite.CreateEllipsisTrimmingSign(&f) {
                    let _ = f.SetTrimming(&trim, &ellipsis);
                }
                if let Some((line_h, baseline)) = line_spacing {
                    let _ = f.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, line_h, baseline);
                }
                Ok(f)
            };

            let ui = pick_installed_font(&dwrite, &[w!("Microsoft YaHei UI"), w!("Segoe UI")]);
            let mono = pick_installed_font(
                &dwrite,
                &[w!("Cascadia Mono"), w!("Consolas"), w!("Courier New")],
            );

            Ok(Self {
                fmt_title_13: mk(ui, DWRITE_FONT_WEIGHT_SEMI_BOLD, 14.5, false, None)?,
                fmt_ui_12: mk(
                    ui,
                    DWRITE_FONT_WEIGHT_REGULAR,
                    12.5,
                    true,
                    Some((18.0, 14.0)),
                )?,
                fmt_ui_12_med: mk(
                    ui,
                    DWRITE_FONT_WEIGHT_MEDIUM,
                    12.5,
                    true,
                    Some((18.0, 14.0)),
                )?,
                fmt_ui_115: mk(ui, DWRITE_FONT_WEIGHT_REGULAR, 12.0, false, None)?,
                fmt_ui_115_med: mk(ui, DWRITE_FONT_WEIGHT_MEDIUM, 12.0, false, None)?,
                fmt_ui_105: mk(ui, DWRITE_FONT_WEIGHT_REGULAR, 11.0, false, None)?,
                fmt_ui_105_med: mk(ui, DWRITE_FONT_WEIGHT_MEDIUM, 11.0, false, None)?,
                fmt_ui_10: mk(ui, DWRITE_FONT_WEIGHT_REGULAR, 10.5, false, None)?,
                fmt_mono_13_semi: mk(mono, DWRITE_FONT_WEIGHT_SEMI_BOLD, 13.5, false, None)?,
                fmt_mono_12: mk(
                    mono,
                    DWRITE_FONT_WEIGHT_REGULAR,
                    12.0,
                    true,
                    Some((17.5, 13.5)),
                )?,
                fmt_mono_11: mk(
                    mono,
                    DWRITE_FONT_WEIGHT_REGULAR,
                    11.5,
                    true,
                    Some((16.5, 12.8)),
                )?,
                fmt_mono_10: mk(mono, DWRITE_FONT_WEIGHT_REGULAR, 10.5, false, None)?,
                d2d,
                dwrite,
                wic,
                _com: com,
            })
        }
    }

    pub fn format(&self, role: FontRole) -> &IDWriteTextFormat {
        match role {
            FontRole::Title13Semi => &self.fmt_title_13,
            FontRole::Ui12 => &self.fmt_ui_12,
            FontRole::Ui12Med => &self.fmt_ui_12_med,
            FontRole::Ui115 => &self.fmt_ui_115,
            FontRole::Ui115Med => &self.fmt_ui_115_med,
            FontRole::Ui105 => &self.fmt_ui_105,
            FontRole::Ui105Med => &self.fmt_ui_105_med,
            FontRole::Ui10 => &self.fmt_ui_10,
            FontRole::Mono13Semi => &self.fmt_mono_13_semi,
            FontRole::Mono12 => &self.fmt_mono_12,
            FontRole::Mono11 => &self.fmt_mono_11,
            FontRole::Mono10 => &self.fmt_mono_10,
        }
    }

    pub fn create_hwnd_target(
        &self,
        hwnd: HWND,
        width_px: u32,
        height_px: u32,
        dpi: f32,
    ) -> windows::core::Result<ID2D1HwndRenderTarget> {
        unsafe {
            let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: dpi,
                dpiY: dpi,
                ..Default::default()
            };
            let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd,
                pixelSize: D2D_SIZE_U {
                    width: width_px.max(1),
                    height: height_px.max(1),
                },
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };
            let rt = self.d2d.CreateHwndRenderTarget(&rt_props, &hwnd_props)?;
            rt.SetDpi(dpi, dpi);
            rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            Ok(rt)
        }
    }

    pub fn measure_text_width(&self, text: &str, role: FontRole) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        unsafe {
            let wide: Vec<u16> = text.encode_utf16().collect();
            if let Ok(layout) = self
                .dwrite
                .CreateTextLayout(&wide, self.format(role), 2000.0, 40.0)
            {
                let mut metrics = Default::default();
                if layout.GetMetrics(&mut metrics).is_ok() {
                    return metrics.widthIncludingTrailingWhitespace;
                }
            }
            text.chars().count() as f32 * 8.0
        }
    }

    pub fn measure_text_height(&self, text: &str, role: FontRole, max_width: f32) -> f32 {
        if text.is_empty() {
            return 18.0;
        }
        unsafe {
            let wide: Vec<u16> = text.encode_utf16().collect();
            if let Ok(layout) =
                self.dwrite
                    .CreateTextLayout(&wide, self.format(role), max_width.max(40.0), 4000.0)
            {
                let mut metrics = Default::default();
                if layout.GetMetrics(&mut metrics).is_ok() {
                    return metrics.height.max(18.0);
                }
            }
            20.0
        }
    }

    pub fn measure_text_height_wrapped(&self, text: &str, role: FontRole, max_width: f32) -> f32 {
        if text.is_empty() {
            return 18.0;
        }
        unsafe {
            let wide: Vec<u16> = text.encode_utf16().collect();
            if let Ok(layout) =
                self.dwrite
                    .CreateTextLayout(&wide, self.format(role), max_width.max(40.0), 16384.0)
            {
                enable_layout_wrap(&layout);
                let mut metrics = Default::default();
                if layout.GetMetrics(&mut metrics).is_ok() {
                    return metrics.height.ceil().max(18.0);
                }
            }
            20.0
        }
    }

    pub fn render_offscreen_png<F>(
        &self,
        dip_w: u32,
        dip_h: u32,
        scale: f32,
        out_png: &Path,
        draw_fn: F,
    ) -> windows::core::Result<()>
    where
        F: FnOnce(&mut Canvas<'_>),
    {
        let (px_w, px_h, bmp) = self.render_offscreen_bitmap(dip_w, dip_h, scale, draw_fn)?;
        unsafe {
            if let Some(parent) = out_png.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let stream = self.wic.CreateStream()?;
            let wide: Vec<u16> = out_png
                .to_string_lossy()
                .encode_utf16()
                .chain(Some(0))
                .collect();
            stream.InitializeFromFilename(PCWSTR(wide.as_ptr()), 0x4000_0000)?;
            let enc = self
                .wic
                .CreateEncoder(&GUID_ContainerFormatPng, ptr::null())?;
            enc.Initialize(&stream, WICBitmapEncoderNoCache)?;
            let mut frame = None;
            let mut pbag = None;
            enc.CreateNewFrame(&mut frame, &mut pbag)?;
            let frame = frame.unwrap();
            frame.Initialize(None)?;
            frame.SetSize(px_w, px_h)?;
            let mut pf = GUID_WICPixelFormat32bppPBGRA;
            frame.SetPixelFormat(&mut pf)?;
            frame.WriteSource(&bmp, ptr::null())?;
            frame.Commit()?;
            enc.Commit()?;
        }
        Ok(())
    }

    /// Renders offscreen and returns straight (non-premultiplied) RGBA pixels.
    /// The PNG golden baseline is decoded through the exact same WIC format
    /// conversion, so the comparison is bit-exact without re-encoding.
    pub fn render_offscreen_rgba<F>(
        &self,
        dip_w: u32,
        dip_h: u32,
        scale: f32,
        draw_fn: F,
    ) -> windows::core::Result<(u32, u32, Vec<u8>)>
    where
        F: FnOnce(&mut Canvas<'_>),
    {
        let (px_w, px_h, bmp) = self.render_offscreen_bitmap(dip_w, dip_h, scale, draw_fn)?;
        unsafe {
            let conv = self.wic.CreateFormatConverter()?;
            conv.Initialize(
                &bmp,
                &GUID_WICPixelFormat32bppRGBA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )?;
            let stride = px_w * 4;
            let mut buf = vec![0u8; (stride * px_h) as usize];
            conv.CopyPixels(ptr::null(), stride, &mut buf)?;
            Ok((px_w, px_h, buf))
        }
    }

    fn render_offscreen_bitmap<F>(
        &self,
        dip_w: u32,
        dip_h: u32,
        scale: f32,
        draw_fn: F,
    ) -> windows::core::Result<(u32, u32, windows::Win32::Graphics::Imaging::IWICBitmap)>
    where
        F: FnOnce(&mut Canvas<'_>),
    {
        unsafe {
            let px_w = ((dip_w as f32) * scale).round() as u32;
            let px_h = ((dip_h as f32) * scale).round() as u32;
            let bmp = self.wic.CreateBitmap(
                px_w,
                px_h,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapCacheOnDemand,
            )?;
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0 * scale,
                dpiY: 96.0 * scale,
                ..Default::default()
            };
            let rt = self.d2d.CreateWicBitmapRenderTarget(&bmp, &props)?;
            rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let mut thumbs = ThumbCache::new();
            rt.BeginDraw();
            {
                let mut canvas = Canvas::new(self, &rt, &mut thumbs);
                draw_fn(&mut canvas);
            }
            rt.EndDraw(None, None)?;
            Ok((px_w, px_h, bmp))
        }
    }

    /// Renders at 1.0x and samples the alpha of the four outer corners plus the
    /// centre (`top_left, top_right, bottom_left, bottom_right, center`).
    pub fn sample_offscreen_corner_alphas<F>(
        &self,
        dip_w: u32,
        dip_h: u32,
        draw_fn: F,
    ) -> windows::core::Result<[u8; 5]>
    where
        F: FnOnce(&mut Canvas<'_>),
    {
        unsafe {
            let bmp = self.wic.CreateBitmap(
                dip_w,
                dip_h,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapCacheOnDemand,
            )?;
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                ..Default::default()
            };
            let rt = self.d2d.CreateWicBitmapRenderTarget(&bmp, &props)?;
            rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let mut thumbs = ThumbCache::new();
            rt.BeginDraw();
            {
                let mut canvas = Canvas::new(self, &rt, &mut thumbs);
                draw_fn(&mut canvas);
            }
            rt.EndDraw(None, None)?;

            let stride = dip_w * 4;
            let mut buf = vec![0u8; (stride * dip_h) as usize];
            bmp.CopyPixels(ptr::null(), stride, &mut buf)?;
            let alpha_at = |x: u32, y: u32| -> u8 {
                let idx = (y * stride + x * 4 + 3) as usize;
                buf[idx]
            };
            Ok([
                alpha_at(0, 0),
                alpha_at(dip_w - 1, 0),
                alpha_at(0, dip_h - 1),
                alpha_at(dip_w - 1, dip_h - 1),
                alpha_at(dip_w / 2, dip_h / 2),
            ])
        }
    }
}

pub fn load_d2d_bitmap_scaled(
    wic: &IWICImagingFactory,
    rt: &ID2D1RenderTarget,
    path: &Path,
    max_width: u32,
) -> Option<(ID2D1Bitmap, u32, u32)> {
    unsafe {
        let wide: Vec<u16> = path
            .to_string_lossy()
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let decoder = wic
            .CreateDecoderFromFilename(
                PCWSTR(wide.as_ptr()),
                None,
                windows::Win32::Foundation::GENERIC_READ,
                WICDecodeMetadataCacheOnLoad,
            )
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let (mut w, mut h) = (0u32, 0u32);
        frame.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 {
            return None;
        }

        let conv = wic.CreateFormatConverter().ok()?;
        if max_width > 0 && w > max_width {
            let new_h = ((h as f64) * (max_width as f64 / w as f64))
                .round()
                .max(1.0) as u32;
            let scaler = wic.CreateBitmapScaler().ok()?;
            scaler
                .Initialize(&frame, max_width, new_h, WICBitmapInterpolationModeFant)
                .ok()?;
            conv.Initialize(
                &scaler,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;
            w = max_width;
            h = new_h;
        } else {
            conv.Initialize(
                &frame,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;
        }

        let bmp = rt.CreateBitmapFromWicBitmap(&conv, None).ok()?;
        Some((bmp, w, h))
    }
}

#[inline]
pub fn d2d_color(c: Rgba) -> D2D1_COLOR_F {
    let (r, g, b, a) = c.to_f32_tuple();
    D2D1_COLOR_F { r, g, b, a }
}

pub struct Canvas<'a> {
    pub gfx: &'a GfxContext,
    pub rt: &'a ID2D1RenderTarget,
    pub thumbs: &'a mut ThumbCache,
    primary_brush: RefCell<Option<ID2D1SolidColorBrush>>,
    effect_brushes: RefCell<HashMap<u32, ID2D1SolidColorBrush>>,
    layer_pool: RefCell<Vec<ID2D1Layer>>,
    layer_stack: RefCell<Vec<ID2D1Layer>>,
}

impl<'a> Canvas<'a> {
    pub fn new(gfx: &'a GfxContext, rt: &'a ID2D1RenderTarget, thumbs: &'a mut ThumbCache) -> Self {
        Self {
            gfx,
            rt,
            thumbs,
            primary_brush: RefCell::new(None),
            effect_brushes: RefCell::new(HashMap::new()),
            layer_pool: RefCell::new(Vec::new()),
            layer_stack: RefCell::new(Vec::new()),
        }
    }

    /// Reuses a single mutable brush updated via `SetColor` so normal draw
    /// primitives do not allocate a fresh COM brush per color.
    fn with_primary_brush(&self, color: Rgba, draw: impl FnOnce(&ID2D1SolidColorBrush)) {
        let d2d_col = d2d_color(color);
        let mut slot = self.primary_brush.borrow_mut();
        let brush = if let Some(brush) = slot.as_ref() {
            unsafe {
                brush.SetColor(&d2d_col);
            }
            brush
        } else {
            let Ok(created) = (unsafe { self.rt.CreateSolidColorBrush(&d2d_col, None) }) else {
                return;
            };
            slot.insert(created)
        };
        draw(brush);
    }

    /// Distinct brushes per syntax color are required for `IDWriteTextLayout::SetDrawingEffect`.
    fn effect_brush(&self, color: Rgba) -> Option<ID2D1SolidColorBrush> {
        let key = u32::from_le_bytes([color.r, color.g, color.b, color.a]);
        if let Some(b) = self.effect_brushes.borrow().get(&key) {
            return Some(b.clone());
        }
        let b = unsafe {
            self.rt
                .CreateSolidColorBrush(&d2d_color(color), None)
                .ok()?
        };
        self.effect_brushes.borrow_mut().insert(key, b.clone());
        Some(b)
    }

    pub fn clear(&self, color: Rgba) {
        unsafe {
            self.rt.Clear(Some(&d2d_color(color)));
        }
    }

    pub fn push_clip(&self, rect: RectF) {
        unsafe {
            self.rt
                .PushAxisAlignedClip(&rect.to_d2d(), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }
    }

    pub fn pop_clip(&self) {
        unsafe {
            self.rt.PopAxisAlignedClip();
        }
    }

    /// Pushes a true anti-aliased rounded-rectangle geometric clip mask via a
    /// (reused) Direct2D layer. Returns true if a layer was pushed; the caller
    /// MUST pair it with `pop_rounded_clip`.
    pub fn push_rounded_clip(&self, rect: RectF, radius: f32) -> bool {
        if radius <= 0.5 {
            return false;
        }
        unsafe {
            let rr = D2D1_ROUNDED_RECT {
                rect: rect.to_d2d(),
                radiusX: radius,
                radiusY: radius,
            };
            let Ok(geom) = self.gfx.d2d.CreateRoundedRectangleGeometry(&rr) else {
                return false;
            };
            let layer = match self.layer_pool.borrow_mut().pop() {
                Some(layer) => layer,
                None => {
                    let Ok(layer) = self.rt.CreateLayer(None) else {
                        return false;
                    };
                    layer
                }
            };
            let mask: ID2D1Geometry = geom.into();
            let params = D2D1_LAYER_PARAMETERS {
                contentBounds: rect.to_d2d(),
                geometricMask: ManuallyDrop::new(Some(mask)),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: windows::Foundation::Numerics::Matrix3x2 {
                    M11: 1.0,
                    M12: 0.0,
                    M21: 0.0,
                    M22: 1.0,
                    M31: 0.0,
                    M32: 0.0,
                },
                opacity: 1.0,
                opacityBrush: ManuallyDrop::new(None),
                layerOptions: D2D1_LAYER_OPTIONS_NONE,
            };
            self.rt.PushLayer(&params, &layer);
            // PushLayer AddRef'd the mask; release the temporary reference.
            let mut m = params.geometricMask;
            ManuallyDrop::drop(&mut m);
            self.layer_stack.borrow_mut().push(layer);
            true
        }
    }

    pub fn pop_rounded_clip(&self) {
        unsafe {
            self.rt.PopLayer();
        }
        if let Some(layer) = self.layer_stack.borrow_mut().pop() {
            self.layer_pool.borrow_mut().push(layer);
        }
    }

    pub fn fill_rect(&self, rect: RectF, color: Rgba) {
        self.with_primary_brush(color, |b| unsafe {
            self.rt.FillRectangle(&rect.to_d2d(), b);
        });
    }

    /// Draws a horizontal linear gradient fill from `left` to `right`.
    pub fn fill_horizontal_fade(&self, rect: RectF, left: Rgba, right: Rgba) {
        if rect.w <= 0.5 || rect.h <= 0.5 {
            return;
        }
        unsafe {
            let stops = [
                D2D1_GRADIENT_STOP {
                    position: 0.0,
                    color: d2d_color(left),
                },
                D2D1_GRADIENT_STOP {
                    position: 1.0,
                    color: d2d_color(right),
                },
            ];
            let Ok(collection) = self.rt.CreateGradientStopCollection(
                &stops,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            ) else {
                return;
            };
            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: D2D_POINT_2F {
                    x: rect.x,
                    y: rect.y,
                },
                endPoint: D2D_POINT_2F {
                    x: rect.x + rect.w,
                    y: rect.y,
                },
            };
            let Ok(brush) = self.rt.CreateLinearGradientBrush(&props, None, &collection) else {
                return;
            };
            self.rt.FillRectangle(&rect.to_d2d(), &brush);
        }
    }

    pub fn fill_rounded(&self, rect: RectF, radius: f32, color: Rgba) {
        let rr = D2D1_ROUNDED_RECT {
            rect: rect.to_d2d(),
            radiusX: radius,
            radiusY: radius,
        };
        self.with_primary_brush(color, |b| unsafe {
            self.rt.FillRoundedRectangle(&rr, b);
        });
    }

    pub fn stroke_rounded(&self, rect: RectF, radius: f32, width: f32, color: Rgba) {
        let rr = D2D1_ROUNDED_RECT {
            rect: rect.to_d2d(),
            radiusX: radius,
            radiusY: radius,
        };
        self.with_primary_brush(color, |b| unsafe {
            self.rt.DrawRoundedRectangle(&rr, b, width, None);
        });
    }

    pub fn fill_circle(&self, cx: f32, cy: f32, r: f32, color: Rgba) {
        let el = D2D1_ELLIPSE {
            point: D2D_POINT_2F { x: cx, y: cy },
            radiusX: r,
            radiusY: r,
        };
        self.with_primary_brush(color, |b| unsafe {
            self.rt.FillEllipse(&el, b);
        });
    }

    pub fn stroke_circle(&self, cx: f32, cy: f32, r: f32, stroke: f32, color: Rgba) {
        let el = D2D1_ELLIPSE {
            point: D2D_POINT_2F { x: cx, y: cy },
            radiusX: r,
            radiusY: r,
        };
        self.with_primary_brush(color, |b| unsafe {
            self.rt.DrawEllipse(&el, b, stroke, None);
        });
    }

    pub fn draw_line(&self, x1: f32, y1: f32, x2: f32, y2: f32, stroke: f32, color: Rgba) {
        self.with_primary_brush(color, |b| unsafe {
            self.rt.DrawLine(
                D2D_POINT_2F { x: x1, y: y1 },
                D2D_POINT_2F { x: x2, y: y2 },
                b,
                stroke,
                None,
            );
        });
    }

    /// Fills a closed polygon defined by three or more `(x, y)` points.
    pub fn fill_polygon(&self, pts: &[(f32, f32)], color: Rgba) {
        if pts.len() < 3 {
            return;
        }
        unsafe {
            let Ok(geom) = self.gfx.d2d.CreatePathGeometry() else {
                return;
            };
            let Ok(sink) = geom.Open() else {
                return;
            };
            sink.BeginFigure(
                D2D_POINT_2F {
                    x: pts[0].0,
                    y: pts[0].1,
                },
                D2D1_FIGURE_BEGIN_FILLED,
            );
            let rest: Vec<D2D_POINT_2F> = pts[1..]
                .iter()
                .map(|&(x, y)| D2D_POINT_2F { x, y })
                .collect();
            sink.AddLines(&rest);
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            if sink.Close().is_err() {
                return;
            }
            self.with_primary_brush(color, |b| {
                self.rt.FillGeometry(&geom, b, None);
            });
        }
    }

    pub fn draw_text(
        &self,
        text: &str,
        rect: RectF,
        role: FontRole,
        color: Rgba,
        align: TextAlign,
        v_center: bool,
    ) {
        self.draw_text_impl(text, rect, role, color, align, v_center, false);
    }

    pub fn draw_text_wrapped(
        &self,
        text: &str,
        rect: RectF,
        role: FontRole,
        color: Rgba,
        align: TextAlign,
        v_center: bool,
    ) {
        self.draw_text_impl(text, rect, role, color, align, v_center, true);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text_impl(
        &self,
        text: &str,
        rect: RectF,
        role: FontRole,
        color: Rgba,
        align: TextAlign,
        v_center: bool,
        wrap: bool,
    ) {
        if text.is_empty() || rect.w <= 1.0 || rect.h <= 1.0 {
            return;
        }
        let fmt = self.gfx.format(role);
        let wide: Vec<u16> = text.encode_utf16().collect();
        self.with_primary_brush(color, |b| unsafe {
            if let Ok(layout) = self.gfx.dwrite.CreateTextLayout(&wide, fmt, rect.w, rect.h) {
                if wrap {
                    enable_layout_wrap(&layout);
                }
                let ta = match align {
                    TextAlign::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                    TextAlign::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                    TextAlign::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
                };
                let _ = layout.SetTextAlignment(ta);
                let _ = layout.SetParagraphAlignment(if v_center {
                    DWRITE_PARAGRAPH_ALIGNMENT_CENTER
                } else {
                    DWRITE_PARAGRAPH_ALIGNMENT_NEAR
                });
                self.rt.DrawTextLayout(
                    D2D_POINT_2F {
                        x: rect.x,
                        y: rect.y,
                    },
                    &layout,
                    b,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                );
            } else {
                self.rt.DrawText(
                    &wide,
                    fmt,
                    &rect.to_d2d(),
                    b,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
        });
    }

    pub fn draw_colored_runs(&self, runs: &[(&str, Rgba)], rect: RectF, role: FontRole) {
        self.draw_colored_runs_impl(runs, rect, role, false);
    }

    pub fn draw_colored_runs_wrapped(&self, runs: &[(&str, Rgba)], rect: RectF, role: FontRole) {
        self.draw_colored_runs_impl(runs, rect, role, true);
    }

    fn draw_colored_runs_impl(
        &self,
        runs: &[(&str, Rgba)],
        rect: RectF,
        role: FontRole,
        wrap: bool,
    ) {
        if runs.is_empty() || rect.w <= 1.0 || rect.h <= 1.0 {
            return;
        }
        let mut full_text = String::new();
        let mut ranges: Vec<(u32, u32, Rgba)> = Vec::with_capacity(runs.len());
        let mut utf16_pos = 0u32;
        for &(seg, col) in runs {
            let len16 = seg.encode_utf16().count() as u32;
            if len16 > 0 {
                full_text.push_str(seg);
                ranges.push((utf16_pos, len16, col));
                utf16_pos += len16;
            }
        }
        if full_text.is_empty() {
            return;
        }
        let fmt = self.gfx.format(role);
        unsafe {
            let wide: Vec<u16> = full_text.encode_utf16().collect();
            let Ok(layout): windows::core::Result<IDWriteTextLayout> =
                self.gfx.dwrite.CreateTextLayout(&wide, fmt, rect.w, rect.h)
            else {
                return;
            };
            if wrap {
                enable_layout_wrap(&layout);
            }
            let _ = layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
            let _ = layout.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR);

            // Reuse pooled brushes; distinct brushes per unique syntax colour.
            for &(start, len, col) in &ranges {
                let Some(brush) = self.effect_brush(col) else {
                    continue;
                };
                let tr = windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_RANGE {
                    startPosition: start,
                    length: len,
                };
                let _ = layout.SetDrawingEffect(&brush, tr);
            }

            if let Some(default_b) = self.effect_brush(ranges[0].2) {
                self.rt.DrawTextLayout(
                    D2D_POINT_2F {
                        x: rect.x,
                        y: rect.y,
                    },
                    &layout,
                    &default_b,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                );
            }
        }
    }

    pub fn draw_image_fit(&mut self, path: &str, dest: RectF, max_decode_w: u32) -> bool {
        let Some((bmp, bw, bh)) = self
            .thumbs
            .get_or_load(self.gfx, self.rt, path, max_decode_w)
        else {
            return false;
        };
        self.draw_bitmap_fit(&bmp, bw, bh, dest, true);
        true
    }

    /// Draws a small source application icon from the dedicated icon cache.
    pub fn draw_app_icon(&mut self, path: &str, dest: RectF) -> bool {
        let Some((bmp, bw, bh)) = self.thumbs.get_or_load_icon(self.gfx, self.rt, path, 48) else {
            return false;
        };
        self.draw_bitmap_fit(&bmp, bw, bh, dest, false);
        true
    }

    fn draw_bitmap_fit(&self, bmp: &ID2D1Bitmap, bw: u32, bh: u32, dest: RectF, cap_at_1x: bool) {
        if bw == 0 || bh == 0 {
            return;
        }
        let mut scale = (dest.w / bw as f32).min(dest.h / bh as f32);
        if cap_at_1x {
            scale = scale.min(1.0);
        }
        let dw = bw as f32 * scale;
        let dh = bh as f32 * scale;
        let dx = dest.x + (dest.w - dw) * 0.5;
        let dy = dest.y + (dest.h - dh) * 0.5;
        let draw_rect = RectF::new(dx, dy, dw, dh).to_d2d();
        unsafe {
            self.rt.DrawBitmap(
                bmp,
                Some(&draw_rect),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            );
        }
    }

    pub fn draw_image_cover(&mut self, path: &str, dest: RectF, max_decode_w: u32) -> bool {
        let Some((bmp, bw, bh)) = self
            .thumbs
            .get_or_load(self.gfx, self.rt, path, max_decode_w)
        else {
            return false;
        };
        if bw == 0 || bh == 0 {
            return false;
        }
        let scale = (dest.w / bw as f32).max(dest.h / bh as f32);
        let dw = bw as f32 * scale;
        let dh = bh as f32 * scale;
        let dx = dest.x + (dest.w - dw) * 0.5;
        let dy = dest.y + (dest.h - dh) * 0.5;
        let draw_rect = RectF::new(dx, dy, dw, dh).to_d2d();
        unsafe {
            self.rt.DrawBitmap(
                &bmp,
                Some(&draw_rect),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            );
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_slot_retries_after_initial_error_then_reuses_success() {
        let slot: Mutex<Option<usize>> = Mutex::new(None);
        let mut calls = 0usize;

        let first = get_or_init_slot(
            &slot,
            || {
                calls += 1;
                Err::<usize, &'static str>("com not initialized")
            },
            |v| *v,
        );
        assert_eq!(first, Err("com not initialized"));
        assert_eq!(calls, 1);

        let second = get_or_init_slot(
            &slot,
            || {
                calls += 1;
                Ok::<usize, &'static str>(42)
            },
            |v| *v,
        );
        assert_eq!(second, Ok(42));
        assert_eq!(calls, 2);

        let third = get_or_init_slot(
            &slot,
            || {
                calls += 1;
                Ok::<usize, &'static str>(99)
            },
            |v| *v,
        );
        assert_eq!(third, Ok(42));
        assert_eq!(calls, 2);
    }
}
