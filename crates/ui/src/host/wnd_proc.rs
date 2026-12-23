//! Main window procedure + Direct2D paint path (Wave 2-A).
//!
//! Safety model (audit M-01): the window stores a `Box<HostSlot>` with a strong
//! `Rc<RefCell<HostState>>`. Every handler clones that `Rc`, borrows with
//! `try_borrow_mut()` and drops the borrow before any nested message pump
//! (menus, shell dialogs, template prompts, OLE drag, `DestroyWindow`). A
//! failed borrow (we are inside our own modal call) simply skips the message.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use win::tray::{
    activate_existing_message, taskbar_created_message, TRAY_CMD_CLEAR, TRAY_CMD_DND,
    TRAY_CMD_EXIT, TRAY_CMD_EXT_BATCH, TRAY_CMD_PAUSE, TRAY_CMD_SETTINGS, TRAY_CMD_SHOW,
    WM_TRAY_ICON,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U;
use windows::Win32::Graphics::Direct2D::ID2D1RenderTarget;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, EndPaint, ScreenToClient, ValidateRect, PAINTSTRUCT,
};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_A,
    VK_C, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F, VK_HOME, VK_LEFT, VK_MENU,
    VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP, VK_V, VK_X,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, GetClassNameW, GetClientRect, GetCursorPos, GetWindowLongPtrW,
    GetWindowRect, IsIconic, KillTimer, LoadCursorW, PostQuitMessage, SetCursor, SetWindowPos,
    GWL_STYLE, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCLIENT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT,
    HTTOPRIGHT, HWND_NOTOPMOST, HWND_TOPMOST, IDC_ARROW, IDC_HAND, MINMAXINFO, SIZE_MINIMIZED,
    SWP_NOACTIVATE, WA_INACTIVE, WM_ACTIVATE, WM_CAPTURECHANGED, WM_CHAR, WM_CLIPBOARDUPDATE,
    WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND, WM_EXITSIZEMOVE, WM_GETMINMAXINFO,
    WM_HOTKEY, WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCALCSIZE, WM_NCDESTROY, WM_NCHITTEST, WM_PAINT, WM_RBUTTONUP,
    WM_SETCURSOR, WM_SETTINGCHANGE, WM_SIZE, WM_SYSKEYDOWN, WM_TIMER, WS_THICKFRAME,
};

use crate::contracts::{
    ActiveOverlay, DraggingSlider, FocusedField, RectF, SidebarView, UiCommand,
};
use crate::gfx::{Canvas, GfxContext};
use crate::host::commands;
use crate::host::state::{HostState, TIMER_SETTINGS_FLUSH, TIMER_TOAST_EXPIRE};
use crate::host::types::{
    LanInboundEvent, PreviewRequest, WorkerRequest, TIMER_AUTOSTART_SYNC, TIMER_AUTO_UPDATE_CHECK,
    TIMER_CLICK_OUTSIDE, TIMER_EDGE_POLL, TIMER_EXPIRY_CLEANUP, TIMER_HOVER_PREVIEW, TIMER_HW_SYNC,
    TIMER_IDLE_TRIM, TIMER_MEM_REFRESH, TIMER_TRAY_TASKBAR_SYNC, TIMER_UPDATE_BLINK,
    WM_APP_ANIM_TICK, WM_APP_AUTOSTART_RESULT, WM_APP_BACKFILL_DONE, WM_APP_BACKFILL_PROGRESS,
    WM_APP_HARDWARE_SYNC, WM_APP_LAN_EVENT, WM_APP_OCR_DONE, WM_APP_OUTSIDE_CLICK,
    WM_APP_TRAY_EVENT, WM_APP_UPDATE_EVENT, WM_APP_WIN_V_TOGGLE, WM_APP_WORKER_EVENT,
};

pub(crate) const WM_CLOSE_REQ: u32 = WM_CLOSE;
use crate::host::{host_from, show_window_host, take_host_slot, toggle_window_host};
use crate::views::centered_view::{
    centered_card_height_for_density, centered_grid_cols, render_centered, CENTERED_CARD_GAP,
};
use crate::views::sidebar_view::{
    card_height_sidebar_for_density, render_sidebar, SIDEBAR_CARD_GAP,
};

fn main_window_overlay(state: &HostState) -> ActiveOverlay {
    if state.settings_win.is_open() && state.overlay == ActiveOverlay::Update {
        ActiveOverlay::None
    } else {
        state.overlay
    }
}

/// Paints one full frame from the frozen view layer.
pub(crate) fn paint(state: &mut HostState) {
    if state.hwnd.0.is_null() {
        return;
    }
    if unsafe { IsIconic(state.hwnd).as_bool() } {
        return;
    }
    let mut rect = RECT::default();
    if unsafe { GetClientRect(state.hwnd, &mut rect) }.is_err() {
        return;
    }
    let px_w = (rect.right - rect.left).max(1) as u32;
    let px_h = (rect.bottom - rect.top).max(1) as u32;
    let dpi = state.dpi_scale.max(0.5);
    let dip_w = px_w as f32 / dpi;
    let dip_h = px_h as f32 / dpi;
    let is_sidebar = state.is_sidebar();
    let hover = state.hover_pt;
    let overlay_override = main_window_overlay(state);

    if state.gfx.is_none() {
        state.gfx = GfxContext::new().ok();
    }
    let Some(gfx) = state.gfx.take() else {
        return;
    };

    let mut layout = std::mem::take(&mut state.layout);
    let mut thumbs = std::mem::take(&mut state.thumbs);
    let mut layered = state.layered.take();
    let mut rt = state.rt.take();
    let caret = layout.caret_anchor_dip;
    let mut device_lost = false;

    if !is_sidebar {
        if rt.is_some() {
            rt = None;
            thumbs.clear();
        }
        if layered.is_none() {
            layered = crate::gfx::LayeredSurface::new(&gfx, px_w, px_h).ok();
        }
        if let Some(surface) = layered.as_mut() {
            if surface.ensure_size(px_w, px_h).is_ok() {
                let mut model = state.render_model(caret);
                model.overlay = overlay_override;
                let result =
                    surface.render_and_present(state.hwnd, &gfx, &mut thumbs, dpi, |canvas| {
                        render_centered(canvas, &model, &mut layout, dip_w, dip_h, hover);
                    });
                if result.is_err() {
                    thumbs.clear();
                    layered = None;
                    device_lost = true;
                }
            }
        }
    } else {
        if layered.is_some() {
            layered = None;
            thumbs.clear();
        }
        if rt.is_none() {
            rt = gfx
                .create_hwnd_target(state.hwnd, px_w, px_h, 96.0 * dpi)
                .ok();
        }
        if let Some(target) = rt.as_ref() {
            unsafe {
                let current = target.GetPixelSize();
                if current.width != px_w || current.height != px_h {
                    let _ = target.Resize(&D2D_SIZE_U {
                        width: px_w,
                        height: px_h,
                    });
                }
                target.SetDpi(96.0 * dpi, 96.0 * dpi);
                let size = target.GetSize();
                target.BeginDraw();
                {
                    let base: &ID2D1RenderTarget = target;
                    let mut canvas = Canvas::new(&gfx, base, &mut thumbs);
                    let mut model = state.render_model(caret);
                    model.overlay = overlay_override;
                    render_sidebar(
                        &mut canvas,
                        &model,
                        &mut layout,
                        size.width,
                        size.height,
                        hover,
                    );
                }
                if target.EndDraw(None, None).is_err() {
                    thumbs.clear();
                    rt = None;
                    device_lost = true;
                }
            }
        }
    }

    state.gfx = Some(gfx);
    state.thumbs = thumbs;
    state.layered = layered;
    state.rt = rt;
    state.layout = layout;
    state.list_max_scroll = state.layout.list_max_scroll;
    if !state.settings_win.is_open() {
        state.settings_max_scroll = state.layout.settings_max_scroll;
    }
    state.actions_max_scroll = state.layout.actions_max_scroll;
    state.pills_max_scroll_x = state.layout.pills_max_scroll_x;
    state.hovered_card_rect = state.layout.hovered_card_rect;
    if let Some(id) = state.layout.hovered_card_id {
        if let Some(index) = state.cards.iter().position(|card| card.id == id) {
            state.hovered_card_idx = Some(index);
        }
    }
    if device_lost {
        state.invalidate();
    }
    if state.preview.is_kbd_preview() {
        refresh_kbd_preview(state);
    } else {
        state.sync_hover_preview();
    }
}

/// Reads a signed 16-bit coordinate out of an `lParam`.
fn low_word(value: LPARAM) -> i32 {
    (value.0 & 0xFFFF) as u16 as i16 as i32
}

fn high_word(value: LPARAM) -> i32 {
    ((value.0 >> 16) & 0xFFFF) as u16 as i16 as i32
}

/// Top-most hit zone at a pixel position.
fn hit_zone_at_zone(state: &HostState, px: i32, py: i32) -> Option<&crate::contracts::HitZone> {
    let dpi = state.dpi_scale.max(0.5);
    let x = px as f32 / dpi;
    let y = py as f32 / dpi;
    state
        .layout
        .hit_zones
        .iter()
        .rev()
        .find(|zone| zone.rect.contains(x, y))
}

fn hit_zone_at(
    state: &HostState,
    px: i32,
    py: i32,
) -> Option<(UiCommand, crate::contracts::RectF)> {
    hit_zone_at_zone(state, px, py).map(|zone| (zone.command.clone(), zone.rect))
}

/// Card under the cursor, ignoring top-right action buttons.
fn card_index_at(state: &HostState, px: i32, py: i32) -> Option<usize> {
    let dpi = state.dpi_scale.max(0.5);
    let x = px as f32 / dpi;
    let y = py as f32 / dpi;
    state
        .layout
        .hit_zones
        .iter()
        .rev()
        .find(|zone| zone.card_idx.is_some() && zone.rect.contains(x, y))
        .and_then(|zone| zone.card_idx)
}

fn clamp_scroll(value: f32, max: f32) -> f32 {
    value.clamp(0.0, max.max(0.0))
}

fn apply_slider(state: &mut HostState, kind: DraggingSlider, px: i32) {
    let track = state.slider_track_rect;
    if track.w <= 1.0 {
        return;
    }
    let dip_x = px as f32 / state.dpi_scale.max(0.5);
    let ratio = ((dip_x - track.x) / track.w).clamp(0.0, 1.0);
    match kind {
        DraggingSlider::Brightness => {
            let value = (ratio * 100.0).round() as i32;
            if value != state.brightness {
                state.brightness = value;
                state.pool.submit(WorkerRequest::SetHardware {
                    brightness: Some(value),
                    volume: None,
                });
                state.invalidate();
            }
        }
        DraggingSlider::Volume => {
            let value = (ratio * 100.0).round() as i32;
            if value != state.volume || state.vol_muted {
                state.volume = value;
                state.vol_muted = false;
                state.pool.submit(WorkerRequest::SetHardware {
                    brightness: None,
                    volume: Some(value),
                });
                state.invalidate();
            }
        }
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
    }
}

/// Handles mouse movement: hover hit-testing, slider dragging, and OLE drag start.
fn on_mouse_move(host: &Rc<RefCell<HostState>>, wparam: WPARAM, lparam: LPARAM) {
    let (px, py) = (low_word(lparam), high_word(lparam));
    let mut pending_drag: Option<(Option<String>, Option<Vec<String>>)> = None;
    {
        let Ok(mut guard) = host.try_borrow_mut() else {
            return;
        };
        let state = &mut *guard;
        if state.slide_anim.is_some() {
            return;
        }
        let dpi = state.dpi_scale.max(0.5);
        let previous_hover = state.hover_pt;
        state.hover_pt = Some((px as f32 / dpi, py as f32 / dpi));

        if let Some(kind) = state.dragging_slider {
            apply_slider(state, kind, px);
            return;
        }

        if let Some((sx, sy, card_id)) = state.drag_start {
            let lbtn = (wparam.0 & 0x0001) != 0;
            if !lbtn {
                state.drag_start = None;
            } else if ((px - sx) as f64).hypot((py - sy) as f64) > 6.0 {
                state.drag_start = None;
                if let Some(card) = state.card(card_id).cloned() {
                    state.cancel_hover_preview();
                    let payload = if card.is_image() {
                        if !card.full_image_path.is_empty()
                            && Path::new(&card.full_image_path).exists()
                        {
                            Some((None, Some(vec![card.full_image_path])))
                        } else {
                            None
                        }
                    } else if card.is_file() {
                        let files: Vec<String> = card
                            .content
                            .lines()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .collect();
                        Some((Some(card.content), (!files.is_empty()).then_some(files)))
                    } else {
                        let prior = if domain::macros::contains_macro(&card.content) {
                            win::clipboard::get_clipboard_text()
                        } else {
                            None
                        };
                        let expanded = domain::macros::expand_macros(
                            &card.content,
                            prior.as_deref(),
                            None,
                            &state.lang,
                        );
                        Some((Some(expanded), None))
                    };
                    if payload.is_some() {
                        state.enter_modal();
                        pending_drag = payload;
                    }
                }
            }
        }

        if pending_drag.is_none() {
            if !state.tracking_mouse {
                state.tracking_mouse = true;
                let mut track = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: state.hwnd,
                    dwHoverTime: 0,
                };
                unsafe {
                    let _ = TrackMouseEvent(&mut track);
                }
            }

            let command = hit_zone_at(state, px, py).map(|(command, _)| command);
            let card_index = card_index_at(state, px, py);
            let visual_change = command != state.hover_command
                || card_index != state.hovered_card_idx
                || previous_hover.is_none();
            state.hover_command = command;
            state.hovered_card_idx = card_index;
            if card_index.is_none() {
                state.hovered_card_rect = None;
            }
            if visual_change {
                state.invalidate();
                if !state.preview.is_kbd_preview() {
                    state.sync_hover_preview();
                }
            }
        }
    }

    if let Some((text, files)) = pending_drag {
        let _ = win::ole_dnd::start_ole_drag(text.as_deref(), files.as_deref());
        if let Ok(mut guard) = host.try_borrow_mut() {
            guard.leave_modal();
            guard.drag_start = None;
            guard.pending_single_click = None;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CardTriggerAction {
    None,
    Copy,
    Paste,
}

fn card_click_action(
    behavior: domain::models::CardClickBehavior,
    is_double_click: bool,
) -> CardTriggerAction {
    use domain::models::CardClickBehavior;
    match (behavior, is_double_click) {
        (CardClickBehavior::SingleClickPaste, false)
        | (CardClickBehavior::DoubleClickPaste, true) => CardTriggerAction::Paste,
        (CardClickBehavior::SingleClickCopy, false)
        | (CardClickBehavior::DoubleClickCopy, true) => CardTriggerAction::Copy,
        _ => CardTriggerAction::None,
    }
}

fn on_left_button_down(host: &Rc<RefCell<HostState>>, lparam: LPARAM) {
    let (px, py) = (low_word(lparam), high_word(lparam));
    let ctrl = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
    let shift = unsafe { (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 };
    let mut pending: Option<UiCommand> = None;
    let mut capture_hwnd: Option<HWND> = None;
    {
        let Ok(mut guard) = host.try_borrow_mut() else {
            return;
        };
        let state = &mut *guard;
        state.cancel_hover_preview();
        state.drag_start = None;

        if let Some(zone) = hit_zone_at_zone(state, px, py).cloned() {
            match zone.command {
                UiCommand::SliderSidebarHeight => {
                    state.slider_track_rect = zone.rect;
                    state.dragging_slider = Some(DraggingSlider::SidebarHeight);
                    capture_hwnd = Some(state.hwnd);
                    apply_slider(state, DraggingSlider::SidebarHeight, px);
                }
                UiCommand::SliderOpacity => {
                    state.slider_track_rect = zone.rect;
                    state.dragging_slider = Some(DraggingSlider::Opacity);
                    capture_hwnd = Some(state.hwnd);
                    apply_slider(state, DraggingSlider::Opacity, px);
                }
                UiCommand::SelectCard(idx)
                    if shift
                        && state.overlay == ActiveOverlay::None
                        && (!state.is_sidebar()
                            || state.sidebar_view == SidebarView::Clipboard) =>
                {
                    state.focused = FocusedField::None;
                    state.range_multi_select_cards(idx);
                    state.invalidate();
                }
                UiCommand::SelectCard(idx) if ctrl || state.multi_select_mode => {
                    state.focused = FocusedField::None;
                    state.toggle_multi_select_card(idx);
                    state.invalidate();
                }
                UiCommand::SelectCard(idx)
                    if state.overlay == ActiveOverlay::None
                        && (!state.is_sidebar()
                            || state.sidebar_view == SidebarView::Clipboard) =>
                {
                    let action = card_click_action(
                        state.settings_mgr.settings.effective_click_behavior(),
                        false,
                    );
                    if let Some(card_id) = state.cards.get(idx).map(|card| card.id) {
                        state.drag_start = Some((px, py, card_id));
                        let dip_x = px as f32 / state.dpi_scale;
                        let dip_y = py as f32 / state.dpi_scale;
                        state.pending_single_click = match action {
                            CardTriggerAction::Paste => Some((card_id, 1, dip_x, dip_y)),
                            CardTriggerAction::Copy => Some((card_id, 2, dip_x, dip_y)),
                            CardTriggerAction::None => None,
                        };
                    }
                    pending = Some(UiCommand::SelectCard(idx));
                }
                other => {
                    if let Some(ci) = zone.card_idx {
                        if let Some(card_id) = state.cards.get(ci).map(|card| card.id) {
                            state.drag_start = Some((px, py, card_id));
                        }
                    }
                    pending = Some(other);
                }
            }
        } else {
            state.focused = FocusedField::None;
            state.invalidate();
        }
    }
    if let Some(hwnd) = capture_hwnd {
        if !hwnd.0.is_null() {
            unsafe {
                SetCapture(hwnd);
            }
        }
    }
    if let Some(command) = pending {
        if command != UiCommand::None {
            commands::dispatch(host, command);
        }
    }
}

fn on_left_button_up(host: &Rc<RefCell<HostState>>) {
    let (released_slider, single_click_action) = {
        let Ok(mut guard) = host.try_borrow_mut() else {
            return;
        };
        let state = &mut *guard;
        state.drag_start = None;
        let click_action = state
            .pending_single_click
            .take()
            .and_then(|(id, kind, sx, sy)| {
                let within_slop = state
                    .hover_pt
                    .map(|(hx, hy)| (hx - sx).abs() <= 5.0 && (hy - sy).abs() <= 5.0)
                    .unwrap_or(true);
                within_slop.then_some((id, kind))
            });
        let kind = state.dragging_slider.take();
        if let Some(kind) = kind {
            match kind {
                DraggingSlider::Brightness | DraggingSlider::Volume => {
                    state.pool.submit(WorkerRequest::HardwarePoll);
                }
                DraggingSlider::SidebarHeight | DraggingSlider::Opacity => {
                    state.flush_settings_now();
                }
            }
            state.invalidate();
        }
        (kind.is_some(), click_action)
    };
    if released_slider {
        unsafe {
            let _ = ReleaseCapture();
        }
    }
    if let Some((card_id, kind)) = single_click_action {
        match kind {
            1 => commands::paste_card(host, card_id, false),
            2 => commands::copy_card(host, card_id, false),
            _ => {}
        }
    }
}

fn on_right_button_up(host: &Rc<RefCell<HostState>>, lparam: LPARAM) {
    let (px, py) = (low_word(lparam), high_word(lparam));
    let pending = {
        let Ok(mut guard) = host.try_borrow_mut() else {
            return;
        };
        if guard.overlay != ActiveOverlay::None {
            return;
        }
        guard.cancel_hover_preview();
        if let Some(zone) = hit_zone_at_zone(&guard, px, py) {
            if let UiCommand::SelectCategory(ref cat) = zone.command {
                cat.strip_prefix("tag:")
                    .map(|tag| UiCommand::DeleteCustomTag(tag.to_string()))
            } else {
                card_index_at(&guard, px, py)
                    .and_then(|index| guard.cards.get(index).map(|card| card.id))
                    .map(UiCommand::CardContextMenu)
            }
        } else {
            card_index_at(&guard, px, py)
                .and_then(|index| guard.cards.get(index).map(|card| card.id))
                .map(UiCommand::CardContextMenu)
        }
    };
    if let Some(command) = pending {
        commands::dispatch(host, command);
    }
}

fn on_double_click(host: &Rc<RefCell<HostState>>, lparam: LPARAM) {
    let (px, py) = (low_word(lparam), high_word(lparam));
    let (card_id, action) = {
        let Ok(mut guard) = host.try_borrow_mut() else {
            return;
        };
        guard.cancel_hover_preview();
        if let Some(zone) = hit_zone_at_zone(&guard, px, py).cloned() {
            if let UiCommand::FocusField(field) = zone.command {
                if guard.focused == field {
                    if let Some(buf) = guard.focused_buffer_mut() {
                        if buf.select_all() {
                            guard.invalidate();
                        }
                    }
                    return;
                }
            }
        }
        if guard.overlay != ActiveOverlay::None {
            return;
        }
        let id = hit_zone_at_zone(&guard, px, py)
            .and_then(|zone| zone.card_idx)
            .and_then(|index| guard.cards.get(index).map(|card| card.id));
        let action =
            card_click_action(guard.settings_mgr.settings.effective_click_behavior(), true);
        (id, action)
    };
    match (card_id, action) {
        (Some(id), CardTriggerAction::Paste) => commands::paste_card(host, id, false),
        (Some(id), CardTriggerAction::Copy) => commands::copy_card(host, id, false),
        _ => {}
    }
}

fn on_mouse_wheel(state: &mut HostState, wparam: WPARAM) {
    if state.overlay != ActiveOverlay::None && state.overlay != ActiveOverlay::CenteredSettings {
        return;
    }
    let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
    if delta == 0 {
        return;
    }
    state.cancel_hover_preview();
    let page_dip = if !state.hwnd.0.is_null() {
        let mut rect = RECT::default();
        if unsafe { GetClientRect(state.hwnd, &mut rect) }.is_ok() {
            let dip_h = (rect.bottom - rect.top).max(1) as f32 / state.dpi_scale.max(0.5);
            (dip_h - 140.0).max(120.0)
        } else {
            420.0
        }
    } else {
        420.0
    };
    let step = state.wheel_scroll_step(delta, page_dip);
    let before = (
        state.list_scroll_y,
        state.settings_scroll_y,
        state.pills_scroll_x,
    );
    let in_settings = (state.is_sidebar() && state.sidebar_view == SidebarView::Settings)
        || (!state.is_sidebar() && state.overlay == ActiveOverlay::CenteredSettings);
    if in_settings {
        state.settings_scroll_y =
            clamp_scroll(state.settings_scroll_y - step, state.settings_max_scroll);
    } else if state.pills_max_scroll_x > 0.0
        && state
            .hover_pt
            .is_some_and(|(dx, dy)| state.layout.pills_bar_rect.contains(dx, dy))
    {
        state.pills_scroll_x = clamp_scroll(state.pills_scroll_x - step, state.pills_max_scroll_x);
    } else {
        state.list_scroll_y = clamp_scroll(state.list_scroll_y - step, state.list_max_scroll);
    }
    let after = (
        state.list_scroll_y,
        state.settings_scroll_y,
        state.pills_scroll_x,
    );
    if before != after {
        state.invalidate();
    }
}

fn sync_focused_text_change(state: &mut HostState) {
    match state.focused {
        FocusedField::Search => {
            state.selected_index = 0;
            state.list_scroll_y = 0.0;
            state.refresh_cards();
        }
        FocusedField::Scratchpad => {
            state.settings_mgr.settings.scratchpad_content = state.scratchpad.text.clone();
            state.mark_settings_dirty();
        }
        FocusedField::Blacklist => {
            state.settings_mgr.settings.custom_privacy_blacklist = state.blacklist.text.clone();
            state.mark_settings_dirty();
        }
        _ => {}
    }
}

fn centered_dip_width(state: &HostState) -> f32 {
    if !state.hwnd.0.is_null() {
        let mut rect = RECT::default();
        if unsafe { GetClientRect(state.hwnd, &mut rect) }.is_ok() {
            let px_w = (rect.right - rect.left).max(1) as f32;
            return px_w / state.dpi_scale.max(0.5);
        }
    }
    state
        .settings_mgr
        .settings
        .centered_width
        .map(|w| w as f32)
        .unwrap_or(crate::host::CENTERED_DIP_W)
}

fn ensure_selected_card_in_view(state: &mut HostState) {
    let n = state.cards.len();
    if n == 0 || state.selected_index >= n {
        return;
    }
    if state.is_sidebar() {
        const GAP: f32 = SIDEBAR_CARD_GAP;
        let density = state.settings_mgr.settings.card_density;
        let mut cur_y = 2.0f32;
        let mut card_top = 2.0f32;
        let mut card_h = 70.0f32;
        let mut total_h = 10.0f32;
        for (i, card) in state.cards.iter().enumerate() {
            let h = card_height_sidebar_for_density(card, density);
            if i == state.selected_index {
                card_top = cur_y;
                card_h = h;
            }
            cur_y += h + GAP;
            total_h += h + GAP;
        }
        let view_h = (total_h - state.list_max_scroll).max(card_h);
        if card_top < state.list_scroll_y {
            state.list_scroll_y = clamp_scroll(card_top, state.list_max_scroll);
        } else if card_top + card_h > state.list_scroll_y + view_h {
            state.list_scroll_y = clamp_scroll(card_top + card_h - view_h, state.list_max_scroll);
        }
    } else {
        let cols = centered_grid_cols(centered_dip_width(state));
        let card_h = centered_card_height_for_density(state.settings_mgr.settings.card_density);
        const GAP: f32 = CENTERED_CARD_GAP;
        let row = state.selected_index / cols;
        let card_top = 2.0 + row as f32 * (card_h + GAP);
        let total_rows = n.div_ceil(cols);
        let total_h = total_rows as f32 * (card_h + GAP) + 12.0;
        let view_h = (total_h - state.list_max_scroll).max(card_h);
        if card_top < state.list_scroll_y {
            state.list_scroll_y = clamp_scroll(card_top, state.list_max_scroll);
        } else if card_top + card_h > state.list_scroll_y + view_h {
            state.list_scroll_y = clamp_scroll(card_top + card_h - view_h, state.list_max_scroll);
        }
    }
}

fn selected_card_rect_dip(state: &HostState, index: usize, owner: RECT) -> RectF {
    let dpi = state.dpi_scale.max(0.5);
    if let Some(zone) = state
        .layout
        .hit_zones
        .iter()
        .rev()
        .find(|z| z.card_idx == Some(index))
    {
        let mut tl = POINT {
            x: (zone.rect.x * dpi).round() as i32,
            y: (zone.rect.y * dpi).round() as i32,
        };
        let mut br = POINT {
            x: (zone.rect.right() * dpi).round() as i32,
            y: (zone.rect.bottom() * dpi).round() as i32,
        };
        if !state.hwnd.0.is_null()
            && unsafe { ClientToScreen(state.hwnd, &mut tl) }.as_bool()
            && unsafe { ClientToScreen(state.hwnd, &mut br) }.as_bool()
        {
            return RectF::new(
                (tl.x - owner.left) as f32 / dpi,
                (tl.y - owner.top) as f32 / dpi,
                (br.x - tl.x).max(1) as f32 / dpi,
                (br.y - tl.y).max(1) as f32 / dpi,
            );
        }
        return zone.rect;
    }
    // Fallback: vertically centered beside the owner window.
    let owner_w_dip = (owner.right - owner.left).max(1) as f32 / dpi;
    let owner_h_dip = (owner.bottom - owner.top).max(1) as f32 / dpi;
    RectF::new(0.0, (owner_h_dip * 0.5 - 40.0).max(0.0), owner_w_dip, 80.0)
}

fn build_selected_preview_request(state: &HostState) -> Option<PreviewRequest> {
    if !state.visible
        || state.overlay != ActiveOverlay::None
        || (state.is_sidebar() && state.sidebar_view != SidebarView::Clipboard)
    {
        return None;
    }
    let index = state.selected_index;
    let card = state.cards.get(index)?.clone();
    let owner = win::window_fx::get_window_rect(state.hwnd)?;
    let revealed = state.revealed_masks.contains(&card.id);
    let card_rect_dip = selected_card_rect_dip(state, index, owner);
    Some(PreviewRequest {
        card,
        theme: state.settings_mgr.settings.theme_mode,
        backdrop: state.settings_mgr.settings.backdrop_material,
        window_opacity: state.settings_mgr.settings.window_opacity,
        lang: state.lang.clone(),
        auto_mask: state.settings_mgr.settings.masks_sensitive(),
        revealed,
        owner_rect_px: (
            owner.left,
            owner.top,
            owner.right - owner.left,
            owner.bottom - owner.top,
        ),
        card_rect_dip,
        dock_left: state.dock_left,
        is_centered: !state.is_sidebar(),
        dpi_scale: state.dpi_scale,
    })
}

fn refresh_kbd_preview(state: &mut HostState) {
    // M-01: extract the owned snapshot before touching the popup window.
    if let Some(request) = build_selected_preview_request(state) {
        state.preview.show_kbd(request);
    } else {
        state.preview.hide();
    }
}

fn show_selected_kbd_preview(state: &mut HostState) {
    if !state.hwnd.0.is_null() {
        unsafe {
            let _ = KillTimer(state.hwnd, TIMER_HOVER_PREVIEW);
        }
    }
    state.pending_preview = None;
    refresh_kbd_preview(state);
}

enum KeyPostAction {
    None,
    Dispatch(UiCommand),
    CopyCard(i64, bool),
    PasteCard(i64, bool),
}

fn handle_key_down(
    state: &mut HostState,
    key: u16,
    control: bool,
    shift: bool,
    alt: bool,
) -> KeyPostAction {
    if state.focused == FocusedField::Blacklist && state.settings_win.is_open() {
        return KeyPostAction::None;
    }

    if key == VK_ESCAPE.0 {
        if state.preview.is_kbd_preview()
            && state.overlay == ActiveOverlay::None
            && state.focused == FocusedField::None
        {
            state.cancel_hover_preview();
            KeyPostAction::None
        } else {
            state.cancel_hover_preview();
            if state.overlay != ActiveOverlay::None {
                state.overlay = ActiveOverlay::None;
                state.focused = FocusedField::None;
                state.invalidate();
                KeyPostAction::None
            } else if state.focused != FocusedField::None {
                state.focused = FocusedField::None;
                state.invalidate();
                KeyPostAction::None
            } else if state.is_sidebar() && state.sidebar_view != SidebarView::Clipboard {
                KeyPostAction::Dispatch(UiCommand::SwitchTab(SidebarView::Clipboard))
            } else if state.multi_select_mode || !state.selected_card_ids.is_empty() {
                KeyPostAction::Dispatch(UiCommand::ClearMultiSelect)
            } else if !state.search.text.is_empty() {
                KeyPostAction::Dispatch(UiCommand::ClearSearch)
            } else {
                state.hide_window();
                KeyPostAction::None
            }
        }
    } else if control && !alt && !shift && key == b'K' as u16 {
        if state.overlay == ActiveOverlay::None {
            state.cancel_hover_preview();
            state.overlay = ActiveOverlay::ShortcutHelp;
            state.focused = FocusedField::None;
            state.invalidate();
        } else if state.overlay == ActiveOverlay::ShortcutHelp {
            state.overlay = ActiveOverlay::None;
            state.invalidate();
        }
        KeyPostAction::None
    } else if control && !alt && key == VK_F.0 {
        if state.overlay == ActiveOverlay::CenteredSettings {
            state.overlay = ActiveOverlay::None;
        }
        if state.overlay == ActiveOverlay::None {
            if state.is_sidebar() && state.sidebar_view != SidebarView::Clipboard {
                state.sidebar_view = SidebarView::Clipboard;
                state.sync_hw_timer();
            }
            state.focused = FocusedField::Search;
            state.invalidate();
        }
        KeyPostAction::None
    } else if state.focused != FocusedField::None {
        if control && !alt && key == VK_A.0 {
            if let Some(buf) = state.focused_buffer_mut() {
                if buf.select_all() {
                    state.invalidate();
                }
            }
            KeyPostAction::None
        } else if control && !alt && key == VK_C.0 {
            let selected = state
                .focused_buffer_mut()
                .and_then(|buf| buf.selected_text().map(str::to_string));
            if let Some(text) = selected {
                let _ = win::clipboard::set_clipboard_text(&text);
            }
            KeyPostAction::None
        } else if control && !alt && key == VK_X.0 {
            let cut = state.focused_buffer_mut().and_then(|buf| {
                let text = buf.selected_text().map(str::to_string)?;
                buf.delete_selection();
                Some(text)
            });
            if let Some(text) = cut {
                let _ = win::clipboard::set_clipboard_text(&text);
                sync_focused_text_change(state);
                state.invalidate();
            }
            KeyPostAction::None
        } else if control && !alt && key == VK_V.0 {
            if let Some(clip) = win::clipboard::get_clipboard_text() {
                let multiline = matches!(
                    state.focused,
                    FocusedField::Scratchpad | FocusedField::AddTagTemplate
                );
                let text = if multiline {
                    clip
                } else {
                    clip.replace(['\r', '\n'], " ")
                };
                if let Some(buf) = state.focused_buffer_mut() {
                    buf.insert_str(&text);
                }
                sync_focused_text_change(state);
                state.invalidate();
            }
            KeyPostAction::None
        } else if key == VK_TAB.0 {
            state.focused = match (state.overlay, state.focused, shift) {
                (ActiveOverlay::AddTag, FocusedField::AddTagName, false) => {
                    FocusedField::AddTagIcon
                }
                (ActiveOverlay::AddTag, FocusedField::AddTagIcon, false) => {
                    FocusedField::AddTagTemplate
                }
                (ActiveOverlay::AddTag, FocusedField::AddTagTemplate, false) => {
                    FocusedField::AddTagName
                }
                (ActiveOverlay::AddTag, FocusedField::AddTagName, true) => {
                    FocusedField::AddTagTemplate
                }
                (ActiveOverlay::AddTag, FocusedField::AddTagIcon, true) => FocusedField::AddTagName,
                (ActiveOverlay::AddTag, FocusedField::AddTagTemplate, true) => {
                    FocusedField::AddTagIcon
                }
                (_, other, _) => other,
            };
            state.invalidate();
            KeyPostAction::None
        } else if key == VK_RETURN.0 {
            match state.focused {
                FocusedField::Search => state
                    .cards
                    .get(state.selected_index)
                    .map(|card| KeyPostAction::PasteCard(card.id, shift))
                    .unwrap_or(KeyPostAction::None),
                FocusedField::Scratchpad | FocusedField::AddTagTemplate => {
                    if let Some(buf) = state.focused_buffer_mut() {
                        buf.insert_char('\n');
                    }
                    sync_focused_text_change(state);
                    state.invalidate();
                    KeyPostAction::None
                }
                FocusedField::AddTagName | FocusedField::AddTagIcon => {
                    KeyPostAction::Dispatch(UiCommand::AddTagSave)
                }
                _ => {
                    state.focused = FocusedField::None;
                    state.invalidate();
                    KeyPostAction::None
                }
            }
        } else {
            let mut edited = false;
            let mut moved = false;
            if let Some(buf) = state.focused_buffer_mut() {
                if key == VK_LEFT.0 {
                    moved = buf.move_left_ext(shift);
                } else if key == VK_RIGHT.0 {
                    moved = buf.move_right_ext(shift);
                } else if key == VK_HOME.0 {
                    moved = buf.move_home_ext(shift);
                } else if key == VK_END.0 {
                    moved = buf.move_end_ext(shift);
                } else if key == VK_DELETE.0 {
                    edited = buf.delete_forward();
                }
            }
            if edited {
                sync_focused_text_change(state);
            }
            if edited || moved {
                state.invalidate();
            }
            KeyPostAction::None
        }
    } else if key == VK_RETURN.0 && state.overlay == ActiveOverlay::AddTag {
        KeyPostAction::Dispatch(UiCommand::AddTagSave)
    } else {
        let on_clipboard_view = state.overlay == ActiveOverlay::None
            && (!state.is_sidebar() || state.sidebar_view == SidebarView::Clipboard);
        if !on_clipboard_view {
            return KeyPostAction::None;
        }
        if control && !alt && key == b'Z' as u16 {
            let _ = commands::undo_last_delete(state);
            return KeyPostAction::None;
        }
        let n = state.cards.len();
        if n == 0 {
            return KeyPostAction::None;
        }
        let cols = if state.is_sidebar() {
            1
        } else {
            centered_grid_cols(centered_dip_width(state))
        };
        if control && !alt && key == VK_A.0 {
            state.select_all_visible_cards();
            state.invalidate();
            KeyPostAction::None
        } else if control && !alt && key == VK_C.0 {
            if state.multi_select_mode && !state.selected_card_ids.is_empty() {
                KeyPostAction::Dispatch(UiCommand::MultiCopyMerged)
            } else {
                state
                    .cards
                    .get(state.selected_index)
                    .map(|card| KeyPostAction::CopyCard(card.id, false))
                    .unwrap_or(KeyPostAction::None)
            }
        } else if control && !alt && !shift && key == b'M' as u16 {
            state
                .cards
                .get(state.selected_index)
                .map(|card| KeyPostAction::Dispatch(UiCommand::CardEditNote(card.id)))
                .unwrap_or(KeyPostAction::None)
        } else if !control && !alt && !shift && key == VK_SPACE.0 {
            if state.preview.is_visible() {
                state.cancel_hover_preview();
            } else {
                show_selected_kbd_preview(state);
            }
            KeyPostAction::None
        } else if !control && !alt && key == b'P' as u16 {
            state
                .cards
                .get(state.selected_index)
                .map(|card| KeyPostAction::Dispatch(UiCommand::CardTogglePin(card.id)))
                .unwrap_or(KeyPostAction::None)
        } else if !control && !alt && (b'1' as u16..=b'9' as u16).contains(&key) {
            let idx = (key - b'1' as u16) as usize;
            state
                .cards
                .get(idx)
                .map(|card| KeyPostAction::PasteCard(card.id, shift))
                .unwrap_or(KeyPostAction::None)
        } else if !control && !alt && key == VK_RETURN.0 {
            if state.multi_select_mode && !state.selected_card_ids.is_empty() {
                KeyPostAction::Dispatch(UiCommand::MultiPasteMerged)
            } else {
                state
                    .cards
                    .get(state.selected_index)
                    .map(|card| KeyPostAction::PasteCard(card.id, shift))
                    .unwrap_or(KeyPostAction::None)
            }
        } else if !control && !alt && key == VK_DELETE.0 {
            if state.multi_select_mode && !state.selected_card_ids.is_empty() {
                KeyPostAction::Dispatch(UiCommand::MultiDeleteSelected)
            } else {
                state
                    .cards
                    .get(state.selected_index)
                    .map(|card| KeyPostAction::Dispatch(UiCommand::CardDelete(card.id)))
                    .unwrap_or(KeyPostAction::None)
            }
        } else if key == VK_DOWN.0 {
            state.selected_index = (state.selected_index + cols).min(n - 1);
            ensure_selected_card_in_view(state);
            if state.preview.is_visible() {
                paint(state);
                show_selected_kbd_preview(state);
            } else {
                state.invalidate();
            }
            KeyPostAction::None
        } else if key == VK_UP.0 {
            state.selected_index = state.selected_index.saturating_sub(cols);
            ensure_selected_card_in_view(state);
            if state.preview.is_visible() {
                paint(state);
                show_selected_kbd_preview(state);
            } else {
                state.invalidate();
            }
            KeyPostAction::None
        } else if key == VK_RIGHT.0 && cols > 1 {
            state.selected_index = (state.selected_index + 1).min(n - 1);
            ensure_selected_card_in_view(state);
            if state.preview.is_visible() {
                paint(state);
                show_selected_kbd_preview(state);
            } else {
                state.invalidate();
            }
            KeyPostAction::None
        } else if key == VK_LEFT.0 && cols > 1 {
            state.selected_index = state.selected_index.saturating_sub(1);
            ensure_selected_card_in_view(state);
            if state.preview.is_visible() {
                paint(state);
                show_selected_kbd_preview(state);
            } else {
                state.invalidate();
            }
            KeyPostAction::None
        } else if key == VK_HOME.0 {
            state.selected_index = 0;
            state.list_scroll_y = 0.0;
            state.invalidate();
            KeyPostAction::None
        } else if key == VK_END.0 {
            state.selected_index = n - 1;
            state.list_scroll_y = state.list_max_scroll;
            state.invalidate();
            KeyPostAction::None
        } else {
            KeyPostAction::None
        }
    }
}

fn on_key_down(host: &Rc<RefCell<HostState>>, wparam: WPARAM) {
    let key = wparam.0 as u16;
    let control = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
    let shift = unsafe { (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 };
    let alt = unsafe { (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0 };

    let post_action = {
        let Ok(mut guard) = host.try_borrow_mut() else {
            return;
        };
        handle_key_down(&mut guard, key, control, shift, alt)
    };

    match post_action {
        KeyPostAction::None => {}
        KeyPostAction::Dispatch(command) => commands::dispatch(host, command),
        KeyPostAction::CopyCard(id, plain) => commands::copy_card(host, id, plain),
        KeyPostAction::PasteCard(id, plain) => commands::paste_card(host, id, plain),
    }
}

fn on_sys_key_down(host: &Rc<RefCell<HostState>>, wparam: WPARAM) -> bool {
    let key = wparam.0 as u16;
    let control = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
    if control || !(b'1' as u16..=b'9' as u16).contains(&key) {
        return false;
    }
    let shift = unsafe { (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 };
    let idx = (key - b'1' as u16) as usize;
    let card_id = {
        let Ok(guard) = host.try_borrow() else {
            return false;
        };
        if guard.overlay != ActiveOverlay::None {
            return false;
        }
        if guard.is_sidebar() && guard.sidebar_view != SidebarView::Clipboard {
            return false;
        }
        guard.cards.get(idx).map(|card| card.id)
    };
    if let Some(id) = card_id {
        commands::paste_card(host, id, shift);
        true
    } else {
        false
    }
}

fn on_char(host: &Rc<RefCell<HostState>>, code: u32) {
    let Ok(mut guard) = host.try_borrow_mut() else {
        return;
    };
    let state = &mut *guard;
    if state.focused == FocusedField::None
        || (state.focused == FocusedField::Blacklist && state.settings_win.is_open())
    {
        return;
    }
    let Some(buffer) = state.focused_buffer_mut() else {
        return;
    };
    let changed = match code {
        0x08 => buffer.backspace(),
        0x7F => buffer.delete_forward(),
        _ => {
            let Some(ch) = char::from_u32(code) else {
                return;
            };
            if ch.is_control() {
                false
            } else {
                buffer.insert_char(ch);
                true
            }
        }
    };
    if !changed {
        return;
    }
    sync_focused_text_change(state);
    state.invalidate();
}

fn on_timer(host: &Rc<RefCell<HostState>>, timer: usize) {
    if timer == TIMER_EDGE_POLL {
        let should_show = {
            let Ok(mut guard) = host.try_borrow_mut() else {
                return;
            };
            guard.poll_edge_wake()
        };
        if should_show {
            crate::host::show_window_host(host, false);
        }
        return;
    }
    let Ok(mut guard) = host.try_borrow_mut() else {
        return;
    };
    let state = &mut *guard;
    match timer {
        TIMER_EDGE_POLL => {}
        TIMER_MEM_REFRESH => {
            state.memory_text = win::memory::get_formatted_memory_usage();
            if state.visible || state.has_active_settings_window() {
                state.invalidate();
            }
        }
        TIMER_HW_SYNC => {
            state.pool.submit(WorkerRequest::HardwarePoll);
        }
        TIMER_IDLE_TRIM => state.idle_trim(),
        TIMER_CLICK_OUTSIDE => state.poll_click_outside(),
        TIMER_HOVER_PREVIEW => state.show_pending_preview(),
        TIMER_SETTINGS_FLUSH => {
            state.tick();
        }
        TIMER_TOAST_EXPIRE => {
            if state.clear_toast() {
                state.invalidate();
            }
            unsafe {
                let _ = KillTimer(state.hwnd, TIMER_TOAST_EXPIRE);
            }
        }
        TIMER_EXPIRY_CLEANUP => {
            unsafe {
                let _ = KillTimer(state.hwnd, TIMER_EXPIRY_CLEANUP);
            }
            let retention_days = state.settings_mgr.settings.history_retention_days;
            let max_history = state.settings_mgr.settings.max_history_count;
            let max_storage_mb = state.settings_mgr.settings.max_storage_mb;
            if retention_days > 0 || max_history > 0 || max_storage_mb > 0 {
                let _ = state
                    .pool
                    .submit(WorkerRequest::PruneExpired { retention_days });
            }
        }
        TIMER_AUTO_UPDATE_CHECK => {
            unsafe {
                let _ = KillTimer(state.hwnd, TIMER_AUTO_UPDATE_CHECK);
            }
            state.start_update_check(false);
        }
        TIMER_UPDATE_BLINK => {
            if (state.visible || state.has_active_settings_window()) && state.update.has_available()
            {
                state.update.blink_on = !state.update.blink_on;
                state.invalidate();
            } else {
                state.sync_update_blink_timer();
            }
        }
        TIMER_TRAY_TASKBAR_SYNC => state.flush_tray_taskbar_sync(),
        TIMER_AUTOSTART_SYNC => state.dispatch_pending_autostart_sync(),
        _ => {}
    }
}

fn drain_workers(state: &mut HostState) {
    let responses = state.pool.drain_responses();
    if responses.is_empty() {
        return;
    }
    let mut changed = false;
    for response in responses {
        changed |= state.apply_worker_response(response);
    }
    if changed {
        state.invalidate();
    }
}

fn drain_lan(state: &mut HostState) {
    let events = state.lan_flow.drain_events();
    if events.is_empty() {
        return;
    }
    let mut changed = false;
    for event in events {
        match event {
            LanInboundEvent::Text { text, peer } => {
                if !text.is_empty() {
                    state.clip_flow.copy_text(&text);
                    state.reload_all();
                    let message = if state.lang == "en-US" {
                        format!("Received from {peer}")
                    } else {
                        format!("来自 {peer} 的剪贴板")
                    };
                    state.set_toast(message);
                    changed = true;
                }
            }
            LanInboundEvent::Image { item_id, peer } => {
                state.reload_all();
                if let Ok(Some(item)) = state.db.get_item_by_id(item_id) {
                    if let Some(name) = Path::new(&item.full_image_path)
                        .file_name()
                        .and_then(|n| n.to_str())
                    {
                        if let Some(path) =
                            crate::host::types::safe_image_path(&state.image_root(), name)
                        {
                            state.pool.request_ocr(item_id, &path, false);
                        }
                    }
                }
                let message = if state.lang == "en-US" {
                    format!("Image from {peer}")
                } else {
                    format!("来自 {peer} 的图片")
                };
                state.set_toast(message);
                changed = true;
            }
            LanInboundEvent::PairingReady { url } => {
                state.lan.running = true;
                if !url.is_empty() {
                    let (port, token) = crate::host::state::parse_pairing_url(&url);
                    state.lan.url = url.clone();
                    state.lan.status = url;
                    state.lan_port = port;
                    state.lan_token = token;
                }
                changed = true;
            }
            LanInboundEvent::StatusText { running, message } => {
                state.lan.running = running;
                if !message.is_empty() {
                    if message.starts_with('⚠') {
                        state.set_toast(message.clone());
                    }
                    state.lan.status = message;
                }
                changed = true;
            }
        }
    }
    if changed {
        state.invalidate();
    }
}

fn open_tray_menu(host: &Rc<RefCell<HostState>>) {
    let snapshot = {
        let Ok(guard) = host.try_borrow() else {
            return;
        };
        let state = &*guard;
        (
            state.lang.clone(),
            state.clip_flow.is_paused(),
            state.settings_mgr.settings.is_manual_dnd_mode,
            state.external_batch_active,
        )
    };
    let (lang, paused, dnd, ext_batch) = snapshot;
    let tray = {
        let Ok(mut guard) = host.try_borrow_mut() else {
            return;
        };
        // A tracked popup menu runs its own message loop: mark the state as
        // modal so `WM_ACTIVATE` cannot hide the window beneath the menu.
        guard.enter_modal();
        guard.tray.take()
    };
    let command = tray
        .as_ref()
        .map(|tray| tray.show_menu(&lang, paused, dnd, ext_batch))
        .unwrap_or(0);
    {
        let Ok(mut guard) = host.try_borrow_mut() else {
            return;
        };
        guard.tray = tray;
        guard.leave_modal();
    }

    match command {
        TRAY_CMD_SHOW => show_window_host(host, false),
        TRAY_CMD_SETTINGS => crate::host::settings_window::open_settings_window(host),
        TRAY_CMD_PAUSE => {
            let Ok(mut guard) = host.try_borrow_mut() else {
                return;
            };
            let paused = !guard.clip_flow.is_paused();
            guard.apply_pause(paused);
            guard.update_tray_tooltip();
            guard.invalidate();
        }
        TRAY_CMD_DND => {
            let Ok(mut guard) = host.try_borrow_mut() else {
                return;
            };
            let enabled = !guard.settings_mgr.settings.is_manual_dnd_mode;
            guard.settings_mgr.settings.is_manual_dnd_mode = enabled;
            guard.apply_settings_change();
        }
        TRAY_CMD_CLEAR => commands::dispatch(host, UiCommand::ClearHistoryConfirm),
        TRAY_CMD_EXT_BATCH => commands::dispatch(host, UiCommand::ToggleExternalBatch),
        TRAY_CMD_EXIT => {
            let hwnd = {
                let Ok(guard) = host.try_borrow() else {
                    return;
                };
                guard.hwnd
            };
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                    hwnd,
                    WM_CLOSE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
        _ => {}
    }
}

fn handle_tray_click(host: &Rc<RefCell<HostState>>, lparam: LPARAM) {
    let event = (lparam.0 & 0xFFFF) as u32;
    if event == WM_LBUTTONUP || event == WM_LBUTTONDBLCLK {
        toggle_window_host(host);
    } else if event == WM_RBUTTONUP {
        open_tray_menu(host);
    }
}

fn on_taskbar_created(host: &Rc<RefCell<HostState>>) {
    if let Ok(mut guard) = host.try_borrow_mut() {
        guard.rebuild_tray();
    }
}

fn is_taskbar_window(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    let mut buf = [0u16; 64];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
    if len == 0 {
        return false;
    }
    let class = String::from_utf16_lossy(&buf[..len]);
    class.eq_ignore_ascii_case("Shell_TrayWnd")
        || class.eq_ignore_ascii_case("Shell_SecondaryTrayWnd")
}

fn on_activate(host: &Rc<RefCell<HostState>>, wparam: WPARAM, lparam: LPARAM) {
    if (wparam.0 & 0xFFFF) as u32 != WA_INACTIVE {
        return;
    }
    let other_hwnd = HWND(lparam.0 as *mut std::ffi::c_void);
    let Ok(mut guard) = host.try_borrow_mut() else {
        return;
    };
    let state = &mut *guard;
    if state.in_modal
        || state.dragging_slider.is_some()
        || state.slide_anim.is_some()
        || state.overlay != ActiveOverlay::None
        || state.has_active_settings_window()
        || state.shown_at.elapsed().as_millis() < 350
    {
        return;
    }
    if state.is_sidebar() {
        if !state.is_pinned {
            state.hide_window();
        }
    } else if state.settings_mgr.settings.hide_on_deactivate
        && !state.is_pinned
        && !unsafe { IsIconic(state.hwnd).as_bool() }
        && !is_taskbar_window(other_hwnd)
    {
        state.hide_window();
    }
}

fn on_dpi_changed(host: &Rc<RefCell<HostState>>, wparam: WPARAM, lparam: LPARAM) {
    let new_dpi = (wparam.0 & 0xFFFF) as u32;
    if new_dpi < 96 || lparam.0 == 0 {
        return;
    }
    let suggested = unsafe { *(lparam.0 as *const RECT) };
    let Ok(mut guard) = host.try_borrow_mut() else {
        return;
    };
    let state = &mut *guard;
    state.dpi_scale = new_dpi as f32 / 96.0;
    state.rt = None;
    state.layered = None;
    state.thumbs.clear();
    let width = suggested.right - suggested.left;
    let height = suggested.bottom - suggested.top;
    unsafe {
        let _ = SetWindowPos(
            state.hwnd,
            if state.is_sidebar() || state.is_pinned {
                HWND_TOPMOST
            } else {
                HWND_NOTOPMOST
            },
            suggested.left,
            suggested.top,
            width,
            height,
            SWP_NOACTIVATE,
        );
    }
    state.apply_visual_chrome();
    state.invalidate();
}

pub(crate) fn centered_hit_test(dip_x: f32, dip_y: f32, dip_w: f32, dip_h: f32) -> isize {
    const EDGE: f32 = 6.0;
    const CORNER: f32 = 12.0;
    if dip_w <= 0.0 || dip_h <= 0.0 {
        return HTCLIENT as isize;
    }
    let left = dip_x < EDGE;
    let right = dip_x >= dip_w - EDGE;
    let top = dip_y < EDGE;
    let bottom = dip_y >= dip_h - EDGE;
    let near_left = dip_x < CORNER;
    let near_right = dip_x >= dip_w - CORNER;
    let near_top = dip_y < CORNER;
    let near_bottom = dip_y >= dip_h - CORNER;

    if (left && near_top) || (top && near_left) {
        HTTOPLEFT as isize
    } else if (right && near_top) || (top && near_right) {
        HTTOPRIGHT as isize
    } else if (left && near_bottom) || (bottom && near_left) {
        HTBOTTOMLEFT as isize
    } else if (right && near_bottom) || (bottom && near_right) {
        HTBOTTOMRIGHT as isize
    } else if left {
        HTLEFT as isize
    } else if right {
        HTRIGHT as isize
    } else if top {
        HTTOP as isize
    } else if bottom {
        HTBOTTOM as isize
    } else {
        HTCLIENT as isize
    }
}

fn on_nc_hit_test(host: &Rc<RefCell<HostState>>, lparam: LPARAM) -> Option<isize> {
    let guard = host.try_borrow().ok()?;
    if guard.is_sidebar()
        || guard.hwnd.0.is_null()
        || guard.dragging_slider.is_some()
        || guard.drag_start.is_some()
        || unsafe { IsIconic(guard.hwnd).as_bool() }
    {
        return None;
    }
    let mut pt = POINT {
        x: low_word(lparam),
        y: high_word(lparam),
    };
    if !unsafe { ScreenToClient(guard.hwnd, &mut pt) }.as_bool() {
        return None;
    }
    let mut rect = RECT::default();
    if unsafe { GetClientRect(guard.hwnd, &mut rect) }.is_err() {
        return None;
    }
    let dpi = guard.dpi_scale.max(0.5);
    let dip_w = (rect.right - rect.left) as f32 / dpi;
    let dip_h = (rect.bottom - rect.top) as f32 / dpi;
    let dip_x = pt.x as f32 / dpi;
    let dip_y = pt.y as f32 / dpi;
    Some(centered_hit_test(dip_x, dip_y, dip_w, dip_h))
}

fn on_get_minmax_info(hwnd: HWND, host: &Rc<RefCell<HostState>>, lparam: LPARAM) -> bool {
    let is_centered = (unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32 & WS_THICKFRAME.0) != 0;
    if !is_centered || lparam.0 == 0 {
        return false;
    }
    let monitor = win::window_fx::get_monitor_bounds_for_window(hwnd);
    let dpi = host
        .try_borrow()
        .map(|g| g.dpi_scale)
        .unwrap_or(monitor.dpi_scale_x as f32)
        .max(0.5);
    let work = monitor.work_rect;
    let work_w = (work.right - work.left).max(320);
    let work_h = (work.bottom - work.top).max(240);
    let min_w = ((crate::host::CENTERED_MIN_DIP_W * dpi).round() as i32).min(work_w);
    let min_h = ((crate::host::CENTERED_MIN_DIP_H * dpi).round() as i32).min(work_h);
    let info = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
    info.ptMinTrackSize.x = min_w;
    info.ptMinTrackSize.y = min_h;
    info.ptMaxTrackSize.x = work_w;
    info.ptMaxTrackSize.y = work_h;
    true
}

fn on_exit_size_move(host: &Rc<RefCell<HostState>>) {
    let Ok(mut guard) = host.try_borrow_mut() else {
        return;
    };
    let state = &mut *guard;
    if state.is_sidebar() || state.hwnd.0.is_null() || unsafe { IsIconic(state.hwnd).as_bool() } {
        return;
    }
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(state.hwnd, &mut rect) }.is_err() {
        return;
    }
    let px_w = rect.right - rect.left;
    let px_h = rect.bottom - rect.top;
    if px_w <= 0 || px_h <= 0 {
        return;
    }
    let monitor = win::window_fx::get_monitor_bounds_for_window(state.hwnd);
    state.dpi_scale = monitor.dpi_scale_x.max(0.5) as f32;
    let dip_w = ((px_w as f32 / state.dpi_scale).round() as i32)
        .max(crate::host::CENTERED_MIN_DIP_W as i32);
    let dip_h = ((px_h as f32 / state.dpi_scale).round() as i32)
        .max(crate::host::CENTERED_MIN_DIP_H as i32);
    let s = &mut state.settings_mgr.settings;
    let changed = s.centered_x != Some(rect.left)
        || s.centered_y != Some(rect.top)
        || s.centered_width != Some(dip_w)
        || s.centered_height != Some(dip_h);
    if changed {
        s.centered_x = Some(rect.left);
        s.centered_y = Some(rect.top);
        s.centered_width = Some(dip_w);
        s.centered_height = Some(dip_h);
        state.mark_settings_dirty();
        state.flush_settings_now();
    }
}

fn on_size(host: &Rc<RefCell<HostState>>, wparam: WPARAM) {
    if wparam.0 as u32 == SIZE_MINIMIZED {
        return;
    }
    let Ok(mut guard) = host.try_borrow_mut() else {
        return;
    };
    if guard.visible && !guard.is_sidebar() && !guard.in_modal {
        paint(&mut guard);
        unsafe {
            let _ = ValidateRect(guard.hwnd, None);
        }
    } else {
        guard.invalidate();
    }
}

fn on_set_cursor(host: &Rc<RefCell<HostState>>, lparam: LPARAM) -> bool {
    if (low_word(lparam) as u32) != HTCLIENT {
        return false;
    }
    let hand = {
        let Ok(guard) = host.try_borrow() else {
            return false;
        };
        let mut pt = POINT::default();
        let dip_pt = if unsafe { GetCursorPos(&mut pt) }.is_ok()
            && unsafe { ScreenToClient(guard.hwnd, &mut pt) }.as_bool()
        {
            let dpi = guard.dpi_scale.max(0.5);
            Some((pt.x as f32 / dpi, pt.y as f32 / dpi))
        } else {
            guard.hover_pt
        };
        dip_pt
            .and_then(|(x, y)| {
                guard
                    .layout
                    .hit_zones
                    .iter()
                    .rev()
                    .find(|zone| zone.rect.contains(x, y))
                    .map(|zone| zone.hand_cursor)
            })
            .unwrap_or(false)
    };
    unsafe {
        if let Ok(cursor) = LoadCursorW(None, if hand { IDC_HAND } else { IDC_ARROW }) {
            let _ = SetCursor(cursor);
        }
    }
    true
}

fn on_close(host: &Rc<RefCell<HostState>>) {
    let settings_hwnd = {
        if let Ok(mut guard) = host.try_borrow_mut() {
            let sh = guard.take_settings_hwnd_for_destroy();
            guard.shutdown();
            sh
        } else {
            None
        }
    };
    // Destroy only after the borrow has been released (audit M-01).
    if let Some(sh) = settings_hwnd {
        unsafe {
            let _ = DestroyWindow(sh);
        }
    }
    let hwnd = {
        let Ok(guard) = host.try_borrow() else {
            return;
        };
        guard.hwnd
    };
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

/// Registers the mouse-leave tracking flag reset on leave.
fn on_mouse_leave(state: &mut HostState) {
    state.tracking_mouse = false;
    state.hover_pt = None;
    state.hovered_card_idx = None;
    state.hovered_card_rect = None;
    state.hover_command = None;
    if !state.preview.is_kbd_preview() {
        state.cancel_hover_preview();
    }
    state.invalidate();
}

pub(crate) unsafe extern "system" fn main_wnd_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == taskbar_created_message() {
        if let Some(host) = host_from(hwnd) {
            on_taskbar_created(&host);
        }
        return LRESULT(0);
    }
    if message == activate_existing_message() {
        if let Some(host) = host_from(hwnd) {
            show_window_host(&host, false);
        }
        return LRESULT(0);
    }

    match message {
        WM_PAINT => {
            let mut paint_struct = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut paint_struct);
            if let Some(host) = host_from(hwnd) {
                if let Ok(mut guard) = host.try_borrow_mut() {
                    if guard.visible {
                        paint(&mut guard);
                    }
                }
            }
            let _ = EndPaint(hwnd, &paint_struct);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_SETCURSOR => {
            if let Some(host) = host_from(hwnd) {
                if on_set_cursor(&host, lparam) {
                    return LRESULT(1);
                }
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        WM_DPICHANGED => {
            if let Some(host) = host_from(hwnd) {
                on_dpi_changed(&host, wparam, lparam);
            }
            LRESULT(0)
        }
        WM_NCCALCSIZE => {
            if wparam.0 != 0 && (GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 & WS_THICKFRAME.0) != 0 {
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        WM_NCHITTEST => {
            if let Some(host) = host_from(hwnd) {
                if let Some(ht) = on_nc_hit_test(&host, lparam) {
                    return LRESULT(ht);
                }
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        WM_GETMINMAXINFO => {
            if let Some(host) = host_from(hwnd) {
                if on_get_minmax_info(hwnd, &host, lparam) {
                    return LRESULT(0);
                }
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        WM_EXITSIZEMOVE => {
            if let Some(host) = host_from(hwnd) {
                on_exit_size_move(&host);
            }
            LRESULT(0)
        }
        WM_SIZE => {
            if let Some(host) = host_from(hwnd) {
                on_size(&host, wparam);
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            if let Some(host) = host_from(hwnd) {
                if let Ok(mut guard) = host.try_borrow_mut() {
                    if guard.dragging_slider.take().is_some() {
                        guard.slider_capture_lost = true;
                        guard.invalidate();
                    }
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            if let Some(host) = host_from(hwnd) {
                on_close(&host);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            take_host_slot(hwnd);
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        WM_CLIPBOARDUPDATE => {
            if let Some(host) = host_from(hwnd) {
                if let Ok(mut guard) = host.try_borrow_mut() {
                    let state = &mut *guard;
                    state.clip_flow.on_clipboard_update(&state.pool);
                }
            }
            LRESULT(0)
        }
        WM_HOTKEY => {
            if let Some(host) = host_from(hwnd) {
                let id = wparam.0 as i32;
                if id == win::hotkey::MAIN_HOTKEY_ID || id == win::hotkey::WIN_V_HOTKEY_ID {
                    crate::host::toggle_window_host(&host);
                } else if id >= win::hotkey::CUSTOM_ACTION_HOTKEY_BASE {
                    let index = (id - win::hotkey::CUSTOM_ACTION_HOTKEY_BASE) as usize;
                    let action_info = host.try_borrow().ok().and_then(|guard| {
                        guard
                            .settings_mgr
                            .settings
                            .custom_actions
                            .get(index)
                            .cloned()
                            .map(|a| (a, guard.lang.clone()))
                    });
                    if let Some((action, lang)) = action_info {
                        if !win::sys_ctrl::execute_custom_action(&action) {
                            if let Ok(mut guard) = host.try_borrow_mut() {
                                let message = if lang == "en-US" {
                                    format!("Failed to launch: {}", action.name)
                                } else {
                                    format!("启动失败：{}", action.name)
                                };
                                guard.set_toast(message);
                            }
                        }
                    }
                } else if let Ok(mut guard) = host.try_borrow_mut() {
                    guard.on_hotkey(id);
                }
            }
            LRESULT(0)
        }
        WM_TRAY_ICON | WM_APP_TRAY_EVENT => {
            if let Some(host) = host_from(hwnd) {
                handle_tray_click(&host, lparam);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if let Some(host) = host_from(hwnd) {
                on_timer(&host, wparam.0);
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if let Some(host) = host_from(hwnd) {
                on_activate(&host, wparam, lparam);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if let Some(host) = host_from(hwnd) {
                on_mouse_move(&host, wparam, lparam);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if let Some(host) = host_from(hwnd) {
                if let Ok(mut guard) = host.try_borrow_mut() {
                    on_mouse_leave(&mut guard);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            if let Some(host) = host_from(hwnd) {
                on_left_button_down(&host, lparam);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if let Some(host) = host_from(hwnd) {
                on_left_button_up(&host);
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            if let Some(host) = host_from(hwnd) {
                on_double_click(&host, lparam);
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            if let Some(host) = host_from(hwnd) {
                on_right_button_up(&host, lparam);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            if let Some(host) = host_from(hwnd) {
                if let Ok(mut guard) = host.try_borrow_mut() {
                    on_mouse_wheel(&mut guard, wparam);
                }
            }
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            if let Some(host) = host_from(hwnd) {
                if let Ok(mut guard) = host.try_borrow_mut() {
                    guard.refresh_wheel_scroll_lines();
                }
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        WM_KEYDOWN => {
            if let Some(host) = host_from(hwnd) {
                on_key_down(&host, wparam);
            }
            LRESULT(0)
        }
        WM_SYSKEYDOWN => {
            if let Some(host) = host_from(hwnd) {
                if on_sys_key_down(&host, wparam) {
                    return LRESULT(0);
                }
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        WM_CHAR => {
            if let Some(host) = host_from(hwnd) {
                on_char(&host, wparam.0 as u32);
            }
            LRESULT(0)
        }
        WM_IME_STARTCOMPOSITION => {
            if let Some(host) = host_from(hwnd) {
                if let Ok(guard) = host.try_borrow() {
                    let (x, y) = guard.layout.caret_anchor_dip;
                    crate::views::text_input::position_ime_window(hwnd, x, y, guard.dpi_scale);
                }
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        WM_APP_WORKER_EVENT
        | WM_APP_OCR_DONE
        | WM_APP_BACKFILL_PROGRESS
        | WM_APP_BACKFILL_DONE
        | WM_APP_HARDWARE_SYNC => {
            if let Some(host) = host_from(hwnd) {
                if let Ok(mut guard) = host.try_borrow_mut() {
                    drain_workers(&mut guard);
                }
            }
            LRESULT(0)
        }
        WM_APP_LAN_EVENT => {
            if let Some(host) = host_from(hwnd) {
                if let Ok(mut guard) = host.try_borrow_mut() {
                    drain_lan(&mut guard);
                }
            }
            LRESULT(0)
        }
        WM_APP_UPDATE_EVENT => {
            if let Some(host) = host_from(hwnd) {
                if let Ok(mut guard) = host.try_borrow_mut() {
                    if guard.drain_update_events() {
                        guard.invalidate();
                    }
                }
            }
            LRESULT(0)
        }
        WM_APP_AUTOSTART_RESULT => {
            if let Some(host) = host_from(hwnd) {
                if let Ok(mut guard) = host.try_borrow_mut() {
                    guard.drain_autostart_results();
                }
            }
            LRESULT(0)
        }
        WM_APP_WIN_V_TOGGLE => {
            if let Some(host) = host_from(hwnd) {
                let should_toggle = {
                    let Ok(mut guard) = host.try_borrow_mut() else {
                        return LRESULT(0);
                    };
                    let now = std::time::Instant::now();
                    if now.duration_since(guard.last_win_v_toggle_at)
                        < std::time::Duration::from_millis(150)
                    {
                        false
                    } else {
                        guard.last_win_v_toggle_at = now;
                        true
                    }
                };
                if should_toggle {
                    crate::host::toggle_window_host(&host);
                }
            }
            LRESULT(0)
        }
        WM_APP_OUTSIDE_CLICK => {
            if let Some(host) = host_from(hwnd) {
                if let Ok(mut guard) = host.try_borrow_mut() {
                    guard.hide_window();
                }
            }
            LRESULT(0)
        }
        WM_APP_ANIM_TICK => {
            if let Some(host) = host_from(hwnd) {
                if let Ok(mut guard) = host.try_borrow_mut() {
                    guard.step_slide_anim(wparam.0);
                }
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn centered_hit_test_detects_edges_corners_and_preserves_interior() {
        let w = 860.0;
        let h = 580.0;
        assert_eq!(centered_hit_test(2.0, 200.0, w, h), HTLEFT as isize);
        assert_eq!(centered_hit_test(857.0, 200.0, w, h), HTRIGHT as isize);
        assert_eq!(centered_hit_test(200.0, 2.0, w, h), HTTOP as isize);
        assert_eq!(centered_hit_test(200.0, 577.0, w, h), HTBOTTOM as isize);
        assert_eq!(centered_hit_test(2.0, 10.0, w, h), HTTOPLEFT as isize);
        assert_eq!(centered_hit_test(857.0, 10.0, w, h), HTTOPRIGHT as isize);
        assert_eq!(centered_hit_test(2.0, 572.0, w, h), HTBOTTOMLEFT as isize);
        assert_eq!(
            centered_hit_test(857.0, 572.0, w, h),
            HTBOTTOMRIGHT as isize
        );
        // Close button rect is x in [w-38, w-12], y in [10, 36] -> must stay HTCLIENT.
        assert_eq!(centered_hit_test(w - 20.0, 20.0, w, h), HTCLIENT as isize);
        assert_eq!(centered_hit_test(400.0, 300.0, w, h), HTCLIENT as isize);
    }

    #[test]
    fn main_window_overlay_suppresses_update_while_settings_window_is_open() {
        let _com = win::com::ComGuard::sta();
        let dir = std::env::temp_dir().join(format!(
            "clipvertex_wnd_proc_overlay_{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let mut config = crate::host::types::HostRuntimeConfig::new(dir.clone(), dir.clone());
        config.self_test = true;
        let state = HostState::try_new(config, HWND::default()).expect("HostState");
        let host = Rc::new(RefCell::new(state));

        host.borrow_mut().overlay = ActiveOverlay::Update;
        assert_eq!(main_window_overlay(&host.borrow()), ActiveOverlay::Update);

        crate::host::settings_window::open_settings_window(&host);
        assert!(host.borrow().settings_win.is_open());
        assert_eq!(main_window_overlay(&host.borrow()), ActiveOverlay::None);

        host.borrow_mut().overlay = ActiveOverlay::LanSync;
        assert_eq!(main_window_overlay(&host.borrow()), ActiveOverlay::LanSync);

        crate::host::settings_window::close_settings_window(&host);
        drop(host);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn ctrl_k_toggles_shortcut_help_without_overriding_other_overlays_and_esc_closes() {
        let _com = win::com::ComGuard::sta();
        let dir = std::env::temp_dir().join(format!(
            "clipvertex_wnd_proc_shortcut_help_{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let mut config = crate::host::types::HostRuntimeConfig::new(dir.clone(), dir.clone());
        config.self_test = true;
        let mut state = HostState::try_new(config, HWND::default()).expect("HostState");

        assert_eq!(state.overlay, ActiveOverlay::None);
        handle_key_down(&mut state, b'K' as u16, true, false, false);
        assert_eq!(state.overlay, ActiveOverlay::ShortcutHelp);

        handle_key_down(&mut state, b'K' as u16, true, false, false);
        assert_eq!(state.overlay, ActiveOverlay::None);

        handle_key_down(&mut state, b'K' as u16, true, false, false);
        assert_eq!(state.overlay, ActiveOverlay::ShortcutHelp);
        handle_key_down(&mut state, VK_ESCAPE.0, false, false, false);
        assert_eq!(state.overlay, ActiveOverlay::None);

        for other in [
            ActiveOverlay::LanSync,
            ActiveOverlay::AddTag,
            ActiveOverlay::CenteredSettings,
            ActiveOverlay::Update,
        ] {
            state.overlay = other;
            handle_key_down(&mut state, b'K' as u16, true, false, false);
            assert_eq!(state.overlay, other, "Ctrl+K must not override {other:?}");
        }

        drop(state);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn space_does_not_hijack_focused_input_fields() {
        let _com = win::com::ComGuard::sta();
        let dir = std::env::temp_dir().join(format!(
            "clipvertex_wnd_proc_space_focus_{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let mut config = crate::host::types::HostRuntimeConfig::new(dir.clone(), dir.clone());
        config.self_test = true;
        let mut state = HostState::try_new(config, HWND::default()).expect("HostState");
        state.visible = true;
        state.cards.push(crate::contracts::CardViewItem {
            id: 1,
            item_type: domain::models::ItemType::Text,
            content: "hello".to_string(),
            summary: "hello".to_string(),
            source_app: "Test".to_string(),
            created_at: "2026-01-01T00:00:00".to_string(),
            is_pinned: false,
            is_favorite: false,
            char_count: 5,
            custom_tag: String::new(),
            ocr_text: String::new(),
            note: String::new(),
            full_image_path: String::new(),
            full_source_icon_path: String::new(),
            is_ocr_keyword_matched: false,
            sensitive: None,
            sha256: String::new(),
            ocr_status: domain::models::OcrStatus::Done,
            missing_files: Vec::new(),
            file_icon_paths: Vec::new(),
        });

        for field in [FocusedField::Search, FocusedField::Scratchpad] {
            state.focused = field;
            let action = handle_key_down(&mut state, VK_SPACE.0, false, false, false);
            assert!(matches!(action, KeyPostAction::None));
            assert!(!state.preview.is_visible());
            assert_eq!(state.focused, field);
        }

        // Also ensure selected_card_rect_dip falls back cleanly when hit_zones has no card rect.
        let owner = RECT {
            left: 100,
            top: 200,
            right: 460,
            bottom: 820,
        };
        let fallback = selected_card_rect_dip(&state, 0, owner);
        assert!(fallback.w > 0.0 && fallback.h > 0.0);
        assert!(fallback.y > 0.0);

        drop(state);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn card_click_action_dispatches_all_five_behaviors() {
        use domain::models::CardClickBehavior;

        assert_eq!(
            card_click_action(CardClickBehavior::Disabled, false),
            CardTriggerAction::None
        );
        assert_eq!(
            card_click_action(CardClickBehavior::Disabled, true),
            CardTriggerAction::None
        );
        assert_eq!(
            card_click_action(CardClickBehavior::SingleClickPaste, false),
            CardTriggerAction::Paste
        );
        assert_eq!(
            card_click_action(CardClickBehavior::SingleClickPaste, true),
            CardTriggerAction::None
        );
        assert_eq!(
            card_click_action(CardClickBehavior::DoubleClickPaste, false),
            CardTriggerAction::None
        );
        assert_eq!(
            card_click_action(CardClickBehavior::DoubleClickPaste, true),
            CardTriggerAction::Paste
        );
        assert_eq!(
            card_click_action(CardClickBehavior::SingleClickCopy, false),
            CardTriggerAction::Copy
        );
        assert_eq!(
            card_click_action(CardClickBehavior::SingleClickCopy, true),
            CardTriggerAction::None
        );
        assert_eq!(
            card_click_action(CardClickBehavior::DoubleClickCopy, false),
            CardTriggerAction::None
        );
        assert_eq!(
            card_click_action(CardClickBehavior::DoubleClickCopy, true),
            CardTriggerAction::Copy
        );
    }
}
