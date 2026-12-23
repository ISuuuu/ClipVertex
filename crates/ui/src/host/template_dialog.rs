//! Template input dialog (Wave 2-C).
//!
//! Audit items addressed here:
//!
//! - **M-01** the dialog state lives in an `Rc<RefCell<TemplateState>>` stored
//!   in `GWLP_USERDATA` and is only touched through `try_borrow_mut()`. The
//!   window-drag branch releases the borrow before calling
//!   `WM_NCLBUTTONDOWN`, so the nested move loop cannot alias the state;
//! - **R-10** `WM_CLOSE` (i.e. `Alt+F4`) and `WM_DESTROY` always terminate the
//!   local modal loop as a *cancel* instead of leaving the UI thread pumping
//!   forever;
//! - **R-13** the visible field limit (the frozen painter draws at most
//!   [`MAX_VISIBLE_FIELDS`]) is shared with the `Tab` order and the click hit
//!   test, so focus can never land on an invisible field.
//!
//! Painting is delegated to the frozen [`crate::views::template_paint`].

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Once;

use domain::macros::TemplateInputPrompt;
use domain::models::{BackdropMode, MonitorStrategy, ThemeKind};
use domain::theme::{get_spec, PaletteSpec};
use win::window_fx::{apply_window_backdrop, get_target_monitor_bounds};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U;
use windows::Win32::Graphics::Direct2D::{ID2D1HwndRenderTarget, ID2D1RenderTarget};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetFocus, VK_A, VK_BACK, VK_C, VK_CONTROL, VK_DELETE, VK_END,
    VK_ESCAPE, VK_HOME, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_TAB, VK_V, VK_X,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW,
    GetWindowLongPtrW, LoadCursorW, PostQuitMessage, RegisterClassW, SendMessageW,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage, CS_HREDRAW,
    CS_VREDRAW, GWLP_USERDATA, HTCAPTION, HWND_TOPMOST, IDC_ARROW, MSG, SWP_NOACTIVATE,
    SWP_NOZORDER, SW_SHOW, WM_CHAR, WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_IME_STARTCOMPOSITION,
    WM_KEYDOWN, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_NCDESTROY, WM_NCLBUTTONDOWN, WM_PAINT, WM_SIZE,
    WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::contracts::{RectF, TextBufferView};
use crate::gfx::{Canvas, GfxContext, ThumbCache};
use crate::host::types::TemplateDialogResult;
use crate::views::template_paint::paint_input_dialog;
use crate::views::text_input::position_ime_window;

static DIALOG_CLASS: Once = Once::new();
const DIALOG_CLASS_NAME: PCWSTR = w!("ClipVertexTemplateInputDialog");

/// Fields the frozen painter renders; focus order is restricted to these.
pub const MAX_VISIBLE_FIELDS: usize = 7;

const DIALOG_DIP_W: f32 = 380.0;
/// Title bar + button row; each visible field adds one label and one input row.
const DIALOG_CHROME_DIP_H: f32 = 108.0;
const FIELD_ROW_DIP_H: f32 = 58.0;

/// Number of fields rendered and reachable via click/Tab (`<= MAX_VISIBLE_FIELDS`).
pub fn visible_field_count(prompt_count: usize) -> usize {
    prompt_count.min(MAX_VISIBLE_FIELDS)
}

/// Dialog DIP dimensions `(width, height)` for `prompt_count` prompts.
pub fn dialog_dip_size(prompt_count: usize) -> (f32, f32) {
    let visible_fields = visible_field_count(prompt_count);
    (
        DIALOG_DIP_W,
        DIALOG_CHROME_DIP_H + visible_fields as f32 * FIELD_ROW_DIP_H,
    )
}

/// Computes the next focused field index within the visible field range.
pub fn next_focus_index(current: usize, prompt_count: usize, backwards: bool) -> usize {
    let visible = visible_field_count(prompt_count);
    if visible == 0 {
        return 0;
    }
    let cur = current.min(visible - 1);
    if backwards {
        (cur + visible - 1) % visible
    } else {
        (cur + 1) % visible
    }
}

/// Optional customization for [`show_input_dialog`].
#[derive(Debug, Clone, Default)]
pub struct InputDialogOptions {
    pub title: Option<String>,
    pub masked_fields: Vec<bool>,
}

/// Single-line editable text buffer (character-indexed cursor and selection).
#[derive(Debug, Clone, Default)]
struct TextBuffer {
    text: String,
    cursor: usize,
    selection: Option<(usize, usize)>,
}

impl TextBuffer {
    fn new(initial: &str) -> Self {
        Self {
            text: initial.to_string(),
            cursor: initial.chars().count(),
            selection: None,
        }
    }

    fn byte_index(&self, char_index: usize) -> usize {
        self.text
            .char_indices()
            .nth(char_index)
            .map(|(byte, _)| byte)
            .unwrap_or(self.text.len())
    }

    fn normalized_selection(&self) -> Option<(usize, usize)> {
        let (a, b) = self.selection?;
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        (hi > lo).then_some((lo, hi))
    }

    fn delete_selection(&mut self) -> bool {
        let Some((lo, hi)) = self.normalized_selection() else {
            self.selection = None;
            return false;
        };
        let start = self.byte_index(lo);
        let end = self.byte_index(hi);
        self.text.replace_range(start..end, "");
        self.cursor = lo;
        self.selection = None;
        true
    }

    fn select_all(&mut self) {
        let len = self.text.chars().count();
        self.cursor = len;
        self.selection = if len > 0 { Some((0, len)) } else { None };
    }

    fn selected_text(&self) -> Option<String> {
        let (lo, hi) = self.normalized_selection()?;
        let start = self.byte_index(lo);
        let end = self.byte_index(hi);
        Some(self.text[start..end].to_string())
    }

    fn insert_char(&mut self, ch: char) {
        if ch.is_control() {
            return;
        }
        self.delete_selection();
        let at = self.byte_index(self.cursor);
        self.text.insert(at, ch);
        self.cursor += 1;
    }

    fn insert_str(&mut self, value: &str) {
        self.delete_selection();
        let at = self.byte_index(self.cursor);
        self.text.insert_str(at, value);
        self.cursor += value.chars().count();
    }

    fn backspace(&mut self) {
        if self.delete_selection() {
            return;
        }
        if self.cursor == 0 {
            return;
        }
        let start = self.byte_index(self.cursor - 1);
        let end = self.byte_index(self.cursor);
        self.text.replace_range(start..end, "");
        self.cursor -= 1;
    }

    fn delete(&mut self) {
        if self.delete_selection() {
            return;
        }
        if self.cursor >= self.text.chars().count() {
            return;
        }
        let start = self.byte_index(self.cursor);
        let end = self.byte_index(self.cursor + 1);
        self.text.replace_range(start..end, "");
    }

    fn move_left(&mut self) {
        if let Some((lo, _)) = self.normalized_selection() {
            self.cursor = lo;
            self.selection = None;
            return;
        }
        self.selection = None;
        if self.cursor > 0 {
            self.cursor -= 1;
        }
    }

    fn move_right(&mut self) {
        if let Some((_, hi)) = self.normalized_selection() {
            self.cursor = hi;
            self.selection = None;
            return;
        }
        self.selection = None;
        if self.cursor < self.text.chars().count() {
            self.cursor += 1;
        }
    }

    fn move_home(&mut self) {
        self.selection = None;
        self.cursor = 0;
    }

    fn move_end(&mut self) {
        self.selection = None;
        self.cursor = self.text.chars().count();
    }

    fn view(&self) -> TextBufferView<'_> {
        TextBufferView {
            text: &self.text,
            cursor: self.cursor,
            selection: self.selection,
        }
    }
}

struct TemplateState {
    gfx: GfxContext,
    rt: Option<ID2D1HwndRenderTarget>,
    spec: PaletteSpec,
    lang: String,
    title_override: Option<String>,
    masked_fields: Vec<bool>,
    prompts: Vec<TemplateInputPrompt>,
    fields: Vec<TextBuffer>,
    focused_idx: usize,
    field_rects: Vec<RectF>,
    ok_rect: RectF,
    cancel_rect: RectF,
    header_rect: RectF,
    hover_pt: Option<(f32, f32)>,
    caret_anchor: (f32, f32),
    dpi_scale: f32,
    done: bool,
    confirmed: bool,
}

impl TemplateState {
    fn visible_fields(&self) -> usize {
        visible_field_count(self.prompts.len())
    }

    fn cycle_focus(&mut self, backwards: bool) {
        self.focused_idx = next_focus_index(self.focused_idx, self.prompts.len(), backwards);
    }

    fn field_at(&self, x: f32, y: f32) -> Option<usize> {
        (0..self.visible_fields()).find(|index| {
            self.field_rects
                .get(*index)
                .is_some_and(|rect| rect.contains(x, y))
        })
    }

    fn finish(&mut self, confirmed: bool) {
        self.confirmed = confirmed;
        self.done = true;
    }
}

fn build_dialog_result(
    confirmed: bool,
    prompts: &[TemplateInputPrompt],
    fields: &[TextBuffer],
) -> TemplateDialogResult {
    if !confirmed {
        return TemplateDialogResult::cancelled();
    }
    let values = prompts
        .iter()
        .zip(fields.iter())
        .map(|(prompt, field)| (prompt.key.clone(), field.text.clone()))
        .collect();
    TemplateDialogResult {
        confirmed: true,
        values,
    }
}

/// Shows the modal input dialog for `{{input:Field=Default}}` prompts.
pub fn show_template_dialog(
    prompts: &[TemplateInputPrompt],
    theme: ThemeKind,
    lang: &str,
) -> TemplateDialogResult {
    show_input_dialog(prompts, theme, lang, InputDialogOptions::default())
}

/// Shows a modal input dialog with an optional custom title and masked password fields.
pub fn show_input_dialog(
    prompts: &[TemplateInputPrompt],
    theme: ThemeKind,
    lang: &str,
    options: InputDialogOptions,
) -> TemplateDialogResult {
    if prompts.is_empty() {
        // Nothing to ask for: behave like the reference "accepted empty" path.
        return TemplateDialogResult {
            confirmed: true,
            values: HashMap::new(),
        };
    }
    show_dialog(prompts, theme, lang, options).unwrap_or_else(TemplateDialogResult::cancelled)
}

fn show_dialog(
    prompts: &[TemplateInputPrompt],
    theme: ThemeKind,
    lang: &str,
    options: InputDialogOptions,
) -> Option<TemplateDialogResult> {
    let gfx = GfxContext::new().ok()?;
    let spec = get_spec(theme.as_str());

    unsafe {
        let instance = GetModuleHandleW(None).ok()?;
        DIALOG_CLASS.call_once(|| {
            let class = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(dialog_wnd_proc),
                hInstance: instance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: DIALOG_CLASS_NAME,
                ..Default::default()
            };
            let _ = RegisterClassW(&class);
        });

        let bounds = get_target_monitor_bounds(MonitorStrategy::FollowCursor);
        let dpi_scale = (bounds.dpi_scale_x.max(1.0)) as f32;
        let (dip_w, dip_h) = dialog_dip_size(prompts.len());
        let px_w = (dip_w * dpi_scale).round() as i32;
        let px_h = (dip_h * dpi_scale).round() as i32;
        let window_x =
            bounds.work_rect.left + ((bounds.work_rect.right - bounds.work_rect.left) - px_w) / 2;
        let window_y =
            bounds.work_rect.top + ((bounds.work_rect.bottom - bounds.work_rect.top) - px_h) / 2;

        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            DIALOG_CLASS_NAME,
            w!("ClipVertex Template Input"),
            WS_POPUP,
            window_x,
            window_y,
            px_w,
            px_h,
            None,
            None,
            instance,
            None,
        )
        .ok()?;

        apply_window_backdrop(hwnd, BackdropMode::Default, !spec.is_light, true);
        let rt = gfx
            .create_hwnd_target(hwnd, px_w as u32, px_h as u32, 96.0 * dpi_scale)
            .ok();

        let fields: Vec<TextBuffer> = prompts
            .iter()
            .map(|prompt| TextBuffer::new(&prompt.default_value))
            .collect();

        let state = Rc::new(RefCell::new(TemplateState {
            gfx,
            rt,
            spec,
            lang: lang.to_string(),
            title_override: options.title,
            masked_fields: options.masked_fields,
            prompts: prompts.to_vec(),
            fields,
            focused_idx: 0,
            field_rects: vec![RectF::default(); prompts.len()],
            ok_rect: RectF::default(),
            cancel_rect: RectF::default(),
            header_rect: RectF::new(0.0, 0.0, dip_w, 40.0),
            hover_pt: None,
            caret_anchor: (24.0, 82.0),
            dpi_scale,
            done: false,
            confirmed: false,
        }));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Rc::into_raw(state.clone()) as isize);

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(hwnd);
        let _ = InvalidateRect(hwnd, None, false);

        // Local modal loop. `WM_QUIT` (`GetMessageW == 0`) is re-posted so
        // application shutdown is not swallowed by the modal pump.
        let mut message = MSG::default();
        loop {
            let finished = state.try_borrow().map(|st| st.done).unwrap_or(true);
            if finished {
                break;
            }
            let result = GetMessageW(&mut message, None, 0, 0);
            if result.0 == 0 {
                PostQuitMessage(message.wParam.0 as i32);
                break;
            }
            if result.0 < 0 {
                break;
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }

        let result = match state.try_borrow() {
            Ok(st) => build_dialog_result(st.confirmed, &st.prompts, &st.fields),
            Err(_) => TemplateDialogResult::cancelled(),
        };

        let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<TemplateState>;
        if !raw.is_null() {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Rc::from_raw(raw));
        }
        let _ = DestroyWindow(hwnd);
        Some(result)
    }
}

/// Clones the shared dialog state out of `GWLP_USERDATA`.
unsafe fn dialog_state(hwnd: HWND) -> Option<Rc<RefCell<TemplateState>>> {
    let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<TemplateState>;
    if raw.is_null() {
        return None;
    }
    let borrowed = Rc::from_raw(raw);
    let cloned = Rc::clone(&borrowed);
    std::mem::forget(borrowed);
    Some(cloned)
}

fn dip_point(lparam: LPARAM, dpi_scale: f32) -> (f32, f32) {
    let x = (lparam.0 & 0xFFFF) as i16 as f32 / dpi_scale;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / dpi_scale;
    (x, y)
}

/// What a left click resolved to, decided while holding the borrow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClickAction {
    None,
    Confirm,
    Cancel,
    Focus(usize),
    Drag,
}

unsafe extern "system" fn dialog_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            if let Some(state) = dialog_state(hwnd) {
                if let Ok(mut st) = state.try_borrow_mut() {
                    paint_dialog(hwnd, &mut st);
                }
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_SIZE => {
            if let Some(state) = dialog_state(hwnd) {
                if let Ok(st) = state.try_borrow() {
                    let mut rect = RECT::default();
                    if GetClientRect(hwnd, &mut rect).is_ok() {
                        if let Some(target) = st.rt.as_ref() {
                            let width = (rect.right - rect.left).max(1) as u32;
                            let height = (rect.bottom - rect.top).max(1) as u32;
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
            if let Some(state) = dialog_state(hwnd) {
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
            if let Some(state) = dialog_state(hwnd) {
                if let Ok(mut st) = state.try_borrow_mut() {
                    st.hover_pt = Some(dip_point(lparam, st.dpi_scale));
                }
            }
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let action = match dialog_state(hwnd) {
                Some(state) => match state.try_borrow() {
                    Ok(st) => {
                        let (px, py) = dip_point(lparam, st.dpi_scale);
                        if st.ok_rect.contains(px, py) {
                            ClickAction::Confirm
                        } else if st.cancel_rect.contains(px, py) {
                            ClickAction::Cancel
                        } else if let Some(index) = st.field_at(px, py) {
                            ClickAction::Focus(index)
                        } else if st.header_rect.contains(px, py) {
                            ClickAction::Drag
                        } else {
                            ClickAction::None
                        }
                    }
                    Err(_) => ClickAction::None,
                },
                None => ClickAction::None,
            };
            match action {
                ClickAction::Confirm | ClickAction::Cancel => {
                    let confirmed = matches!(action, ClickAction::Confirm);
                    if let Some(state) = dialog_state(hwnd) {
                        if let Ok(mut st) = state.try_borrow_mut() {
                            st.finish(confirmed);
                        }
                    }
                }
                ClickAction::Focus(index) => {
                    if let Some(state) = dialog_state(hwnd) {
                        if let Ok(mut st) = state.try_borrow_mut() {
                            st.focused_idx = index;
                        }
                    }
                    let _ = InvalidateRect(hwnd, None, false);
                }
                ClickAction::Drag => {
                    // Borrow released above: the system drag may re-enter freely.
                    let _ = ReleaseCapture();
                    let _ = SendMessageW(
                        hwnd,
                        WM_NCLBUTTONDOWN,
                        WPARAM(HTCAPTION as usize),
                        LPARAM(0),
                    );
                }
                ClickAction::None => {}
            }
            LRESULT(0)
        }
        WM_IME_STARTCOMPOSITION => {
            if let Some(state) = dialog_state(hwnd) {
                if let Ok(st) = state.try_borrow() {
                    position_ime_window(hwnd, st.caret_anchor.0, st.caret_anchor.1, st.dpi_scale);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_KEYDOWN => {
            let mut needs_paint = false;
            if let Some(state) = dialog_state(hwnd) {
                if let Ok(mut st) = state.try_borrow_mut() {
                    needs_paint = handle_key_down(&mut st, wparam);
                }
            }
            if needs_paint {
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_CHAR => {
            if let Some(state) = dialog_state(hwnd) {
                if let Ok(mut st) = state.try_borrow_mut() {
                    let focused = st.focused_idx;
                    if let Some(ch) = char::from_u32(wparam.0 as u32) {
                        if !ch.is_control() {
                            if let Some(field) = st.fields.get_mut(focused) {
                                field.insert_char(ch);
                            }
                        }
                    }
                }
            }
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_CLOSE => {
            // Alt+F4 / system close: cancel and leave the modal loop. The outer
            // function destroys the window once no borrow is outstanding.
            if let Some(state) = dialog_state(hwnd) {
                if let Ok(mut st) = state.try_borrow_mut() {
                    st.finish(false);
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            if let Some(state) = dialog_state(hwnd) {
                if let Ok(mut st) = state.try_borrow_mut() {
                    if !st.done {
                        st.finish(false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<TemplateState>;
            if !raw.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Rc::from_raw(raw));
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Applies one `WM_KEYDOWN`; returns whether the dialog needs a repaint.
fn handle_key_down(st: &mut TemplateState, wparam: WPARAM) -> bool {
    let vk = wparam.0 as u16;
    let ctrl = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
    let shift = unsafe { (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 };

    if vk == VK_ESCAPE.0 {
        st.finish(false);
        return false;
    }
    if vk == VK_RETURN.0 {
        st.finish(true);
        return false;
    }
    if vk == VK_TAB.0 {
        st.cycle_focus(shift);
        return true;
    }
    let focused = st.focused_idx;
    let is_masked = st.masked_fields.get(focused).copied().unwrap_or(false);
    if ctrl && vk == VK_A.0 {
        if let Some(field) = st.fields.get_mut(focused) {
            field.select_all();
        }
        return true;
    }
    if ctrl && vk == VK_C.0 {
        if !is_masked {
            if let Some(selected) = st.fields.get(focused).and_then(TextBuffer::selected_text) {
                let _ = win::clipboard::set_clipboard_text(&selected);
            }
        }
        return false;
    }
    if ctrl && vk == VK_X.0 {
        if !is_masked {
            if let Some(field) = st.fields.get_mut(focused) {
                if let Some(selected) = field.selected_text() {
                    let _ = win::clipboard::set_clipboard_text(&selected);
                    field.delete_selection();
                }
            }
            return true;
        }
        return false;
    }
    if ctrl && vk == VK_V.0 {
        if let Some(clip) = win::clipboard::get_clipboard_text() {
            let single = clip.replace(['\r', '\n'], " ");
            if let Some(field) = st.fields.get_mut(focused) {
                field.insert_str(&single);
            }
        }
        return true;
    }

    let Some(field) = st.fields.get_mut(focused) else {
        return false;
    };
    if vk == VK_BACK.0 {
        field.backspace();
    } else if vk == VK_DELETE.0 {
        field.delete();
    } else if vk == VK_LEFT.0 {
        field.move_left();
    } else if vk == VK_RIGHT.0 {
        field.move_right();
    } else if vk == VK_HOME.0 {
        field.move_home();
    } else if vk == VK_END.0 {
        field.move_end();
    }
    true
}

unsafe fn paint_dialog(hwnd: HWND, st: &mut TemplateState) {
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
    }
    let dip_w = px_w as f32 / st.dpi_scale;
    let dip_h = px_h as f32 / st.dpi_scale;

    let (layout, lost_device) = {
        let Some(target) = st.rt.as_ref() else {
            return;
        };
        target.BeginDraw();
        let layout = {
            let mut thumbs = ThumbCache::new();
            let base: &ID2D1RenderTarget = target;
            let canvas = Canvas::new(&st.gfx, base, &mut thumbs);
            let views: Vec<TextBufferView<'_>> = st.fields.iter().map(TextBuffer::view).collect();
            paint_input_dialog(
                &canvas,
                &st.spec,
                &st.lang,
                st.title_override.as_deref(),
                &st.masked_fields,
                &st.prompts,
                &views,
                st.focused_idx,
                st.hover_pt,
                dip_w,
                dip_h,
            )
        };
        (layout, target.EndDraw(None, None).is_err())
    };

    st.field_rects = layout.field_rects;
    st.cancel_rect = layout.cancel_rect;
    st.ok_rect = layout.ok_rect;
    st.caret_anchor = layout.caret_anchor;
    if lost_device {
        st.rt = None;
        let _ = InvalidateRect(hwnd, None, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_dialog_discards_default_values() {
        let prompts = vec![TemplateInputPrompt {
            key: "name".into(),
            label: "Name".into(),
            default_value: "Alice".into(),
        }];
        let fields = vec![TextBuffer::new("Bob")];

        let cancelled = build_dialog_result(false, &prompts, &fields);
        assert!(!cancelled.confirmed);
        assert!(cancelled.values.is_empty());

        let confirmed = build_dialog_result(true, &prompts, &fields);
        assert!(confirmed.confirmed);
        assert_eq!(
            confirmed.values.get("name").map(String::as_str),
            Some("Bob")
        );
    }

    #[test]
    fn wm_close_cancels_live_template_dialog_without_hanging() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        use win::com::ComGuard;
        use windows::Win32::Foundation::BOOL;
        use windows::Win32::System::Threading::GetCurrentThreadId;
        use windows::Win32::UI::WindowsAndMessaging::{EnumThreadWindows, PostMessageW};

        unsafe extern "system" fn close_thread_dialog(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let posted = &*(lparam.0 as *const AtomicBool);
            if PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)).is_ok() {
                posted.store(true, Ordering::Release);
                return BOOL(0);
            }
            BOOL(1)
        }

        let _com = ComGuard::sta();
        let tid = unsafe { GetCurrentThreadId() };
        let done = Arc::new(AtomicBool::new(false));
        let done_bg = Arc::clone(&done);

        let closer = std::thread::spawn(move || {
            let posted = AtomicBool::new(false);
            let deadline = Instant::now() + Duration::from_secs(3);
            while !done_bg.load(Ordering::Acquire) && Instant::now() < deadline {
                unsafe {
                    let _ = EnumThreadWindows(
                        tid,
                        Some(close_thread_dialog),
                        LPARAM(&posted as *const AtomicBool as isize),
                    );
                }
                if posted.load(Ordering::Acquire) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
        });

        let prompts = vec![TemplateInputPrompt {
            key: "token".into(),
            label: "Token".into(),
            default_value: "abc".into(),
        }];
        let result = show_template_dialog(&prompts, ThemeKind::Dark, "zh-CN");
        done.store(true, Ordering::Release);
        let _ = closer.join();

        assert!(!result.confirmed);
        assert!(result.values.is_empty());
    }
}
