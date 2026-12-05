//! Pure pinned-image overlay painting (no window / message-loop code).

use copybox_core::theme::Rgba;

use crate::gfx::{Canvas, FontRole, RectF, TextAlign};
use crate::views::icons::{draw_icon, IconKind};

/// Paints the border, hover close button and zoom/opacity HUD of a pinned
/// image window. Returns the close-button rectangle for hit testing.
pub fn paint_pin_overlay(
    c: &Canvas<'_>,
    dip_w: f32,
    dip_h: f32,
    hovered: bool,
    zoom: f32,
    opacity: f32,
) -> RectF {
    c.stroke_rounded(
        RectF::new(0.5, 0.5, dip_w - 1.0, dip_h - 1.0),
        4.0,
        1.5,
        if hovered {
            Rgba::new(0x3B, 0x82, 0xF6, 220)
        } else {
            Rgba::new(0x45, 0x45, 0x52, 180)
        },
    );

    let mut close_rect = RectF::default();
    if hovered {
        let cr = RectF::new((dip_w - 28.0).max(4.0), 6.0, 22.0, 22.0);
        close_rect = cr;
        c.fill_rounded(cr, 11.0, Rgba::new(0x11, 0x11, 0x14, 200));
        draw_icon(
            c,
            IconKind::Close,
            cr.inset(5.0),
            Rgba::new(255, 255, 255, 240),
        );

        let hud = format!("{:.0}% · {:.0}%", zoom * 100.0, opacity * 100.0);
        let hw = (c.gfx.measure_text_width(&hud, FontRole::Mono10) + 16.0).min(dip_w - 12.0);
        let hr = RectF::new(6.0, (dip_h - 24.0).max(6.0), hw, 18.0);
        c.fill_rounded(hr, 5.0, Rgba::new(0x11, 0x11, 0x14, 195));
        c.draw_text(
            &hud,
            hr,
            FontRole::Mono10,
            Rgba::new(244, 244, 245, 240),
            TextAlign::Center,
            true,
        );
    }
    close_rect
}
