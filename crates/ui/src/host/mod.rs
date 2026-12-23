//! Wave 2 host module root.
//!
//! `types.rs` is frozen for the whole wave. `mod.rs` owns window creation, the
//! message loop, window geometry/chrome, hotkey and tray registration, hover
//! preview scheduling and process shutdown. `state.rs` owns the data; the
//! window procedure lives in `wnd_proc.rs` and command semantics in
//! `commands.rs`.
//!
//! Re-entrancy rule (audit M-01): nobody may hold a `RefMut` across a modal
//! message pump, menu, shell dialog, OLE drag or `DestroyWindow`. Every handler
//! takes a fresh `try_borrow_mut()` and drops it before re-entering user32.

pub mod clipboard_flow;
pub mod commands;
pub mod context_menu;
pub mod lan_flow;
pub mod pin_window;
pub mod preview_window;
pub mod settings_window;
pub mod state;
pub mod template_dialog;
pub mod types;
pub mod wnd_proc;
pub mod workers;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use domain::models::{BackdropMode, WindowMode};
use domain::theme::normalize_window_opacity;
use win::clipboard::attach_clipboard_listener;
use win::hotkey::{
    parse_main_hotkey, register_hotkey, register_hotkey_gesture, register_win_v_hotkey,
    unregister_hotkey, WinVHookGuard, CUSTOM_ACTION_HOTKEY_BASE, EXT_BATCH_HOTKEY_ID,
    MAIN_HOTKEY_ID, WIN_V_HOTKEY_ID,
};
use win::memory::{get_formatted_memory_usage, trim_working_set};
use win::paste::record_foreground_window;
use win::sound::play_pop_cue;
use win::tray::TrayIcon;
use win::window_fx::{
    apply_window_backdrop, bring_window_to_front, get_monitor_bounds_for_rect,
    get_target_monitor_bounds, is_foreground_fullscreen_or_game, reset_window_backdrop,
    set_taskbar_button_visible,
};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U;
use windows::Win32::Graphics::Dwm::{DwmExtendFrameIntoClientArea, DwmFlush};
use windows::Win32::Graphics::Gdi::{InvalidateRect, ValidateRect};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SetFocus, MOD_ALT, MOD_CONTROL, VK_LBUTTON, VK_RBUTTON,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, GetClientRect, GetForegroundWindow,
    GetMessageW, GetWindowLongPtrW, GetWindowRect, IsIconic, IsWindowVisible, KillTimer,
    LoadCursorW, PostMessageW, RegisterClassW, SendMessageW, SetForegroundWindow,
    SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    TranslateMessage, CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, GWL_EXSTYLE, GWL_STYLE,
    HICON, HWND_NOTOPMOST, HWND_TOPMOST, ICON_BIG, ICON_SMALL, IDC_ARROW, LWA_ALPHA, MSG,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    SW_HIDE, SW_RESTORE, SW_SHOW, WM_SETICON, WNDCLASSW, WS_EX_APPWINDOW, WS_EX_LAYERED,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
};

use crate::contracts::{ActiveOverlay, BoolSetting, FocusedField, SidebarView, UpdateUiPhase};
use crate::host::state::{HostState, SlideAnim, TIMER_SETTINGS_FLUSH, TIMER_TOAST_EXPIRE};
pub use state::HostState as PublicHostState;
pub use types::*;

/// Keeps the strong `Rc` alive inside `GWLP_USERDATA`.
///
/// The window stores a raw pointer to a `Box<HostSlot>`; every message clones
/// the inner `Rc` before touching the state, so the state can never be freed
/// underneath a nested message pump (audit M-01).
pub(crate) struct HostSlot(pub(crate) Rc<RefCell<HostState>>);

/// Clones the state handle out of the window's user data slot.
pub(crate) fn host_from(hwnd: HWND) -> Option<Rc<RefCell<HostState>>> {
    if hwnd.0.is_null() {
        return None;
    }
    unsafe {
        let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const HostSlot;
        if raw.is_null() {
            None
        } else {
            Some((*raw).0.clone())
        }
    }
}

/// Installs the state handle and returns it.
fn install_host(hwnd: HWND, state: HostState) -> Rc<RefCell<HostState>> {
    let host = Rc::new(RefCell::new(state));
    let slot = Box::new(HostSlot(host.clone()));
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(slot) as isize);
    }
    host
}

/// Reclaims the user-data box after `WM_NCDESTROY`.
pub(crate) unsafe fn take_host_slot(hwnd: HWND) {
    let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut HostSlot;
    if raw.is_null() {
        return;
    }
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
    drop(Box::from_raw(raw));
}

pub(crate) const CENTERED_MIN_DIP_W: f32 = 380.0;
pub(crate) const CENTERED_MIN_DIP_H: f32 = 420.0;
pub(crate) const CENTERED_MAX_AUTO_DIP_W: f32 = 1160.0;
pub(crate) const CENTERED_MAX_AUTO_DIP_H: f32 = 780.0;

pub(crate) fn compute_auto_centered_dip_size(work: RECT, dpi_scale: f32) -> (f32, f32) {
    let dpi = dpi_scale.max(0.5);
    let work_w_dip = (work.right - work.left).max(320) as f32 / dpi;
    let work_h_dip = (work.bottom - work.top).max(240) as f32 / dpi;
    let max_w = (work_w_dip - 24.0).max(320.0);
    let max_h = (work_h_dip - 24.0).max(240.0);
    let w = (work_w_dip * 0.62)
        .clamp(CENTERED_MIN_DIP_W.min(max_w), CENTERED_MAX_AUTO_DIP_W)
        .min(max_w);
    let h = (work_h_dip * 0.72)
        .clamp(CENTERED_MIN_DIP_H.min(max_h), CENTERED_MAX_AUTO_DIP_H)
        .min(max_h);
    (w, h)
}

pub(crate) fn resolve_centered_geometry(
    work: RECT,
    dpi_scale: f32,
    saved_pos: Option<(i32, i32)>,
    saved_size_dip: Option<(i32, i32)>,
) -> TargetGeometry {
    let dpi = dpi_scale.max(0.5);
    let work_w = (work.right - work.left).max(320);
    let work_h = (work.bottom - work.top).max(240);
    let (auto_w_dip, auto_h_dip) = compute_auto_centered_dip_size(work, dpi);
    let (dip_w, dip_h) = match saved_size_dip {
        Some((sw, sh)) if sw > 0 && sh > 0 => (
            (sw as f32).max(CENTERED_MIN_DIP_W),
            (sh as f32).max(CENTERED_MIN_DIP_H),
        ),
        _ => (auto_w_dip, auto_h_dip),
    };
    let target_w = (dip_w * dpi).round().clamp(1.0, work_w as f32) as i32;
    let target_h = (dip_h * dpi).round().clamp(1.0, work_h as f32) as i32;
    let (target_x, target_y) = match saved_pos {
        Some((sx, sy)) => (
            sx.clamp(work.left, (work.right - target_w).max(work.left)),
            sy.clamp(work.top, (work.bottom - target_h).max(work.top)),
        ),
        None => (
            work.left + (work_w - target_w) / 2,
            work.top + (work_h - target_h) / 2,
        ),
    };
    TargetGeometry {
        off_x: target_x,
        target_x,
        target_y,
        target_w,
        target_h,
    }
}

/// Window geometry computed for the current monitor + settings.
pub(crate) struct TargetGeometry {
    pub off_x: i32,
    pub target_x: i32,
    pub target_y: i32,
    pub target_w: i32,
    pub target_h: i32,
}

pub(crate) struct ShowPlan {
    pub hwnd: HWND,
    pub is_sidebar: bool,
    pub is_pinned: bool,
    pub geometry: TargetGeometry,
    pub animate_in: bool,
}

/// Decides whether the global hotkey should hide the window or bring it to the front.
pub(crate) fn should_hide_on_hotkey(
    visible: bool,
    iconic: bool,
    is_pinned: bool,
    is_foreground: bool,
) -> bool {
    if is_pinned {
        visible && !iconic
    } else {
        visible && !iconic && is_foreground
    }
}

impl HostState {
    /// Resolves `self.dock_left` from `settings.dock_edge` and cursor position.
    pub(crate) fn resolve_dock_left_for_cursor(&mut self) -> bool {
        let edge = &self.settings_mgr.settings.dock_edge;
        if edge.eq_ignore_ascii_case("Left") {
            self.dock_left = true;
        } else if edge.eq_ignore_ascii_case("Auto") {
            let monitor = get_target_monitor_bounds(self.settings_mgr.settings.monitor_strategy);
            if let Some(pt) = win::window_fx::get_cursor_pos() {
                let mid_x = (monitor.monitor_rect.left + monitor.monitor_rect.right) / 2;
                self.dock_left = pt.x < mid_x;
            }
        } else {
            self.dock_left = false;
        }
        self.dock_left
    }

    /// Target rectangle for the current window mode / dock edge.
    pub(crate) fn compute_target_geometry(&mut self) -> TargetGeometry {
        if self.is_sidebar() {
            let monitor = get_target_monitor_bounds(self.settings_mgr.settings.monitor_strategy);
            self.dpi_scale = monitor.dpi_scale_x.max(0.5) as f32;
            let work = monitor.work_rect;

            let width = (SIDEBAR_DIP_W * self.dpi_scale).round() as i32;
            let work_h = (work.bottom - work.top).max(400);
            let percent = self
                .settings_mgr
                .settings
                .sidebar_height_percent
                .clamp(45, 100);
            let height =
                ((work_h as f32 * percent as f32 / 100.0).round() as i32).clamp(320, work_h);
            let align = &self.settings_mgr.settings.sidebar_vertical_align;
            let y = if align.eq_ignore_ascii_case("Top") {
                work.top
            } else if align.eq_ignore_ascii_case("Bottom") {
                work.bottom - height
            } else {
                work.top + (work_h - height) / 2
            };

            let edge = &self.settings_mgr.settings.dock_edge;
            if edge.eq_ignore_ascii_case("Left") {
                self.dock_left = true;
            } else if !edge.eq_ignore_ascii_case("Auto") {
                self.dock_left = false;
            }
            let target_x = if self.dock_left {
                work.left
            } else {
                work.right - width
            };
            let off_x = if self.dock_left {
                work.left - width
            } else {
                work.right
            };
            TargetGeometry {
                off_x,
                target_x,
                target_y: y,
                target_w: width,
                target_h: height,
            }
        } else {
            let s = &self.settings_mgr.settings;
            let saved_size = s.centered_width.zip(s.centered_height);
            let saved_pos = s.centered_x.zip(s.centered_y);
            let monitor = if let Some((sx, sy)) = saved_pos {
                let est_w = saved_size
                    .map(|(w, _)| w)
                    .unwrap_or(CENTERED_DIP_W as i32)
                    .max(320);
                let est_h = saved_size
                    .map(|(_, h)| h)
                    .unwrap_or(CENTERED_DIP_H as i32)
                    .max(240);
                get_monitor_bounds_for_rect(RECT {
                    left: sx,
                    top: sy,
                    right: sx + est_w,
                    bottom: sy + est_h,
                })
            } else {
                get_target_monitor_bounds(s.monitor_strategy)
            };
            self.dpi_scale = monitor.dpi_scale_x.max(0.5) as f32;
            resolve_centered_geometry(monitor.work_rect, self.dpi_scale, saved_pos, saved_size)
        }
    }

    /// Returns whether the main window currently lives in the Win32 topmost Z-band.
    pub(crate) fn is_main_topmost(&self) -> bool {
        self.is_sidebar() || self.is_pinned
    }

    pub(crate) fn has_active_settings_window(&self) -> bool {
        self.settings_win.is_active()
    }

    /// Runs `TIMER_MEM_REFRESH` while either the main window or the standalone Settings window is active.
    pub(crate) fn sync_mem_timer(&mut self) {
        if self.hwnd.0.is_null() || self.config.self_test {
            return;
        }
        let want = self.visible || self.has_active_settings_window();
        unsafe {
            if want {
                let _ = SetTimer(self.hwnd, TIMER_MEM_REFRESH, 2000, None);
            } else {
                let _ = KillTimer(self.hwnd, TIMER_MEM_REFRESH);
            }
        }
    }

    /// Keeps the standalone Settings window in the same topmost Z-band as the main window
    /// so a topmost main window (Sidebar or pinned Centered) never permanently covers it.
    pub(crate) fn sync_settings_topmost_band(&self) -> bool {
        if !self.settings_win.is_open() {
            return false;
        }
        let want_topmost = self.is_main_topmost();
        let settings_hwnd = self.settings_win.hwnd;
        unsafe {
            let ex = GetWindowLongPtrW(settings_hwnd, GWL_EXSTYLE) as u32;
            let is_topmost = (ex & WS_EX_TOPMOST.0) != 0;
            if is_topmost == want_topmost {
                return false;
            }
            let _ = SetWindowPos(
                settings_hwnd,
                if want_topmost {
                    HWND_TOPMOST
                } else {
                    HWND_NOTOPMOST
                },
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
        true
    }

    fn place_main_behind_settings(&self, show_window: bool) {
        if !self.has_active_settings_window() || self.hwnd.0.is_null() {
            return;
        }
        self.sync_settings_topmost_band();
        let mut flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        if show_window {
            flags |= SWP_SHOWWINDOW;
        }
        unsafe {
            let _ = SetWindowPos(self.hwnd, self.settings_win.hwnd, 0, 0, 0, 0, flags);
        }
    }

    pub(crate) fn apply_target_geometry(&mut self) {
        self.outside_armed = false;
        let geometry = self.compute_target_geometry();
        if self.hwnd.0.is_null() {
            return;
        }
        let want_topmost = self.is_main_topmost();
        let preserve_settings_front = self.has_active_settings_window();
        let main_is_topmost =
            unsafe { (GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0) != 0 };
        let atomic_behind_settings = preserve_settings_front && main_is_topmost == want_topmost;
        if atomic_behind_settings {
            self.sync_settings_topmost_band();
        }
        let z_order = if atomic_behind_settings {
            self.settings_win.hwnd
        } else if want_topmost {
            HWND_TOPMOST
        } else {
            HWND_NOTOPMOST
        };
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                z_order,
                geometry.target_x,
                geometry.target_y,
                geometry.target_w,
                geometry.target_h,
                SWP_NOACTIVATE,
            );
            if preserve_settings_front && !atomic_behind_settings {
                self.place_main_behind_settings(false);
            }
            // If `SetWindowPos` triggered `WM_SIZE` while `HostState` was borrowed,
            // keep the render target synchronized with the updated client size.
            let mut rect = RECT::default();
            if GetClientRect(self.hwnd, &mut rect).is_ok() {
                let px_w = (rect.right - rect.left).max(1) as u32;
                let px_h = (rect.bottom - rect.top).max(1) as u32;
                if let Some(target) = self.rt.as_ref() {
                    let cur = target.GetPixelSize();
                    if cur.width != px_w || cur.height != px_h {
                        let _ = target.Resize(&D2D_SIZE_U {
                            width: px_w,
                            height: px_h,
                        });
                    }
                }
            }
        }
        self.invalidate();
    }

    /// Re-applies rounded corners, backdrop material and layered alpha.
    pub(crate) fn apply_visual_chrome(&mut self) {
        if self.hwnd.0.is_null() {
            return;
        }
        let settings = &self.settings_mgr.settings;
        let dark = !settings.theme_mode.is_light();

        if !self.is_sidebar() {
            unsafe {
                let zero = MARGINS {
                    cxLeftWidth: 0,
                    cxRightWidth: 0,
                    cyTopHeight: 0,
                    cyBottomHeight: 0,
                };
                let _ = DwmExtendFrameIntoClientArea(self.hwnd, &zero);
            }
            reset_window_backdrop(self.hwnd);
            unsafe {
                let _ = InvalidateRect(self.hwnd, None, false);
            }
            return;
        }

        let op = normalize_window_opacity(settings.window_opacity);
        let use_dwm_backdrop = matches!(
            settings.backdrop_material,
            BackdropMode::Mica | BackdropMode::Acrylic
        ) && op >= 0.99;

        unsafe {
            let cur_ex = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE);
            if use_dwm_backdrop {
                let next_ex = cur_ex & !(WS_EX_LAYERED.0 as isize);
                if next_ex != cur_ex {
                    SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, next_ex);
                    let _ = SetWindowPos(
                        self.hwnd,
                        HWND::default(),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED | SWP_NOACTIVATE,
                    );
                }
                let margins = MARGINS {
                    cxLeftWidth: -1,
                    cxRightWidth: -1,
                    cyTopHeight: -1,
                    cyBottomHeight: -1,
                };
                let _ = DwmExtendFrameIntoClientArea(self.hwnd, &margins);
                apply_window_backdrop(self.hwnd, settings.backdrop_material, dark, true);
            } else {
                let zero = MARGINS {
                    cxLeftWidth: 0,
                    cxRightWidth: 0,
                    cyTopHeight: 0,
                    cyBottomHeight: 0,
                };
                let _ = DwmExtendFrameIntoClientArea(self.hwnd, &zero);
                let next_ex = cur_ex | (WS_EX_LAYERED.0 as isize);
                if next_ex != cur_ex {
                    SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, next_ex);
                    let _ = SetWindowPos(
                        self.hwnd,
                        HWND::default(),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED | SWP_NOACTIVATE,
                    );
                }
                apply_window_backdrop(self.hwnd, BackdropMode::Default, dark, true);
                let alpha = (op * 255.0).round().clamp(38.0, 255.0) as u8;
                let _ = SetLayeredWindowAttributes(self.hwnd, COLORREF(0), alpha, LWA_ALPHA);
            }
            let _ = InvalidateRect(self.hwnd, None, false);
        }
    }

    /// Applies Win32 window styles/extended styles/DWM margins for `Sidebar` vs `Centered`.
    pub(crate) fn apply_window_mode_styles(&mut self, keep_visible: bool) {
        let target_mode = self.settings_mgr.settings.window_mode;
        self.presented_window_mode = target_mode;
        if self.hwnd.0.is_null() {
            return;
        }

        let preserve_settings_front = self.has_active_settings_window();
        self.enter_modal();
        self.rt = None;
        self.layered = None;
        self.thumbs.clear();

        let want_centered = !self.is_sidebar();
        let geometry = self.compute_target_geometry();

        unsafe {
            if keep_visible {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }

            let base_ex = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE);
            let cleared_ex = base_ex
                & !((WS_EX_LAYERED.0 | WS_EX_TOOLWINDOW.0 | WS_EX_APPWINDOW.0 | WS_EX_TOPMOST.0)
                    as isize);
            SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, cleared_ex);

            if want_centered {
                let style = (WS_POPUP | WS_MINIMIZEBOX | WS_SYSMENU | WS_THICKFRAME).0 as isize;
                SetWindowLongPtrW(self.hwnd, GWL_STYLE, style);
                let taskbar_ex = if self.settings_mgr.settings.hide_tray_and_taskbar {
                    WS_EX_TOOLWINDOW
                } else {
                    WS_EX_APPWINDOW
                };
                let mut ex = cleared_ex | ((taskbar_ex | WS_EX_LAYERED).0 as isize);
                if self.is_pinned {
                    ex |= WS_EX_TOPMOST.0 as isize;
                }
                SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, ex);
                let _ = SetWindowPos(
                    self.hwnd,
                    if self.is_pinned {
                        HWND_TOPMOST
                    } else {
                        HWND_NOTOPMOST
                    },
                    geometry.target_x,
                    geometry.target_y,
                    geometry.target_w,
                    geometry.target_h,
                    SWP_FRAMECHANGED | SWP_NOACTIVATE,
                );
            } else {
                let style = WS_POPUP.0 as isize;
                SetWindowLongPtrW(self.hwnd, GWL_STYLE, style);
                let ex =
                    cleared_ex | ((WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED).0 as isize);
                SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, ex);
                let _ = SetWindowPos(
                    self.hwnd,
                    HWND_TOPMOST,
                    geometry.target_x,
                    geometry.target_y,
                    geometry.target_w,
                    geometry.target_h,
                    SWP_FRAMECHANGED | SWP_NOACTIVATE,
                );
            }

            self.apply_visual_chrome();

            if want_centered {
                let _ = KillTimer(self.hwnd, TIMER_CLICK_OUTSIDE);
            }

            if keep_visible {
                self.visible = true;
                self.shown_at = Instant::now();
                self.outside_armed = false;
                self.auto_retract_ticks = 0;
                self.mouse_entered_after_show = false;
                if want_centered {
                    wnd_proc::paint(self);
                    if preserve_settings_front {
                        self.place_main_behind_settings(true);
                    } else {
                        let _ = ShowWindow(self.hwnd, SW_SHOW);
                    }
                } else {
                    if preserve_settings_front {
                        self.place_main_behind_settings(true);
                    } else {
                        let _ = ShowWindow(self.hwnd, SW_SHOW);
                    }
                    wnd_proc::paint(self);
                    let _ = SetTimer(self.hwnd, TIMER_CLICK_OUTSIDE, 60, None);
                }
                let _ = ValidateRect(self.hwnd, None);
                if !preserve_settings_front {
                    let _ = SetForegroundWindow(self.hwnd);
                    let _ = SetFocus(self.hwnd);
                }
            } else if self.settings_win.is_open() {
                self.sync_settings_topmost_band();
            }
        }
        self.leave_modal();
    }

    /// Synchronizes Win32 topmost Z-order and `WS_EX_TOPMOST` with `self.is_pinned` in centered mode.
    pub(crate) fn apply_centered_topmost(&self) {
        if self.is_sidebar() || self.hwnd.0.is_null() {
            return;
        }
        unsafe {
            let ex = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE);
            let new_ex = if self.is_pinned {
                ex | (WS_EX_TOPMOST.0 as isize)
            } else {
                ex & !(WS_EX_TOPMOST.0 as isize)
            };
            if new_ex != ex {
                SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, new_ex);
            }
            let _ = SetWindowPos(
                self.hwnd,
                if self.is_pinned {
                    HWND_TOPMOST
                } else {
                    HWND_NOTOPMOST
                },
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
            if self.sync_settings_topmost_band() {
                let _ = SetWindowPos(
                    self.settings_win.hwnd,
                    self.hwnd,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
    }

    /// Synchronizes view/overlay state with `settings.window_mode` and resets
    /// Win32 styles + D2D surfaces whenever the presentation mode flips between
    /// `Sidebar` and `Centered`.
    pub(crate) fn sync_window_mode_transition(&mut self) -> bool {
        let target_mode = self.settings_mgr.settings.window_mode;
        let mode_changed = self.presented_window_mode != target_mode;
        let in_settings = self.sidebar_view == SidebarView::Settings
            || self.overlay == ActiveOverlay::CenteredSettings;

        if target_mode == WindowMode::Centered {
            self.sidebar_view = SidebarView::Clipboard;
            if in_settings {
                self.overlay = ActiveOverlay::CenteredSettings;
            }
        } else if self.overlay == ActiveOverlay::CenteredSettings {
            self.sidebar_view = SidebarView::Settings;
            self.overlay = ActiveOverlay::None;
        }

        if mode_changed {
            self.cancel_hover_preview();
            self.slide_anim = None;
            self.stop_slide_anim();
            self.focused = FocusedField::None;
            self.dragging_slider = None;
            self.drag_start = None;
            self.hover_pt = None;
            self.hover_command = None;
            self.hovered_card_idx = None;
            self.hovered_card_rect = None;
            self.outside_armed = false;
            self.apply_window_mode_styles(self.visible);
        }

        mode_changed
    }

    /// Re-applies window styles/geometry after a mode or theme change.
    pub(crate) fn restyle_window_styles(&mut self) {
        let mode_changed = self.sync_window_mode_transition();
        if self.hwnd.0.is_null() {
            return;
        }
        if !mode_changed {
            self.apply_visual_chrome();
            if self.visible {
                self.apply_target_geometry();
            }
        }
    }

    pub(crate) fn start_slide_anim(&mut self) {
        if self.hwnd.0.is_null() || self.config.self_test {
            return;
        }
        let gen = self.bump_anim_generation();
        self.slide_pacer_gen.store(gen, Ordering::SeqCst);
        let pacer_gen = self.slide_pacer_gen.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        std::thread::spawn(move || loop {
            if pacer_gen.load(Ordering::SeqCst) != gen {
                break;
            }
            let flushed = unsafe { DwmFlush().is_ok() };
            if !flushed {
                std::thread::sleep(Duration::from_millis(8));
            }
            if pacer_gen.load(Ordering::SeqCst) != gen {
                break;
            }
            unsafe {
                let _ = PostMessageW(
                    HWND(hwnd_raw as *mut std::ffi::c_void),
                    WM_APP_ANIM_TICK,
                    WPARAM(gen as usize),
                    LPARAM(0),
                );
            }
        });
    }

    pub(crate) fn stop_slide_anim(&mut self) {
        self.slide_pacer_gen.store(0, Ordering::SeqCst);
    }

    pub(crate) fn step_slide_anim(&mut self, tick_gen: usize) {
        if tick_gen != 0 && tick_gen as u64 != self.slide_pacer_gen.load(Ordering::SeqCst) {
            return;
        }
        let Some(anim) = self.slide_anim else {
            self.stop_slide_anim();
            return;
        };
        let t = (anim.started_at.elapsed().as_secs_f32() * 1000.0 / anim.duration_ms.max(1.0))
            .clamp(0.0, 1.0);
        let eased = 1.0 - (1.0 - t).powi(3);
        let cur_x = anim.start_x + ((anim.target_x - anim.start_x) as f32 * eased).round() as i32;
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = SetWindowPos(
                    self.hwnd,
                    HWND_TOPMOST,
                    cur_x,
                    anim.y,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
        if t >= 1.0 {
            if anim.hide_on_finish {
                self.finish_hide_cleanup();
            } else {
                self.slide_anim = None;
                self.stop_slide_anim();
                self.invalidate();
            }
        }
    }

    pub(crate) fn prepare_show(&mut self, open_settings: bool) -> Option<ShowPlan> {
        if self.hwnd.0.is_null() {
            return None;
        }
        self.enter_modal();
        let foreground = record_foreground_window();
        if !foreground.0.is_null() && foreground != self.hwnd {
            self.target_hwnd = foreground;
        }
        self.clip_flow.set_paste_target(self.target_hwnd);
        self.memory_text = get_formatted_memory_usage();
        if self.settings_mgr.settings.clear_filters_on_open {
            self.search.clear();
            self.active_category = "all".to_string();
        }
        if self.settings_mgr.settings.scroll_to_top_on_open {
            self.list_scroll_y = 0.0;
            self.selected_index = 0;
        }
        self.reload_all();
        if let Some(msg) = self.pending_startup_toast.take() {
            self.set_toast(msg);
        }

        if open_settings {
            if self.is_sidebar() {
                self.sidebar_view = SidebarView::Settings;
                self.overlay = ActiveOverlay::None;
            } else {
                self.overlay = ActiveOverlay::CenteredSettings;
            }
        }

        if self.is_sidebar() && !self.visible {
            self.resolve_dock_left_for_cursor();
        }
        self.apply_visual_chrome();
        let geometry = self.compute_target_geometry();
        let animate_in = self.is_sidebar() && !self.visible && !self.config.self_test;
        if !animate_in {
            self.slide_anim = None;
            self.stop_slide_anim();
        }
        Some(ShowPlan {
            hwnd: self.hwnd,
            is_sidebar: self.is_sidebar(),
            is_pinned: self.is_pinned,
            geometry,
            animate_in,
        })
    }

    pub(crate) fn finish_show(&mut self, plan: &ShowPlan) {
        self.leave_modal();
        self.visible = true;
        self.shown_at = Instant::now();
        self.hover_pt = None;
        self.hovered_card_idx = None;
        self.hovered_card_rect = None;
        self.edge_dwell_ticks = 0;
        self.auto_retract_ticks = 0;
        self.outside_armed = false;
        self.mouse_entered_after_show = false;

        if plan.animate_in {
            self.slide_anim = Some(SlideAnim {
                start_x: plan.geometry.off_x,
                target_x: plan.geometry.target_x,
                y: plan.geometry.target_y,
                started_at: Instant::now(),
                duration_ms: 145.0,
                hide_on_finish: false,
            });
            self.start_slide_anim();
        }

        if !self.hwnd.0.is_null() {
            unsafe {
                if self.is_sidebar() {
                    let _ = SetTimer(self.hwnd, TIMER_CLICK_OUTSIDE, 60, None);
                } else {
                    let _ = KillTimer(self.hwnd, TIMER_CLICK_OUTSIDE);
                }
            }
        }
        self.sync_mem_timer();
        self.sync_edge_timer();
        self.sync_hw_timer();
        self.sync_update_blink_timer();
        play_pop_cue(&self.settings_mgr.settings);
        self.invalidate();
    }

    /// Shows the window, recording the paste target window first.
    pub(crate) fn show_window(&mut self, open_settings: bool) {
        let Some(plan) = self.prepare_show(open_settings) else {
            return;
        };
        unsafe {
            let _ = KillTimer(plan.hwnd, TIMER_IDLE_TRIM);
            if IsIconic(plan.hwnd).as_bool() {
                let _ = ShowWindow(plan.hwnd, SW_RESTORE);
            }
            if !plan.is_sidebar {
                let _ = SetWindowPos(
                    plan.hwnd,
                    if plan.is_pinned {
                        HWND_TOPMOST
                    } else {
                        HWND_NOTOPMOST
                    },
                    plan.geometry.target_x,
                    plan.geometry.target_y,
                    plan.geometry.target_w,
                    plan.geometry.target_h,
                    SWP_NOACTIVATE,
                );
                wnd_proc::paint(self);
                let _ = ShowWindow(plan.hwnd, SW_SHOW);
                let _ = bring_window_to_front(plan.hwnd);
                let _ = ValidateRect(plan.hwnd, None);
                let _ = SetFocus(plan.hwnd);
            } else {
                let x = if plan.animate_in {
                    plan.geometry.off_x
                } else {
                    plan.geometry.target_x
                };
                let _ = SetWindowPos(
                    plan.hwnd,
                    HWND_TOPMOST,
                    x,
                    plan.geometry.target_y,
                    plan.geometry.target_w,
                    plan.geometry.target_h,
                    SWP_NOACTIVATE,
                );
                let _ = ShowWindow(plan.hwnd, SW_SHOW);
                wnd_proc::paint(self);
                let _ = ValidateRect(plan.hwnd, None);
                let _ = bring_window_to_front(plan.hwnd);
                let _ = SetFocus(plan.hwnd);
            }
        }
        self.finish_show(&plan);
    }

    pub(crate) fn finish_hide_cleanup(&mut self) {
        self.cancel_hover_preview();
        self.slide_anim = None;
        self.stop_slide_anim();
        self.focused = FocusedField::None;
        self.dragging_slider = None;
        self.drag_start = None;
        self.hover_pt = None;
        self.hovered_card_idx = None;
        self.hovered_card_rect = None;
        self.outside_armed = false;
        self.auto_retract_ticks = 0;
        self.mouse_entered_after_show = false;
        self.visible = false;
        self.last_hide_at = Instant::now();
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = KillTimer(self.hwnd, TIMER_CLICK_OUTSIDE);
                let _ = KillTimer(self.hwnd, TIMER_HW_SYNC);
                let _ = ShowWindow(self.hwnd, SW_HIDE);
                let _ = SetTimer(self.hwnd, TIMER_IDLE_TRIM, 5000, None);
            }
        }
        self.sync_mem_timer();
        self.sync_edge_timer();
        self.sync_update_blink_timer();
    }

    pub(crate) fn hide_window_animated(&mut self, animate_sidebar: bool) {
        if (!self.visible && self.slide_anim.is_none()) || self.hwnd.0.is_null() {
            return;
        }
        if animate_sidebar && self.visible && self.is_sidebar() && !self.config.self_test {
            self.cancel_hover_preview();
            self.focused = FocusedField::None;
            self.dragging_slider = None;
            self.drag_start = None;
            self.hover_pt = None;
            self.hovered_card_idx = None;
            self.hovered_card_rect = None;
            self.outside_armed = false;
            unsafe {
                let _ = KillTimer(self.hwnd, TIMER_CLICK_OUTSIDE);
                let _ = KillTimer(self.hwnd, TIMER_HW_SYNC);
            }
            let geometry = self.compute_target_geometry();
            let cur_x = win::window_fx::get_window_rect(self.hwnd)
                .map(|r| r.left)
                .unwrap_or(geometry.target_x);
            self.visible = false;
            self.sync_mem_timer();
            self.slide_anim = Some(SlideAnim {
                start_x: cur_x,
                target_x: geometry.off_x,
                y: geometry.target_y,
                started_at: Instant::now(),
                duration_ms: 115.0,
                hide_on_finish: true,
            });
            self.start_slide_anim();
        } else {
            self.finish_hide_cleanup();
        }
    }

    /// Hides the window and cancels every transient hover/drag state.
    pub(crate) fn hide_window(&mut self) {
        self.hide_window_animated(true);
    }

    pub(crate) fn hide_window_immediate(&mut self) {
        self.hide_window_animated(false);
    }

    pub(crate) fn should_block_wake_for_foreground(&self) -> bool {
        let info = win::window_fx::get_foreground_app_info();
        self.app_policies.blocks_wake(&info.process_name)
    }

    pub(crate) fn toggle_window(&mut self) {
        let iconic = !self.hwnd.0.is_null() && unsafe { IsIconic(self.hwnd).as_bool() };
        let is_foreground = !self.hwnd.0.is_null() && unsafe { GetForegroundWindow() == self.hwnd };
        if should_hide_on_hotkey(self.visible, iconic, self.is_pinned, is_foreground) {
            self.hide_window();
        } else if !self.should_block_wake_for_foreground() {
            self.show_window(false);
        }
    }

    /// Enables the 60 ms edge poll while a hidden sidebar or unpinned visible sidebar is active.
    pub(crate) fn sync_edge_timer(&mut self) {
        if self.hwnd.0.is_null() {
            return;
        }
        let want = self.is_sidebar() && (!self.visible || !self.is_pinned);
        unsafe {
            if want {
                let _ = SetTimer(self.hwnd, TIMER_EDGE_POLL, 60, None);
            } else {
                let _ = KillTimer(self.hwnd, TIMER_EDGE_POLL);
            }
        }
        if !want {
            self.edge_dwell_ticks = 0;
            self.auto_retract_ticks = 0;
        }
    }

    /// Polls the dock edge for wake-up and cursor leave for unpinned sidebar auto-retract.
    /// Returns `true` when the caller should wake the window (after releasing the `RefCell` borrow).
    pub(crate) fn poll_edge_wake(&mut self) -> bool {
        if !self.is_sidebar()
            || self.in_modal
            || self.dragging_slider.is_some()
            || self.slide_anim.is_some()
        {
            self.edge_dwell_ticks = 0;
            self.auto_retract_ticks = 0;
            return false;
        }
        let Some(pos) = win::window_fx::get_cursor_pos() else {
            return false;
        };
        let s = self.settings_mgr.settings.clone();
        let is_auto = s.dock_edge.eq_ignore_ascii_case("Auto");
        let cfg_left = s.dock_edge.eq_ignore_ascii_case("Left");

        if !self.visible {
            self.auto_retract_ticks = 0;
            if s.is_manual_dnd_mode || self.last_hide_at.elapsed().as_millis() < 350 {
                self.edge_dwell_ticks = 0;
                return false;
            }
            let monitor = get_target_monitor_bounds(s.monitor_strategy);
            let work = monitor.work_rect;
            let in_y = pos.y >= work.top + 24 && pos.y <= work.bottom - 24;
            let mon = monitor.monitor_rect;
            let at_left = pos.x <= mon.left + 6 && pos.x >= mon.left - 2;
            let at_right = pos.x >= mon.right - 6 && pos.x <= mon.right + 2;
            let triggered_side = if is_auto {
                if at_left {
                    Some(true)
                } else if at_right {
                    Some(false)
                } else {
                    None
                }
            } else if cfg_left {
                at_left.then_some(true)
            } else {
                at_right.then_some(false)
            };
            if in_y {
                if let Some(side_left) = triggered_side {
                    self.edge_dwell_ticks = self.edge_dwell_ticks.saturating_add(1);
                    if self.edge_dwell_ticks >= 2 {
                        self.edge_dwell_ticks = 0;
                        if (s.enable_fullscreen_dnd && is_foreground_fullscreen_or_game())
                            || self.should_block_wake_for_foreground()
                        {
                            return false;
                        }
                        self.dock_left = side_left;
                        self.mouse_entered_after_show = true;
                        return true;
                    }
                    return false;
                }
            }
            self.edge_dwell_ticks = 0;
            return false;
        }

        self.edge_dwell_ticks = 0;
        if self.is_pinned
            || self.overlay != ActiveOverlay::None
            || self.has_active_settings_window()
            || self.shown_at.elapsed().as_millis() < 260
        {
            self.auto_retract_ticks = 0;
            return false;
        }
        let Some(wr) = win::window_fx::get_window_rect(self.hwnd) else {
            return false;
        };
        let inside = pos.x >= wr.left && pos.x <= wr.right && pos.y >= wr.top && pos.y <= wr.bottom;
        if inside {
            self.mouse_entered_after_show = true;
            self.auto_retract_ticks = 0;
        } else {
            const MARGIN_PX: i32 = 16;
            let x_outside = if self.dock_left {
                pos.x > wr.right + MARGIN_PX
            } else {
                pos.x < wr.left - MARGIN_PX
            };
            let y_outside = pos.y < wr.top - MARGIN_PX || pos.y > wr.bottom + MARGIN_PX;
            if self.mouse_entered_after_show && (x_outside || y_outside) {
                self.auto_retract_ticks = self.auto_retract_ticks.saturating_add(1);
                if self.auto_retract_ticks >= 4 {
                    self.auto_retract_ticks = 0;
                    self.hide_window();
                }
            } else {
                self.auto_retract_ticks = 0;
            }
        }
        false
    }

    /// Polls the mouse buttons to dismiss an unpinned sidebar on an outside click.
    pub(crate) fn poll_click_outside(&mut self) {
        if !self.visible
            || !self.is_sidebar()
            || self.is_pinned
            || self.in_modal
            || self.overlay != ActiveOverlay::None
            || self.has_active_settings_window()
            || self.dragging_slider.is_some()
            || self.slide_anim.is_some()
            || self.hwnd.0.is_null()
        {
            return;
        }
        if self.shown_at.elapsed().as_millis() < 250 {
            return;
        }
        let pressed = unsafe {
            let state = (GetAsyncKeyState(VK_LBUTTON.0 as i32)
                | GetAsyncKeyState(VK_RBUTTON.0 as i32)) as u16;
            (state & 0x8000) != 0
        };
        if !pressed {
            self.outside_armed = true;
            return;
        }
        if !self.outside_armed {
            return;
        }
        self.outside_armed = false;
        let Some(cursor) = win::window_fx::get_cursor_pos() else {
            return;
        };
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(self.hwnd, &mut rect) }.is_err() {
            return;
        }
        let inside = cursor.x >= rect.left
            && cursor.x < rect.right
            && cursor.y >= rect.top
            && cursor.y < rect.bottom;
        if !inside {
            self.hide_window();
        }
    }

    /// Hardware polling is no longer needed; keep the timer stopped.
    pub(crate) fn sync_hw_timer(&mut self) {
        if self.hwnd.0.is_null() {
            return;
        }
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_HW_SYNC);
        }
    }

    /// Idle maintenance: orphan image GC and working-set trim.
    pub(crate) fn idle_trim(&mut self) {
        if self.hwnd.0.is_null() {
            return;
        }
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_IDLE_TRIM);
        }
        self.pool.request_gc();
        self.thumbs.clear();
        trim_working_set();
        self.memory_text = get_formatted_memory_usage();
    }

    /// Registers the main and per-action global hotkeys (audit R-11: conflict toast).
    pub(crate) fn register_hotkeys(&mut self) {
        if self.hwnd.0.is_null() {
            return;
        }
        let (modifiers, key, actions) = {
            let settings = &self.settings_mgr.settings;
            (
                settings.hotkey_modifiers.clone(),
                settings.hotkey_key.clone(),
                settings.custom_actions.clone(),
            )
        };
        unregister_hotkey(self.hwnd, MAIN_HOTKEY_ID);
        unregister_hotkey(self.hwnd, EXT_BATCH_HOTKEY_ID);
        let (mods, vk) = parse_main_hotkey(&modifiers, &key);
        let mut main_ok = register_hotkey(self.hwnd, MAIN_HOTKEY_ID, mods, vk).is_ok();
        if !main_ok {
            let (fallback_mods, fallback_vk) = parse_main_hotkey("Alt", "V");
            main_ok =
                register_hotkey(self.hwnd, MAIN_HOTKEY_ID, fallback_mods, fallback_vk).is_ok();
            let message = if self.lang == "en-US" {
                if main_ok {
                    "Hotkey unavailable; using Alt+V"
                } else {
                    "Global hotkey and Alt+V fallback are unavailable"
                }
            } else if main_ok {
                "热键被占用，已回退到 Alt+V"
            } else {
                "全局热键与 Alt+V 回退均不可用"
            };
            self.set_toast(message);
        }
        self.main_hotkey_registered = main_ok;
        let _ = register_hotkey(
            self.hwnd,
            EXT_BATCH_HOTKEY_ID,
            MOD_CONTROL.0 | MOD_ALT.0,
            b'C' as u32,
        );

        for index in 0..self.registered_custom_hotkeys {
            unregister_hotkey(self.hwnd, CUSTOM_ACTION_HOTKEY_BASE + index as i32);
        }
        self.registered_custom_hotkeys = 0;
        for (index, action) in actions.iter().enumerate() {
            if action.hotkey.trim().is_empty() {
                continue;
            }
            let id = CUSTOM_ACTION_HOTKEY_BASE + index as i32;
            if let Err(err) = register_hotkey_gesture(self.hwnd, id, &action.hotkey) {
                let message = if self.lang == "en-US" {
                    format!("Action hotkey failed ({}): {err}", action.name)
                } else {
                    format!("动作热键注册失败（{}）：{err}", action.name)
                };
                self.set_toast(message);
            }
            self.registered_custom_hotkeys = index + 1;
        }
        self.sync_win_v_takeover();
    }

    /// Synchronizes registry-free dual-track `Win + V` takeover:
    /// - Track 1 tries `RegisterHotKey(MOD_WIN | MOD_NOREPEAT, 'V')` first;
    /// - Track 2 falls back to `WH_KEYBOARD_LL` + `0xE8` Start-Menu mask key.
    pub fn sync_win_v_takeover(&mut self) {
        if !self.hwnd.0.is_null() {
            unregister_hotkey(self.hwnd, WIN_V_HOTKEY_ID);
        }
        self.win_v_via_reg = false;
        self.win_v_hook = None;

        if self.config.self_test
            || self.hwnd.0.is_null()
            || !self.settings_mgr.settings.takeover_win_v
        {
            return;
        }

        if register_win_v_hotkey(self.hwnd).is_ok() {
            self.win_v_via_reg = true;
            return;
        }
        if let Some(guard) = WinVHookGuard::install(self.hwnd, WM_APP_WIN_V_TOGGLE) {
            self.win_v_hook = Some(guard);
            return;
        }

        let message = if self.lang == "en-US" {
            "Failed to take over Win + V; main hotkey remains active"
        } else {
            "接管 Win + V 失败，主热键仍可正常呼出"
        };
        self.set_toast(message);
    }

    /// Unregisters every global hotkey owned by the host.
    pub(crate) fn detach_hotkeys(&mut self) {
        if !self.hwnd.0.is_null() {
            unregister_hotkey(self.hwnd, MAIN_HOTKEY_ID);
            unregister_hotkey(self.hwnd, WIN_V_HOTKEY_ID);
            unregister_hotkey(self.hwnd, EXT_BATCH_HOTKEY_ID);
            for index in 0..self.registered_custom_hotkeys {
                unregister_hotkey(self.hwnd, CUSTOM_ACTION_HOTKEY_BASE + index as i32);
            }
        }
        self.win_v_via_reg = false;
        self.win_v_hook = None;
        self.registered_custom_hotkeys = 0;
    }

    /// Returns whether the system tray icon should actually be hidden, keeping
    /// it visible as a lockout guard if no global wake hotkey is active in Centered mode.
    pub fn effective_hide_tray(&self) -> bool {
        if !self.settings_mgr.settings.hide_tray_and_taskbar {
            return false;
        }
        let has_wake_hotkey =
            self.main_hotkey_registered || self.win_v_via_reg || self.win_v_hook.is_some();
        has_wake_hotkey || self.is_sidebar()
    }

    fn create_tray(&mut self) {
        if self.effective_hide_tray() {
            return;
        }
        let tooltip = self.formatted_tray_tooltip();
        self.tray = Some(TrayIcon::add_with_icon(self.hwnd, self.app_icon, &tooltip));
    }

    pub(crate) fn sync_tray_visibility(&mut self) {
        if self.settings_mgr.settings.hide_tray_and_taskbar && !self.effective_hide_tray() {
            let message = if self.lang == "en-US" {
                "Global hotkey unavailable in Centered mode; keeping tray icon to prevent lockout"
            } else {
                "全局热键不可用且非贴边模式，已保留系统托盘图标防止无法唤出"
            };
            self.set_toast(message);
        }
        if self.effective_hide_tray() {
            self.tray = None;
        } else if self.tray.is_none() && !self.config.self_test && !self.hwnd.0.is_null() {
            self.create_tray();
        }
    }

    pub(crate) fn apply_taskbar_ex_style(&self) {
        if self.hwnd.0.is_null() || self.is_sidebar() {
            return;
        }
        let hide = self.settings_mgr.settings.hide_tray_and_taskbar;
        unsafe {
            let cur_ex = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE);
            let next_ex = if hide {
                (cur_ex & !(WS_EX_APPWINDOW.0 as isize)) | (WS_EX_TOOLWINDOW.0 as isize)
            } else {
                (cur_ex & !(WS_EX_TOOLWINDOW.0 as isize)) | (WS_EX_APPWINDOW.0 as isize)
            };
            if next_ex != cur_ex {
                SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, next_ex);
            }
        }
    }

    pub(crate) fn sync_taskbar_button_ipc(&self) {
        if self.hwnd.0.is_null() || self.is_sidebar() {
            return;
        }
        let hide = self.settings_mgr.settings.hide_tray_and_taskbar;
        unsafe {
            if self.visible && IsWindowVisible(self.hwnd).as_bool() {
                let _ = set_taskbar_button_visible(self.hwnd, !hide);
            }
        }
    }

    pub(crate) fn apply_taskbar_visibility_change(&mut self) {
        self.apply_taskbar_ex_style();
        self.sync_taskbar_button_ipc();
    }

    pub(crate) fn cancel_pending_tray_taskbar_sync(&mut self) {
        self.pending_tray_taskbar_sync = false;
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = KillTimer(self.hwnd, TIMER_TRAY_TASKBAR_SYNC);
            }
        }
    }

    pub(crate) fn schedule_tray_taskbar_sync(&mut self) {
        self.pending_tray_taskbar_sync = true;
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = SetTimer(
                    self.hwnd,
                    TIMER_TRAY_TASKBAR_SYNC,
                    EXPLORER_SYNC_DEBOUNCE_MS,
                    None,
                );
            }
        }
    }

    pub fn flush_tray_taskbar_sync(&mut self) {
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = KillTimer(self.hwnd, TIMER_TRAY_TASKBAR_SYNC);
            }
        }
        if std::mem::take(&mut self.pending_tray_taskbar_sync) {
            self.sync_tray_visibility();
            self.sync_taskbar_button_ipc();
        }
    }

    pub(crate) fn cancel_pending_autostart_sync(&mut self) {
        self.autostart_sync.generation = self.autostart_sync.generation.wrapping_add(1);
        self.autostart_sync.pending_target = None;
        if let Ok(mut pending) = self.autostart_sync.worker_pending.lock() {
            *pending = None;
        }
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = KillTimer(self.hwnd, TIMER_AUTOSTART_SYNC);
            }
        }
    }

    pub(crate) fn schedule_autostart_sync(&mut self, target: bool) {
        self.autostart_sync.generation = self.autostart_sync.generation.wrapping_add(1);
        self.autostart_sync.pending_target = Some(target);
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = SetTimer(
                    self.hwnd,
                    TIMER_AUTOSTART_SYNC,
                    AUTOSTART_SYNC_DEBOUNCE_MS,
                    None,
                );
            }
        }
    }

    pub(crate) fn dispatch_pending_autostart_sync(&mut self) {
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = KillTimer(self.hwnd, TIMER_AUTOSTART_SYNC);
            }
        }
        let Some(target) = self.autostart_sync.pending_target.take() else {
            return;
        };
        let generation = self.autostart_sync.generation;
        {
            let mut guard = match self.autostart_sync.worker_pending.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            *guard = Some((generation, target));
        }
        if !self
            .autostart_sync
            .worker_running
            .swap(true, Ordering::SeqCst)
        {
            let worker_pending = self.autostart_sync.worker_pending.clone();
            let worker_running = self.autostart_sync.worker_running.clone();
            let results = self.autostart_sync.results.clone();
            let hwnd_raw = self.hwnd.0 as isize;
            std::thread::spawn(move || loop {
                let next = {
                    let mut guard = match worker_pending.lock() {
                        Ok(g) => g,
                        Err(p) => p.into_inner(),
                    };
                    guard.take()
                };
                let Some((gen_id, desired)) = next else {
                    worker_running.store(false, Ordering::SeqCst);
                    let has_more = {
                        let guard = match worker_pending.lock() {
                            Ok(g) => g,
                            Err(p) => p.into_inner(),
                        };
                        guard.is_some()
                    };
                    if has_more && !worker_running.swap(true, Ordering::SeqCst) {
                        continue;
                    }
                    break;
                };
                let ok = win::sys_ctrl::set_start_with_windows(desired);
                {
                    let mut guard = match results.lock() {
                        Ok(g) => g,
                        Err(p) => p.into_inner(),
                    };
                    guard.push((gen_id, desired, ok));
                }
                if hwnd_raw != 0 {
                    unsafe {
                        let _ = PostMessageW(
                            HWND(hwnd_raw as *mut std::ffi::c_void),
                            WM_APP_AUTOSTART_RESULT,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
            });
        }
    }

    pub(crate) fn drain_autostart_results(&mut self) {
        let items = {
            let mut guard = match self.autostart_sync.results.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            std::mem::take(&mut *guard)
        };
        if items.is_empty() {
            return;
        }
        for (gen_id, target, ok) in items {
            if !ok && gen_id == self.autostart_sync.generation {
                self.settings_mgr.settings.start_with_windows = !target;
                self.settings_win
                    .start_switch_anim(BoolSetting::StartWithWindows, !target);
                self.mark_settings_dirty();
                let message = if self.lang == "en-US" {
                    "Failed to update startup setting"
                } else {
                    "更新开机自启设置失败"
                };
                self.set_toast(message);
                self.invalidate_settings_only();
            }
        }
    }

    /// Rebuilds the tray icon after an Explorer restart (`TaskbarCreated`).
    pub(crate) fn rebuild_tray(&mut self) {
        if self.effective_hide_tray() {
            self.tray = None;
            return;
        }
        let tooltip = self.formatted_tray_tooltip();
        match self.tray.as_mut() {
            Some(tray) => {
                if !tray.recreate(&tooltip) {
                    self.tray = None;
                    self.create_tray();
                }
            }
            None => self.create_tray(),
        }
    }

    /// Attaches the clipboard listener and arms the tray.
    pub(crate) fn start_services(&mut self) {
        if self.hwnd.0.is_null() {
            return;
        }
        attach_clipboard_listener(self.hwnd);
        if !self.config.self_test {
            if self.settings_mgr.settings.start_with_windows {
                let _ = win::sys_ctrl::repair_autostart_path_if_needed();
            }
            self.register_hotkeys();
            if !self.effective_hide_tray() {
                self.create_tray();
            }
            unsafe {
                let _ = SetTimer(
                    self.hwnd,
                    TIMER_EXPIRY_CLEANUP,
                    EXPIRY_CLEANUP_DELAY_MS,
                    None,
                );
                let _ = SetTimer(
                    self.hwnd,
                    TIMER_AUTO_UPDATE_CHECK,
                    AUTO_UPDATE_CHECK_DELAY_MS,
                    None,
                );
            }
        }
        self.sync_edge_timer();
        self.sync_hw_timer();
    }

    pub(crate) fn sync_update_blink_timer(&mut self) {
        if self.hwnd.0.is_null() {
            return;
        }
        let want = (self.visible || self.has_active_settings_window())
            && self.update.has_available()
            && !self.config.self_test;
        unsafe {
            if want {
                let _ = SetTimer(
                    self.hwnd,
                    TIMER_UPDATE_BLINK,
                    UPDATE_BLINK_INTERVAL_MS,
                    None,
                );
            } else {
                let _ = KillTimer(self.hwnd, TIMER_UPDATE_BLINK);
            }
        }
        if !want {
            self.update.blink_on = true;
        }
    }

    pub(crate) fn start_update_check(&mut self, manual: bool) {
        if self.update.check_in_flight || self.update.download_in_flight {
            if manual {
                self.invalidate();
            }
            return;
        }
        let now_ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        if !manual {
            if !self.settings_mgr.settings.auto_check_update {
                return;
            }
            let last_ts = self.settings_mgr.settings.last_update_check_ts;
            if last_ts > 0 && now_ts.saturating_sub(last_ts) < 86_400 {
                return;
            }
        }

        self.settings_mgr.settings.last_update_check_ts = now_ts;
        self.mark_settings_dirty();
        self.update.check_in_flight = true;
        if manual {
            self.update.phase = UpdateUiPhase::Checking;
            self.update.status_message = domain::i18n::tr(&self.lang, "UpdateChecking").to_string();
            self.invalidate();
        }

        let install_kind = self.update.install_kind;
        let events = self.update.events.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let result = win::updater::check_latest_release(domain::APP_VERSION, install_kind);
            crate::host::state::UpdateRuntimeState::push_event(
                &events,
                UpdateWorkerEvent::CheckFinished { manual, result },
            );
            if hwnd_raw != 0 {
                unsafe {
                    let _ = PostMessageW(
                        HWND(hwnd_raw as *mut std::ffi::c_void),
                        WM_APP_UPDATE_EVENT,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        });
    }

    pub(crate) fn start_update_download(&mut self) {
        if self.update.download_in_flight {
            return;
        }
        let Some(rel) = self.update.release.clone() else {
            return;
        };
        let Some(expected_sha256) = rel
            .expected_sha256
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
        else {
            self.update.phase = UpdateUiPhase::Failed;
            self.update.can_resume = false;
            self.update.status_message =
                domain::i18n::tr(&self.lang, "UpdateErrChecksum").to_string();
            self.invalidate();
            return;
        };
        let safe_tag: String = rel
            .tag_name
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || ch == '.' || ch == '-' || ch == '_' {
                    ch
                } else {
                    '_'
                }
            })
            .collect();
        let safe_tag = if safe_tag.is_empty() || safe_tag == "." || safe_tag == ".." {
            "release".to_string()
        } else {
            safe_tag
        };
        let dest_dir = win::updater::private_update_root().join(safe_tag);
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.update.cancel_flag = Some(cancel.clone());
        self.update.download_in_flight = true;
        self.update.phase = UpdateUiPhase::Downloading;
        self.update.downloaded_bytes = 0;
        self.update.total_bytes = rel.asset_size;
        self.update.speed_bps = 0;
        self.update.reconnect_attempt = 0;
        self.update.can_resume = false;
        self.update.ready_path = None;
        self.update.status_message =
            domain::i18n::tr(&self.lang, "UpdateStatusDownloading").to_string();
        self.invalidate();

        let events = self.update.events.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let wake = || {
                if hwnd_raw != 0 {
                    unsafe {
                        let _ = PostMessageW(
                            HWND(hwnd_raw as *mut std::ffi::c_void),
                            WM_APP_UPDATE_EVENT,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
            };
            let result = win::updater::download_update_resumable(
                &rel.download_url,
                &dest_dir,
                &rel.asset_name,
                Some(expected_sha256.as_str()),
                &cancel,
                |ev| {
                    crate::host::state::UpdateRuntimeState::push_event(
                        &events,
                        UpdateWorkerEvent::DownloadEvent(ev),
                    );
                    wake();
                },
            );
            crate::host::state::UpdateRuntimeState::push_event(
                &events,
                UpdateWorkerEvent::DownloadFinished(result),
            );
            wake();
        });
    }

    pub(crate) fn cancel_update_download(&mut self) {
        if let Some(flag) = self.update.cancel_flag.as_ref() {
            flag.store(true, Ordering::SeqCst);
        }
    }

    pub(crate) fn install_downloaded_update(&mut self) {
        let Some(path) = self.update.ready_path.clone() else {
            return;
        };
        let install_kind = self
            .update
            .release
            .as_ref()
            .map(|r| r.install_kind)
            .unwrap_or(self.update.install_kind);
        self.flush_settings_now();
        let res = match install_kind {
            win::updater::InstallKind::Installer => win::updater::launch_installer_update(&path),
            win::updater::InstallKind::Portable => match std::env::current_exe() {
                Ok(exe) => {
                    win::updater::launch_portable_self_update(&path, &exe, std::process::id())
                }
                Err(err) => Err(err.to_string()),
            },
        };
        match res {
            Ok(()) => {
                if !self.hwnd.0.is_null() {
                    unsafe {
                        let _ = PostMessageW(
                            self.hwnd,
                            crate::host::wnd_proc::WM_CLOSE_REQ,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
            }
            Err(err) => {
                self.update.phase = UpdateUiPhase::Failed;
                self.update.can_resume = false;
                let lower = err.to_ascii_lowercase();
                self.update.status_message = if lower.contains("permission")
                    || lower.contains("access is denied")
                    || lower.contains("writable")
                    || lower.contains("权限")
                {
                    domain::i18n::tr(&self.lang, "UpdateErrPermission").to_string()
                } else {
                    err
                };
                self.invalidate();
            }
        }
    }

    pub(crate) fn drain_update_events(&mut self) -> bool {
        let events = self.update.drain_events();
        if events.is_empty() {
            return false;
        }
        let mut changed = false;
        for ev in events {
            changed = true;
            match ev {
                UpdateWorkerEvent::CheckFinished { manual, result } => {
                    self.update.check_in_flight = false;
                    match result {
                        Ok(Some(info)) => {
                            self.update.release = Some(info);
                            if !self.update.download_in_flight && self.update.ready_path.is_none() {
                                self.update.phase = UpdateUiPhase::Available;
                                self.update.status_message.clear();
                            }
                            self.sync_update_blink_timer();
                        }
                        Ok(None) => {
                            self.update.release = None;
                            self.update.ready_path = None;
                            if manual {
                                self.update.phase = UpdateUiPhase::UpToDate;
                                self.update.status_message =
                                    domain::i18n::tr(&self.lang, "UpdateUpToDate").to_string();
                            } else {
                                self.update.phase = UpdateUiPhase::Idle;
                            }
                            self.sync_update_blink_timer();
                        }
                        Err(err) => {
                            if manual {
                                self.update.phase = UpdateUiPhase::Failed;
                                self.update.can_resume = false;
                                self.update.status_message = if err.is_rate_limited {
                                    domain::i18n::tr(&self.lang, "UpdateErrRateLimit").to_string()
                                } else {
                                    domain::i18n::tr(&self.lang, "UpdateErrNetwork").to_string()
                                };
                            }
                        }
                    }
                }
                UpdateWorkerEvent::DownloadEvent(dev) => match dev {
                    win::updater::DownloadEvent::Progress(p) => {
                        self.update.phase = UpdateUiPhase::Downloading;
                        self.update.downloaded_bytes = p.downloaded_bytes;
                        self.update.total_bytes = p.total_bytes;
                        self.update.speed_bps = p.speed_bps;
                        self.update.status_message =
                            domain::i18n::tr(&self.lang, "UpdateStatusDownloading").to_string();
                    }
                    win::updater::DownloadEvent::Reconnecting {
                        attempt,
                        max_attempts,
                        downloaded_bytes,
                        total_bytes,
                    } => {
                        self.update.phase = UpdateUiPhase::Reconnecting;
                        self.update.reconnect_attempt = attempt;
                        self.update.reconnect_max = max_attempts;
                        self.update.downloaded_bytes = downloaded_bytes;
                        self.update.total_bytes = total_bytes;
                        self.update.status_message = domain::i18n::tr_fmt2(
                            &self.lang,
                            "UpdateStatusReconnectingFmt",
                            attempt,
                            max_attempts,
                        );
                    }
                    win::updater::DownloadEvent::Verifying => {
                        self.update.phase = UpdateUiPhase::Verifying;
                        self.update.status_message =
                            domain::i18n::tr(&self.lang, "UpdateStatusVerifying").to_string();
                    }
                },
                UpdateWorkerEvent::DownloadFinished(res) => {
                    self.update.download_in_flight = false;
                    self.update.cancel_flag = None;
                    match res {
                        Ok(path) => {
                            self.update.phase = UpdateUiPhase::ReadyToInstall;
                            self.update.ready_path = Some(path);
                            if let Some(total) = self.update.total_bytes {
                                self.update.downloaded_bytes = total;
                            }
                            self.update.status_message =
                                domain::i18n::tr(&self.lang, "UpdateStatusReady").to_string();
                        }
                        Err(err) => {
                            if err.is_cancelled {
                                self.update.phase = if self.update.release.is_some() {
                                    UpdateUiPhase::Available
                                } else {
                                    UpdateUiPhase::Idle
                                };
                                self.update.can_resume = err.can_resume;
                                self.update.status_message.clear();
                            } else {
                                self.update.phase = UpdateUiPhase::Failed;
                                self.update.can_resume = err.can_resume;
                                let lower = err.message.to_ascii_lowercase();
                                self.update.status_message = if lower.contains("sha")
                                    || lower.contains("checksum")
                                {
                                    domain::i18n::tr(&self.lang, "UpdateErrChecksum").to_string()
                                } else {
                                    domain::i18n::tr(&self.lang, "UpdateErrNetwork").to_string()
                                };
                            }
                        }
                    }
                }
            }
        }
        changed
    }

    /// Takes the standalone Settings window handle and clears its runtime state
    /// so `on_close` can `DestroyWindow` after releasing the `RefCell` borrow.
    pub(crate) fn take_settings_hwnd_for_destroy(&mut self) -> Option<HWND> {
        let open = self.settings_win.is_open();
        let hwnd = self.settings_win.hwnd;
        self.settings_win.hwnd = HWND::default();
        self.settings_win.surface = None;
        self.settings_win.clear_switch_anims();
        open.then_some(hwnd)
    }

    /// Full shutdown used by `WM_CLOSE`; safe to call more than once.
    pub(crate) fn shutdown(&mut self) {
        if self.hwnd.0.is_null() {
            return;
        }
        self.cancel_update_download();
        self.slide_anim = None;
        self.stop_slide_anim();
        self.cancel_hover_preview();
        self.detach_hotkeys();
        win::clipboard::detach_clipboard_listener(self.hwnd);
        self.preview.destroy();
        self.pins.destroy_all();
        if let Some(hwnd) = self.take_settings_hwnd_for_destroy() {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        self.pending_tray_taskbar_sync = false;
        self.autostart_sync.generation = self.autostart_sync.generation.wrapping_add(1);
        if let Ok(mut pending) = self.autostart_sync.worker_pending.lock() {
            *pending = None;
        }
        if let Some(target) = self.autostart_sync.pending_target.take() {
            if !self.config.self_test {
                let _ = win::sys_ctrl::set_start_with_windows(target);
            }
        }
        self.lan_flow.stop();
        self.pool.shutdown();
        self.clip_flow.shutdown();
        self.flush_settings_now();
        self.tray = None;
        unsafe {
            for timer in [
                TIMER_EDGE_POLL,
                TIMER_MEM_REFRESH,
                TIMER_HW_SYNC,
                TIMER_IDLE_TRIM,
                TIMER_CLICK_OUTSIDE,
                TIMER_HOVER_PREVIEW,
                TIMER_SETTINGS_FLUSH,
                TIMER_TOAST_EXPIRE,
                TIMER_EXPIRY_CLEANUP,
                TIMER_AUTO_UPDATE_CHECK,
                TIMER_UPDATE_BLINK,
                TIMER_TRAY_TASKBAR_SYNC,
                TIMER_AUTOSTART_SYNC,
            ] {
                let _ = KillTimer(self.hwnd, timer);
            }
        }
    }

    /// Applies every dependent setting after an edit (R-11: one chokepoint).
    pub(crate) fn apply_settings_change(&mut self) {
        let _theme = self.normalized_theme();
        self.lang = self.settings_mgr.settings.language.clone();

        let flow_settings = self.settings_mgr.settings.clone();
        self.clip_flow.set_settings(flow_settings.clone());
        self.clip_flow.set_image_root(
            std::path::PathBuf::from(&flow_settings.storage_directory).join("images"),
        );
        self.pool
            .set_deduplicate_on_copy(flow_settings.deduplicate_on_copy);
        self.pool
            .set_max_history_count(flow_settings.max_history_count);
        self.pool.set_max_storage_mb(flow_settings.max_storage_mb);
        self.lan_flow.set_auto_mask(flow_settings.masks_sensitive());

        let scratchpad = self.settings_mgr.settings.scratchpad_content.clone();
        if self.scratchpad.text != scratchpad {
            self.scratchpad.set_text(scratchpad);
        }
        let blacklist = self.settings_mgr.settings.custom_privacy_blacklist.clone();
        if self.blacklist.text != blacklist {
            self.blacklist.set_text(blacklist);
        }

        if self
            .settings_mgr
            .settings
            .dock_edge
            .eq_ignore_ascii_case("Auto")
        {
            self.resolve_dock_left_for_cursor();
        }
        if !self.config.self_test {
            self.register_hotkeys();
            if self.settings_mgr.settings.hide_tray_and_taskbar
                && !self.effective_hide_tray()
                && self.tray.is_none()
            {
                self.sync_tray_visibility();
            }
        }
        self.restyle_window_styles();
        self.update_tray_tooltip();
        self.sync_edge_timer();
        self.sync_hw_timer();
        self.sync_hover_preview();
        self.refresh_stats();
        self.mark_settings_dirty();
        self.sync_settings_window_title();
        self.invalidate();
    }

    /// Cancels any pending hover preview and hides the popup.
    pub(crate) fn cancel_hover_preview(&mut self) {
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = KillTimer(self.hwnd, crate::host::types::TIMER_HOVER_PREVIEW);
            }
        }
        self.pending_preview = None;
        self.preview.hide();
    }

    fn can_show_hover_preview(&self) -> bool {
        self.visible
            && self.slide_anim.is_none()
            && !self.in_modal
            && self.settings_mgr.settings.enable_hover_preview
            && self.overlay == ActiveOverlay::None
            && !(self.is_sidebar() && self.sidebar_view != SidebarView::Clipboard)
            && self.dragging_slider.is_none()
            && self.drag_start.is_none()
            && self.hovered_card_idx.is_some()
    }

    /// Schedules the hover preview timer for the card under the cursor.
    pub(crate) fn sync_hover_preview(&mut self) {
        if !self.can_show_hover_preview() {
            self.cancel_hover_preview();
            return;
        }
        let Some(idx) = self.hovered_card_idx else {
            self.cancel_hover_preview();
            return;
        };
        let Some(card_id) = self.cards.get(idx).map(|card| card.id) else {
            self.cancel_hover_preview();
            return;
        };
        if self.preview.shown_card_id() == Some(card_id) {
            return;
        }
        if self.pending_preview.map(|(id, _)| id) == Some(card_id) {
            return;
        }
        let delay = if self.preview.is_visible() { 115 } else { 320 };
        self.pending_preview = Some((card_id, idx));
        self.pending_preview_generation = self.bump_anim_generation();
        unsafe {
            let _ = SetTimer(
                self.hwnd,
                crate::host::types::TIMER_HOVER_PREVIEW,
                delay,
                None,
            );
        }
    }

    /// Fires the pending preview if it is still the current request.
    pub(crate) fn show_pending_preview(&mut self) {
        unsafe {
            let _ = KillTimer(self.hwnd, crate::host::types::TIMER_HOVER_PREVIEW);
        }
        let Some((card_id, idx)) = self.pending_preview else {
            return;
        };
        self.pending_preview = None;
        if !self.can_show_hover_preview()
            || self.hovered_card_idx != Some(idx)
            || self.preview.shown_card_id() == Some(card_id)
        {
            return;
        }
        let Some(card) = self.cards.get(idx).cloned() else {
            return;
        };
        if self.pending_preview_generation == 0
            || self.anim_generation() != self.pending_preview_generation
        {
            return;
        }
        let revealed = self.revealed_masks.contains(&card.id);
        let Some(card_rect) = self.hovered_card_rect else {
            return;
        };
        let Some(owner) = win::window_fx::get_window_rect(self.hwnd) else {
            return;
        };
        let request = PreviewRequest {
            card,
            theme: self.settings_mgr.settings.theme_mode,
            backdrop: self.settings_mgr.settings.backdrop_material,
            window_opacity: self.settings_mgr.settings.window_opacity,
            lang: self.lang.clone(),
            auto_mask: self.settings_mgr.settings.masks_sensitive(),
            revealed,
            owner_rect_px: (
                owner.left,
                owner.top,
                owner.right - owner.left,
                owner.bottom - owner.top,
            ),
            card_rect_dip: card_rect,
            dock_left: self.dock_left,
            is_centered: !self.is_sidebar(),
            dpi_scale: self.dpi_scale,
        };
        self.preview.show(request);
    }

    /// Applies a `WM_HOTKEY` id (main/Win+V/custom actions are dispatched lock-free in `wnd_proc`).
    pub(crate) fn on_hotkey(&mut self, id: i32) {
        if id == MAIN_HOTKEY_ID || id == WIN_V_HOTKEY_ID {
            self.toggle_window();
        } else if id == EXT_BATCH_HOTKEY_ID {
            commands::toggle_external_batch(self);
        } else if id >= CUSTOM_ACTION_HOTKEY_BASE {
            let index = (id - CUSTOM_ACTION_HOTKEY_BASE) as usize;
            if let Some(action) = self
                .settings_mgr
                .settings
                .custom_actions
                .get(index)
                .cloned()
            {
                if !win::sys_ctrl::execute_custom_action(&action) {
                    let message = if self.lang == "en-US" {
                        format!("Failed to launch: {}", action.name)
                    } else {
                        format!("启动失败：{}", action.name)
                    };
                    self.set_toast(message);
                }
            }
        }
    }
}

/// Shows the window while releasing the `RefCell` borrow across OS focus/size calls.
pub(crate) fn show_window_host(host: &Rc<RefCell<HostState>>, open_settings: bool) {
    let plan = {
        let Ok(mut guard) = host.try_borrow_mut() else {
            return;
        };
        guard.prepare_show(open_settings)
    };
    let Some(plan) = plan else {
        return;
    };
    unsafe {
        let _ = KillTimer(plan.hwnd, TIMER_IDLE_TRIM);
        if IsIconic(plan.hwnd).as_bool() {
            let _ = ShowWindow(plan.hwnd, SW_RESTORE);
        }
        if !plan.is_sidebar {
            let _ = SetWindowPos(
                plan.hwnd,
                if plan.is_pinned {
                    HWND_TOPMOST
                } else {
                    HWND_NOTOPMOST
                },
                plan.geometry.target_x,
                plan.geometry.target_y,
                plan.geometry.target_w,
                plan.geometry.target_h,
                SWP_NOACTIVATE,
            );
            if let Ok(mut guard) = host.try_borrow_mut() {
                wnd_proc::paint(&mut guard);
            }
            let _ = ShowWindow(plan.hwnd, SW_SHOW);
            let _ = bring_window_to_front(plan.hwnd);
            let _ = ValidateRect(plan.hwnd, None);
            let _ = SetFocus(plan.hwnd);
        } else {
            let x = if plan.animate_in {
                plan.geometry.off_x
            } else {
                plan.geometry.target_x
            };
            let _ = SetWindowPos(
                plan.hwnd,
                HWND_TOPMOST,
                x,
                plan.geometry.target_y,
                plan.geometry.target_w,
                plan.geometry.target_h,
                SWP_NOACTIVATE,
            );
            let _ = ShowWindow(plan.hwnd, SW_SHOW);
            if let Ok(mut guard) = host.try_borrow_mut() {
                wnd_proc::paint(&mut guard);
            }
            let _ = ValidateRect(plan.hwnd, None);
            let _ = bring_window_to_front(plan.hwnd);
            let _ = SetFocus(plan.hwnd);
        }
    }
    if let Ok(mut guard) = host.try_borrow_mut() {
        guard.finish_show(&plan);
    }
}

/// Toggles window visibility without holding a `RefCell` borrow across Win32 calls.
pub(crate) fn toggle_window_host(host: &Rc<RefCell<HostState>>) {
    let (should_hide, block_wake) = {
        let Ok(guard) = host.try_borrow() else {
            return;
        };
        let iconic = !guard.hwnd.0.is_null() && unsafe { IsIconic(guard.hwnd).as_bool() };
        let is_foreground =
            !guard.hwnd.0.is_null() && unsafe { GetForegroundWindow() == guard.hwnd };
        let hide = should_hide_on_hotkey(guard.visible, iconic, guard.is_pinned, is_foreground);
        let blocked = !hide && guard.should_block_wake_for_foreground();
        (hide, blocked)
    };
    if should_hide {
        if let Ok(mut guard) = host.try_borrow_mut() {
            guard.hide_window();
        }
    } else if !block_wake {
        show_window_host(host, false);
    }
}

/// Runs the native ClipVertex host: registers the window class, creates the main
/// window, installs the state and pumps messages until `WM_QUIT`.
///
/// `--self-test` runs one synchronous paint pass, writes a telemetry report to
/// `%TEMP%/clipvertex_v4_selftest.txt` and exits without entering the loop.
pub fn run_app(config: HostRuntimeConfig, app_icon: Option<HICON>) -> Result<(), String> {
    let started_at = Instant::now();
    let self_test = config.self_test;
    let start_silent = config.start_silent;

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let instance = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)
            .map_err(|err| err.to_string())?;

        let class_name = to_wide(MAIN_CLASS_NAME);
        let class = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(wnd_proc::main_wnd_proc),
            hInstance: instance.into(),
            hIcon: app_icon.unwrap_or_default(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassW(&class);

        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
            PCWSTR(class_name.as_ptr()),
            w!("ClipVertex"),
            WS_POPUP,
            -32000,
            0,
            360,
            720,
            HWND::default(),
            windows::Win32::UI::WindowsAndMessaging::HMENU::default(),
            instance,
            None,
        )
        .map_err(|err| format!("CreateWindowExW failed: {err}"))?;

        let mut state = match HostState::try_new(config, hwnd) {
            Ok(state) => state,
            Err(err) => {
                let _ = DestroyWindow(hwnd);
                return Err(err);
            }
        };
        state.app_icon = app_icon;
        if let Some(icon) = app_icon {
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                WPARAM(ICON_BIG as usize),
                LPARAM(icon.0 as isize),
            );
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                WPARAM(ICON_SMALL as usize),
                LPARAM(icon.0 as isize),
            );
        }

        let host = install_host(hwnd, state);
        {
            let Ok(mut guard) = host.try_borrow_mut() else {
                return Err("host state is unexpectedly borrowed".to_string());
            };
            let state = &mut *guard;
            state.apply_window_mode_styles(false);
            state.start_services();
            if state.config.recovered_from_corrupt
                || state.settings_mgr.report.recovered_from_corrupt
            {
                let msg = if state.lang == "en-US" {
                    "Corrupt settings.json was backed up; defaults restored"
                } else {
                    "检测到损坏的 settings.json，已备份并恢复默认设置"
                };
                state.set_toast(msg);
            }
        }

        if self_test {
            let cold_start_ms = started_at.elapsed().as_millis();
            let report = {
                let Ok(mut guard) = host.try_borrow_mut() else {
                    return Err("host state is unexpectedly borrowed".to_string());
                };
                let state = &mut *guard;
                state.show_window(false);
                wnd_proc::paint(state);
                format!(
                    "SELF_TEST_OK|cold_start_ms={cold_start_ms}|cards={}|tags={}|dpi_scale={:.2}|visible={}",
                    state.cards.len(),
                    state.custom_tags.len(),
                    state.dpi_scale,
                    state.visible
                )
            };
            let _ = std::fs::write(
                std::env::temp_dir().join("clipvertex_v4_selftest.txt"),
                &report,
            );
            println!("{report}");

            if let Some(host) = host_from(hwnd) {
                if let Ok(mut guard) = host.try_borrow_mut() {
                    guard.shutdown();
                }
            }
            take_host_slot(hwnd);
            let _ = DestroyWindow(hwnd);
            return Ok(());
        }

        if !start_silent {
            show_window_host(&host, false);
        }

        let mut message: MSG = MSG::default();
        while GetMessageW(&mut message, HWND::default(), 0, 0).0 > 0 {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }

        // The window may already be gone (WM_CLOSE destroyed it), so only run
        // the shutdown path when the handle is still valid.
        if let Some(host) = host_from(hwnd) {
            if let Ok(mut guard) = host.try_borrow_mut() {
                guard.shutdown();
            }
        }
        take_host_slot(hwnd);
        drop(host);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::{SettingPatch, UiCommand};
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{PeekMessageW, PM_REMOVE, WM_QUIT};

    struct LiveWindowGuard {
        hwnd: HWND,
        root: std::path::PathBuf,
    }

    impl Drop for LiveWindowGuard {
        fn drop(&mut self) {
            if !self.hwnd.0.is_null() {
                if let Some(host) = host_from(self.hwnd) {
                    if let Ok(mut guard) = host.try_borrow_mut() {
                        guard.shutdown();
                    }
                }
                unsafe {
                    let _ = DestroyWindow(self.hwnd);
                    take_host_slot(self.hwnd);
                    let mut msg = MSG::default();
                    while PeekMessageW(&mut msg, HWND::default(), WM_QUIT, WM_QUIT, PM_REMOVE)
                        .as_bool()
                    {}
                }
            }
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn live_window_mode_switch_roundtrip_presents_both_layered_modes() {
        let _com = win::com::ComGuard::sta();
        let root = std::env::temp_dir().join(format!(
            "clipvertex_live_mode_switch_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create temp root");

        let hwnd = unsafe {
            let instance =
                windows::Win32::System::LibraryLoader::GetModuleHandleW(None).expect("module");
            let class_str = format!("ClipVertexTestHost_{}", std::process::id());
            let class_name = to_wide(&class_str);
            let class = WNDCLASSW {
                style: CS_DBLCLKS,
                lpfnWndProc: Some(wnd_proc::main_wnd_proc),
                hInstance: instance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassW(&class);

            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
                PCWSTR(class_name.as_ptr()),
                w!("ClipVertexTest"),
                WS_POPUP,
                -32000,
                0,
                360,
                720,
                HWND::default(),
                windows::Win32::UI::WindowsAndMessaging::HMENU::default(),
                instance,
                None,
            )
            .expect("CreateWindowExW")
        };

        let _guard = LiveWindowGuard {
            hwnd,
            root: root.clone(),
        };

        let config = HostRuntimeConfig::new(root.clone(), root.clone());
        let state = HostState::try_new(config, hwnd).expect("HostState::try_new");
        let host = install_host(hwnd, state);

        // Initial visible Sidebar(Settings) frame rendered with ID2D1HwndRenderTarget.
        {
            let mut state = host.borrow_mut();
            state.sidebar_view = SidebarView::Settings;
            state.apply_visual_chrome();
            state.apply_target_geometry();
            state.visible = true;
            wnd_proc::paint(&mut state);
            assert!(state.is_sidebar());
            assert!(
                state.rt.is_some(),
                "sidebar mode must create an HWND render target"
            );
            assert!(
                state.layered.is_none(),
                "sidebar mode must not create a ULW surface"
            );
        }

        // Hot-switch Sidebar(Settings) -> Centered on the exact same HWND.
        crate::host::commands::dispatch(
            &host,
            UiCommand::UpdateSetting(SettingPatch::WindowMode(WindowMode::Centered)),
        );
        {
            let mut state = host.borrow_mut();
            assert!(!state.is_sidebar());
            assert_eq!(state.presented_window_mode, WindowMode::Centered);
            assert_eq!(state.sidebar_view, SidebarView::Clipboard);
            assert_eq!(state.overlay, ActiveOverlay::CenteredSettings);
            assert!(
                state.rt.is_none(),
                "old HWND render target must be released when switching to centered"
            );
            assert!(
                state.layered.is_some(),
                "UpdateLayeredWindow must succeed after WS_EX_LAYERED reset"
            );
            assert!(
                state
                    .layout
                    .hit_zones
                    .iter()
                    .any(|zone| zone.command == UiCommand::CloseSettings),
                "centered settings drawer hit zone must be present"
            );
            let mut rect = RECT::default();
            unsafe {
                GetWindowRect(hwnd, &mut rect).expect("GetWindowRect");
            }
            let expected = state.compute_target_geometry();
            assert!(
                ((rect.right - rect.left) - expected.target_w).abs() <= 1,
                "window width {} must match centered width {}",
                rect.right - rect.left,
                expected.target_w
            );
            let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 };
            let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 };
            assert_ne!(style & WS_MINIMIZEBOX.0, 0, "centered needs WS_MINIMIZEBOX");
            assert_ne!(style & WS_SYSMENU.0, 0, "centered needs WS_SYSMENU");
            assert_ne!(style & WS_THICKFRAME.0, 0, "centered needs WS_THICKFRAME");
            assert_eq!(
                style & windows::Win32::UI::WindowsAndMessaging::WS_MAXIMIZEBOX.0,
                0,
                "centered must not enable WS_MAXIMIZEBOX"
            );
            assert_ne!(
                ex_style & WS_EX_APPWINDOW.0,
                0,
                "centered needs WS_EX_APPWINDOW"
            );
            assert_eq!(
                ex_style & WS_EX_TOOLWINDOW.0,
                0,
                "centered strips WS_EX_TOOLWINDOW"
            );
            assert_eq!(
                ex_style & WS_EX_TOPMOST.0,
                0,
                "centered strips WS_EX_TOPMOST"
            );
        }

        // Switch back Centered -> Sidebar on the same HWND.
        crate::host::commands::dispatch(
            &host,
            UiCommand::UpdateSetting(SettingPatch::WindowMode(WindowMode::Sidebar)),
        );
        {
            let state = host.borrow();
            assert!(state.is_sidebar());
            assert_eq!(state.presented_window_mode, WindowMode::Sidebar);
            assert_eq!(state.sidebar_view, SidebarView::Settings);
            assert_eq!(state.overlay, ActiveOverlay::None);
            assert!(
                state.layered.is_none(),
                "ULW surface must be released when switching back to sidebar"
            );
            assert!(
                state.rt.is_some(),
                "sidebar HWND render target must be recreated cleanly"
            );
            let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 };
            let ex_style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 };
            assert_eq!(style & (WS_MINIMIZEBOX | WS_SYSMENU).0, 0);
            assert_eq!(ex_style & WS_EX_APPWINDOW.0, 0);
            assert_ne!(ex_style & WS_EX_TOOLWINDOW.0, 0);
            assert_ne!(ex_style & WS_EX_TOPMOST.0, 0);
        }

        // Switch Sidebar -> Centered a second time to verify repeated toggles stay clean.
        crate::host::commands::dispatch(
            &host,
            UiCommand::UpdateSetting(SettingPatch::WindowMode(WindowMode::Centered)),
        );
        {
            let state = host.borrow();
            assert!(state.rt.is_none());
            assert!(state.layered.is_some());
            assert_eq!(state.sidebar_view, SidebarView::Clipboard);
            assert_eq!(state.overlay, ActiveOverlay::CenteredSettings);
        }

        // Resize & move Centered window via Win32 and verify WM_EXITSIZEMOVE persists bounds.
        unsafe {
            let _ = SetWindowPos(hwnd, HWND_NOTOPMOST, 40, 50, 720, 520, SWP_NOACTIVATE);
            let _ = SendMessageW(
                hwnd,
                windows::Win32::UI::WindowsAndMessaging::WM_EXITSIZEMOVE,
                WPARAM(0),
                LPARAM(0),
            );
        }
        {
            let mut state = host.borrow_mut();
            let s = &state.settings_mgr.settings;
            assert_eq!(s.centered_x, Some(40));
            assert_eq!(s.centered_y, Some(50));
            let expected_w_dip = (720.0 / state.dpi_scale).round() as i32;
            let expected_h_dip = (520.0 / state.dpi_scale).round() as i32;
            assert_eq!(s.centered_width, Some(expected_w_dip));
            assert_eq!(s.centered_height, Some(expected_h_dip));

            let geo = state.compute_target_geometry();
            assert_eq!(geo.target_x, 40);
            assert_eq!(geo.target_y, 50);
            assert!((geo.target_w - 720).abs() <= 1);
            assert!((geo.target_h - 520).abs() <= 1);

            let reloaded = domain::settings::SettingsManager::load_with_root_no_save(root);
            assert_eq!(reloaded.settings.centered_x, Some(40));
            assert_eq!(reloaded.settings.centered_y, Some(50));
            assert_eq!(reloaded.settings.centered_width, Some(expected_w_dip));
            assert_eq!(reloaded.settings.centered_height, Some(expected_h_dip));
        }

        drop(host);
    }

    #[test]
    fn compute_auto_centered_dip_size_adapts_to_work_area() {
        let small = RECT {
            left: 0,
            top: 0,
            right: 1280,
            bottom: 720,
        };
        let (sw, sh) = compute_auto_centered_dip_size(small, 1.25);
        assert!((sw - 634.88).abs() < 1.0);
        assert!((sh - 420.0).abs() < 1.0);

        let large = RECT {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1400,
        };
        let (lw, lh) = compute_auto_centered_dip_size(large, 1.0);
        assert_eq!(lw, CENTERED_MAX_AUTO_DIP_W);
        assert_eq!(lh, CENTERED_MAX_AUTO_DIP_H);
    }

    #[test]
    fn resolve_centered_geometry_preserves_saved_bounds_and_clamps_offscreen() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        let auto_geo = resolve_centered_geometry(work, 1.0, None, None);
        assert_eq!(auto_geo.target_w, 1160);
        assert_eq!(auto_geo.target_h, 749);
        assert_eq!(auto_geo.target_x, (1920 - 1160) / 2);
        assert_eq!(auto_geo.target_y, (1040 - 749) / 2);

        let saved_geo = resolve_centered_geometry(work, 1.0, Some((120, 80)), Some((900, 620)));
        assert_eq!(saved_geo.target_x, 120);
        assert_eq!(saved_geo.target_y, 80);
        assert_eq!(saved_geo.target_w, 900);
        assert_eq!(saved_geo.target_h, 620);

        let clamped_geo =
            resolve_centered_geometry(work, 1.0, Some((5000, -200)), Some((2400, 1200)));
        assert_eq!(clamped_geo.target_w, 1920);
        assert_eq!(clamped_geo.target_h, 1040);
        assert_eq!(clamped_geo.target_x, 0);
        assert_eq!(clamped_geo.target_y, 0);

        let min_clamped = resolve_centered_geometry(work, 1.0, Some((100, 100)), Some((200, 200)));
        assert_eq!(min_clamped.target_w, CENTERED_MIN_DIP_W as i32);
        assert_eq!(min_clamped.target_h, CENTERED_MIN_DIP_H as i32);
    }

    #[test]
    fn should_hide_on_hotkey_covers_all_flag_combinations() {
        for visible in [false, true] {
            for iconic in [false, true] {
                for is_pinned in [false, true] {
                    for is_foreground in [false, true] {
                        let expected = if is_pinned {
                            visible && !iconic
                        } else {
                            visible && !iconic && is_foreground
                        };
                        assert_eq!(
                            should_hide_on_hotkey(visible, iconic, is_pinned, is_foreground),
                            expected,
                            "mismatch for visible={visible}, iconic={iconic}, is_pinned={is_pinned}, is_foreground={is_foreground}"
                        );
                    }
                }
            }
        }
    }
}
