//! Hover preview popup (Wave 2-C).
//!
//! Audit items addressed here:
//!
//! - **M-03** every layered render goes through one recovery path: a failed
//!   `render_and_present` (device loss, surface invalidation) drops the
//!   `LayeredSurface` and rebuilds it once instead of leaving a permanently
//!   black or crashing popup;
//! - **R-12** the process-wide D2D / DWrite / WIC factories are reused through
//!   [`GfxContext`] instead of creating a fresh factory set per window, and the
//!   *same* card (id + modification fingerprint) is painted at most once — the
//!   popup is not re-decoded or re-tokenised on every mouse move. Hiding the
//!   popup releases the `LayeredSurface` immediately so it does not sit on a
//!   full-window DIB while invisible.
//!
//! Painting is 100% delegated to the frozen
//! [`crate::views::preview_paint`] functions: this module owns window lifetime,
//! placement, caching and surface management only.

use std::collections::hash_map::DefaultHasher;
use std::fmt;
use std::hash::{Hash, Hasher};

use domain::models::{BackdropMode, MonitorStrategy, ThemeKind};
use win::window_fx::get_target_monitor_bounds;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, SetWindowPos, ShowWindow,
    CS_HREDRAW, CS_VREDRAW, HWND_TOPMOST, MA_NOACTIVATE, SWP_NOACTIVATE, SW_HIDE,
    SW_SHOWNOACTIVATE, WM_MOUSEACTIVATE, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::contracts::RectF;
use crate::gfx::{Canvas, GfxContext, LayeredSurface, ThumbCache};
use crate::host::types::PreviewRequest;
use crate::views::preview_paint::{compute_preview_dip_size, render_preview_card};
use crate::views::widgets::ThemeRuntime;

static PREVIEW_CLASS: std::sync::Once = std::sync::Once::new();
const PREVIEW_CLASS_NAME: PCWSTR = w!("ClipVertexHoverPreviewPopup");

/// Outer shadow padding baked into the frozen preview layout (DIP).
const SHADOW_PAD: f32 = 5.0;

/// Identity of the card currently painted into the layered surface. When two
/// consecutive `show` calls agree on this key the popup is only re-positioned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct PreviewCacheKey {
    card_id: i64,
    fingerprint: u64,
}

impl PreviewCacheKey {
    fn new(request: &PreviewRequest, is_masked: bool) -> Self {
        let mut hasher = DefaultHasher::new();
        let card = &request.card;
        card.content.hash(&mut hasher);
        card.ocr_text.hash(&mut hasher);
        card.custom_tag.hash(&mut hasher);
        card.note.hash(&mut hasher);
        card.missing_files.hash(&mut hasher);
        card.file_icon_paths.hash(&mut hasher);
        card.summary.hash(&mut hasher);
        card.source_app.hash(&mut hasher);
        card.created_at.hash(&mut hasher);
        card.is_pinned.hash(&mut hasher);
        card.full_image_path.hash(&mut hasher);
        is_masked.hash(&mut hasher);
        request.theme.as_str().hash(&mut hasher);
        request.backdrop.as_str().hash(&mut hasher);
        request.window_opacity.to_bits().hash(&mut hasher);
        request.lang.hash(&mut hasher);
        request.auto_mask.hash(&mut hasher);
        request.revealed.hash(&mut hasher);
        request.dpi_scale.to_bits().hash(&mut hasher);
        Self {
            card_id: card.id,
            fingerprint: hasher.finish(),
        }
    }
}

/// Owns the preview popup window, its layered surface and decoded image cache.
pub struct PreviewWindow {
    hwnd: Option<HWND>,
    surface: Option<LayeredSurface>,
    thumbs: ThumbCache,
    gfx: Option<GfxContext>,
    visible: bool,
    kbd_mode: bool,
    shown_card_id: Option<i64>,
    cache_key: Option<PreviewCacheKey>,
    /// Computed layout for `cache_key`, reused while the same card is shown so
    /// the popup never re-probes image metadata on pointer moves.
    dip_size: Option<(f32, f32)>,
    last_placement: Option<(i32, i32, u32, u32)>,
}

impl Default for PreviewWindow {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for PreviewWindow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreviewWindow")
            .field("hwnd", &self.hwnd)
            .field("visible", &self.visible)
            .field("shown_card_id", &self.shown_card_id)
            .field("has_surface", &self.surface.is_some())
            .finish()
    }
}

impl PreviewWindow {
    pub fn new() -> Self {
        Self {
            hwnd: None,
            surface: None,
            thumbs: ThumbCache::new(),
            gfx: None,
            visible: false,
            kbd_mode: false,
            shown_card_id: None,
            cache_key: None,
            dip_size: None,
            last_placement: None,
        }
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    pub fn is_kbd_preview(&self) -> bool {
        self.visible && self.kbd_mode
    }

    /// Shows (or updates in place) the popup from keyboard navigation (`Space` + arrows).
    pub fn show_kbd(&mut self, request: PreviewRequest) {
        self.kbd_mode = true;
        self.show(request);
    }

    pub fn shown_card_id(&self) -> Option<i64> {
        if self.visible {
            self.shown_card_id
        } else {
            None
        }
    }

    /// Shows (or re-positions) the popup for `request`.
    pub fn show(&mut self, request: PreviewRequest) {
        let is_masked = compute_is_masked(&request);
        let cache_key = PreviewCacheKey::new(&request, is_masked);

        if self.gfx.is_none() {
            self.gfx = GfxContext::new().ok();
        }

        let same_card = self.cache_key == Some(cache_key);
        // Reuse the cached layout (and its single WIC metadata probe) when the
        // very same card is still on screen.
        let (dip_w, dip_h) = match (same_card, self.dip_size) {
            (true, Some(size)) => size,
            _ => {
                let Some(gfx) = self.gfx.as_ref() else {
                    return;
                };
                compute_preview_dip_size(gfx, &request.card, is_masked)
            }
        };
        let dpi_scale = request.dpi_scale.max(0.5);
        let px_w = (dip_w * dpi_scale).round().max(80.0) as u32;
        let px_h = (dip_h * dpi_scale).round().max(80.0) as u32;

        let Some(hwnd) = self.ensure_window() else {
            return;
        };
        let (popup_x, popup_y) = compute_placement(&request, px_w as i32, px_h as i32, dpi_scale);
        let placement = (popup_x, popup_y, px_w, px_h);

        // Paint only when the card itself (or its presentation inputs) changed.
        let needs_render = !same_card || self.surface.is_none();
        if !self.visible && self.last_placement != Some(placement) {
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    popup_x,
                    popup_y,
                    px_w as i32,
                    px_h as i32,
                    SWP_NOACTIVATE,
                );
            }
        }
        if needs_render {
            let theme = request.theme;
            let backdrop = request.backdrop;
            let opacity = request.window_opacity;
            let lang = request.lang.clone();
            let card = &request.card;

            let Self {
                surface,
                thumbs,
                gfx,
                ..
            } = self;
            let rendered = Self::render_with_recovery(
                surface,
                gfx,
                thumbs,
                hwnd,
                dpi_scale,
                (px_w, px_h),
                |canvas| {
                    let runtime = theme_runtime(theme, backdrop, opacity);
                    render_preview_card(canvas, &runtime, &lang, card, is_masked, dip_w, dip_h);
                },
            );
            if !rendered {
                // Never leave a half-initialised or stale popup on screen.
                self.hide();
                return;
            }
        }

        if self.visible && self.last_placement != Some(placement) {
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    popup_x,
                    popup_y,
                    px_w as i32,
                    px_h as i32,
                    SWP_NOACTIVATE,
                );
            }
        }

        if !self.visible {
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
        }
        self.visible = true;
        self.shown_card_id = Some(request.card.id);
        self.cache_key = Some(cache_key);
        self.dip_size = Some((dip_w, dip_h));
        self.last_placement = Some(placement);
    }

    /// Hides the popup and immediately releases the backing layered surface.
    pub fn hide(&mut self) {
        if let Some(hwnd) = self.hwnd {
            if self.visible {
                unsafe {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
            }
        }
        self.visible = false;
        self.kbd_mode = false;
        self.shown_card_id = None;
        self.cache_key = None;
        self.dip_size = None;
        self.last_placement = None;
        self.surface = None;
        self.thumbs.clear();
    }

    /// Destroys the native window; the object stays reusable.
    pub fn destroy(&mut self) {
        self.hide();
        if let Some(hwnd) = self.hwnd.take() {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        self.gfx = None;
    }

    fn ensure_window(&mut self) -> Option<HWND> {
        if let Some(hwnd) = self.hwnd {
            if !hwnd.0.is_null() {
                return Some(hwnd);
            }
        }
        unsafe {
            let instance = GetModuleHandleW(None).ok()?;
            PREVIEW_CLASS.call_once(|| {
                let class = WNDCLASSW {
                    style: CS_HREDRAW | CS_VREDRAW,
                    lpfnWndProc: Some(preview_wnd_proc),
                    hInstance: instance.into(),
                    lpszClassName: PREVIEW_CLASS_NAME,
                    ..Default::default()
                };
                let _ = RegisterClassW(&class);
            });

            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_LAYERED
                    | WS_EX_NOACTIVATE
                    | WS_EX_TRANSPARENT,
                PREVIEW_CLASS_NAME,
                w!("ClipVertex Preview"),
                WS_POPUP,
                -32000,
                -32000,
                320,
                160,
                None,
                None,
                instance,
                None,
            )
            .ok()?;
            self.hwnd = Some(hwnd);
            Some(hwnd)
        }
    }

    /// Renders into the layered surface, rebuilding it once on device loss.
    fn render_with_recovery<F>(
        surface: &mut Option<LayeredSurface>,
        gfx: &Option<GfxContext>,
        thumbs: &mut ThumbCache,
        hwnd: HWND,
        dpi_scale: f32,
        px: (u32, u32),
        mut draw: F,
    ) -> bool
    where
        F: FnMut(&mut Canvas<'_>),
    {
        for _ in 0..2 {
            if surface.is_none() {
                let Some(context) = gfx.as_ref() else {
                    return false;
                };
                match LayeredSurface::new(context, px.0, px.1) {
                    Ok(created) => *surface = Some(created),
                    Err(_) => return false,
                }
            }
            let Some(context) = gfx.as_ref() else {
                return false;
            };
            let Some(target) = surface.as_mut() else {
                return false;
            };
            if target.ensure_size(px.0, px.1).is_err() {
                thumbs.clear();
                *surface = None;
                continue;
            }
            match target.render_and_present(hwnd, context, thumbs, dpi_scale, &mut draw) {
                Ok(()) => return true,
                // `D2DERR_RECREATE_TARGET` (or any other device loss): clear
                // target-bound bitmaps first, then drop the surface and retry.
                Err(_) => {
                    thumbs.clear();
                    *surface = None;
                }
            }
        }
        false
    }
}

impl Drop for PreviewWindow {
    fn drop(&mut self) {
        self.destroy();
    }
}

unsafe extern "system" fn preview_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// Mirrors the reference masking decision using the host-precomputed view data.
fn compute_is_masked(request: &PreviewRequest) -> bool {
    !request.card.is_image()
        && !request.card.is_file()
        && request.auto_mask
        && !request.revealed
        && request.card.sensitive.is_some()
}

fn theme_runtime(theme: ThemeKind, backdrop: BackdropMode, window_opacity: f64) -> ThemeRuntime {
    ThemeRuntime::from_parts(theme.as_str(), backdrop.as_str(), window_opacity)
}

/// Resolves the work area of the monitor containing the owner window centre,
/// falling back safely if headless or offscreen.
fn work_area_for_owner(owner_rect_px: (i32, i32, i32, i32)) -> RECT {
    let (owner_left, owner_top, owner_w, owner_h) = owner_rect_px;
    let center = POINT {
        x: owner_left.saturating_add(owner_w / 2),
        y: owner_top.saturating_add(owner_h / 2),
    };
    unsafe {
        let monitor = MonitorFromPoint(center, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !monitor.is_invalid() && GetMonitorInfoW(monitor, &mut info).as_bool() {
            return info.rcWork;
        }
    }
    get_target_monitor_bounds(MonitorStrategy::PrimaryOnly).work_rect
}

/// Pure placement calculation inside a known monitor `work` rectangle.
///
/// `owner_rect_px` uses `(owner_left, owner_top, owner_w, owner_h)`.
pub fn compute_placement_in_work(
    work: RECT,
    owner_rect_px: (i32, i32, i32, i32),
    card_rect_dip: RectF,
    dock_left: bool,
    is_centered: bool,
    popup_px: (i32, i32),
    dpi_scale: f32,
) -> (i32, i32) {
    let (owner_left, owner_top, owner_w, _) = owner_rect_px;
    let owner_right = owner_left + owner_w;
    let (px_w, px_h) = popup_px;
    let gap = (8.0 * dpi_scale).round() as i32;
    let margin = (8.0 * dpi_scale).round() as i32;

    let place_right = owner_right + gap;
    let place_left = owner_left - px_w - gap;

    let popup_x = if is_centered {
        let prefer_right = card_rect_dip.x + card_rect_dip.w * 0.5 > 360.0;
        if prefer_right {
            if place_right + px_w <= work.right - margin {
                place_right
            } else if place_left >= work.left + margin {
                place_left
            } else {
                (work.right - px_w - margin).max(work.left + margin)
            }
        } else if place_left >= work.left + margin {
            place_left
        } else if place_right + px_w <= work.right - margin {
            place_right
        } else {
            work.left + margin
        }
    } else if dock_left {
        if place_right + px_w <= work.right - margin {
            place_right
        } else {
            (work.right - px_w - margin).max(work.left + margin)
        }
    } else if place_left >= work.left + margin {
        place_left
    } else if place_right + px_w <= work.right - margin {
        place_right
    } else {
        work.left + margin
    };

    let card_top = owner_top + (card_rect_dip.y * dpi_scale).round() as i32;
    let min_y = work.top + margin;
    let max_y = (work.bottom - px_h - margin).max(min_y);
    let popup_y = (card_top - (SHADOW_PAD * dpi_scale).round() as i32).clamp(min_y, max_y);
    (popup_x, popup_y)
}

/// Reference placement: beside the owning window, clamped to the work area.
fn compute_placement(request: &PreviewRequest, px_w: i32, px_h: i32, dpi_scale: f32) -> (i32, i32) {
    let work = work_area_for_owner(request.owner_rect_px);
    compute_placement_in_work(
        work,
        request.owner_rect_px,
        request.card_rect_dip,
        request.dock_left,
        request.is_centered,
        (px_w, px_h),
        dpi_scale,
    )
}
