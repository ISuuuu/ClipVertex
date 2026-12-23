//! Standalone QQ-style two-column Settings window.
//!
//! Safety model (audit M-01): stores `Box<SettingsHostSlot(Weak<RefCell<HostState>>)>`
//! in `GWLP_USERDATA`. Every message upgrades the `Weak` to `Rc`, borrows with
//! `try_borrow_mut()`, and drops the borrow before any nested loop
//! (`CreateWindowExW`, `ShowWindow`, `DestroyWindow`, `WM_NCLBUTTONDOWN`,
//! or `commands::dispatch`).

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::sync::Once;

use domain::i18n::tr;
use win::window_fx::get_target_monitor_bounds;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, InvalidateRect, ScreenToClient, ValidateRect, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
    VK_A, VK_C, VK_CONTROL, VK_DELETE, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_MENU, VK_RETURN,
    VK_RIGHT, VK_SHIFT, VK_V, VK_X,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetCursorPos, GetWindowLongPtrW,
    IsIconic, IsWindow, KillTimer, LoadCursorW, RegisterClassW, SendMessageW, SetCursor,
    SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, CS_DBLCLKS,
    CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, HTCAPTION, HTCLIENT, ICON_BIG, ICON_SMALL, IDC_ARROW,
    IDC_HAND, SIZE_MINIMIZED, SWP_NOACTIVATE, SWP_NOZORDER, SW_MINIMIZE, SW_RESTORE, SW_SHOW,
    WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND,
    WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY, WM_NCLBUTTONDOWN, WM_PAINT,
    WM_SETCURSOR, WM_SETICON, WM_SETTINGCHANGE, WM_SIZE, WM_TIMER, WNDCLASSW, WS_EX_APPWINDOW,
    WS_EX_LAYERED, WS_EX_TOPMOST, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU,
};

use crate::contracts::{ActiveOverlay, DraggingSlider, FocusedField, SidebarView, UiCommand};
use crate::gfx::{GfxContext, LayeredSurface};
use crate::host::commands;
use crate::host::state::HostState;
use crate::host::types::{SWITCH_ANIM_INTERVAL_MS, TIMER_SWITCH_ANIM};
use crate::views::settings_view::{
    render_settings_window_with_policies, SETTINGS_WIN_DIP_H, SETTINGS_WIN_DIP_W,
};

static SETTINGS_CLASS: Once = Once::new();
const SETTINGS_CLASS_NAME: PCWSTR = w!("ClipVertexSettingsWindow");

struct SettingsHostSlot(Weak<RefCell<HostState>>);

fn settings_host_from(hwnd: HWND) -> Option<Rc<RefCell<HostState>>> {
    if hwnd.0.is_null() {
        return None;
    }
    unsafe {
        let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const SettingsHostSlot;
        if raw.is_null() {
            None
        } else {
            (*raw).0.upgrade()
        }
    }
}

unsafe fn take_settings_host_slot(hwnd: HWND) {
    if hwnd.0.is_null() {
        return;
    }
    let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SettingsHostSlot;
    if raw.is_null() {
        return;
    }
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
    drop(Box::from_raw(raw));
}

/// Opens the single-instance standalone Settings window, or focuses it if already open.
pub fn open_settings_window(host: &Rc<RefCell<HostState>>) {
    let existing = {
        let Ok(mut guard) = host.try_borrow_mut() else {
            return;
        };
        guard.focused = FocusedField::None;
        let mut main_changed = false;
        if guard.sidebar_view == SidebarView::Settings {
            guard.sidebar_view = SidebarView::Clipboard;
            guard.sync_hw_timer();
            main_changed = true;
        }
        if guard.overlay == ActiveOverlay::CenteredSettings {
            guard.overlay = ActiveOverlay::None;
            main_changed = true;
        }
        if main_changed {
            guard.invalidate();
        }
        if guard.settings_win.is_open() {
            guard.memory_text = win::memory::get_formatted_memory_usage();
            guard.refresh_stats();
            guard.sync_settings_topmost_band();
            guard.sync_settings_window_title();
            guard.sync_mem_timer();
            guard.sync_update_blink_timer();
            Some((guard.settings_win.hwnd, guard.config.self_test))
        } else {
            None
        }
    };

    if let Some((hwnd, self_test)) = existing {
        if !self_test {
            unsafe {
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                } else {
                    let _ = ShowWindow(hwnd, SW_SHOW);
                }
                let _ = SetForegroundWindow(hwnd);
            }
        }
        unsafe {
            let _ = InvalidateRect(hwnd, None, false);
        }
        return;
    }

    let (monitor_strategy, app_icon, lang, self_test, want_topmost) = {
        let Ok(guard) = host.try_borrow() else {
            return;
        };
        (
            guard.settings_mgr.settings.monitor_strategy,
            guard.app_icon,
            guard.lang.clone(),
            guard.config.self_test,
            guard.is_main_topmost(),
        )
    };

    let Ok(instance) = (unsafe { GetModuleHandleW(None) }) else {
        return;
    };
    SETTINGS_CLASS.call_once(|| {
        let class = WNDCLASSW {
            style: CS_DBLCLKS | CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(settings_wnd_proc),
            hInstance: instance.into(),
            hIcon: app_icon.unwrap_or_default(),
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
            lpszClassName: SETTINGS_CLASS_NAME,
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassW(&class);
        }
    });

    let bounds = get_target_monitor_bounds(monitor_strategy);
    let dpi = bounds.dpi_scale_x.max(1.0) as f32;
    let work = bounds.work_rect;
    let work_w_dip = (work.right - work.left).max(320) as f32 / dpi;
    let work_h_dip = (work.bottom - work.top).max(240) as f32 / dpi;
    let dip_w = SETTINGS_WIN_DIP_W.min((work_w_dip - 24.0).max(320.0));
    let dip_h = SETTINGS_WIN_DIP_H.min((work_h_dip - 24.0).max(240.0));
    let px_w = (dip_w * dpi).round() as i32;
    let px_h = (dip_h * dpi).round() as i32;
    let x = work.left + ((work.right - work.left) - px_w) / 2;
    let y = work.top + ((work.bottom - work.top) - px_h) / 2;

    let title: Vec<u16> = format!("{} - {}", tr(&lang, "AppTitle"), tr(&lang, "SettingsTitle"))
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    let ex_style = if want_topmost {
        WS_EX_LAYERED | WS_EX_APPWINDOW | WS_EX_TOPMOST
    } else {
        WS_EX_LAYERED | WS_EX_APPWINDOW
    };

    let Ok(hwnd) = (unsafe {
        CreateWindowExW(
            ex_style,
            SETTINGS_CLASS_NAME,
            PCWSTR(title.as_ptr()),
            WS_POPUP | WS_MINIMIZEBOX | WS_SYSMENU,
            x,
            y,
            px_w,
            px_h,
            None,
            None,
            instance,
            None,
        )
    }) else {
        return;
    };

    if hwnd.0.is_null() {
        return;
    }

    let slot = Box::new(SettingsHostSlot(Rc::downgrade(host)));
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(slot) as isize);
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
    }

    {
        let Ok(mut guard) = host.try_borrow_mut() else {
            unsafe {
                let _ = DestroyWindow(hwnd);
                take_settings_host_slot(hwnd);
            }
            return;
        };
        guard.settings_win.hwnd = hwnd;
        guard.settings_win.dpi_scale = dpi;
        guard.settings_win.surface = None;
        guard.settings_win.hover_pt = None;
        guard.settings_win.tracking_mouse = false;
        guard.settings_win.dragging_slider = None;
        guard.settings_win.clear_switch_anims();
        guard.settings_scroll_y = 0.0;
        guard.memory_text = win::memory::get_formatted_memory_usage();
        guard.refresh_stats();
        guard.sync_mem_timer();
        guard.sync_update_blink_timer();
        paint_settings_window(&mut guard);
    }

    if !self_test {
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

/// Closes the standalone Settings window if open and clears any residual settings view flags.
pub fn close_settings_window(host: &Rc<RefCell<HostState>>) {
    let hwnd_to_destroy = {
        let Ok(mut guard) = host.try_borrow_mut() else {
            return;
        };
        if guard.focused == FocusedField::Blacklist {
            guard.focused = FocusedField::None;
        }
        if guard.sidebar_view == SidebarView::Settings {
            guard.sidebar_view = SidebarView::Clipboard;
            guard.sync_hw_timer();
        }
        if guard.overlay == ActiveOverlay::CenteredSettings {
            guard.overlay = ActiveOverlay::None;
        }
        guard.invalidate();
        guard
            .settings_win
            .is_open()
            .then_some(guard.settings_win.hwnd)
    };

    if let Some(hwnd) = hwnd_to_destroy {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

pub(crate) fn paint_settings_window(state: &mut HostState) {
    paint_settings_window_inner(state, true);
}

fn paint_settings_window_inner(state: &mut HostState, allow_scroll_clamp_repaint: bool) {
    let hwnd = state.settings_win.hwnd;
    if hwnd.0.is_null() || !unsafe { IsWindow(hwnd).as_bool() } {
        return;
    }
    if unsafe { IsIconic(hwnd).as_bool() } {
        return;
    }
    let mut rect = RECT::default();
    if unsafe { GetClientRect(hwnd, &mut rect) }.is_err() {
        return;
    }
    if rect.right <= rect.left || rect.bottom <= rect.top {
        return;
    }
    let px_w = (rect.right - rect.left) as u32;
    let px_h = (rect.bottom - rect.top) as u32;
    let dpi = state.settings_win.dpi_scale.max(0.5);
    let dip_w = px_w as f32 / dpi;
    let dip_h = px_h as f32 / dpi;
    let hover = state.settings_win.hover_pt;

    if state.gfx.is_none() {
        state.gfx = GfxContext::new().ok();
    }
    let Some(gfx) = state.gfx.take() else {
        return;
    };

    let mut layout = std::mem::take(&mut state.settings_win.layout);
    let mut thumbs = std::mem::take(&mut state.thumbs);
    let mut surface = state.settings_win.surface.take();
    let caret = layout.caret_anchor_dip;
    let mut device_lost = false;

    if surface.is_none() {
        surface = LayeredSurface::new(&gfx, px_w, px_h).ok();
    }
    if let Some(surf) = surface.as_mut() {
        if surf.ensure_size(px_w, px_h).is_ok() {
            let model = state.render_model(caret);
            let res = surf.render_and_present(hwnd, &gfx, &mut thumbs, dpi, |canvas| {
                render_settings_window_with_policies(
                    canvas,
                    &model,
                    &mut layout,
                    dip_w,
                    dip_h,
                    hover,
                    &state.policy_rules,
                    &state.known_source_apps,
                );
            });
            if res.is_err() {
                thumbs.clear();
                surface = None;
                device_lost = true;
            }
        }
    }

    state.gfx = Some(gfx);
    state.thumbs = thumbs;
    state.settings_win.surface = surface;
    state.settings_max_scroll = layout.settings_max_scroll;
    state.settings_win.layout = layout;

    let max_scroll = state.settings_max_scroll.max(0.0);
    let need_clamp_repaint = if state.settings_scroll_y > max_scroll + 0.01 {
        state.settings_scroll_y = max_scroll;
        allow_scroll_clamp_repaint && !device_lost
    } else {
        false
    };

    if device_lost {
        unsafe {
            let _ = InvalidateRect(hwnd, None, false);
        }
    } else if need_clamp_repaint {
        paint_settings_window_inner(state, false);
    }
}

fn low_word(value: LPARAM) -> i32 {
    (value.0 & 0xFFFF) as u16 as i16 as i32
}

fn high_word(value: LPARAM) -> i32 {
    ((value.0 >> 16) & 0xFFFF) as u16 as i16 as i32
}

fn hit_zone_at(state: &HostState, px: i32, py: i32) -> Option<&crate::contracts::HitZone> {
    let dpi = state.settings_win.dpi_scale.max(0.5);
    let x = px as f32 / dpi;
    let y = py as f32 / dpi;
    state
        .settings_win
        .layout
        .hit_zones
        .iter()
        .rev()
        .find(|z| z.rect.contains(x, y))
}

fn apply_settings_slider(state: &mut HostState, kind: DraggingSlider, px: i32) {
    let track = state.settings_win.slider_track_rect;
    if track.w <= 1.0 {
        return;
    }
    let dip_x = px as f32 / state.settings_win.dpi_scale.max(0.5);
    let ratio = ((dip_x - track.x) / track.w).clamp(0.0, 1.0);
    match kind {
        DraggingSlider::SidebarHeight => {
            let percent = (45.0 + ratio * 55.0).round().clamp(45.0, 100.0) as i32;
            if percent != state.settings_mgr.settings.sidebar_height_percent {
                state.settings_mgr.settings.sidebar_height_percent = percent;
                state.mark_settings_dirty();
                state.apply_target_geometry();
                state.invalidate();
            }
        }
        DraggingSlider::Opacity => {
            let transparency = (ratio * 0.85).clamp(0.0, 0.85);
            let opacity = (1.0 - transparency as f64).clamp(0.15, 1.0);
            state.settings_mgr.settings.window_opacity = opacity;
            state.apply_visual_chrome();
            state.mark_settings_dirty();
            state.invalidate();
        }
        DraggingSlider::Brightness | DraggingSlider::Volume => {}
    }
}

fn on_settings_lbutton_down(host: &Rc<RefCell<HostState>>, hwnd: HWND, lparam: LPARAM) {
    let (px, py) = (low_word(lparam), high_word(lparam));
    enum PostAction {
        None,
        DragHeader,
        Minimize,
        Close,
        Focus(FocusedField),
        Dispatch(UiCommand),
    }

    let mut capture = false;
    let action = {
        let Ok(mut guard) = host.try_borrow_mut() else {
            return;
        };
        let state = &mut *guard;
        if let Some(zone) = hit_zone_at(state, px, py).cloned() {
            match zone.command {
                UiCommand::DragWindowHeader => PostAction::DragHeader,
                UiCommand::MinimizeWindow => PostAction::Minimize,
                UiCommand::CloseSettings | UiCommand::CloseWindow => PostAction::Close,
                UiCommand::SliderSidebarHeight => {
                    state.settings_win.slider_track_rect = zone.rect;
                    state.settings_win.dragging_slider = Some(DraggingSlider::SidebarHeight);
                    capture = true;
                    apply_settings_slider(state, DraggingSlider::SidebarHeight, px);
                    PostAction::None
                }
                UiCommand::SliderOpacity => {
                    state.settings_win.slider_track_rect = zone.rect;
                    state.settings_win.dragging_slider = Some(DraggingSlider::Opacity);
                    capture = true;
                    apply_settings_slider(state, DraggingSlider::Opacity, px);
                    PostAction::None
                }
                UiCommand::FocusField(field) => {
                    state.focused = field;
                    state.invalidate();
                    PostAction::Focus(field)
                }
                other => {
                    if state.focused != FocusedField::None {
                        state.focused = FocusedField::None;
                    }
                    PostAction::Dispatch(other)
                }
            }
        } else {
            if state.focused != FocusedField::None {
                state.focused = FocusedField::None;
                state.invalidate();
            }
            PostAction::None
        }
    };

    if capture {
        unsafe {
            SetCapture(hwnd);
        }
    }

    match action {
        PostAction::None => {}
        PostAction::DragHeader => unsafe {
            let _ = ReleaseCapture();
            let _ = SendMessageW(
                hwnd,
                WM_NCLBUTTONDOWN,
                WPARAM(HTCAPTION as usize),
                LPARAM(0),
            );
        },
        PostAction::Minimize => unsafe {
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
        },
        PostAction::Close => unsafe {
            let _ = DestroyWindow(hwnd);
        },
        PostAction::Focus(field) => {
            if field != FocusedField::None {
                unsafe {
                    let _ = SetFocus(hwnd);
                }
            }
        }
        PostAction::Dispatch(cmd) => {
            if cmd != UiCommand::None {
                commands::dispatch(host, cmd);
                let start_anim_timer = if let Ok(mut guard) = host.try_borrow_mut() {
                    if guard.settings_win.is_active() {
                        paint_settings_window(&mut guard);
                        unsafe {
                            let _ = ValidateRect(hwnd, None);
                        }
                    }
                    !guard.settings_win.switch_anims.is_empty() && !guard.config.self_test
                } else {
                    false
                };
                if start_anim_timer {
                    unsafe {
                        let _ = SetTimer(hwnd, TIMER_SWITCH_ANIM, SWITCH_ANIM_INTERVAL_MS, None);
                    }
                }
            }
        }
    }
}

fn on_settings_mouse_move(host: &Rc<RefCell<HostState>>, hwnd: HWND, lparam: LPARAM) {
    let (px, py) = (low_word(lparam), high_word(lparam));
    let Ok(mut guard) = host.try_borrow_mut() else {
        return;
    };
    let state = &mut *guard;
    let dpi = state.settings_win.dpi_scale.max(0.5);
    let prev_hover = state.settings_win.hover_pt;
    let prev_cmd = prev_hover.and_then(|(hx, hy)| {
        state
            .settings_win
            .layout
            .hit_zones
            .iter()
            .rev()
            .find(|z| z.rect.contains(hx, hy))
            .map(|z| z.command.clone())
    });

    state.settings_win.hover_pt = Some((px as f32 / dpi, py as f32 / dpi));
    if let Some(kind) = state.settings_win.dragging_slider {
        apply_settings_slider(state, kind, px);
        return;
    }

    if !state.settings_win.tracking_mouse {
        state.settings_win.tracking_mouse = true;
        let mut track = TRACKMOUSEEVENT {
            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: hwnd,
            dwHoverTime: 0,
        };
        unsafe {
            let _ = TrackMouseEvent(&mut track);
        }
    }

    let next_cmd = hit_zone_at(state, px, py).map(|z| z.command.clone());
    if prev_hover.is_none() || next_cmd != prev_cmd {
        unsafe {
            let _ = InvalidateRect(hwnd, None, false);
        }
    }
}

fn finish_settings_slider_drag(host: &Rc<RefCell<HostState>>, hwnd: HWND, release_capture: bool) {
    let released = {
        let Ok(mut guard) = host.try_borrow_mut() else {
            return;
        };
        let kind = guard.settings_win.dragging_slider.take();
        if kind.is_some() {
            guard.flush_settings_now();
            guard.invalidate();
        }
        kind.is_some()
    };
    if released {
        unsafe {
            if release_capture {
                let _ = ReleaseCapture();
            }
            let _ = InvalidateRect(hwnd, None, false);
        }
    }
}

fn on_settings_mouse_wheel(host: &Rc<RefCell<HostState>>, hwnd: HWND, wparam: WPARAM) {
    let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
    if delta == 0 {
        return;
    }
    let Ok(mut guard) = host.try_borrow_mut() else {
        return;
    };
    let step = guard.wheel_scroll_step(delta, SETTINGS_WIN_DIP_H - 80.0);
    let max_scroll = guard.settings_win.layout.settings_max_scroll.max(0.0);
    let next = (guard.settings_scroll_y - step).clamp(0.0, max_scroll);
    if (next - guard.settings_scroll_y).abs() > 0.01 {
        guard.settings_scroll_y = next;
        unsafe {
            let _ = InvalidateRect(hwnd, None, false);
        }
    }
}

fn on_settings_key_down(host: &Rc<RefCell<HostState>>, hwnd: HWND, wparam: WPARAM) {
    let key = wparam.0 as u16;
    let control = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
    let shift = unsafe { (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 };
    let alt = unsafe { (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0 };

    let should_destroy = {
        let Ok(mut guard) = host.try_borrow_mut() else {
            return;
        };
        let state = &mut *guard;
        if key == VK_ESCAPE.0 {
            if state.overlay == ActiveOverlay::Update {
                state.overlay = ActiveOverlay::None;
                state.invalidate();
                false
            } else if state.focused == FocusedField::Blacklist {
                state.focused = FocusedField::None;
                state.invalidate();
                false
            } else {
                true
            }
        } else if state.focused == FocusedField::Blacklist {
            if control && !alt && key == VK_A.0 {
                if state.blacklist.select_all() {
                    state.invalidate();
                }
            } else if control && !alt && key == VK_C.0 {
                if let Some(text) = state.blacklist.selected_text() {
                    let _ = win::clipboard::set_clipboard_text(text);
                }
            } else if control && !alt && key == VK_X.0 {
                if let Some(text) = state.blacklist.selected_text().map(str::to_string) {
                    let _ = win::clipboard::set_clipboard_text(&text);
                    state.blacklist.delete_selection();
                    state.settings_mgr.settings.custom_privacy_blacklist =
                        state.blacklist.text.clone();
                    state.mark_settings_dirty();
                    state.invalidate();
                }
            } else if control && !alt && key == VK_V.0 {
                if let Some(clip) = win::clipboard::get_clipboard_text() {
                    let clean = clip.replace(['\r', '\n'], " ");
                    state.blacklist.insert_str(&clean);
                    state.settings_mgr.settings.custom_privacy_blacklist =
                        state.blacklist.text.clone();
                    state.mark_settings_dirty();
                    state.invalidate();
                }
            } else if key == VK_RETURN.0 {
                state.focused = FocusedField::None;
                state.invalidate();
            } else {
                let mut edited = false;
                let mut moved = false;
                if key == VK_LEFT.0 {
                    moved = state.blacklist.move_left_ext(shift);
                } else if key == VK_RIGHT.0 {
                    moved = state.blacklist.move_right_ext(shift);
                } else if key == VK_HOME.0 {
                    moved = state.blacklist.move_home_ext(shift);
                } else if key == VK_END.0 {
                    moved = state.blacklist.move_end_ext(shift);
                } else if key == VK_DELETE.0 {
                    edited = state.blacklist.delete_forward();
                }
                if edited {
                    state.settings_mgr.settings.custom_privacy_blacklist =
                        state.blacklist.text.clone();
                    state.mark_settings_dirty();
                }
                if edited || moved {
                    state.invalidate();
                }
            }
            false
        } else {
            false
        }
    };

    if should_destroy {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

fn on_settings_char(host: &Rc<RefCell<HostState>>, code: u32) {
    let Ok(mut guard) = host.try_borrow_mut() else {
        return;
    };
    let state = &mut *guard;
    if state.focused != FocusedField::Blacklist {
        return;
    }
    let changed = match code {
        0x08 => state.blacklist.backspace(),
        0x7F => state.blacklist.delete_forward(),
        _ => {
            let Some(ch) = char::from_u32(code) else {
                return;
            };
            if ch.is_control() {
                false
            } else {
                state.blacklist.insert_char(ch);
                true
            }
        }
    };
    if changed {
        state.settings_mgr.settings.custom_privacy_blacklist = state.blacklist.text.clone();
        state.mark_settings_dirty();
        state.invalidate();
    }
}

fn on_settings_set_cursor(host: &Rc<RefCell<HostState>>, hwnd: HWND, lparam: LPARAM) -> bool {
    if (low_word(lparam) as u32) != HTCLIENT {
        return false;
    }
    let hand = {
        let Ok(guard) = host.try_borrow() else {
            return false;
        };
        let mut pt = POINT::default();
        let dip_pt = if unsafe { GetCursorPos(&mut pt) }.is_ok()
            && unsafe { ScreenToClient(hwnd, &mut pt) }.as_bool()
        {
            let dpi = guard.settings_win.dpi_scale.max(0.5);
            Some((pt.x as f32 / dpi, pt.y as f32 / dpi))
        } else {
            guard.settings_win.hover_pt
        };
        dip_pt
            .and_then(|(x, y)| {
                guard
                    .settings_win
                    .layout
                    .hit_zones
                    .iter()
                    .rev()
                    .find(|z| z.rect.contains(x, y))
                    .map(|z| z.hand_cursor)
            })
            .unwrap_or(false)
    };
    unsafe {
        if let Ok(cursor) = LoadCursorW(None, if hand { IDC_HAND } else { IDC_ARROW }) {
            SetCursor(cursor);
        }
    }
    true
}

unsafe extern "system" fn settings_wnd_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            if let Some(host) = settings_host_from(hwnd) {
                if let Ok(mut guard) = host.try_borrow_mut() {
                    paint_settings_window(&mut guard);
                }
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if let Some(host) = settings_host_from(hwnd) {
                if on_settings_set_cursor(&host, hwnd, lparam) {
                    return LRESULT(1);
                }
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        WM_LBUTTONDOWN => {
            if let Some(host) = settings_host_from(hwnd) {
                on_settings_lbutton_down(&host, hwnd, lparam);
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            if let Some(host) = settings_host_from(hwnd) {
                if let Ok(mut guard) = host.try_borrow_mut() {
                    let (px, py) = (low_word(lparam), high_word(lparam));
                    if let Some(zone) = hit_zone_at(&guard, px, py) {
                        if zone.command == UiCommand::FocusField(FocusedField::Blacklist)
                            && guard.focused == FocusedField::Blacklist
                            && guard.blacklist.select_all()
                        {
                            guard.invalidate();
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if let Some(host) = settings_host_from(hwnd) {
                on_settings_mouse_move(&host, hwnd, lparam);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if let Some(host) = settings_host_from(hwnd) {
                finish_settings_slider_drag(&host, hwnd, true);
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            if let Some(host) = settings_host_from(hwnd) {
                finish_settings_slider_drag(&host, hwnd, false);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if let Some(host) = settings_host_from(hwnd) {
                if let Ok(mut guard) = host.try_borrow_mut() {
                    guard.settings_win.tracking_mouse = false;
                    guard.settings_win.hover_pt = None;
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            if let Some(host) = settings_host_from(hwnd) {
                on_settings_mouse_wheel(&host, hwnd, wparam);
            }
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            if let Some(host) = settings_host_from(hwnd) {
                if let Ok(mut guard) = host.try_borrow_mut() {
                    guard.refresh_wheel_scroll_lines();
                }
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        WM_KEYDOWN => {
            if let Some(host) = settings_host_from(hwnd) {
                on_settings_key_down(&host, hwnd, wparam);
            }
            LRESULT(0)
        }
        WM_CHAR => {
            if let Some(host) = settings_host_from(hwnd) {
                on_settings_char(&host, wparam.0 as u32);
            }
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            if let Some(host) = settings_host_from(hwnd) {
                if let Ok(mut guard) = host.try_borrow_mut() {
                    if guard.focused == FocusedField::Blacklist {
                        guard.focused = FocusedField::None;
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_IME_STARTCOMPOSITION => {
            if let Some(host) = settings_host_from(hwnd) {
                if let Ok(guard) = host.try_borrow() {
                    let (x, y) = guard.settings_win.layout.caret_anchor_dip;
                    crate::views::text_input::position_ime_window(
                        hwnd,
                        x,
                        y,
                        guard.settings_win.dpi_scale,
                    );
                }
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as u32;
            if new_dpi >= 96 && lparam.0 != 0 {
                let suggested = *(lparam.0 as *const RECT);
                if let Some(host) = settings_host_from(hwnd) {
                    if let Ok(mut guard) = host.try_borrow_mut() {
                        guard.settings_win.dpi_scale = new_dpi as f32 / 96.0;
                        guard.settings_win.surface = None;
                        guard.thumbs.clear();
                    }
                }
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    suggested.left,
                    suggested.top,
                    suggested.right - suggested.left,
                    suggested.bottom - suggested.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_SIZE => {
            if let Some(host) = settings_host_from(hwnd) {
                if let Ok(mut guard) = host.try_borrow_mut() {
                    guard.sync_mem_timer();
                    guard.sync_update_blink_timer();
                    if wparam.0 as u32 != SIZE_MINIMIZED && guard.settings_win.is_active() {
                        paint_settings_window(&mut guard);
                        let _ = ValidateRect(hwnd, None);
                    }
                }
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_SWITCH_ANIM {
                let mut stop_timer = false;
                if let Some(host) = settings_host_from(hwnd) {
                    if let Ok(mut guard) = host.try_borrow_mut() {
                        let (changed, running) = guard.settings_win.advance_switch_anims();
                        if changed && guard.settings_win.is_active() {
                            paint_settings_window(&mut guard);
                            let _ = ValidateRect(hwnd, None);
                        }
                        if !running {
                            stop_timer = true;
                        }
                    }
                } else {
                    stop_timer = true;
                }
                if stop_timer {
                    let _ = KillTimer(hwnd, TIMER_SWITCH_ANIM);
                }
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, TIMER_SWITCH_ANIM);
            if let Some(host) = settings_host_from(hwnd) {
                if let Ok(mut guard) = host.try_borrow_mut() {
                    guard.flush_settings_now();
                    guard.settings_win.hwnd = HWND::default();
                    guard.settings_win.surface = None;
                    guard.settings_win.layout = Default::default();
                    guard.settings_win.hover_pt = None;
                    guard.settings_win.tracking_mouse = false;
                    guard.settings_win.dragging_slider = None;
                    guard.settings_win.clear_switch_anims();
                    if guard.focused == FocusedField::Blacklist {
                        guard.focused = FocusedField::None;
                    }
                    if guard.overlay == ActiveOverlay::Update {
                        guard.overlay = ActiveOverlay::None;
                        guard.invalidate();
                    }
                    guard.sync_update_blink_timer();
                    guard.sync_mem_timer();
                }
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            take_settings_host_slot(hwnd);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::types::HostRuntimeConfig;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_root(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "clipvertex_settings_win_{tag}_{}_{}",
            std::process::id(),
            id
        ));
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn settings_window_is_single_instance_and_releases_surface_on_close() {
        let _com = win::com::ComGuard::sta();
        let root = temp_root("lifecycle");
        let mut config = HostRuntimeConfig::new(root.clone(), root.clone());
        config.self_test = true;
        let state = HostState::try_new(config, HWND::default()).expect("HostState");
        let host = Rc::new(RefCell::new(state));

        open_settings_window(&host);
        let first_hwnd = {
            let guard = host.borrow();
            assert!(guard.settings_win.is_open());
            assert_eq!(guard.settings_dialog_owner_hwnd(), guard.settings_win.hwnd);
            assert!(guard.settings_win.surface.is_some());
            guard.settings_win.hwnd
        };

        open_settings_window(&host);
        {
            let guard = host.borrow();
            assert_eq!(guard.settings_win.hwnd, first_hwnd);
        }

        {
            let mut guard = host.borrow_mut();
            guard.overlay = ActiveOverlay::Update;
        }

        close_settings_window(&host);
        {
            let guard = host.borrow();
            assert!(!guard.settings_win.is_open());
            assert!(guard.settings_win.hwnd.0.is_null());
            assert!(guard.settings_win.surface.is_none());
            assert_eq!(guard.overlay, ActiveOverlay::None);
            assert_eq!(guard.settings_dialog_owner_hwnd(), guard.hwnd);
        }

        drop(host);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn dropping_host_destroys_settings_window_without_rc_cycle() {
        let _com = win::com::ComGuard::sta();
        let root = temp_root("drop_weak");
        let mut config = HostRuntimeConfig::new(root.clone(), root.clone());
        config.self_test = true;
        let state = HostState::try_new(config, HWND::default()).expect("HostState");
        let host = Rc::new(RefCell::new(state));
        assert_eq!(Rc::strong_count(&host), 1);

        open_settings_window(&host);
        let hwnd = {
            let guard = host.borrow();
            assert!(guard.settings_win.is_open());
            guard.settings_win.hwnd
        };
        assert_eq!(Rc::strong_count(&host), 1);
        assert!(unsafe { IsWindow(hwnd).as_bool() });

        drop(host);
        assert!(!unsafe { IsWindow(hwnd).as_bool() });
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn paint_settings_window_clamps_excess_scroll_y() {
        let _com = win::com::ComGuard::sta();
        let root = temp_root("scroll_clamp");
        let mut config = HostRuntimeConfig::new(root.clone(), root.clone());
        config.self_test = true;
        let state = HostState::try_new(config, HWND::default()).expect("HostState");
        let host = Rc::new(RefCell::new(state));

        open_settings_window(&host);
        {
            let mut guard = host.borrow_mut();
            guard.settings_scroll_y = 50_000.0;
            paint_settings_window(&mut guard);
            let max_scroll = guard.settings_max_scroll.max(0.0);
            assert!(
                (guard.settings_scroll_y - max_scroll).abs() <= 0.01,
                "expected scroll_y {} to clamp to max_scroll {}",
                guard.settings_scroll_y,
                max_scroll
            );
            assert!(guard.settings_win.surface.is_some());
        }

        close_settings_window(&host);
        drop(host);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn kill_focus_clears_blacklist_focus() {
        let _com = win::com::ComGuard::sta();
        let root = temp_root("kill_focus");
        let mut config = HostRuntimeConfig::new(root.clone(), root.clone());
        config.self_test = true;
        let state = HostState::try_new(config, HWND::default()).expect("HostState");
        let host = Rc::new(RefCell::new(state));

        open_settings_window(&host);
        let hwnd = host.borrow().settings_win.hwnd;

        host.borrow_mut().focused = FocusedField::Blacklist;
        unsafe {
            let _ = SendMessageW(hwnd, WM_KILLFOCUS, WPARAM(0), LPARAM(0));
        }
        assert_eq!(host.borrow().focused, FocusedField::None);

        host.borrow_mut().focused = FocusedField::Search;
        unsafe {
            let _ = SendMessageW(hwnd, WM_KILLFOCUS, WPARAM(0), LPARAM(0));
        }
        assert_eq!(host.borrow().focused, FocusedField::Search);

        close_settings_window(&host);
        drop(host);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn switch_anim_reverses_from_midpoint_and_converges() {
        use crate::contracts::BoolSetting;
        use crate::host::state::SettingsWindowState;
        use std::time::Duration;

        let mut sw = SettingsWindowState::default();
        sw.start_switch_anim(BoolSetting::AutoMask, true);
        assert_eq!(sw.switch_anims.len(), 1);
        sw.switch_anims[0].1.started_at = sw.switch_anims[0]
            .1
            .started_at
            .checked_sub(Duration::from_millis(50))
            .expect("instant sub");

        let (changed, running) = sw.advance_switch_anims();
        assert!(changed);
        assert!(running);
        assert_eq!(sw.switch_anim_snapshot.len(), 1);
        let mid = sw.switch_anim_snapshot[0].1;
        assert!(mid > 0.1 && mid < 0.99, "unexpected midpoint {mid}");

        sw.start_switch_anim(BoolSetting::AutoMask, false);
        assert_eq!(sw.switch_anims.len(), 1);
        assert!(sw.switch_anims[0].1.from >= mid && sw.switch_anims[0].1.from < 1.0);
        assert_eq!(sw.switch_anims[0].1.to, 0.0);

        sw.switch_anims[0].1.started_at = sw.switch_anims[0]
            .1
            .started_at
            .checked_sub(Duration::from_millis(150))
            .expect("instant sub");
        let (changed_done, running_done) = sw.advance_switch_anims();
        assert!(changed_done);
        assert!(!running_done);
        assert!(sw.switch_anims.is_empty());
        assert!(sw.switch_anim_snapshot.is_empty());
        assert_eq!(sw.advance_switch_anims(), (false, false));
    }
}
