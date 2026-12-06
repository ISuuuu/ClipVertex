//! Main window procedure + Direct2D paint path (Wave 2-A).
//!
//! Safety model (audit M-01): the window stores a `Box<HostSlot>` with a strong
//! `Rc<RefCell<HostState>>`. Every handler clones that `Rc`, borrows with
//! `try_borrow_mut()` and drops the borrow before any nested message pump
//! (menus, shell dialogs, template prompts, OLE drag, `DestroyWindow`). A
//! failed borrow (we are inside our own modal call) simply skips the message.

use std::cell::RefCell;
use std::rc::Rc;

use win::tray::{
    activate_existing_message, taskbar_created_message, TRAY_CMD_CLEAR, TRAY_CMD_DND,
    TRAY_CMD_EXIT, TRAY_CMD_EXT_BATCH, TRAY_CMD_PAUSE, TRAY_CMD_SETTINGS, TRAY_CMD_SHOW,
    WM_TRAY_ICON,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U;
use windows::Win32::Graphics::Direct2D::ID2D1RenderTarget;
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
    VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F, VK_HOME, VK_RETURN, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, GetClientRect, IsIconic, KillTimer, PostQuitMessage,
    SetWindowPos, HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOACTIVATE, WA_INACTIVE, WM_ACTIVATE,
    WM_CAPTURECHANGED, WM_CHAR, WM_CLIPBOARDUPDATE, WM_CLOSE, WM_DESTROY, WM_DPICHANGED,
    WM_ERASEBKGND, WM_HOTKEY, WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY, WM_PAINT,
    WM_RBUTTONUP, WM_SIZE, WM_TIMER,
};

use crate::contracts::{DraggingSlider, UiCommand};
use crate::gfx::{Canvas, GfxContext};
use crate::host::commands;
use crate::host::state::{HostState, TIMER_SETTINGS_FLUSH, TIMER_TOAST_EXPIRE};
use crate::host::types::{
    LanInboundEvent, WorkerRequest, TIMER_CLICK_OUTSIDE, TIMER_EDGE_POLL, TIMER_HOVER_PREVIEW,
    TIMER_HW_SYNC, TIMER_IDLE_TRIM, TIMER_MEM_REFRESH, WM_APP_ANIM_TICK, WM_APP_BACKFILL_DONE,
    WM_APP_BACKFILL_PROGRESS, WM_APP_HARDWARE_SYNC, WM_APP_LAN_EVENT, WM_APP_OCR_DONE,
    WM_APP_OUTSIDE_CLICK, WM_APP_TRAY_EVENT, WM_APP_WORKER_EVENT,
};
use crate::host::{host_from, take_host_slot};
use crate::views::centered_view::render_centered;
use crate::views::sidebar_view::render_sidebar;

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
                let model = state.render_model(caret);
                let result =
                    surface.render_and_present(state.hwnd, &gfx, &mut thumbs, dpi, |canvas| {
                        render_centered(canvas, &model, &mut layout, dip_w, dip_h, hover);
                    });
                if result.is_err() {
                    thumbs.clear();
                    layered = None;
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
                    let model = state.render_model(caret);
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
    state.settings_max_scroll = state.layout.settings_max_scroll;
    state.actions_max_scroll = state.layout.actions_max_scroll;
    state.pills_max_scroll_x = state.layout.pills_max_scroll_x;
    state.hovered_card_rect = state.layout.hovered_card_rect;
    if let Some(id) = state.layout.hovered_card_id {
        if let Some(index) = state.cards.iter().position(|card| card.id == id) {
            state.hovered_card_idx = Some(index);
        }
    }
    state.sync_hover_preview();
}

/// Reads a signed 16-bit coordinate out of an `lParam`.
fn low_word(value: LPARAM) -> i32 {
    (value.0 & 0xFFFF) as u16 as i16 as i32
}

fn high_word(value: LPARAM) -> i32 {
    ((value.0 >> 16) & 0xFFFF) as u16 as i16 as i32
}

/// Top-most hit zone at a pixel position.
fn hit_zone_at(
    state: &HostState,
    px: i32,
    py: i32,
) -> Option<(UiCommand, crate::contracts::RectF)> {
    let dpi = state.dpi_scale.max(0.5);
    let x = px as f32 / dpi;
    let y = py as f32 / dpi;
    state
        .layout
        .hit_zones
        .iter()
        .rev()
        .find(|zone| zone.rect.contains(x, y))
        .map(|zone| (zone.command.clone(), zone.rect))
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
                let _ = win::sys_ctrl::set_screen_brightness(value);
                state.pool.submit(WorkerRequest::HardwarePoll);
                state.invalidate();
            }
        }
        DraggingSlider::Volume => {
            let value = (ratio * 100.0).round() as i32;
            if value != state.volume {
                state.volume = value;
                state.vol_muted = false;
                let _ = win::sys_ctrl::set_master_volume(value);
                state.pool.submit(WorkerRequest::HardwarePoll);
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

/// Handles mouse movement: hover hit-testing and slider dragging.
fn on_mouse_move(state: &mut HostState, lparam: LPARAM) {
    let (px, py) = (low_word(lparam), high_word(lparam));
    let dpi = state.dpi_scale.max(0.5);
    let previous_hover = state.hover_pt;
    state.hover_pt = Some((px as f32 / dpi, py as f32 / dpi));

    if let Some(kind) = state.dragging_slider {
        apply_slider(state, kind, px);
    }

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
        || previous_hover.is_none()
        || state.dragging_slider.is_some();
    state.hover_command = command;
    state.hovered_card_idx = card_index;
    if card_index.is_none() {
        state.hovered_card_rect = None;
    }
    if visual_change {
        state.invalidate();
        state.sync_hover_preview();
    }
}

fn on_left_button_down(host: &Rc<RefCell<HostState>>, lparam: LPARAM) {
    let (px, py) = (low_word(lparam), high_word(lparam));
    let mut pending: Option<UiCommand> = None;
    let mut use_capture = false;
    {
        let Ok(mut guard) = host.try_borrow_mut() else {
            return;
        };
        let state = &mut *guard;
        if let Some((command, rect)) = hit_zone_at(state, px, py) {
            match command {
                UiCommand::SliderBrightness => {
                    state.slider_track_rect = rect;
                    state.dragging_slider = Some(DraggingSlider::Brightness);
                    use_capture = true;
                    apply_slider(state, DraggingSlider::Brightness, px);
                }
                UiCommand::SliderVolume => {
                    state.slider_track_rect = rect;
                    state.dragging_slider = Some(DraggingSlider::Volume);
                    use_capture = true;
                    apply_slider(state, DraggingSlider::Volume, px);
                }
                other => pending = Some(other),
            }
        }
    }
    if use_capture {
        if let Ok(guard) = host.try_borrow() {
            unsafe {
                SetCapture(guard.hwnd);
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
    let Ok(mut guard) = host.try_borrow_mut() else {
        return;
    };
    let state = &mut *guard;
    if state.dragging_slider.take().is_some() {
        state.pool.submit(WorkerRequest::HardwarePoll);
        unsafe {
            let _ = ReleaseCapture();
        }
        state.invalidate();
    }
}

fn on_right_button_up(host: &Rc<RefCell<HostState>>, lparam: LPARAM) {
    let (px, py) = (low_word(lparam), high_word(lparam));
    let card_id = {
        let Ok(guard) = host.try_borrow() else {
            return;
        };
        card_index_at(&guard, px, py).and_then(|index| guard.cards.get(index).map(|card| card.id))
    };
    if let Some(id) = card_id {
        commands::dispatch(host, UiCommand::CardContextMenu(id));
    }
}

fn on_double_click(host: &Rc<RefCell<HostState>>, lparam: LPARAM) {
    let (px, py) = (low_word(lparam), high_word(lparam));
    let (card_id, paste) = {
        let Ok(guard) = host.try_borrow() else {
            return;
        };
        let id = card_index_at(&guard, px, py)
            .and_then(|index| guard.cards.get(index).map(|card| card.id));
        let paste = guard
            .settings_mgr
            .settings
            .double_click_action
            .to_ascii_lowercase()
            .contains("paste");
        (id, paste)
    };
    match card_id {
        Some(id) if paste => commands::paste_card(host, id, false),
        Some(id) => commands::copy_card(host, id, false),
        None => {}
    }
}

fn on_mouse_wheel(state: &mut HostState, wparam: WPARAM) {
    let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
    if delta == 0 {
        return;
    }
    let step = (delta as f32 / 120.0) * 60.0;
    let before = (
        state.list_scroll_y,
        state.settings_scroll_y,
        state.actions_scroll_y,
        state.pills_scroll_x,
    );
    let in_settings = (state.is_sidebar()
        && state.sidebar_view == crate::contracts::SidebarView::Settings)
        || (!state.is_sidebar()
            && state.overlay == crate::contracts::ActiveOverlay::CenteredSettings);
    let in_actions =
        state.is_sidebar() && state.sidebar_view == crate::contracts::SidebarView::Actions;
    if in_settings {
        state.settings_scroll_y =
            clamp_scroll(state.settings_scroll_y - step, state.settings_max_scroll);
    } else if in_actions {
        state.actions_scroll_y =
            clamp_scroll(state.actions_scroll_y - step, state.actions_max_scroll);
    } else {
        state.list_scroll_y = clamp_scroll(state.list_scroll_y - step, state.list_max_scroll);
        state.pills_scroll_x = clamp_scroll(state.pills_scroll_x - step, state.pills_max_scroll_x);
    }
    let after = (
        state.list_scroll_y,
        state.settings_scroll_y,
        state.actions_scroll_y,
        state.pills_scroll_x,
    );
    if before != after {
        state.invalidate();
    }
}

fn on_key_down(host: &Rc<RefCell<HostState>>, wparam: WPARAM) {
    let key = wparam.0 as u16;
    let control = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };

    if control && key == VK_F.0 {
        let Ok(mut guard) = host.try_borrow_mut() else {
            return;
        };
        guard.focused = crate::contracts::FocusedField::Search;
        guard.invalidate();
        return;
    }

    match key {
        k if k == VK_ESCAPE.0 => {
            let Ok(mut guard) = host.try_borrow_mut() else {
                return;
            };
            if guard.overlay != crate::contracts::ActiveOverlay::None {
                guard.overlay = crate::contracts::ActiveOverlay::None;
                guard.focused = crate::contracts::FocusedField::None;
                guard.invalidate();
            } else {
                guard.hide_window();
            }
        }
        k if k == VK_RETURN.0 => {
            let pending = {
                let Ok(guard) = host.try_borrow_mut() else {
                    return;
                };
                if guard.focused != crate::contracts::FocusedField::None {
                    return;
                }
                match guard.overlay {
                    crate::contracts::ActiveOverlay::AddTag => Some(UiCommand::AddTagSave),
                    crate::contracts::ActiveOverlay::AddAction => Some(UiCommand::AddActionSave),
                    _ => {
                        let id = guard.cards.get(guard.selected_index).map(|card| card.id);
                        id.map(UiCommand::CardCopy)
                    }
                }
            };
            if let Some(command) = pending {
                commands::dispatch(host, command);
            }
        }
        k if k == VK_UP.0 => {
            let Ok(mut guard) = host.try_borrow_mut() else {
                return;
            };
            guard.selected_index = guard.selected_index.saturating_sub(1);
            guard.invalidate();
        }
        k if k == VK_DOWN.0 => {
            let Ok(mut guard) = host.try_borrow_mut() else {
                return;
            };
            let last = guard.cards.len().saturating_sub(1);
            guard.selected_index = (guard.selected_index + 1).min(last);
            guard.invalidate();
        }
        k if k == VK_DELETE.0 => {
            let pending = {
                let Ok(guard) = host.try_borrow() else {
                    return;
                };
                if guard.multi_select_mode {
                    Some(UiCommand::MultiDeleteSelected)
                } else {
                    guard
                        .cards
                        .get(guard.selected_index)
                        .map(|card| UiCommand::CardDelete(card.id))
                }
            };
            if let Some(command) = pending {
                commands::dispatch(host, command);
            }
        }
        k if k == VK_HOME.0 => {
            let Ok(mut guard) = host.try_borrow_mut() else {
                return;
            };
            guard.list_scroll_y = 0.0;
            guard.selected_index = 0;
            guard.invalidate();
        }
        k if k == VK_END.0 => {
            let Ok(mut guard) = host.try_borrow_mut() else {
                return;
            };
            guard.list_scroll_y = guard.list_max_scroll;
            guard.selected_index = guard.cards.len().saturating_sub(1);
            guard.invalidate();
        }
        _ => {}
    }
}

fn on_char(host: &Rc<RefCell<HostState>>, code: u32) {
    let Ok(mut guard) = host.try_borrow_mut() else {
        return;
    };
    let state = &mut *guard;
    if state.focused == crate::contracts::FocusedField::None {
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
    match state.focused {
        crate::contracts::FocusedField::Search => {
            state.selected_index = 0;
            state.list_scroll_y = 0.0;
            state.refresh_cards();
        }
        crate::contracts::FocusedField::Scratchpad => {
            state.settings_mgr.settings.scratchpad_content = state.scratchpad.text.clone();
            state.mark_settings_dirty();
        }
        crate::contracts::FocusedField::Blacklist => {
            state.settings_mgr.settings.custom_privacy_blacklist = state.blacklist.text.clone();
            state.mark_settings_dirty();
        }
        _ => {}
    }
    state.invalidate();
}

fn on_timer(host: &Rc<RefCell<HostState>>, timer: usize) {
    let Ok(mut guard) = host.try_borrow_mut() else {
        return;
    };
    let state = &mut *guard;
    match timer {
        TIMER_EDGE_POLL => state.poll_edge_wake(),
        TIMER_MEM_REFRESH => {
            state.memory_text = win::memory::get_formatted_memory_usage();
            if state.sidebar_view == crate::contracts::SidebarView::Settings
                || state.overlay == crate::contracts::ActiveOverlay::CenteredSettings
            {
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
                    let message = if state.lang == "en-US" {
                        format!("Received from {peer}")
                    } else {
                        format!("来自 {peer} 的剪贴板")
                    };
                    state.set_toast(message);
                    changed = true;
                }
            }
            LanInboundEvent::Image {
                item_id: _,
                peer: _,
            } => {
                state.reload_all();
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
        guard.in_modal = true;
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
        guard.in_modal = false;
    }

    match command {
        TRAY_CMD_SHOW => {
            let Ok(mut guard) = host.try_borrow_mut() else {
                return;
            };
            guard.show_window(false);
        }
        TRAY_CMD_SETTINGS => {
            let Ok(mut guard) = host.try_borrow_mut() else {
                return;
            };
            guard.show_window(true);
        }
        TRAY_CMD_PAUSE => {
            let Ok(mut guard) = host.try_borrow_mut() else {
                return;
            };
            let paused = !guard.clip_flow.is_paused();
            guard.apply_pause(paused);
            guard.invalidate();
        }
        TRAY_CMD_DND => {
            let Ok(mut guard) = host.try_borrow_mut() else {
                return;
            };
            let enabled = !guard.settings_mgr.settings.is_manual_dnd_mode;
            guard.settings_mgr.settings.is_manual_dnd_mode = enabled;
            guard.apply_pause(enabled);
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
        let Ok(mut guard) = host.try_borrow_mut() else {
            return;
        };
        guard.toggle_window();
    } else {
        open_tray_menu(host);
    }
}

fn on_taskbar_created(host: &Rc<RefCell<HostState>>) {
    if let Ok(mut guard) = host.try_borrow_mut() {
        guard.rebuild_tray();
    }
}

fn on_activate(host: &Rc<RefCell<HostState>>, wparam: WPARAM) {
    if (wparam.0 & 0xFFFF) as u32 != WA_INACTIVE {
        return;
    }
    let Ok(mut guard) = host.try_borrow_mut() else {
        return;
    };
    let state = &mut *guard;
    if state.settings_mgr.settings.hide_on_deactivate
        && !state.in_modal
        && state.overlay == crate::contracts::ActiveOverlay::None
        && state.dragging_slider.is_none()
    {
        state.hide_window();
    }
}

fn on_dpi_changed(host: &Rc<RefCell<HostState>>, wparam: WPARAM, lparam: LPARAM) {
    let new_dpi = (wparam.0 & 0xFFFF) as u32;
    if new_dpi < 96 {
        return;
    }
    let suggested = unsafe { *(lparam.0 as *const RECT) };
    let Ok(mut guard) = host.try_borrow_mut() else {
        return;
    };
    let state = &mut *guard;
    state.dpi_scale = new_dpi as f32 / 96.0;
    state.rt = None;
    state.thumbs.clear();
    let width = suggested.right - suggested.left;
    let height = suggested.bottom - suggested.top;
    unsafe {
        let _ = SetWindowPos(
            state.hwnd,
            if state.is_sidebar() {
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

fn on_size(host: &Rc<RefCell<HostState>>) {
    let Ok(mut guard) = host.try_borrow_mut() else {
        return;
    };
    guard.rt = None;
    guard.thumbs.clear();
    guard.invalidate();
}

fn on_close(host: &Rc<RefCell<HostState>>) {
    {
        if let Ok(mut guard) = host.try_borrow_mut() {
            guard.shutdown();
        }
    }
    // Destroy only after the borrow has been released (audit M-01).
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
    state.cancel_hover_preview();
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
            if let Ok(mut guard) = host.try_borrow_mut() {
                guard.show_window(false);
            }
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
        WM_DPICHANGED => {
            if let Some(host) = host_from(hwnd) {
                on_dpi_changed(&host, wparam, lparam);
            }
            LRESULT(0)
        }
        WM_SIZE => {
            if let Some(host) = host_from(hwnd) {
                on_size(&host);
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
                if let Ok(mut guard) = host.try_borrow_mut() {
                    guard.on_hotkey(wparam.0 as i32);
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
                on_activate(&host, wparam);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if let Some(host) = host_from(hwnd) {
                if let Ok(mut guard) = host.try_borrow_mut() {
                    on_mouse_move(&mut guard, lparam);
                }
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
        WM_KEYDOWN => {
            if let Some(host) = host_from(hwnd) {
                on_key_down(&host, wparam);
            }
            LRESULT(0)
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
            LRESULT(0)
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
                if let Ok(guard) = host.try_borrow() {
                    guard.invalidate();
                }
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}
