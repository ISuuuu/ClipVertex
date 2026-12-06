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
pub mod state;
pub mod template_dialog;
pub mod types;
pub mod wnd_proc;
pub mod workers;

use std::cell::RefCell;
use std::rc::Rc;

use domain::i18n::tr;
use domain::models::WindowMode;
use domain::theme::compute_alphas;
use win::clipboard::attach_clipboard_listener;
use win::hotkey::{
    parse_main_hotkey, register_hotkey, register_hotkey_gesture, unregister_hotkey,
    CUSTOM_ACTION_HOTKEY_BASE, MAIN_HOTKEY_ID,
};
use win::memory::{get_formatted_memory_usage, trim_working_set};
use win::paste::record_foreground_window;
use win::tray::TrayIcon;
use win::window_fx::{apply_window_backdrop, get_target_monitor_bounds};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM};
use windows::Win32::Graphics::Gdi::InvalidateRect;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, GetMessageW, GetWindowLongPtrW,
    GetWindowRect, KillTimer, LoadCursorW, RegisterClassW, SetForegroundWindow,
    SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    TranslateMessage, CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, GWL_EXSTYLE, HICON,
    HWND_NOTOPMOST, HWND_TOPMOST, IDC_ARROW, LWA_ALPHA, MSG, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_SHOW, WNDCLASSW, WS_EX_LAYERED,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::contracts::{ActiveOverlay, SidebarView};
use crate::host::state::HostState;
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

/// Window geometry computed for the current monitor + settings.
pub(crate) struct TargetGeometry {
    pub target_x: i32,
    pub target_y: i32,
    pub target_w: i32,
    pub target_h: i32,
}

impl HostState {
    /// Target rectangle for the current window mode / dock edge.
    pub(crate) fn compute_target_geometry(&mut self) -> TargetGeometry {
        let monitor = get_target_monitor_bounds(self.settings_mgr.settings.monitor_strategy);
        self.dpi_scale = monitor.dpi_scale_x.max(0.5) as f32;
        let work = monitor.work_rect;

        if self.is_sidebar() {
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
            TargetGeometry {
                target_x: if self.dock_left {
                    work.left
                } else {
                    work.right - width
                },
                target_y: y,
                target_w: width,
                target_h: height,
            }
        } else {
            let width = (CENTERED_DIP_W * self.dpi_scale).round() as i32;
            let height = (CENTERED_DIP_H * self.dpi_scale).round() as i32;
            let x = work.left + ((work.right - work.left) - width) / 2;
            let y = work.top + ((work.bottom - work.top) - height) / 2;
            TargetGeometry {
                target_x: x,
                target_y: y,
                target_w: width,
                target_h: height,
            }
        }
    }

    pub(crate) fn apply_target_geometry(&mut self) {
        self.outside_armed = false;
        let geometry = self.compute_target_geometry();
        let z_order = if self.is_sidebar() {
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
        }
    }

    /// Re-applies rounded corners, backdrop material and layered alpha.
    pub(crate) fn apply_visual_chrome(&mut self) {
        if self.hwnd.0.is_null() {
            return;
        }
        let settings = &self.settings_mgr.settings;
        let dark = !settings.theme_mode.is_light();
        apply_window_backdrop(self.hwnd, settings.backdrop_material, dark, true);
        // Centered mode presents through UpdateLayeredWindow, which owns the
        // per-pixel alpha. Calling SetLayeredWindowAttributes on the same window
        // makes UpdateLayeredWindow fail with E_INVALIDARG, so only the sidebar
        // (HWND render target) uses constant alpha.
        if self.is_sidebar() {
            let alphas =
                compute_alphas(settings.backdrop_material.as_str(), settings.window_opacity);
            unsafe {
                let _ = SetLayeredWindowAttributes(
                    self.hwnd,
                    COLORREF(0),
                    alphas.canvas_alpha,
                    LWA_ALPHA,
                );
            }
        }
        unsafe {
            let _ = InvalidateRect(self.hwnd, None, false);
        }
    }

    /// Synchronizes view/overlay state with `settings.window_mode` and resets
    /// Win32 `WS_EX_LAYERED` + D2D surfaces whenever the presentation mode
    /// flips between `Sidebar` (`SetLayeredWindowAttributes`) and `Centered`
    /// (`UpdateLayeredWindow`).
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
            self.focused = crate::contracts::FocusedField::None;
            self.dragging_slider = None;
            self.hover_pt = None;
            self.hover_command = None;
            self.hovered_card_idx = None;
            self.hovered_card_rect = None;
            self.outside_armed = false;

            // Release existing D2D targets and cached bitmaps before resetting
            // WS_EX_LAYERED so no DXGI/D2D resource stays bound to the old mode.
            self.rt = None;
            self.layered = None;
            self.thumbs.clear();

            if !self.hwnd.0.is_null() {
                unsafe {
                    let ex = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE);
                    let cleared = ex & !(WS_EX_LAYERED.0 as isize);
                    SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, cleared);
                    SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, cleared | (WS_EX_LAYERED.0 as isize));
                    let _ = SetWindowPos(
                        self.hwnd,
                        HWND::default(),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                    );
                }
            }
            self.presented_window_mode = target_mode;
        }

        mode_changed
    }

    /// Re-applies window styles/geometry after a mode or theme change.
    pub(crate) fn restyle_window_styles(&mut self) {
        let mode_changed = self.sync_window_mode_transition();
        if self.hwnd.0.is_null() {
            return;
        }
        self.apply_visual_chrome();
        if self.visible {
            self.apply_target_geometry();
            if mode_changed {
                wnd_proc::paint(self);
            }
        }
    }

    /// Shows the window, recording the paste target window first.
    pub(crate) fn show_window(&mut self, open_settings: bool) {
        if self.hwnd.0.is_null() {
            return;
        }
        let foreground = record_foreground_window();
        if !foreground.0.is_null() && foreground != self.hwnd {
            self.target_hwnd = foreground;
        }
        self.clip_flow.set_paste_target(self.target_hwnd);
        self.memory_text = get_formatted_memory_usage();
        self.reload_all();

        if open_settings {
            if self.is_sidebar() {
                self.sidebar_view = SidebarView::Settings;
                self.overlay = ActiveOverlay::None;
            } else {
                self.overlay = ActiveOverlay::CenteredSettings;
            }
        }

        self.apply_visual_chrome();
        let geometry = self.compute_target_geometry();
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_IDLE_TRIM);
            let _ = SetWindowPos(
                self.hwnd,
                if self.is_sidebar() {
                    HWND_TOPMOST
                } else {
                    HWND_NOTOPMOST
                },
                geometry.target_x,
                geometry.target_y,
                geometry.target_w,
                geometry.target_h,
                SWP_NOACTIVATE,
            );
            let _ = ShowWindow(self.hwnd, SW_SHOW);
            let _ = SetForegroundWindow(self.hwnd);
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(self.hwnd);
        }

        self.visible = true;
        self.hover_pt = None;
        self.hovered_card_idx = None;
        self.hovered_card_rect = None;
        self.edge_dwell_ticks = 0;
        self.outside_armed = false;

        unsafe {
            let _ = SetTimer(self.hwnd, TIMER_MEM_REFRESH, 2000, None);
            let _ = SetTimer(self.hwnd, TIMER_CLICK_OUTSIDE, 60, None);
        }
        self.sync_edge_timer();
        self.sync_hw_timer();
        // Present the first frame immediately so the layered window never shows
        // an empty/black popup before the asynchronous WM_PAINT arrives.
        wnd_proc::paint(self);
        self.invalidate();
    }

    /// Hides the window and cancels every transient hover/drag state.
    pub(crate) fn hide_window(&mut self) {
        if !self.visible || self.hwnd.0.is_null() {
            return;
        }
        self.cancel_hover_preview();
        self.focused = crate::contracts::FocusedField::None;
        self.dragging_slider = None;
        self.hover_pt = None;
        self.hovered_card_idx = None;
        self.hovered_card_rect = None;
        self.outside_armed = false;
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_MEM_REFRESH);
            let _ = KillTimer(self.hwnd, TIMER_CLICK_OUTSIDE);
            let _ = KillTimer(self.hwnd, TIMER_HW_SYNC);
            let _ = ShowWindow(self.hwnd, SW_HIDE);
            let _ = SetTimer(self.hwnd, TIMER_IDLE_TRIM, 5000, None);
        }
        self.visible = false;
        self.last_hide_at = std::time::Instant::now();
        self.sync_edge_timer();
    }

    pub(crate) fn toggle_window(&mut self) {
        if self.visible {
            self.hide_window();
        } else {
            self.show_window(false);
        }
    }

    /// Enables the 60 ms edge poll only while a hidden sidebar can be re-summoned.
    pub(crate) fn sync_edge_timer(&mut self) {
        if self.hwnd.0.is_null() {
            return;
        }
        let want = self.is_sidebar() && !self.visible;
        unsafe {
            if want {
                let _ = SetTimer(self.hwnd, TIMER_EDGE_POLL, 60, None);
            } else {
                let _ = KillTimer(self.hwnd, TIMER_EDGE_POLL);
            }
        }
        if !want {
            self.edge_dwell_ticks = 0;
        }
    }

    /// Polls the dock edge and shows the sidebar after a short dwell.
    pub(crate) fn poll_edge_wake(&mut self) {
        if self.visible {
            return;
        }
        let Some(pos) = win::window_fx::get_cursor_pos() else {
            return;
        };
        let monitor = get_target_monitor_bounds(self.settings_mgr.settings.monitor_strategy);
        let work = monitor.work_rect;
        let edge = if self.dock_left {
            pos.x <= work.left + 2
        } else {
            pos.x >= work.right - 2
        };
        let inside_vertical = pos.y >= work.top && pos.y <= work.bottom;
        if edge && inside_vertical {
            self.edge_dwell_ticks = self.edge_dwell_ticks.saturating_add(1);
            if self.edge_dwell_ticks >= 3 {
                self.show_window(false);
            }
        } else {
            self.edge_dwell_ticks = 0;
        }
    }

    /// Polls the left mouse button to dismiss the sidebar on an outside click.
    pub(crate) fn poll_click_outside(&mut self) {
        if !self.visible || self.hwnd.0.is_null() {
            return;
        }
        let pressed = unsafe {
            let state = windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(
                windows::Win32::UI::Input::KeyboardAndMouse::VK_LBUTTON.0 as i32,
            ) as u16;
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
        let mut rect = windows::Win32::Foundation::RECT::default();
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

    /// Drives the hardware/action-page polling timer.
    pub(crate) fn sync_hw_timer(&mut self) {
        if self.hwnd.0.is_null() {
            return;
        }
        let want = self.visible && self.is_sidebar() && self.sidebar_view == SidebarView::Actions;
        unsafe {
            if want {
                let _ = SetTimer(self.hwnd, TIMER_HW_SYNC, 900, None);
            } else {
                let _ = KillTimer(self.hwnd, TIMER_HW_SYNC);
            }
        }
        if want {
            self.pool.request_hardware_poll();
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
        let (mods, vk) = parse_main_hotkey(&modifiers, &key);
        if register_hotkey(self.hwnd, MAIN_HOTKEY_ID, mods, vk).is_err() {
            let (fallback_mods, fallback_vk) = parse_main_hotkey("Alt", "V");
            let _ = register_hotkey(self.hwnd, MAIN_HOTKEY_ID, fallback_mods, fallback_vk);
            let message = if self.lang == "en-US" {
                "Hotkey unavailable; using Alt+V"
            } else {
                "热键被占用，已回退到 Alt+V"
            };
            self.set_toast(message);
        }

        for index in 0..self.registered_custom_hotkeys {
            unregister_hotkey(self.hwnd, CUSTOM_ACTION_HOTKEY_BASE + index as i32);
        }
        self.registered_custom_hotkeys = 0;
        for (index, action) in actions.iter().enumerate() {
            if action.hotkey.trim().is_empty() {
                continue;
            }
            let id = CUSTOM_ACTION_HOTKEY_BASE + index as i32;
            if register_hotkey_gesture(self.hwnd, id, &action.hotkey).is_ok() {
                self.registered_custom_hotkeys = index + 1;
            }
        }
    }

    /// Unregisters every global hotkey owned by the host.
    pub(crate) fn detach_hotkeys(&mut self) {
        if self.hwnd.0.is_null() {
            return;
        }
        unregister_hotkey(self.hwnd, MAIN_HOTKEY_ID);
        for index in 0..self.registered_custom_hotkeys {
            unregister_hotkey(self.hwnd, CUSTOM_ACTION_HOTKEY_BASE + index as i32);
        }
        self.registered_custom_hotkeys = 0;
    }

    fn create_tray(&mut self) {
        let tooltip = tr(&self.lang, "TrayTooltip").to_string();
        self.tray = Some(TrayIcon::add_with_icon(self.hwnd, self.app_icon, &tooltip));
    }

    /// Rebuilds the tray icon after an Explorer restart (`TaskbarCreated`).
    pub(crate) fn rebuild_tray(&mut self) {
        let tooltip = tr(&self.lang, "TrayTooltip").to_string();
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
        self.register_hotkeys();
        self.create_tray();
        self.sync_edge_timer();
        self.sync_hw_timer();
    }

    /// Full shutdown used by `WM_CLOSE`; safe to call more than once.
    pub(crate) fn shutdown(&mut self) {
        if self.hwnd.0.is_null() {
            return;
        }
        self.cancel_hover_preview();
        self.detach_hotkeys();
        win::clipboard::detach_clipboard_listener(self.hwnd);
        self.preview.destroy();
        self.pins.destroy_all();
        self.lan_flow.stop();
        self.pool.shutdown();
        self.clip_flow.shutdown();
        self.flush_settings_now();
        self.tray = None;
        unsafe {
            for timer in [TIMER_EDGE_POLL, TIMER_MEM_REFRESH, TIMER_HW_SYNC] {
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

        let scratchpad = self.settings_mgr.settings.scratchpad_content.clone();
        if self.scratchpad.text != scratchpad {
            self.scratchpad.set_text(scratchpad);
        }
        let blacklist = self.settings_mgr.settings.custom_privacy_blacklist.clone();
        if self.blacklist.text != blacklist {
            self.blacklist.set_text(blacklist);
        }

        self.register_hotkeys();
        self.restyle_window_styles();
        self.sync_edge_timer();
        self.sync_hw_timer();
        self.sync_hover_preview();
        self.refresh_stats();
        self.mark_settings_dirty();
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
            && !self.in_modal
            && self.settings_mgr.settings.enable_hover_preview
            && self.overlay == ActiveOverlay::None
            && !(self.is_sidebar() && self.sidebar_view != SidebarView::Clipboard)
            && self.dragging_slider.is_none()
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
            auto_mask: self.settings_mgr.settings.auto_mask_sensitive_data,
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

    /// Applies a `WM_HOTKEY` id.
    pub(crate) fn on_hotkey(&mut self, id: i32) {
        if id == MAIN_HOTKEY_ID {
            self.toggle_window();
        } else if id >= CUSTOM_ACTION_HOTKEY_BASE {
            let index = (id - CUSTOM_ACTION_HOTKEY_BASE) as usize;
            if let Some(action) = self
                .settings_mgr
                .settings
                .custom_actions
                .get(index)
                .cloned()
            {
                let _ = win::sys_ctrl::execute_custom_action(&action);
            }
        }
    }
}

/// Runs the native ClipVertex host: registers the window class, creates the main
/// window, installs the state and pumps messages until `WM_QUIT`.
///
/// `--self-test` runs one synchronous paint pass, writes a telemetry report to
/// `%TEMP%/clipvertex_v4_selftest.txt` and exits without entering the loop.
pub fn run_app(config: HostRuntimeConfig, app_icon: Option<HICON>) -> Result<(), String> {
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
            let _ = windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                hwnd,
                windows::Win32::UI::WindowsAndMessaging::WM_SETICON,
                windows::Win32::Foundation::WPARAM(
                    windows::Win32::UI::WindowsAndMessaging::ICON_BIG as usize,
                ),
                LPARAM(icon.0 as isize),
            );
        }

        let host = install_host(hwnd, state);
        {
            let Ok(mut guard) = host.try_borrow_mut() else {
                return Err("host state is unexpectedly borrowed".to_string());
            };
            let state = &mut *guard;
            state.apply_visual_chrome();
            state.start_services();
        }

        if self_test {
            let report = {
                let Ok(mut guard) = host.try_borrow_mut() else {
                    return Err("host state is unexpectedly borrowed".to_string());
                };
                let state = &mut *guard;
                state.show_window(false);
                wnd_proc::paint(state);
                format!(
                    "SELF_TEST_OK|cold_start_ms=0|cards={}|tags={}|dpi_scale={:.2}|visible={}",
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
            if let Ok(mut guard) = host.try_borrow_mut() {
                guard.show_window(false);
            }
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

        let config = HostRuntimeConfig::new(root.clone(), root);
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
            let state = host.borrow();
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
            let expected_w = (CENTERED_DIP_W * state.dpi_scale).round() as i32;
            assert!(
                ((rect.right - rect.left) - expected_w).abs() <= 1,
                "window width {} must match centered width {expected_w}",
                rect.right - rect.left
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

        drop(host);
    }
}
