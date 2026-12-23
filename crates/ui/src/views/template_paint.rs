//! Pure template-prompt dialog painting (no modal message loop).

use domain::i18n::tr;
use domain::macros::TemplateInputPrompt;
use domain::theme::{PaletteSpec, Rgba};

use crate::contracts::TextBufferView;
use crate::gfx::{Canvas, FontRole, RectF, TextAlign};

#[derive(Debug, Clone, Default)]
pub struct TemplatePaintLayout {
    pub field_rects: Vec<RectF>,
    pub cancel_rect: RectF,
    pub ok_rect: RectF,
    pub caret_anchor: (f32, f32),
}

/// Paints the template input dialog 1:1 with the reference implementation.
pub fn paint_template_dialog(
    c: &Canvas<'_>,
    spec: &PaletteSpec,
    lang: &str,
    prompts: &[TemplateInputPrompt],
    fields: &[TextBufferView<'_>],
    focused_idx: usize,
    hover_pt: Option<(f32, f32)>,
    dip_w: f32,
    dip_h: f32,
) -> TemplatePaintLayout {
    paint_input_dialog(
        c,
        spec,
        lang,
        None,
        &[],
        prompts,
        fields,
        focused_idx,
        hover_pt,
        dip_w,
        dip_h,
    )
}

/// Paints a modal input dialog with an optional custom title and per-field
/// password masking (`'•'`).
#[allow(clippy::too_many_arguments)]
pub fn paint_input_dialog(
    c: &Canvas<'_>,
    spec: &PaletteSpec,
    lang: &str,
    title_override: Option<&str>,
    masked_fields: &[bool],
    prompts: &[TemplateInputPrompt],
    fields: &[TextBufferView<'_>],
    focused_idx: usize,
    hover_pt: Option<(f32, f32)>,
    dip_w: f32,
    dip_h: f32,
) -> TemplatePaintLayout {
    let mut layout = TemplatePaintLayout {
        field_rects: vec![RectF::default(); prompts.len()],
        caret_anchor: (24.0, 82.0),
        ..Default::default()
    };

    let bg = spec.canvas.with_alpha(255);
    let border = spec.border.with_alpha(255);
    let input_bg = spec.input_bg.with_alpha(255);
    let text_p = spec.text_primary.with_alpha(255);
    let text_s = spec.text_secondary.with_alpha(255);
    let accent = spec.accent.with_alpha(255);

    c.clear(bg);
    c.stroke_rounded(
        RectF::new(0.5, 0.5, dip_w - 1.0, dip_h - 1.0),
        10.0,
        1.0,
        border,
    );
    c.draw_text(
        title_override.unwrap_or_else(|| tr(lang, "TemplateDialogTitle")),
        RectF::new(16.0, 10.0, dip_w - 32.0, 24.0),
        FontRole::Title13Semi,
        text_p,
        TextAlign::Left,
        true,
    );
    c.draw_line(14.0, 40.0, dip_w - 14.0, 40.0, 1.0, border);

    let mut y = 50.0;
    for (i, prompt) in prompts.iter().enumerate().take(7) {
        c.draw_text(
            &prompt.label,
            RectF::new(16.0, y, dip_w - 32.0, 18.0),
            FontRole::Ui115,
            text_s,
            TextAlign::Left,
            true,
        );
        y += 20.0;
        let fr = RectF::new(16.0, y, dip_w - 32.0, 30.0);
        if i < layout.field_rects.len() {
            layout.field_rects[i] = fr;
        }
        let focused = focused_idx == i;
        c.fill_rounded(fr, 6.0, input_bg);
        c.stroke_rounded(
            fr.inset(0.5),
            6.0,
            1.0,
            if focused { accent } else { border },
        );

        let field = fields.get(i).copied().unwrap_or(TextBufferView {
            text: "",
            cursor: 0,
            selection: None,
        });
        let is_masked = masked_fields.get(i).copied().unwrap_or(false);
        let masked_display: String = if is_masked {
            "•".repeat(field.text.chars().count())
        } else {
            String::new()
        };
        let display_text: &str = if is_masked {
            &masked_display
        } else {
            field.text
        };
        let prefix_owned: String;
        let display_prefix: &str = if is_masked {
            prefix_owned = "•".repeat(field.prefix_up_to_cursor().chars().count());
            &prefix_owned
        } else {
            field.prefix_up_to_cursor()
        };
        let tr_r = RectF::new(fr.x + 10.0, fr.y, fr.w - 20.0, fr.h);
        if focused {
            if let Some((a, b)) = field.selection {
                let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                if hi > lo {
                    let lo_str: String = display_text.chars().take(lo).collect();
                    let hi_str: String = display_text.chars().take(hi).collect();
                    let sx = tr_r.x + c.gfx.measure_text_width(&lo_str, FontRole::Ui115);
                    let ex = (tr_r.x + c.gfx.measure_text_width(&hi_str, FontRole::Ui115))
                        .min(tr_r.x + tr_r.w);
                    if ex > sx {
                        c.fill_rect(
                            RectF::new(sx, fr.y + 6.0, ex - sx, fr.h - 12.0),
                            Rgba::new(accent.r, accent.g, accent.b, 72),
                        );
                    }
                }
            }
        }
        if !display_text.is_empty() {
            c.draw_text(
                display_text,
                tr_r,
                FontRole::Ui115,
                text_p,
                TextAlign::Left,
                true,
            );
        }
        if focused {
            let cx = (tr_r.x + c.gfx.measure_text_width(display_prefix, FontRole::Ui115))
                .min(tr_r.x + tr_r.w - 1.0);
            let cy = fr.y + 7.0;
            c.draw_line(cx, cy, cx, cy + 16.0, 1.3, accent);
            layout.caret_anchor = (cx, cy + 18.0);
        }
        y += 38.0;
    }

    let cancel_r = RectF::new(dip_w - 154.0, dip_h - 42.0, 64.0, 28.0);
    let ok_r = RectF::new(dip_w - 82.0, dip_h - 42.0, 66.0, 28.0);
    layout.cancel_rect = cancel_r;
    layout.ok_rect = ok_r;

    let cancel_h = hover_pt
        .map(|(x, y)| cancel_r.contains(x, y))
        .unwrap_or(false);
    let ok_h = hover_pt.map(|(x, y)| ok_r.contains(x, y)).unwrap_or(false);

    c.fill_rounded(
        cancel_r,
        6.0,
        if cancel_h {
            spec.surface_hover.with_alpha(255)
        } else {
            spec.surface.with_alpha(255)
        },
    );
    c.stroke_rounded(cancel_r.inset(0.5), 6.0, 1.0, border);
    c.draw_text(
        tr(lang, "BtnCancel"),
        cancel_r,
        FontRole::Ui115,
        text_p,
        TextAlign::Center,
        true,
    );

    c.fill_rounded(
        ok_r,
        6.0,
        if ok_h {
            Rgba::new(
                accent.r.saturating_add(16),
                accent.g.saturating_add(16),
                accent.b.saturating_add(16),
                255,
            )
        } else {
            accent
        },
    );
    c.draw_text(
        tr(lang, "TemplateDialogConfirm"),
        ok_r,
        FontRole::Ui115Med,
        Rgba::new(255, 255, 255, 255),
        TextAlign::Center,
        true,
    );

    layout
}
