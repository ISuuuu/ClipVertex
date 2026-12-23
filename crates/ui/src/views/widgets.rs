use chrono::Local;
use domain::card_meta::{
    analyze_card_meta, middle_truncate_filename, tokenize_code_preview, CodeTokenKind,
};
use domain::i18n::{tr, tr_fmt1};
use domain::models::CardDensity;
use domain::theme::{compute_alphas, get_spec, PaletteSpec, Rgba};

/// Returns `(text_lines, image_thumb_height_dip, max_file_items)` for the given density.
pub fn card_density_metrics(density: CardDensity) -> (usize, f32, usize) {
    match density {
        CardDensity::Compact => (1, 40.0, 2),
        CardDensity::Standard => (3, 64.0, 3),
        CardDensity::Comfortable => (5, 100.0, 4),
    }
}

use crate::contracts::{CardViewItem, FocusedField, TextBufferView, UiCommand};
use crate::gfx::{Canvas, FontRole, RectF, TextAlign};
use crate::views::icons::{draw_icon, IconKind};
use crate::views::ViewCtx;

pub struct ThemeRuntime {
    pub spec: PaletteSpec,
    pub canvas_bg: Rgba,
    pub header_bg: Rgba,
    pub card_bg: Rgba,
    pub card_hover: Rgba,
    pub card_selected: Rgba,
    pub border: Rgba,
    pub text_primary: Rgba,
    pub text_secondary: Rgba,
    pub accent: Rgba,
    pub accent_soft: Rgba,
    pub link: Rgba,
    pub warning: Rgba,
    pub warning_soft: Rgba,
    pub success: Rgba,
    pub success_soft: Rgba,
    pub danger: Rgba,
    pub danger_soft: Rgba,
    pub favorite: Rgba,
    pub favorite_soft: Rgba,
    pub code_bg: Rgba,
    pub input_bg: Rgba,
}

impl ThemeRuntime {
    pub fn from_parts(theme_mode: &str, backdrop_material: &str, window_opacity: f64) -> Self {
        let spec = get_spec(theme_mode);
        let alphas = compute_alphas(backdrop_material, window_opacity);
        let accent_soft = if spec.is_light {
            spec.accent.with_alpha(26)
        } else {
            spec.accent.with_alpha(40)
        };
        let border_a = if spec.is_light { 235 } else { 225 };
        let input_a = alphas.card_alpha.max(150);
        let hover_a = alphas.card_alpha.saturating_add(18);
        let card_selected = if spec.is_light {
            Rgba::new(0xF6, 0xF9, 0xFF, alphas.card_alpha.max(242))
        } else {
            Rgba::new(
                spec.surface.r.saturating_add(5),
                spec.surface.g.saturating_add(6),
                spec.surface.b.saturating_add(9),
                alphas.card_alpha.saturating_add(12),
            )
        };
        let soft_a = if spec.is_light { 24 } else { 32 };
        Self {
            spec,
            canvas_bg: spec.canvas.with_alpha(alphas.canvas_alpha),
            header_bg: spec.header.with_alpha(alphas.header_alpha),
            card_bg: spec.surface.with_alpha(alphas.card_alpha),
            card_hover: spec.surface_hover.with_alpha(hover_a),
            card_selected,
            border: spec.border.with_alpha(border_a),
            text_primary: spec.text_primary.with_alpha(255),
            text_secondary: spec.text_secondary.with_alpha(255),
            accent: spec.accent.with_alpha(255),
            accent_soft,
            link: spec.link.with_alpha(255),
            warning: spec.warning.with_alpha(255),
            warning_soft: spec.warning.with_alpha(soft_a),
            success: spec.success.with_alpha(255),
            success_soft: spec.success.with_alpha(soft_a),
            danger: spec.danger.with_alpha(255),
            danger_soft: spec.danger.with_alpha(if spec.is_light { 20 } else { 24 }),
            favorite: spec.favorite.with_alpha(255),
            favorite_soft: spec
                .favorite
                .with_alpha(if spec.is_light { 22 } else { 28 }),
            code_bg: spec.code_bg.with_alpha(alphas.card_alpha.max(185)),
            input_bg: spec.input_bg.with_alpha(input_a),
        }
    }

    pub fn from_model(model: &crate::contracts::UiRenderModel<'_>) -> Self {
        let s = model.settings;
        Self::from_parts(
            s.theme_mode.as_str(),
            s.backdrop_material.as_str(),
            s.window_opacity,
        )
    }

    pub fn from_state(st: &ViewCtx<'_, '_>) -> Self {
        Self::from_model(st.model)
    }
}

/// Shared unified Azure Fluent V layered glass clipboard brand logo mark (20x20 DIP).
pub fn draw_brand_logo(c: &Canvas<'_>, lx: f32, ly: f32) {
    let ls = 20.0;
    c.fill_rounded(
        RectF::new(lx, ly, ls, ls),
        5.5,
        Rgba::new(0x25, 0x63, 0xEB, 255),
    );
    c.stroke_rounded(
        RectF::new(lx + 0.5, ly + 0.5, ls - 1.0, ls - 1.0),
        5.0,
        0.9,
        Rgba::new(0x7D, 0xD3, 0xFC, 155),
    );
    c.fill_rounded(
        RectF::new(lx + 3.4, ly + 6.0, 8.2, 10.2),
        2.0,
        Rgba::new(255, 255, 255, 115),
    );
    c.fill_rounded(
        RectF::new(lx + 6.4, ly + 4.8, 9.6, 11.4),
        2.2,
        Rgba::new(255, 255, 255, 252),
    );
    c.fill_rounded(
        RectF::new(lx + 8.6, ly + 3.3, 5.2, 2.5),
        1.2,
        Rgba::new(0xBA, 0xE6, 0xFD, 255),
    );
    c.fill_circle(lx + 11.2, ly + 4.4, 0.75, Rgba::new(0x25, 0x63, 0xEB, 255));
    c.fill_polygon(
        &[
            (lx + 8.1, ly + 7.5),
            (lx + 9.75, ly + 7.5),
            (lx + 11.2, ly + 11.0),
            (lx + 11.2, ly + 13.6),
        ],
        Rgba::new(0x25, 0x63, 0xEB, 255),
    );
    c.fill_polygon(
        &[
            (lx + 14.3, ly + 7.5),
            (lx + 12.65, ly + 7.5),
            (lx + 11.2, ly + 11.0),
            (lx + 11.2, ly + 13.6),
        ],
        Rgba::new(0x06, 0xB6, 0xD4, 255),
    );
    c.draw_line(
        lx + 9.3,
        ly + 14.7,
        lx + 13.1,
        ly + 14.7,
        0.9,
        Rgba::new(0x93, 0xC5, 0xFD, 185),
    );
}

/// Splits a single-line URL into `(scheme, host, rest)` for hierarchical coloring.
pub fn split_url_parts(raw: &str) -> (&str, &str, &str) {
    let s = raw.trim();
    let lower = s.to_ascii_lowercase();
    let scheme_len = if lower.starts_with("https://") {
        8
    } else if lower.starts_with("http://") {
        7
    } else {
        return ("", s, "");
    };
    let scheme = &s[..scheme_len];
    let after = &s[scheme_len..];
    let path_idx = after.find(['/', '?', '#']).unwrap_or(after.len());
    (scheme, &after[..path_idx], &after[path_idx..])
}

pub fn format_relative_time(lang: &str, item: &CardViewItem) -> String {
    let dt = item.parsed_created_at();
    let secs = (Local::now() - dt).num_seconds().max(0);
    if secs < 60 {
        tr(lang, "TimeJustNow").to_string()
    } else if secs < 3600 {
        tr_fmt1(lang, "TimeMinsAgo", secs / 60)
    } else if secs < 86_400 {
        tr_fmt1(lang, "TimeHoursAgo", secs / 3600)
    } else {
        tr_fmt1(lang, "TimeDaysAgo", secs / 86_400)
    }
}

pub fn draw_window_chrome(
    c: &mut Canvas<'_>,
    st: &ViewCtx<'_, '_>,
    th: &ThemeRuntime,
    bounds: RectF,
    radius: f32,
) {
    let s = &st.settings;
    let is_custom = s.theme_mode.as_str().eq_ignore_ascii_case("Custom")
        && !s.custom_background_image_path.trim().is_empty();
    let op = domain::theme::normalize_window_opacity(s.window_opacity);
    let is_dwm_translucent = (s.backdrop_material.as_str().eq_ignore_ascii_case("Mica")
        || s.backdrop_material.as_str().eq_ignore_ascii_case("Acrylic"))
        && op >= 0.99;

    // Centered mode (radius > 0.5) uses true per-pixel alpha UpdateLayeredWindow -> clear to alpha=0
    // so all 4 outer R-corners are 100% transparent & razor-sharp anti-aliased on both Win10 & Win11!
    if radius > 0.5 || is_dwm_translucent {
        c.clear(Rgba::new(0, 0, 0, 0));
    } else {
        c.clear(th.spec.canvas.with_alpha(255));
    }

    if is_custom {
        if radius > 0.5 {
            c.fill_rounded(bounds, radius, th.spec.canvas.with_alpha(255));
        } else {
            c.fill_rect(bounds, th.spec.canvas.with_alpha(255));
        }
        c.push_clip(bounds);
        let _ = c.draw_image_cover(&s.custom_background_image_path, bounds, 1280);
        let ov_a = (s.background_overlay_opacity.clamp(0.15, 0.92) * 255.0).round() as u8;
        c.fill_rect(bounds, Rgba::new(0x10, 0x10, 0x14, ov_a));
        c.pop_clip();
    } else if radius > 0.5 {
        c.fill_rounded(bounds, radius, th.canvas_bg);
    } else {
        c.fill_rect(bounds, th.canvas_bg);
    }

    if radius <= 0.5 {
        c.stroke_rounded(bounds.inset(0.5), 0.0, 1.0, th.border);
    }
}

pub fn draw_icon_btn(
    c: &Canvas<'_>,
    st: &mut ViewCtx<'_, '_>,
    th: &ThemeRuntime,
    rect: RectF,
    icon: IconKind,
    active: bool,
    danger: bool,
    hovered: bool,
    action: UiCommand,
) {
    if active {
        c.fill_rounded(rect, 6.0, th.accent_soft);
    } else if hovered {
        let bg = if danger {
            th.danger_soft.with_alpha_override(42)
        } else {
            th.card_hover
        };
        c.fill_rounded(rect, 6.0, bg);
    }
    let col = if danger && hovered {
        th.danger
    } else if active {
        th.accent
    } else if hovered {
        th.text_primary
    } else {
        th.text_secondary
    };
    let ir = RectF::new(
        rect.x + (rect.w - 14.0) * 0.5,
        rect.y + (rect.h - 14.0) * 0.5,
        14.0,
        14.0,
    );
    draw_icon(c, icon, ir, col);
    st.push_hit(rect, action, true);
}

pub fn draw_update_blink_dot(c: &Canvas<'_>, cx: f32, cy: f32, blink_on: bool) {
    let fill = if blink_on {
        Rgba::new(0xEF, 0x44, 0x44, 255)
    } else {
        Rgba::new(0xEF, 0x44, 0x44, 95)
    };
    c.fill_circle(cx, cy, 3.2, fill);
    if blink_on {
        c.stroke_circle(cx, cy, 4.4, 1.0, Rgba::new(0xEF, 0x44, 0x44, 110));
    }
}

pub fn draw_pill_btn(
    c: &Canvas<'_>,
    st: &mut ViewCtx<'_, '_>,
    th: &ThemeRuntime,
    rect: RectF,
    label: &str,
    active: bool,
    primary_accent: bool,
    danger: bool,
    hovered: bool,
    action: UiCommand,
) {
    let (bg, border, fg) = if primary_accent {
        (
            if hovered {
                Rgba::new(
                    th.accent.r.saturating_add(14),
                    th.accent.g.saturating_add(14),
                    th.accent.b.saturating_add(14),
                    255,
                )
            } else {
                th.accent
            },
            th.accent,
            Rgba::new(255, 255, 255, 255),
        )
    } else if danger {
        (
            if hovered {
                th.danger.with_alpha_override(42)
            } else {
                th.danger_soft
            },
            th.danger.with_alpha_override(115),
            th.danger,
        )
    } else if active {
        (
            th.accent_soft,
            th.accent.with_alpha_override(120),
            th.accent,
        )
    } else if hovered {
        (th.card_hover, th.border, th.text_primary)
    } else {
        (th.card_bg, th.border, th.text_secondary)
    };
    c.fill_rounded(rect, 7.0, bg);
    c.stroke_rounded(rect.inset(0.5), 7.0, 1.0, border);
    c.draw_text(
        label,
        RectF::new(rect.x + 6.0, rect.y, (rect.w - 12.0).max(4.0), rect.h),
        if active || primary_accent {
            FontRole::Ui115Med
        } else {
            FontRole::Ui115
        },
        fg,
        TextAlign::Center,
        true,
    );
    st.push_hit(rect, action, true);
}

pub fn draw_segmented(
    c: &Canvas<'_>,
    st: &mut ViewCtx<'_, '_>,
    th: &ThemeRuntime,
    rect: RectF,
    items: &[(&str, bool, UiCommand)],
    hover_pt: Option<(f32, f32)>,
) {
    if items.is_empty() {
        return;
    }
    c.fill_rounded(rect, 7.0, th.input_bg);
    c.stroke_rounded(rect.inset(0.5), 7.0, 1.0, th.border);
    let pad = 2.0;
    let cell_w = (rect.w - pad * 2.0) / items.len() as f32;
    for (i, (label, active, action)) in items.iter().enumerate() {
        let cr = RectF::new(
            rect.x + pad + i as f32 * cell_w,
            rect.y + pad,
            cell_w,
            rect.h - pad * 2.0,
        );
        let hov = hover_pt.map(|(x, y)| cr.contains(x, y)).unwrap_or(false);
        if *active {
            if th.spec.is_light {
                c.fill_rounded(cr, 5.0, th.card_bg);
                c.stroke_rounded(cr.inset(0.5), 5.0, 1.0, th.accent.with_alpha_override(110));
            } else {
                c.fill_rounded(cr, 5.0, th.accent_soft);
                c.stroke_rounded(cr.inset(0.5), 5.0, 1.0, th.accent.with_alpha_override(125));
            }
        } else if hov {
            c.fill_rounded(cr, 5.0, th.card_hover);
        }
        c.draw_text(
            label,
            cr,
            if *active {
                FontRole::Ui115Med
            } else {
                FontRole::Ui115
            },
            if *active {
                if th.spec.is_light {
                    th.accent
                } else {
                    th.text_primary
                }
            } else if hov {
                th.text_primary
            } else {
                th.text_secondary
            },
            TextAlign::Center,
            true,
        );
        st.push_hit(cr, action.clone(), true);
    }
}

pub fn draw_toggle_row(
    c: &Canvas<'_>,
    st: &mut ViewCtx<'_, '_>,
    th: &ThemeRuntime,
    rect: RectF,
    label: &str,
    checked: bool,
    hover_pt: Option<(f32, f32)>,
    action: UiCommand,
) {
    let hov = hover_pt.map(|(x, y)| rect.contains(x, y)).unwrap_or(false);
    if hov {
        c.fill_rounded(rect, 6.0, th.card_hover);
    }
    c.draw_text(
        label,
        RectF::new(rect.x + 6.0, rect.y, (rect.w - 48.0).max(20.0), rect.h),
        FontRole::Ui115,
        th.text_primary,
        TextAlign::Left,
        true,
    );
    let sw_w = 32.0;
    let sw_h = 18.0;
    let sw = RectF::new(
        rect.x + rect.w - sw_w - 6.0,
        rect.y + (rect.h - sw_h) * 0.5,
        sw_w,
        sw_h,
    );
    let track_col = if checked {
        th.accent
    } else if th.spec.is_light {
        Rgba::new(0xCB, 0xCB, 0xD2, 255)
    } else {
        Rgba::new(0x34, 0x34, 0x3E, 255)
    };
    c.fill_rounded(sw, 9.0, track_col);
    let kx = if checked {
        sw.x + sw.w - 9.0
    } else {
        sw.x + 9.0
    };
    c.fill_circle(kx, sw.y + sw.h * 0.5, 6.5, Rgba::new(255, 255, 255, 255));
    st.push_hit(rect, action, true);
}

pub fn draw_slider_row(
    c: &Canvas<'_>,
    st: &mut ViewCtx<'_, '_>,
    th: &ThemeRuntime,
    rect: RectF,
    icon: Option<IconKind>,
    label: &str,
    value_text: &str,
    ratio: f32,
    action: UiCommand,
) -> RectF {
    let r = ratio.clamp(0.0, 1.0);
    let mut lx = rect.x + 4.0;
    if let Some(ic) = icon {
        draw_icon(
            c,
            ic,
            RectF::new(lx, rect.y + 3.0, 14.0, 14.0),
            th.text_secondary,
        );
        lx += 20.0;
    }
    c.draw_text(
        label,
        RectF::new(lx, rect.y, rect.w * 0.55, 20.0),
        FontRole::Ui115,
        th.text_primary,
        TextAlign::Left,
        true,
    );
    c.draw_text(
        value_text,
        RectF::new(rect.x + rect.w - 56.0, rect.y, 52.0, 20.0),
        FontRole::Mono10,
        th.text_secondary,
        TextAlign::Right,
        true,
    );

    let track_hit = RectF::new(rect.x + 4.0, rect.y + 20.0, rect.w - 8.0, 18.0);
    let ty = track_hit.y + track_hit.h * 0.5;
    let bar = RectF::new(track_hit.x, ty - 2.0, track_hit.w, 4.0);
    c.fill_rounded(bar, 2.0, th.border);
    let fill_w = (bar.w * r).max(4.0);
    c.fill_rounded(RectF::new(bar.x, bar.y, fill_w, bar.h), 2.0, th.accent);

    let tx = bar.x + bar.w * r;
    c.fill_circle(tx, ty, 6.0, Rgba::new(255, 255, 255, 255));
    c.stroke_circle(tx, ty, 6.0, 1.5, th.accent);
    st.push_hit(track_hit, action, true);
    track_hit
}

struct TextInputOpts<'a> {
    placeholder: &'a str,
    leading_icon: Option<IconKind>,
    multiline: bool,
    trailing_pad: f32,
}

pub fn draw_text_input(
    c: &Canvas<'_>,
    st: &mut ViewCtx<'_, '_>,
    th: &ThemeRuntime,
    rect: RectF,
    field: FocusedField,
    state: &TextBufferView<'_>,
    placeholder: &str,
    leading_icon: Option<IconKind>,
    multiline: bool,
) {
    draw_text_input_inner(
        c,
        st,
        th,
        rect,
        field,
        state,
        TextInputOpts {
            placeholder,
            leading_icon,
            multiline,
            trailing_pad: 10.0,
        },
    );
}

/// Search input with built-in clear button and trailing clearance so long
/// queries and the text caret never collide with the close icon.
pub fn draw_search_input(
    c: &Canvas<'_>,
    st: &mut ViewCtx<'_, '_>,
    th: &ThemeRuntime,
    rect: RectF,
    state: &TextBufferView<'_>,
    placeholder: &str,
    hover_pt: Option<(f32, f32)>,
) {
    let trailing_pad = if state.text.is_empty() { 10.0 } else { 28.0 };
    draw_text_input_inner(
        c,
        st,
        th,
        rect,
        FocusedField::Search,
        state,
        TextInputOpts {
            placeholder,
            leading_icon: Some(IconKind::Search),
            multiline: false,
            trailing_pad,
        },
    );
    if !state.text.is_empty() {
        let clr_r = RectF::new(rect.x + rect.w - 24.0, rect.y + 5.0, 20.0, 22.0);
        let h = hover_pt.map(|(x, y)| clr_r.contains(x, y)).unwrap_or(false);
        draw_icon_btn(
            c,
            st,
            th,
            clr_r,
            IconKind::Close,
            false,
            false,
            h,
            UiCommand::ClearSearch,
        );
    }
}

fn slice_chars(text: &str, start_char: usize, end_char: usize) -> &str {
    if start_char >= end_char || text.is_empty() {
        return "";
    }
    let start_byte = text
        .char_indices()
        .nth(start_char)
        .map(|(b, _)| b)
        .unwrap_or(text.len());
    let end_byte = text
        .char_indices()
        .nth(end_char)
        .map(|(b, _)| b)
        .unwrap_or(text.len());
    if start_byte >= end_byte {
        ""
    } else {
        &text[start_byte..end_byte]
    }
}

fn draw_text_input_inner(
    c: &Canvas<'_>,
    st: &mut ViewCtx<'_, '_>,
    th: &ThemeRuntime,
    rect: RectF,
    field: FocusedField,
    state: &TextBufferView<'_>,
    opts: TextInputOpts<'_>,
) {
    let TextInputOpts {
        placeholder,
        leading_icon,
        multiline,
        trailing_pad,
    } = opts;
    let focused = st.focused == field;
    c.fill_rounded(rect, 7.0, th.input_bg);
    c.stroke_rounded(
        rect.inset(0.5),
        7.0,
        1.0,
        if focused { th.accent } else { th.border },
    );

    let mut tx = rect.x + 10.0;
    if let Some(ic) = leading_icon {
        draw_icon(
            c,
            ic,
            RectF::new(rect.x + 9.0, rect.y + (rect.h - 14.0) * 0.5, 14.0, 14.0),
            if focused {
                th.accent
            } else {
                th.text_secondary
            },
        );
        tx += 20.0;
    }

    let text_rect = RectF::new(
        tx,
        if multiline { rect.y + 6.0 } else { rect.y },
        (rect.x + rect.w - tx - trailing_pad.max(10.0)).max(16.0),
        if multiline {
            (rect.h - 12.0).max(16.0)
        } else {
            rect.h
        },
    );

    let role = if multiline {
        FontRole::Ui12
    } else {
        FontRole::Ui115
    };
    if state.text.is_empty() {
        c.draw_text(
            placeholder,
            text_rect,
            role,
            th.text_secondary.with_alpha_override(165),
            TextAlign::Left,
            !multiline,
        );
    } else {
        if focused {
            if let Some((sel_s, sel_e)) = state.selection {
                if sel_s < sel_e {
                    let sel_bg = th.accent.with_alpha_override(85);
                    if !multiline {
                        let s_str = slice_chars(state.text, 0, sel_s);
                        let e_str = slice_chars(state.text, 0, sel_e);
                        let x1 = c.gfx.measure_text_width(s_str, role);
                        let x2 = c.gfx.measure_text_width(e_str, role);
                        let sx = (text_rect.x + x1).clamp(text_rect.x, text_rect.right());
                        let ex = (text_rect.x + x2).clamp(sx, text_rect.right());
                        if ex > sx {
                            let sy = rect.y + (rect.h - 16.0) * 0.5;
                            c.fill_rounded(RectF::new(sx, sy, ex - sx, 16.0), 3.0, sel_bg);
                        }
                    } else {
                        let mut char_pos = 0usize;
                        for (line_idx, line) in state.text.split('\n').enumerate() {
                            let line_len = line.chars().count();
                            let line_end = char_pos + line_len;
                            let ov_s = sel_s.max(char_pos);
                            let ov_e = sel_e.min(line_end);
                            if ov_s < ov_e {
                                let prefix = slice_chars(line, 0, ov_s - char_pos);
                                let upto = slice_chars(line, 0, ov_e - char_pos);
                                let x1 = c.gfx.measure_text_width(prefix, role);
                                let x2 = c.gfx.measure_text_width(upto, role);
                                let sx = (text_rect.x + x1).clamp(text_rect.x, text_rect.right());
                                let ex = (text_rect.x + x2).clamp(sx, text_rect.right());
                                let sy = text_rect.y + line_idx as f32 * 18.0;
                                if ex > sx && sy < text_rect.bottom() {
                                    let sh = 17.0_f32.min(text_rect.bottom() - sy).max(0.0);
                                    c.fill_rounded(RectF::new(sx, sy, ex - sx, sh), 3.0, sel_bg);
                                }
                            }
                            char_pos = line_end + 1;
                        }
                    }
                }
            }
        }
        c.draw_text(
            state.text,
            text_rect,
            role,
            th.text_primary,
            TextAlign::Left,
            !multiline,
        );
    }

    if focused {
        let prefix = state.prefix_up_to_cursor();
        let last_line = prefix.rsplit('\n').next().unwrap_or("");
        let line_idx = if multiline {
            prefix.matches('\n').count() as f32
        } else {
            0.0
        };
        let cx_off = c.gfx.measure_text_width(last_line, role);
        let cx = (text_rect.x + cx_off).min(text_rect.x + text_rect.w - 1.0);
        let cy1 = if multiline {
            (text_rect.y + line_idx * 18.0).min(text_rect.y + text_rect.h - 14.0)
        } else {
            rect.y + (rect.h - 15.0) * 0.5
        };
        c.draw_line(cx, cy1, cx, cy1 + 15.0, 1.3, th.accent);
        st.caret_anchor_dip = (cx, cy1 + 18.0);
    }

    st.push_hit(rect, UiCommand::FocusField(field), false);
}

pub fn draw_card(
    c: &mut Canvas<'_>,
    st: &mut ViewCtx<'_, '_>,
    th: &ThemeRuntime,
    rect: RectF,
    idx: usize,
    hover_pt: Option<(f32, f32)>,
    compact_grid: bool,
) {
    let item = match st.cards.get(idx) {
        Some(it) => it.clone(),
        None => return,
    };
    let lang = st.lang().to_string();
    let is_selected = st.selected_index == idx;
    let multi_pos = st.multi_select_position(item.id);
    let is_hovered = hover_pt.map(|(x, y)| rect.contains(x, y)).unwrap_or(false);
    if is_hovered {
        st.hovered_card_idx = Some(idx);
        st.hovered_card_rect = Some(rect);
    }

    let bg = if is_hovered {
        th.card_hover
    } else if is_selected && multi_pos.is_none() {
        th.card_selected
    } else {
        th.card_bg
    };
    let border = if multi_pos.is_some() {
        th.accent
    } else if is_selected {
        th.accent
            .with_alpha_override(if th.spec.is_light { 165 } else { 140 })
    } else if item.is_pinned {
        th.accent.with_alpha_override(95)
    } else {
        th.border
    };
    c.fill_rounded(rect, 10.0, bg);
    if multi_pos.is_some() {
        c.fill_rounded(rect, 10.0, th.accent_soft);
    }
    c.stroke_rounded(
        rect.inset(0.5),
        10.0,
        if multi_pos.is_some() {
            1.5
        } else if is_selected {
            1.15
        } else {
            1.0
        },
        border,
    );
    if is_selected && multi_pos.is_none() {
        c.fill_rounded(
            RectF::new(rect.x + 2.5, rect.y + 11.0, 3.0, (rect.h - 22.0).max(12.0)),
            1.5,
            th.accent,
        );
    }

    // Base card hit zone (added BEFORE top-right action buttons so buttons win hit-test)
    st.push_card_hit(rect, idx);

    // Smart metadata & sensitive detection
    let meta = analyze_card_meta(&item.content, item.is_image(), item.is_file());
    let sens = if !item.is_image() && !item.is_file() && st.settings.masks_sensitive() {
        item.sensitive.as_ref()
    } else {
        None
    };
    let is_masked = st.is_masked(&item);
    let in_queue = st.paste_queue.iter().any(|q| q.id == item.id);

    // Top metadata row (20px)
    let pad_x = 12.0;
    let top_y = rect.y + 8.0;
    let mut chip_x = rect.x + pad_x;

    let hover_btn_count = 5usize
        + if item.is_image() {
            2
        } else if meta.extracted_url.is_some() || sens.is_some() {
            1
        } else {
            0
        };
    let heart_btn_w = 21.0;
    let right_limit_x = if is_hovered {
        rect.x + rect.w - 8.0 - heart_btn_w - 2.0 - (hover_btn_count as f32) * 23.0 - 4.0
    } else if !item.full_source_icon_path.is_empty() && idx >= 9 {
        rect.x + rect.w - 64.0 - heart_btn_w - 4.0
    } else {
        rect.x + rect.w - 86.0 - heart_btn_w - 4.0
    };

    // Multi-select numbered badge or checkbox
    if let Some(order) = multi_pos {
        let bw = if order >= 10 { 22.0 } else { 17.0 };
        let br = RectF::new(chip_x, top_y + 0.5, bw, 17.0);
        c.fill_rounded(br, 4.5, th.accent);
        c.draw_text(
            &order.to_string(),
            br,
            FontRole::Mono10,
            Rgba::new(255, 255, 255, 255),
            TextAlign::Center,
            true,
        );
        st.push_hit(br, UiCommand::ToggleCardMultiSelect(idx), true);
        chip_x += bw + 5.0;
    } else if st.multi_select_mode {
        let cb_r = RectF::new(chip_x, top_y + 1.0, 15.0, 15.0);
        c.fill_rounded(cb_r, 4.0, th.input_bg);
        c.stroke_rounded(cb_r.inset(0.5), 4.0, 1.1, th.border);
        st.push_hit(cb_r, UiCommand::ToggleCardMultiSelect(idx), true);
        chip_x += 20.0;
    }

    // Source app icon anchored on the top-left so badges or hover buttons never push it out
    let mut drew_source_icon = false;
    if !item.full_source_icon_path.is_empty() && chip_x + 14.0 <= rect.x + rect.w - 10.0 {
        let icon_rect = RectF::new(chip_x, top_y + 2.0, 14.0, 14.0);
        if c.draw_app_icon(&item.full_source_icon_path, icon_rect) {
            chip_x += 18.0;
            drew_source_icon = true;
        }
    }

    // Pinned accent dot
    if item.is_pinned && chip_x + 7.0 <= right_limit_x {
        c.fill_circle(chip_x + 3.5, top_y + 9.0, 3.0, th.accent);
        chip_x += 11.0;
    }

    // Tag pill (shrinks with ellipsis instead of colliding with right-side controls)
    if item.has_custom_tag() {
        let avail_tag = (right_limit_x - chip_x).max(0.0);
        let desired_tw = (c
            .gfx
            .measure_text_width(&item.custom_tag, FontRole::Ui105Med)
            + 12.0)
            .min(90.0);
        let tw = desired_tw.min(avail_tag);
        if tw >= 24.0 {
            let tr_rect = RectF::new(chip_x, top_y, tw, 18.0);
            c.fill_rounded(tr_rect, 5.0, th.accent_soft);
            c.draw_text(
                &item.custom_tag,
                RectF::new(tr_rect.x + 5.0, tr_rect.y, tr_rect.w - 10.0, tr_rect.h),
                FontRole::Ui105Med,
                th.accent,
                TextAlign::Center,
                true,
            );
            chip_x += tw + 5.0;
        }
    }

    // OCR matched badge
    if item.is_ocr_keyword_matched {
        let badge = tr(&lang, "OcrMatchedBadge");
        let bw = (c.gfx.measure_text_width(badge, FontRole::Ui105Med) + 12.0).max(34.0);
        if chip_x + bw <= right_limit_x {
            let br = RectF::new(chip_x, top_y, bw, 18.0);
            c.fill_rounded(br, 5.0, th.success_soft);
            c.draw_text(
                badge,
                br,
                FontRole::Ui105Med,
                th.success,
                TextAlign::Center,
                true,
            );
            chip_x += bw + 5.0;
        }
    }

    // Sensitive badge
    if let Some(sk) = sens {
        let label = tr(&lang, &sk.badge_key);
        let avail_sens = (right_limit_x - chip_x).max(0.0);
        let desired_bw = (c.gfx.measure_text_width(label, FontRole::Ui105Med) + 12.0).min(72.0);
        let bw = desired_bw.min(avail_sens);
        if bw >= 28.0 {
            let br = RectF::new(chip_x, top_y, bw, 18.0);
            c.fill_rounded(br, 5.0, th.warning_soft);
            c.draw_text(
                label,
                br,
                FontRole::Ui105Med,
                th.warning,
                TextAlign::Center,
                true,
            );
            chip_x += bw + 5.0;
        }
    }

    // Queue badge
    if in_queue && chip_x + 20.0 <= right_limit_x {
        let br = RectF::new(chip_x, top_y, 20.0, 18.0);
        c.fill_rounded(br, 5.0, th.accent_soft);
        c.draw_text(
            "Q",
            br,
            FontRole::Ui105Med,
            th.accent,
            TextAlign::Center,
            true,
        );
        chip_x += 24.0;
    }

    // Source app quiet label when room permits
    if !item.source_app.is_empty() && !is_hovered {
        let avail = (right_limit_x - chip_x).max(0.0);
        let min_label_w = if drew_source_icon { 20.0 } else { 36.0 };
        if avail > min_label_w {
            c.draw_text(
                &item.source_app,
                RectF::new(chip_x, top_y, avail, 18.0),
                FontRole::Ui10,
                th.text_secondary.with_alpha_override(220),
                TextAlign::Left,
                true,
            );
        }
    }

    // Right side of top row: permanent favorite heart on far right + hover bar or timestamp + [1..9]
    let heart_r = RectF::new(
        rect.x + rect.w - 8.0 - heart_btn_w,
        top_y - 1.5,
        heart_btn_w,
        heart_btn_w,
    );
    let heart_h = hover_pt
        .map(|(x, y)| heart_r.contains(x, y))
        .unwrap_or(false);
    if item.is_favorite {
        c.fill_rounded(
            heart_r,
            6.0,
            th.favorite
                .with_alpha_override(if heart_h { 44 } else { 24 }),
        );
    } else if heart_h {
        c.fill_rounded(heart_r, 6.0, th.card_hover);
    }
    let heart_col = if item.is_favorite {
        th.favorite
    } else if heart_h {
        th.favorite.with_alpha_override(215)
    } else {
        th.text_secondary.with_alpha_override(145)
    };
    draw_icon(
        c,
        if item.is_favorite {
            IconKind::HeartFilled
        } else {
            IconKind::Heart
        },
        RectF::new(
            heart_r.x + (heart_r.w - 13.0) * 0.5,
            heart_r.y + (heart_r.h - 13.0) * 0.5,
            13.0,
            13.0,
        ),
        heart_col,
    );
    st.push_hit(heart_r, UiCommand::CardToggleFavorite(item.id), true);

    if is_hovered {
        let mut bx = heart_r.x - 2.0;
        let btn_s = 21.0;
        let by = top_y - 2.0;

        let mut push_btn = |c: &Canvas<'_>,
                            st: &mut ViewCtx<'_, '_>,
                            icon: IconKind,
                            active: bool,
                            danger: bool,
                            act: UiCommand| {
            bx -= btn_s;
            let r = RectF::new(bx, by, btn_s, btn_s);
            let h = hover_pt.map(|(x, y)| r.contains(x, y)).unwrap_or(false);
            draw_icon_btn(c, st, th, r, icon, active, danger, h, act);
            bx -= 2.0;
        };

        push_btn(
            c,
            st,
            IconKind::Trash,
            false,
            true,
            UiCommand::CardDelete(item.id),
        );
        push_btn(
            c,
            st,
            IconKind::More,
            false,
            false,
            UiCommand::CardContextMenu(item.id),
        );
        push_btn(
            c,
            st,
            IconKind::Tag,
            item.has_custom_tag(),
            false,
            UiCommand::CardAssignTagMenu(item.id),
        );
        push_btn(
            c,
            st,
            IconKind::Pin,
            item.is_pinned,
            false,
            UiCommand::CardTogglePin(item.id),
        );
        push_btn(
            c,
            st,
            IconKind::Copy,
            false,
            false,
            UiCommand::CardCopy(item.id),
        );

        if item.is_image() {
            push_btn(
                c,
                st,
                IconKind::PinScreen,
                false,
                false,
                UiCommand::CardPinScreen(item.id),
            );
            push_btn(
                c,
                st,
                IconKind::Ocr,
                item.has_ocr_text(),
                false,
                UiCommand::CardRequestOcr(item.id),
            );
        } else if meta.extracted_url.is_some() {
            push_btn(
                c,
                st,
                IconKind::Link,
                false,
                false,
                UiCommand::CardOpenUrl(item.id),
            );
        } else if sens.is_some() {
            push_btn(
                c,
                st,
                IconKind::Eye,
                !is_masked,
                false,
                UiCommand::CardToggleMask(item.id),
            );
        }
    } else {
        let mut rx = heart_r.x - 4.0;
        if idx < 9 {
            let bw = 17.0;
            let br = RectF::new(rx - bw, top_y + 0.5, bw, 17.0);
            c.fill_rounded(br, 4.5, th.input_bg);
            c.stroke_rounded(br.inset(0.5), 4.5, 1.0, th.border);
            c.draw_text(
                &(idx + 1).to_string(),
                br,
                FontRole::Mono10,
                th.text_secondary,
                TextAlign::Center,
                true,
            );
            rx -= bw + 6.0;
        }
        let rel = format_relative_time(&lang, &item);
        c.draw_text(
            &rel,
            RectF::new(rx - 68.0, top_y, 68.0, 18.0),
            FontRole::Ui10,
            th.text_secondary.with_alpha_override(205),
            TextAlign::Right,
            true,
        );
    }

    // Body region
    let note_text = item.note.trim();
    let body_h_full = (rect.h - 42.0).max(20.0);
    let (body_h, note_rect) = if !note_text.is_empty() && body_h_full >= 34.0 {
        let nh = 16.0;
        let bh = (body_h_full - nh - 2.0).max(20.0);
        (
            bh,
            Some(RectF::new(
                rect.x + pad_x,
                rect.y + 32.0 + bh + 2.0,
                rect.w - pad_x * 2.0,
                nh,
            )),
        )
    } else {
        (body_h_full, None)
    };
    let body = RectF::new(rect.x + pad_x, rect.y + 32.0, rect.w - pad_x * 2.0, body_h);
    let density = st.settings.card_density;
    let (_, density_img_h, density_file_limit) = card_density_metrics(density);

    if item.is_image() {
        let has_ocr = item.has_ocr_text();
        let max_img_h = if has_ocr {
            (body.h - 19.0).max(20.0)
        } else {
            body.h
        };
        let img_rect = match density {
            CardDensity::Standard => RectF::new(body.x, body.y, body.w, max_img_h),
            CardDensity::Compact | CardDensity::Comfortable => {
                RectF::new(body.x, body.y, body.w, max_img_h.min(density_img_h))
            }
        };
        c.fill_rounded(img_rect, 7.0, th.input_bg);
        let ok = c.draw_image_fit(&item.full_image_path, img_rect.inset(2.0), 420);
        c.stroke_rounded(
            img_rect.inset(0.5),
            7.0,
            1.0,
            th.border.with_alpha_override(130),
        );
        if !ok {
            c.draw_text(
                &item.summary,
                img_rect,
                FontRole::Ui115,
                th.text_secondary,
                TextAlign::Center,
                true,
            );
        }
        if has_ocr {
            let ocr_y = img_rect.y + img_rect.h + 3.0;
            let ocr_h = (body.bottom() - ocr_y).clamp(0.0, 16.0);
            if ocr_h >= 10.0 {
                let ocr_line = item.ocr_text.replace(['\r', '\n'], " ");
                c.draw_text(
                    &ocr_line,
                    RectF::new(body.x, ocr_y, body.w, ocr_h),
                    FontRole::Ui10,
                    th.text_secondary,
                    TextAlign::Left,
                    true,
                );
            }
        }
    } else if let Some(swatch) = meta.color_swatch {
        let sw_s = if compact_grid { 44.0 } else { 40.0 };
        let sw_y = body.y + ((body.h - sw_s) * 0.5).max(0.0);
        let sw = RectF::new(body.x, sw_y, sw_s, sw_s);
        c.fill_rounded(sw, 9.0, swatch);
        c.stroke_rounded(sw.inset(0.5), 9.0, 1.0, th.border);
        c.stroke_rounded(
            sw.inset(1.5),
            8.0,
            1.0,
            Rgba::new(255, 255, 255, if th.spec.is_light { 70 } else { 42 }),
        );
        let info_x = sw.x + sw.w + 12.0;
        let info_w = (body.right() - info_x).max(24.0);
        let info_y = sw_y + ((sw_s - 38.0) * 0.5).max(0.0);
        c.draw_text(
            item.content.trim(),
            RectF::new(info_x, info_y, info_w, 21.0),
            FontRole::Mono13Semi,
            th.text_primary,
            TextAlign::Left,
            true,
        );
        c.draw_text(
            &format!("RGB({}, {}, {})", swatch.r, swatch.g, swatch.b),
            RectF::new(info_x, info_y + 21.0, info_w, 17.0),
            FontRole::Mono10,
            th.text_secondary,
            TextAlign::Left,
            true,
        );
    } else if is_masked {
        let masked = &sens.as_ref().unwrap().masked_text;
        let box_h = if compact_grid {
            body.h.min(36.0)
        } else {
            body.h.min(34.0)
        };
        let box_y = body.y + ((body.h - box_h) * 0.5).max(0.0);
        let pill_r = RectF::new(body.x, box_y, body.w, box_h);
        c.fill_rounded(pill_r, 7.0, th.warning_soft);
        c.stroke_rounded(
            pill_r.inset(0.5),
            7.0,
            1.0,
            th.warning
                .with_alpha_override(if th.spec.is_light { 95 } else { 85 }),
        );
        c.draw_text(
            masked,
            pill_r.inset(8.0),
            FontRole::Mono11,
            th.text_primary,
            TextAlign::Left,
            true,
        );
    } else if item.is_code() || meta.is_json {
        c.fill_rounded(body, 7.0, th.code_bg);
        c.stroke_rounded(
            body.inset(0.5),
            7.0,
            1.0,
            th.border.with_alpha_override(125),
        );
        let tokens = tokenize_code_preview(&item.content);
        let mut runs: Vec<(&str, Rgba)> = Vec::with_capacity(tokens.len());
        for tk in &tokens {
            let col = match tk.kind {
                CodeTokenKind::Key => th.spec.code_key.with_alpha(255),
                CodeTokenKind::Colon | CodeTokenKind::Brace => th.spec.code_brace.with_alpha(255),
                CodeTokenKind::StringLit => th.spec.code_str.with_alpha(255),
                CodeTokenKind::NumberOrKeyword => th.spec.code_num.with_alpha(255),
                CodeTokenKind::Plain => th.spec.code_text.with_alpha(255),
            };
            runs.push((tk.text.as_str(), col));
        }
        c.draw_colored_runs(&runs, body.inset(7.0), FontRole::Mono11);
    } else if let Some(ref url) = meta.extracted_url {
        let box_h = if compact_grid {
            body.h.min(42.0)
        } else {
            body.h.min(34.0)
        };
        let box_y = body.y + ((body.h - box_h) * 0.5).max(0.0);
        let url_box = RectF::new(body.x, box_y, body.w, box_h);
        c.fill_rounded(url_box, 7.0, th.input_bg);
        c.stroke_rounded(
            url_box.inset(0.5),
            7.0,
            1.0,
            th.border.with_alpha_override(140),
        );
        draw_icon(
            c,
            IconKind::Link,
            RectF::new(
                url_box.x + 9.0,
                url_box.y + (url_box.h - 13.0) * 0.5,
                13.0,
                13.0,
            ),
            th.link,
        );
        let (scheme, host, rest) = split_url_parts(url);
        let mut runs: Vec<(&str, Rgba)> = Vec::with_capacity(3);
        if !scheme.is_empty() {
            runs.push((scheme, th.text_secondary));
        }
        if !host.is_empty() {
            runs.push((host, th.link));
        }
        if !rest.is_empty() {
            runs.push((rest, th.text_primary.with_alpha_override(220)));
        }
        let text_r = RectF::new(
            url_box.x + 28.0,
            url_box.y + ((url_box.h - 17.0) * 0.5).max(0.0),
            (url_box.w - 36.0).max(20.0),
            18.0,
        );
        c.draw_colored_runs(&runs, text_r, FontRole::Mono11);
    } else if item.is_file() {
        let files: Vec<&str> = item
            .content
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        let fallback = [item.summary.as_str()];
        let iter_files: &[&str] = if files.is_empty() { &fallback } else { &files };
        let use_multi_rows = files.len() > 1 || density != CardDensity::Standard;
        if use_multi_rows {
            let line_h = 16.0;
            let shown = iter_files.len().min(density_file_limit);
            let total_h = shown as f32 * line_h;
            let mut fy = body.y + ((body.h - total_h) * 0.5).max(0.0);
            for (idx, raw_path) in iter_files.iter().take(density_file_limit).enumerate() {
                if fy + line_h > body.bottom() + 2.0 {
                    break;
                }
                let row_missing = item.missing_files.get(idx).copied().unwrap_or(false);
                let row_icon_path = item
                    .file_icon_paths
                    .get(idx)
                    .map(String::as_str)
                    .unwrap_or("");
                let row_icon_col = if row_missing {
                    th.text_secondary.with_alpha_override(170)
                } else {
                    th.accent
                };
                let row_name_col = if row_missing {
                    th.text_secondary
                } else {
                    th.text_primary
                };
                let p = std::path::Path::new(raw_path);
                let name = p.file_name().and_then(|n| n.to_str()).unwrap_or(raw_path);
                let display_name = middle_truncate_filename(name, 34);
                let icon_rect = RectF::new(body.x, fy + 2.0, 12.0, 12.0);
                if row_icon_path.is_empty() || !c.draw_image_fit(row_icon_path, icon_rect, 32) {
                    draw_icon(c, IconKind::File, icon_rect, row_icon_col);
                }
                let name_rect = RectF::new(body.x + 17.0, fy, (body.w - 17.0).max(20.0), line_h);
                c.draw_text(
                    &display_name,
                    name_rect,
                    FontRole::Ui105,
                    row_name_col,
                    TextAlign::Left,
                    true,
                );
                if row_missing {
                    let text_w = c
                        .gfx
                        .measure_text_width(&display_name, FontRole::Ui105)
                        .min(name_rect.w);
                    let strike_y = name_rect.y + name_rect.h * 0.52;
                    c.draw_line(
                        name_rect.x,
                        strike_y,
                        name_rect.x + text_w,
                        strike_y,
                        1.0,
                        th.text_secondary.with_alpha_override(200),
                    );
                }
                fy += line_h;
            }
        } else {
            let first = iter_files[0];
            let row_missing = item.missing_files.first().copied().unwrap_or(false);
            let row_icon_path = item
                .file_icon_paths
                .first()
                .map(String::as_str)
                .unwrap_or("");
            let row_icon_col = if row_missing {
                th.text_secondary.with_alpha_override(170)
            } else {
                th.accent
            };
            let row_name_col = if row_missing {
                th.text_secondary
            } else {
                th.text_primary
            };
            let first_path = std::path::Path::new(first);
            let file_name = first_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(first);
            let display_name = middle_truncate_filename(file_name, 34);
            let sub_text = if row_missing {
                tr(&lang, "FileMissingLabel").to_string()
            } else {
                first_path
                    .parent()
                    .and_then(|p| p.to_str())
                    .unwrap_or("")
                    .to_string()
            };
            let row_h = if sub_text.is_empty() { 20.0 } else { 36.0 };
            let fy = body.y + ((body.h - row_h) * 0.5).max(0.0);
            let name_rect = RectF::new(body.x + 20.0, fy, (body.w - 20.0).max(20.0), 19.0);
            let icon_rect = RectF::new(body.x, fy + 3.0, 14.0, 14.0);
            if row_icon_path.is_empty() || !c.draw_image_fit(row_icon_path, icon_rect, 32) {
                draw_icon(c, IconKind::File, icon_rect, row_icon_col);
            }
            c.draw_text(
                &display_name,
                name_rect,
                FontRole::Ui12Med,
                row_name_col,
                TextAlign::Left,
                true,
            );
            if row_missing {
                let text_w = c
                    .gfx
                    .measure_text_width(&display_name, FontRole::Ui12Med)
                    .min(name_rect.w);
                let strike_y = name_rect.y + name_rect.h * 0.52;
                c.draw_line(
                    name_rect.x,
                    strike_y,
                    name_rect.x + text_w,
                    strike_y,
                    1.0,
                    th.text_secondary.with_alpha_override(200),
                );
            }
            if !sub_text.is_empty() {
                c.draw_text(
                    &sub_text,
                    RectF::new(body.x + 20.0, fy + 19.0, (body.w - 20.0).max(20.0), 16.0),
                    FontRole::Ui10,
                    th.text_secondary,
                    TextAlign::Left,
                    true,
                );
            }
        }
    } else {
        match density {
            CardDensity::Compact => {
                let first_line = item.content.lines().next().unwrap_or("");
                let snippet: String = if first_line.chars().count() > 120 {
                    let mut s: String = first_line.chars().take(120).collect();
                    s.push_str("...");
                    s
                } else {
                    first_line.to_string()
                };
                c.draw_text(
                    &snippet,
                    RectF::new(body.x, body.y, body.w, body.h.min(20.0)),
                    FontRole::Ui12,
                    th.text_primary,
                    TextAlign::Left,
                    true,
                );
            }
            CardDensity::Standard => {
                let preview = item.content.as_str();
                let snippet: String = if preview.chars().count() > 260 {
                    let mut s: String = preview.chars().take(260).collect();
                    s.push_str("...");
                    s
                } else {
                    preview.to_string()
                };
                c.draw_text(
                    &snippet,
                    body,
                    FontRole::Ui12,
                    th.text_primary,
                    TextAlign::Left,
                    false,
                );
            }
            CardDensity::Comfortable => {
                let preview = item.content.as_str();
                let snippet: String = if preview.chars().count() > 520 {
                    let mut s: String = preview.chars().take(520).collect();
                    s.push_str("...");
                    s
                } else {
                    preview.to_string()
                };
                c.draw_text(
                    &snippet,
                    body,
                    FontRole::Ui12,
                    th.text_primary,
                    TextAlign::Left,
                    false,
                );
            }
        }
    }

    if let Some(nr) = note_rect {
        let one_line = note_text.replace(['\r', '\n'], " ");
        c.fill_rounded(nr, 4.0, th.accent_soft);
        c.draw_text(
            &one_line,
            RectF::new(nr.x + 6.0, nr.y, (nr.w - 12.0).max(16.0), nr.h),
            FontRole::Ui10,
            th.accent,
            TextAlign::Left,
            true,
        );
    }
}

pub fn multi_select_bar_height(width: f32) -> f32 {
    if width >= 480.0 {
        34.0
    } else {
        62.0
    }
}

fn multi_sep_label<'a>(lang: &str, sep: &str) -> &'a str {
    match sep {
        " " => tr(lang, "MultiSepSpace"),
        ", " => tr(lang, "MultiSepComma"),
        _ => tr(lang, "MultiSepNewline"),
    }
}

pub fn draw_external_batch_bar(
    c: &Canvas<'_>,
    st: &mut ViewCtx<'_, '_>,
    th: &ThemeRuntime,
    rect: RectF,
    hover_pt: Option<(f32, f32)>,
) {
    let lang = st.lang().to_string();
    let count = st.external_batch_items.len();
    let emerald = th.success;
    c.fill_rounded(rect, 8.0, th.success_soft);
    c.stroke_rounded(rect.inset(0.5), 8.0, 1.0, emerald.with_alpha_override(125));

    // Active green pulse dot + count title
    c.fill_circle(rect.x + 12.0, rect.y + rect.h * 0.5, 4.0, emerald);
    let title = tr_fmt1(&lang, "ExtBatchTitle", count);
    let btns_w = if rect.w >= 480.0 { 200.0 } else { 148.0 };
    c.draw_text(
        &title,
        RectF::new(
            rect.x + 22.0,
            rect.y,
            (rect.w - btns_w - 28.0).max(40.0),
            rect.h,
        ),
        FontRole::Ui115Med,
        emerald,
        TextAlign::Left,
        true,
    );

    let bh = 22.0;
    let by = rect.y + (rect.h - bh) * 0.5;
    let gap = 4.0;
    let stop_w = if rect.w >= 480.0 { 54.0 } else { 44.0 };
    let queue_w = if rect.w >= 480.0 { 56.0 } else { 44.0 };
    let copy_w = if rect.w >= 480.0 { 74.0 } else { 48.0 };

    let stop_r = RectF::new(rect.x + rect.w - 6.0 - stop_w, by, stop_w, bh);
    let queue_r = RectF::new(stop_r.x - gap - queue_w, by, queue_w, bh);
    let copy_r = RectF::new(queue_r.x - gap - copy_w, by, copy_w, bh);

    draw_pill_btn(
        c,
        st,
        th,
        copy_r,
        if rect.w >= 480.0 {
            tr(&lang, "MultiCopyMerged")
        } else {
            tr(&lang, "MenuCopy")
        },
        false,
        count > 0,
        false,
        hover_pt
            .map(|(x, y)| copy_r.contains(x, y))
            .unwrap_or(false),
        UiCommand::ExternalBatchCopyMerged,
    );
    draw_pill_btn(
        c,
        st,
        th,
        queue_r,
        tr(&lang, "MultiQueueBtn"),
        false,
        false,
        false,
        hover_pt
            .map(|(x, y)| queue_r.contains(x, y))
            .unwrap_or(false),
        UiCommand::ExternalBatchQueue,
    );
    draw_pill_btn(
        c,
        st,
        th,
        stop_r,
        tr(&lang, "ExtBatchStopBtn"),
        false,
        false,
        false,
        hover_pt
            .map(|(x, y)| stop_r.contains(x, y))
            .unwrap_or(false),
        UiCommand::ExternalBatchStop,
    );
}

pub fn draw_multi_select_bar(
    c: &Canvas<'_>,
    st: &mut ViewCtx<'_, '_>,
    th: &ThemeRuntime,
    rect: RectF,
    hover_pt: Option<(f32, f32)>,
) {
    let lang = st.lang().to_string();
    let count = st.selected_card_ids.len();
    let sep_lbl = multi_sep_label(&lang, &st.settings.multi_copy_separator);
    let count_lbl = tr_fmt1(&lang, "MultiSelectedCount", count);

    c.fill_rounded(rect, 8.0, th.accent_soft);
    c.stroke_rounded(
        rect.inset(0.5),
        8.0,
        1.0,
        th.accent.with_alpha_override(105),
    );

    if rect.w >= 480.0 {
        // Wide single-row layout (Centered mode)
        let bh = 22.0;
        let by = rect.y + (rect.h - bh) * 0.5;
        c.draw_text(
            &count_lbl,
            RectF::new(rect.x + 10.0, rect.y, 108.0, rect.h),
            FontRole::Ui115Med,
            th.accent,
            TextAlign::Left,
            true,
        );
        let sep_r = RectF::new(rect.x + 114.0, by, 54.0, bh);
        draw_pill_btn(
            c,
            st,
            th,
            sep_r,
            sep_lbl,
            false,
            false,
            false,
            hover_pt.map(|(x, y)| sep_r.contains(x, y)).unwrap_or(false),
            UiCommand::CycleMultiCopySeparator,
        );

        let gap = 5.0;
        let cls_r = RectF::new(rect.x + rect.w - 6.0 - 22.0, by, 22.0, bh);
        let del_r = RectF::new(cls_r.x - gap - 50.0, by, 50.0, bh);
        let q_r = RectF::new(del_r.x - gap - 54.0, by, 54.0, bh);
        let paste_r = RectF::new(q_r.x - gap - 78.0, by, 78.0, bh);
        let copy_r = RectF::new(paste_r.x - gap - 78.0, by, 78.0, bh);

        draw_pill_btn(
            c,
            st,
            th,
            copy_r,
            tr(&lang, "MultiCopyMerged"),
            false,
            count > 0,
            false,
            hover_pt
                .map(|(x, y)| copy_r.contains(x, y))
                .unwrap_or(false),
            UiCommand::MultiCopyMerged,
        );
        draw_pill_btn(
            c,
            st,
            th,
            paste_r,
            tr(&lang, "MultiPasteMerged"),
            false,
            false,
            false,
            hover_pt
                .map(|(x, y)| paste_r.contains(x, y))
                .unwrap_or(false),
            UiCommand::MultiPasteMerged,
        );
        draw_pill_btn(
            c,
            st,
            th,
            q_r,
            tr(&lang, "MultiQueueBtn"),
            false,
            false,
            false,
            hover_pt.map(|(x, y)| q_r.contains(x, y)).unwrap_or(false),
            UiCommand::MultiAddToQueue,
        );
        draw_pill_btn(
            c,
            st,
            th,
            del_r,
            tr(&lang, "MultiDeleteBtn"),
            false,
            false,
            true,
            hover_pt.map(|(x, y)| del_r.contains(x, y)).unwrap_or(false),
            UiCommand::MultiDeleteSelected,
        );
        draw_icon_btn(
            c,
            st,
            th,
            cls_r,
            IconKind::Close,
            false,
            false,
            hover_pt.map(|(x, y)| cls_r.contains(x, y)).unwrap_or(false),
            UiCommand::ClearMultiSelect,
        );
    } else {
        // Compact 2-row layout (Sidebar mode, ~316px wide, zero clipping)
        let row1_y = rect.y + 5.0;
        let row1_h = 22.0;
        c.draw_text(
            &count_lbl,
            RectF::new(rect.x + 10.0, row1_y, rect.w - 102.0, row1_h),
            FontRole::Ui115Med,
            th.accent,
            TextAlign::Left,
            true,
        );
        let cls_r = RectF::new(rect.x + rect.w - 6.0 - 22.0, row1_y, 22.0, row1_h);
        let sep_r = RectF::new(cls_r.x - 5.0 - 52.0, row1_y, 52.0, row1_h);
        draw_pill_btn(
            c,
            st,
            th,
            sep_r,
            sep_lbl,
            false,
            false,
            false,
            hover_pt.map(|(x, y)| sep_r.contains(x, y)).unwrap_or(false),
            UiCommand::CycleMultiCopySeparator,
        );
        draw_icon_btn(
            c,
            st,
            th,
            cls_r,
            IconKind::Close,
            false,
            false,
            hover_pt.map(|(x, y)| cls_r.contains(x, y)).unwrap_or(false),
            UiCommand::ClearMultiSelect,
        );

        // Row 2: 4 proportional action buttons
        let row2_y = rect.y + 32.0;
        let row2_h = 24.0;
        let pad = 6.0;
        let gap = 5.0;
        let iw = (rect.w - pad * 2.0 - gap * 3.0).max(120.0);
        let w_copy = (iw * 0.30).round();
        let w_paste = (iw * 0.30).round();
        let w_queue = (iw * 0.20).round();
        let w_del = (iw - w_copy - w_paste - w_queue).max(36.0);

        let r_copy = RectF::new(rect.x + pad, row2_y, w_copy, row2_h);
        let r_paste = RectF::new(r_copy.x + w_copy + gap, row2_y, w_paste, row2_h);
        let r_queue = RectF::new(r_paste.x + w_paste + gap, row2_y, w_queue, row2_h);
        let r_del = RectF::new(r_queue.x + w_queue + gap, row2_y, w_del, row2_h);

        draw_pill_btn(
            c,
            st,
            th,
            r_copy,
            tr(&lang, "MultiCopyMerged"),
            false,
            count > 0,
            false,
            hover_pt
                .map(|(x, y)| r_copy.contains(x, y))
                .unwrap_or(false),
            UiCommand::MultiCopyMerged,
        );
        draw_pill_btn(
            c,
            st,
            th,
            r_paste,
            tr(&lang, "MultiPasteMerged"),
            false,
            false,
            false,
            hover_pt
                .map(|(x, y)| r_paste.contains(x, y))
                .unwrap_or(false),
            UiCommand::MultiPasteMerged,
        );
        draw_pill_btn(
            c,
            st,
            th,
            r_queue,
            tr(&lang, "MultiQueueBtn"),
            false,
            false,
            false,
            hover_pt
                .map(|(x, y)| r_queue.contains(x, y))
                .unwrap_or(false),
            UiCommand::MultiAddToQueue,
        );
        draw_pill_btn(
            c,
            st,
            th,
            r_del,
            tr(&lang, "MultiDeleteBtn"),
            false,
            false,
            true,
            hover_pt.map(|(x, y)| r_del.contains(x, y)).unwrap_or(false),
            UiCommand::MultiDeleteSelected,
        );
    }
}

pub fn draw_scrollbar(
    c: &Canvas<'_>,
    th: &ThemeRuntime,
    track: RectF,
    scroll_y: f32,
    max_scroll: f32,
) {
    if max_scroll <= 1.0 || track.h < 24.0 {
        return;
    }
    let total_h = track.h + max_scroll;
    let thumb_h = ((track.h / total_h) * track.h).clamp(24.0, track.h * 0.75);
    let ratio = (scroll_y / max_scroll).clamp(0.0, 1.0);
    let ty = track.y + (track.h - thumb_h) * ratio;
    c.fill_rounded(
        RectF::new(track.x + track.w - 4.5, ty, 3.0, thumb_h),
        1.5,
        th.text_secondary.with_alpha_override(95),
    );
}

pub fn draw_toast(c: &Canvas<'_>, st: &mut ViewCtx<'_, '_>, th: &ThemeRuntime, bounds: RectF) {
    let Some(msg) = st.toast_message().map(|s| s.to_string()) else {
        return;
    };
    let tw =
        (c.gfx.measure_text_width(&msg, FontRole::Ui115Med) + 28.0).clamp(80.0, bounds.w - 40.0);
    let th_h = 28.0;
    let r = RectF::new(
        bounds.x + (bounds.w - tw) * 0.5,
        bounds.y + bounds.h - 42.0 - th_h,
        tw,
        th_h,
    );
    let bg = if th.spec.is_light {
        Rgba::new(0x1D, 0x1D, 0x1F, 236)
    } else {
        Rgba::new(0xF4, 0xF4, 0xF5, 240)
    };
    let fg = if th.spec.is_light {
        Rgba::new(255, 255, 255, 255)
    } else {
        Rgba::new(0x11, 0x11, 0x14, 255)
    };
    c.fill_rounded(r, 14.0, bg);
    c.draw_text(&msg, r, FontRole::Ui115Med, fg, TextAlign::Center, true);
}

pub trait RgbaAlphaExt {
    fn with_alpha_override(self, a: u8) -> Rgba;
}

impl RgbaAlphaExt for Rgba {
    fn with_alpha_override(self, a: u8) -> Rgba {
        Rgba::new(self.r, self.g, self.b, a)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use domain::models::{AppSettings, DbStats, ItemType, OcrStatus};
    use win::app_icon::extract_exe_icon_png;
    use win::com::ComGuard;

    use super::*;
    use crate::contracts::{
        ActiveOverlay, FrameLayoutOutput, MediaView, SensitiveView, SidebarView, TextBufferView,
        UiRenderModel, UpdateView,
    };
    use crate::gfx::GfxContext;

    fn temp_png_icon() -> Option<PathBuf> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let exe = [
            r"C:\Windows\System32\notepad.exe",
            r"C:\Windows\System32\cmd.exe",
        ]
        .into_iter()
        .find(|p| std::path::Path::new(p).is_file())?;
        let png = extract_exe_icon_png(exe)?;
        let path = std::env::temp_dir().join(format!(
            "clipvertex_widget_icon_{}_{}.png",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&path, png).ok()?;
        Some(path)
    }

    #[test]
    fn card_header_renders_source_icon_and_clamps_crowded_badges() {
        let _com = ComGuard::sta();
        let icon_path = temp_png_icon().expect("icon png");
        let gfx = GfxContext::new().expect("gfx");
        let settings = AppSettings::default();
        let stats = DbStats::default();
        let cards = vec![CardViewItem {
            id: 1,
            item_type: ItemType::Text,
            content: "OPENAI_API_KEY=sk-proj-1234567890abcdef".to_string(),
            summary: "OPENAI_API_KEY=sk-proj-1234567890abcdef".to_string(),
            source_app: "Very Long Application Window Title That Must Truncate".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            is_pinned: true,
            is_favorite: false,
            char_count: 39,
            custom_tag: "非常长的自定义标签名称测试".to_string(),
            ocr_text: String::new(),
            note: String::new(),
            full_image_path: String::new(),
            full_source_icon_path: icon_path.to_string_lossy().into_owned(),
            is_ocr_keyword_matched: true,
            sensitive: Some(SensitiveView {
                badge_key: "MaskTagApiKey".to_string(),
                masked_text: "OPENAI_API_KEY=sk-••••••••cdef".to_string(),
            }),
            sha256: "h1".to_string(),
            ocr_status: OcrStatus::Done,
            missing_files: Vec::new(),
            file_icon_paths: Vec::new(),
        }];
        let model = UiRenderModel {
            settings: &settings,
            lang: "zh-CN",
            cards: &cards,
            custom_tags: &[],
            stats: &stats,
            paste_queue: &cards,
            external_batch_items: &[],
            revealed_masks: &[],
            active_category: "all",
            selected_index: 0,
            hovered_card_idx: None,
            hovered_card_rect: None,
            multi_select_mode: true,
            selected_card_ids: &[1],
            external_batch_active: false,
            sidebar_view: SidebarView::Clipboard,
            settings_tab: crate::contracts::SettingsTab::General,
            overlay: ActiveOverlay::None,
            focused: FocusedField::None,
            is_pinned: false,
            search_input: TextBufferView::default(),
            scratchpad_input: TextBufferView::default(),
            scratchpad_expanded: false,
            blacklist_input: TextBufferView::default(),
            add_tag_name: TextBufferView::default(),
            add_tag_icon: TextBufferView::default(),
            add_tag_template: TextBufferView::default(),
            list_scroll_y: 0.0,
            list_max_scroll: 0.0,
            settings_scroll_y: 0.0,
            settings_max_scroll: 0.0,
            actions_scroll_y: 0.0,
            actions_max_scroll: 0.0,
            pills_scroll_x: 0.0,
            pills_max_scroll_x: 0.0,
            dragging_slider: None,
            slider_track_rect: RectF::default(),
            brightness: 50,
            volume: 50,
            vol_muted: false,
            media: MediaView::default(),
            memory_text: "",
            toast: None,
            lan: None,
            ocr_backfill_progress: None,
            update: UpdateView::default(),
            switch_anims: &[],
            caret_anchor_dip: (0.0, 0.0),
        };

        for hover in [None, Some((20.0, 20.0))] {
            let mut out = FrameLayoutOutput::default();
            let (w, h, rgba) = gfx
                .render_offscreen_rgba(290, 90, 1.0, |c| {
                    let mut st = ViewCtx::new(&model, &mut out);
                    st.begin_frame();
                    let th = ThemeRuntime::from_state(&st);
                    draw_card(
                        c,
                        &mut st,
                        &th,
                        RectF::new(4.0, 4.0, 282.0, 80.0),
                        0,
                        hover,
                        false,
                    );
                    st.finish();
                })
                .expect("offscreen render");
            assert_eq!(w, 290);
            assert_eq!(h, 90);
            assert!(c_has_non_uniform_pixels(&rgba));
        }

        let _ = std::fs::remove_file(icon_path);
    }

    fn c_has_non_uniform_pixels(rgba: &[u8]) -> bool {
        let first = &rgba[0..4];
        rgba.as_chunks::<4>().0.iter().any(|px| px != first)
    }

    #[test]
    fn missing_file_ids_roundtrip_and_render_without_panic() {
        let _com = ComGuard::sta();
        let gfx = GfxContext::new().expect("gfx");
        let settings = AppSettings::default();
        let stats = DbStats::default();
        let cards = vec![CardViewItem {
            id: 42,
            item_type: ItemType::File,
            content: r"C:\nonexistent\very_long_filename_for_middle_truncation_check_2026_final_report.pdf".to_string(),
            summary: "[文件] report.pdf".to_string(),
            source_app: "Explorer".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            is_pinned: false,
            is_favorite: false,
            char_count: 80,
            custom_tag: String::new(),
            ocr_text: String::new(),
            note: String::new(),
            full_image_path: String::new(),
            full_source_icon_path: String::new(),
            is_ocr_keyword_matched: false,
            sensitive: None,
            sha256: "file-h1".to_string(),
            ocr_status: OcrStatus::Done,
            missing_files: Vec::new(),
            file_icon_paths: Vec::new(),
        }];
        let model = UiRenderModel {
            settings: &settings,
            lang: "zh-CN",
            cards: &cards,
            custom_tags: &[],
            stats: &stats,
            paste_queue: &[],
            external_batch_items: &[],
            revealed_masks: &[],
            active_category: "all",
            selected_index: 0,
            hovered_card_idx: None,
            hovered_card_rect: None,
            multi_select_mode: false,
            selected_card_ids: &[],
            external_batch_active: false,
            sidebar_view: SidebarView::Clipboard,
            settings_tab: crate::contracts::SettingsTab::General,
            overlay: ActiveOverlay::None,
            focused: FocusedField::None,
            is_pinned: false,
            search_input: TextBufferView::default(),
            scratchpad_input: TextBufferView::default(),
            scratchpad_expanded: false,
            blacklist_input: TextBufferView::default(),
            add_tag_name: TextBufferView::default(),
            add_tag_icon: TextBufferView::default(),
            add_tag_template: TextBufferView::default(),
            list_scroll_y: 0.0,
            list_max_scroll: 0.0,
            settings_scroll_y: 0.0,
            settings_max_scroll: 0.0,
            actions_scroll_y: 0.0,
            actions_max_scroll: 0.0,
            pills_scroll_x: 0.0,
            pills_max_scroll_x: 0.0,
            dragging_slider: None,
            slider_track_rect: RectF::default(),
            brightness: 50,
            volume: 50,
            vol_muted: false,
            media: MediaView::default(),
            memory_text: "",
            toast: None,
            lan: None,
            ocr_backfill_progress: None,
            update: UpdateView::default(),
            switch_anims: &[],
            caret_anchor_dip: (0.0, 0.0),
        };

        let mut out_normal = FrameLayoutOutput::default();
        let (_, _, normal_rgba) = gfx
            .render_offscreen_rgba(290, 90, 1.0, |c| {
                let mut st = ViewCtx::new(&model, &mut out_normal);
                st.begin_frame();
                let th = ThemeRuntime::from_state(&st);
                draw_card(
                    c,
                    &mut st,
                    &th,
                    RectF::new(4.0, 4.0, 282.0, 80.0),
                    0,
                    None,
                    false,
                );
                st.finish();
            })
            .expect("render normal file card");

        let mut cards_missing = cards.clone();
        cards_missing[0].missing_files = vec![true];
        let mut model_missing = UiRenderModel {
            settings: &settings,
            lang: "zh-CN",
            cards: &cards_missing,
            custom_tags: &[],
            stats: &stats,
            paste_queue: &[],
            external_batch_items: &[],
            revealed_masks: &[],
            active_category: "all",
            selected_index: 0,
            hovered_card_idx: None,
            hovered_card_rect: None,
            multi_select_mode: false,
            selected_card_ids: &[],
            external_batch_active: false,
            sidebar_view: SidebarView::Clipboard,
            settings_tab: crate::contracts::SettingsTab::General,
            overlay: ActiveOverlay::None,
            focused: FocusedField::None,
            is_pinned: false,
            search_input: TextBufferView::default(),
            scratchpad_input: TextBufferView::default(),
            scratchpad_expanded: false,
            blacklist_input: TextBufferView::default(),
            add_tag_name: TextBufferView::default(),
            add_tag_icon: TextBufferView::default(),
            add_tag_template: TextBufferView::default(),
            list_scroll_y: 0.0,
            list_max_scroll: 0.0,
            settings_scroll_y: 0.0,
            settings_max_scroll: 0.0,
            actions_scroll_y: 0.0,
            actions_max_scroll: 0.0,
            pills_scroll_x: 0.0,
            pills_max_scroll_x: 0.0,
            dragging_slider: None,
            slider_track_rect: RectF::default(),
            brightness: 50,
            volume: 50,
            vol_muted: false,
            media: MediaView::default(),
            memory_text: "",
            toast: None,
            lan: None,
            ocr_backfill_progress: None,
            update: UpdateView::default(),
            switch_anims: &[],
            caret_anchor_dip: (0.0, 0.0),
        };
        let mut out_missing = FrameLayoutOutput::default();
        let (_, _, missing_rgba) = gfx
            .render_offscreen_rgba(290, 90, 1.0, |c| {
                let mut st = ViewCtx::new(&model_missing, &mut out_missing);
                st.begin_frame();
                let th = ThemeRuntime::from_state(&st);
                draw_card(
                    c,
                    &mut st,
                    &th,
                    RectF::new(4.0, 4.0, 282.0, 80.0),
                    0,
                    None,
                    false,
                );
                st.finish();
            })
            .expect("render missing file card");
        let _ = &mut model_missing;
        assert_ne!(
            normal_rgba, missing_rgba,
            "missing file card must render secondary style and strikethrough"
        );
    }

    #[test]
    fn card_density_metrics_match_spec() {
        assert_eq!(card_density_metrics(CardDensity::Compact), (1, 40.0, 2));
        assert_eq!(card_density_metrics(CardDensity::Standard), (3, 64.0, 3));
        assert_eq!(
            card_density_metrics(CardDensity::Comfortable),
            (5, 100.0, 4)
        );
    }
}
