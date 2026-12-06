//! Pinned image windows (Wave 2-C).
//!
//! Audit items addressed here:
//!
//! - **M-01** the window state lives in an `Rc<RefCell<PinState>>` stored in
//!   `GWLP_USERDATA` and is only ever touched through `try_borrow_mut()`. The
//!   `WM_LBUTTONDOWN` handler snapshots the hit test, *drops the borrow*, and
//!   only then starts the `WM_NCLBUTTONDOWN` system drag, so the nested move
//!   loop can never observe a second `&mut` alias (the old UAF);
//! - **R-10** [`PinWindowManager`] tracks every live window and destroys them
//!   all on host exit;
//! - **R-12** the process-wide graphics factories are reused through
//!   [`GfxContext`] instead of a fresh D2D/DWrite/WIC set per window;
//! - **R-14/monitor** `WM_DPICHANGED` is honoured so dragging a pin between
//!   monitors at different scale factors re-renders at the right size.
//!
//! Painting is delegated to the frozen [`crate::views::pin_paint`] overlay.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Once;

use domain::models::{BackdropMode, MonitorStrategy};
use domain::theme::Rgba;
use win::window_fx::{apply_window_backdrop, get_target_monitor_bounds};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D_SIZE_U};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap, ID2D1HwndRenderTarget, ID2D1RenderTarget, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_CONTROL, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetWindowLongPtrW,
    GetWindowRect, IsWindow, LoadCursorW, RegisterClassW, SendMessageW, SetLayeredWindowAttributes,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA,
    HTCAPTION, HWND_TOPMOST, IDC_SIZEALL, LWA_ALPHA, SWP_NOACTIVATE, SWP_NOZORDER, SW_SHOW,
    WM_DESTROY, WM_DPICHANGED, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_NCDESTROY, WM_NCLBUTTONDOWN, WM_PAINT, WM_RBUTTONUP, WM_SIZE, WNDCLASSW,
    WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::gfx::{d2d_color, load_d2d_bitmap_scaled, Canvas, GfxContext, RectF, ThumbCache};
use crate::host::types::PinWindowHandle;
use crate::views::pin_paint::paint_pin_overlay;

static PIN_CLASS: Once = Once::new();
const PIN_CLASS_NAME: PCWSTR = w!("ClipVertexPinImageWindow");

type SharedPinState = Rc<RefCell<PinState>>;
/// `(x, y, width, height)` in physical pixels.
type WindowBox = (i32, i32, i32, i32);

struct PinState {
    gfx: GfxContext,
    rt: Option<ID2D1HwndRenderTarget>,
    bitmap: Option<ID2D1Bitmap>,
    img_path: PathBuf,
    orig_w: u32,
    orig_h: u32,
    zoom: f32,
    opacity: f32,
    hovered: bool,
    tracking_mouse: bool,
    close_rect: RectF,
    dpi_scale: f32,
}

/// Tracks every live pin window so the host can destroy them on exit.
#[derive(Debug, Default)]
pub struct PinWindowManager {
    handles: Vec<PinWindowHandle>,
}

impl PinWindowManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Drops any tracked handles whose native `HWND` has already been closed.
    pub fn retain_alive(&mut self) {
        self.handles
            .retain(|handle| unsafe { IsWindow(handle.hwnd).as_bool() });
    }

    /// Creates a top-most pin window for `image_path`.
    pub fn spawn_image(&mut self, image_path: &Path) -> Option<PinWindowHandle> {
        self.retain_alive();
        let hwnd = create_pin_window(image_path)?;
        let handle = PinWindowHandle::new(hwnd);
        self.handles.push(handle);
        Some(handle)
    }

    /// Prunes closed windows and returns the currently live pin handles.
    pub fn active(&mut self) -> &[PinWindowHandle] {
        self.retain_alive();
        &self.handles
    }

    /// Destroys every tracked window; already-closed windows are skipped.
    pub fn destroy_all(&mut self) {
        for handle in self.handles.drain(..) {
            if unsafe { IsWindow(handle.hwnd).as_bool() } {
                unsafe {
                    let _ = DestroyWindow(handle.hwnd);
                }
            }
        }
    }
}

impl Drop for PinWindowManager {
    fn drop(&mut self) {
        self.destroy_all();
    }
}

fn create_pin_window(image_path: &Path) -> Option<HWND> {
    if !image_path.exists() {
        return None;
    }
    let gfx = GfxContext::new().ok()?;

    unsafe {
        let instance = GetModuleHandleW(None).ok()?;
        PIN_CLASS.call_once(|| {
            let class = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
                lpfnWndProc: Some(pin_wnd_proc),
                hInstance: instance.into(),
                hCursor: LoadCursorW(None, IDC_SIZEALL).unwrap_or_default(),
                lpszClassName: PIN_CLASS_NAME,
                ..Default::default()
            };
            let _ = RegisterClassW(&class);
        });

        let bounds = get_target_monitor_bounds(MonitorStrategy::FollowCursor);
        let dpi_scale = (bounds.dpi_scale_x.max(1.0)) as f32;
        let max_w = ((bounds.work_rect.right - bounds.work_rect.left) as f32 * 0.72).max(200.0);
        let max_h = ((bounds.work_rect.bottom - bounds.work_rect.top) as f32 * 0.72).max(200.0);

        let (orig_w, orig_h) = probe_image_size(&gfx, image_path).unwrap_or((420, 300));
        let fit_scale = (max_w / orig_w as f32).min(max_h / orig_h as f32).min(1.0);
        let win_w = ((orig_w as f32 * fit_scale).round() as i32).max(120);
        let win_h = ((orig_h as f32 * fit_scale).round() as i32).max(90);

        let cx =
            bounds.work_rect.left + ((bounds.work_rect.right - bounds.work_rect.left) - win_w) / 2;
        let cy =
            bounds.work_rect.top + ((bounds.work_rect.bottom - bounds.work_rect.top) - win_h) / 2;

        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
            PIN_CLASS_NAME,
            w!("ClipVertex Pin"),
            WS_POPUP,
            cx,
            cy,
            win_w,
            win_h,
            None,
            None,
            instance,
            None,
        )
        .ok()?;

        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
        apply_window_backdrop(hwnd, BackdropMode::Default, true, true);

        let rt = gfx
            .create_hwnd_target(hwnd, win_w as u32, win_h as u32, 96.0 * dpi_scale)
            .ok();
        let bitmap = rt.as_ref().and_then(|target| {
            let base: &ID2D1RenderTarget = target;
            load_d2d_bitmap_scaled(&gfx.wic, base, image_path, 0).map(|(bmp, _, _)| bmp)
        });
        if bitmap.is_none() {
            let _ = DestroyWindow(hwnd);
            return None;
        }

        let state = Rc::new(RefCell::new(PinState {
            gfx,
            rt,
            bitmap,
            img_path: image_path.to_path_buf(),
            orig_w,
            orig_h,
            zoom: fit_scale,
            opacity: 1.0,
            hovered: false,
            tracking_mouse: false,
            close_rect: RectF::default(),
            dpi_scale,
        }));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Rc::into_raw(state) as isize);

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = InvalidateRect(hwnd, None, false);
        Some(hwnd)
    }
}

fn probe_image_size(gfx: &GfxContext, path: &Path) -> Option<(u32, u32)> {
    unsafe {
        let wide: Vec<u16> = path
            .to_string_lossy()
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let decoder = gfx
            .wic
            .CreateDecoderFromFilename(
                PCWSTR(wide.as_ptr()),
                None,
                windows::Win32::Foundation::GENERIC_READ,
                windows::Win32::Graphics::Imaging::WICDecodeMetadataCacheOnLoad,
            )
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let (mut width, mut height) = (0u32, 0u32);
        frame.GetSize(&mut width, &mut height).ok()?;
        if width > 0 && height > 0 {
            Some((width, height))
        } else {
            None
        }
    }
}

/// Clones the shared state out of `GWLP_USERDATA` without extending its life.
unsafe fn pin_state(hwnd: HWND) -> Option<SharedPinState> {
    let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<PinState>;
    if raw.is_null() {
        return None;
    }
    let borrowed = Rc::from_raw(raw);
    let cloned = Rc::clone(&borrowed);
    std::mem::forget(borrowed);
    Some(cloned)
}

fn dpi_point(lparam: LPARAM, dpi_scale: f32) -> (f32, f32) {
    let x = (lparam.0 & 0xFFFF) as i16 as f32 / dpi_scale;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / dpi_scale;
    (x, y)
}

unsafe extern "system" fn pin_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            if let Some(state) = pin_state(hwnd) {
                if let Ok(mut st) = state.try_borrow_mut() {
                    paint_pin_window(hwnd, &mut st);
                }
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_SIZE => {
            if let Some(state) = pin_state(hwnd) {
                if let Ok(st) = state.try_borrow() {
                    let mut rect = RECT::default();
                    if GetClientRect(hwnd, &mut rect).is_ok() {
                        let width = (rect.right - rect.left).max(1) as u32;
                        let height = (rect.bottom - rect.top).max(1) as u32;
                        if let Some(target) = st.rt.as_ref() {
                            let _ = target.Resize(&D2D_SIZE_U { width, height });
                        }
                    }
                }
            }
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let new_dpi = ((wparam.0 >> 16) & 0xFFFF) as f32 / 96.0;
            if let Some(state) = pin_state(hwnd) {
                if let Ok(mut st) = state.try_borrow_mut() {
                    st.dpi_scale = new_dpi.max(0.5);
                    if let Some(target) = st.rt.as_ref() {
                        target.SetDpi(96.0 * st.dpi_scale, 96.0 * st.dpi_scale);
                    }
                }
            }
            let suggested = lparam.0 as *const RECT;
            if !suggested.is_null() {
                let rect = *suggested;
                let _ = SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    rect.left,
                    rect.top,
                    (rect.right - rect.left).max(1),
                    (rect.bottom - rect.top).max(1),
                    SWP_NOACTIVATE | SWP_NOZORDER,
                );
            }
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let mut needs_paint = false;
            if let Some(state) = pin_state(hwnd) {
                if let Ok(mut st) = state.try_borrow_mut() {
                    if !st.tracking_mouse {
                        let mut track = TRACKMOUSEEVENT {
                            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: hwnd,
                            dwHoverTime: 0,
                        };
                        let _ = TrackMouseEvent(&mut track);
                        st.tracking_mouse = true;
                    }
                    if !st.hovered {
                        st.hovered = true;
                        needs_paint = true;
                    }
                }
            }
            if needs_paint {
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if let Some(state) = pin_state(hwnd) {
                if let Ok(mut st) = state.try_borrow_mut() {
                    st.tracking_mouse = false;
                    st.hovered = false;
                }
            }
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let close_hit = match pin_state(hwnd) {
                Some(state) => match state.try_borrow() {
                    Ok(st) => {
                        let (px, py) = dpi_point(lparam, st.dpi_scale);
                        st.hovered && st.close_rect.contains(px, py)
                    }
                    Err(_) => false,
                },
                None => false,
            };
            if close_hit {
                // The borrow above is already released: no alias survives.
                let _ = DestroyWindow(hwnd);
                return LRESULT(0);
            }
            // No state borrow is held across the system move loop.
            let _ = ReleaseCapture();
            let _ = SendMessageW(
                hwnd,
                WM_NCLBUTTONDOWN,
                WPARAM(HTCAPTION as usize),
                LPARAM(0),
            );
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK | WM_RBUTTONUP => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 as u16 == VK_ESCAPE.0 {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let mut resize: Option<WindowBox> = None;
            if let Some(state) = pin_state(hwnd) {
                if let Ok(mut st) = state.try_borrow_mut() {
                    let delta = ((wparam.0 >> 16) as i16) as f32 / 120.0;
                    let ctrl_down = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
                    if ctrl_down {
                        st.opacity = (st.opacity + delta * 0.08).clamp(0.20, 1.0);
                        let alpha = (st.opacity * 255.0).round() as u8;
                        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
                    } else {
                        let step = if delta > 0.0 { 1.1 } else { 0.9 };
                        st.zoom = (st.zoom * step).clamp(0.25, 3.5);
                        let width = ((st.orig_w as f32 * st.zoom).round() as i32).max(80);
                        let height = ((st.orig_h as f32 * st.zoom).round() as i32).max(80);
                        let mut window_rect = RECT::default();
                        if GetWindowRect(hwnd, &mut window_rect).is_ok() {
                            let center = POINT {
                                x: (window_rect.left + window_rect.right) / 2,
                                y: (window_rect.top + window_rect.bottom) / 2,
                            };
                            resize =
                                Some((center.x - width / 2, center.y - height / 2, width, height));
                        }
                    }
                }
            }
            if let Some((x, y, width, height)) = resize {
                let _ = SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    x,
                    y,
                    width,
                    height,
                    SWP_NOACTIVATE | SWP_NOZORDER,
                );
            }
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_DESTROY => {
            if let Some(state) = pin_state(hwnd) {
                if let Ok(mut st) = state.try_borrow_mut() {
                    // Release the device resources immediately.
                    st.bitmap = None;
                    st.rt = None;
                }
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<PinState>;
            if !raw.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Rc::from_raw(raw));
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn paint_pin_window(hwnd: HWND, st: &mut PinState) {
    let mut rect = RECT::default();
    if GetClientRect(hwnd, &mut rect).is_err() {
        return;
    }
    let px_w = (rect.right - rect.left).max(1) as u32;
    let px_h = (rect.bottom - rect.top).max(1) as u32;

    if st.rt.is_none() {
        st.rt = st
            .gfx
            .create_hwnd_target(hwnd, px_w, px_h, 96.0 * st.dpi_scale)
            .ok();
        if let Some(target) = st.rt.as_ref() {
            let base: &ID2D1RenderTarget = target;
            st.bitmap = load_d2d_bitmap_scaled(&st.gfx.wic, base, &st.img_path, 0)
                .map(|(bitmap, _, _)| bitmap);
        }
    }

    let dip_w = px_w as f32 / st.dpi_scale;
    let dip_h = px_h as f32 / st.dpi_scale;
    let lost_device = {
        let Some(target) = st.rt.as_ref() else {
            return;
        };
        target.BeginDraw();
        target.Clear(Some(&d2d_color(Rgba::new(0x14, 0x14, 0x18, 255))));
        if let Some(bitmap) = st.bitmap.as_ref() {
            let dest = D2D_RECT_F {
                left: 0.0,
                top: 0.0,
                right: dip_w,
                bottom: dip_h,
            };
            target.DrawBitmap(
                bitmap,
                Some(&dest),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            );
        }

        {
            let mut thumbs = ThumbCache::new();
            let base: &ID2D1RenderTarget = target;
            let canvas = Canvas::new(&st.gfx, base, &mut thumbs);
            st.close_rect =
                paint_pin_overlay(&canvas, dip_w, dip_h, st.hovered, st.zoom, st.opacity);
        }
        target.EndDraw(None, None).is_err()
    };
    if lost_device {
        // Device loss: drop everything and immediately request a clean repaint.
        st.bitmap = None;
        st.rt = None;
        let _ = InvalidateRect(hwnd, None, false);
    }
}
