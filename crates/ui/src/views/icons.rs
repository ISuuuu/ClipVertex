use domain::theme::Rgba;

use crate::gfx::{Canvas, RectF};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconKind {
    Clipboard,
    Grid,
    Search,
    Phone,
    Pin,
    Settings,
    Close,
    Minimize,
    Back,
    Plus,
    Copy,
    Trash,
    Tag,
    Ocr,
    PinScreen,
    Link,
    Eye,
    More,
    Sun,
    Moon,
    Note,
    Wifi,
    Bluetooth,
    Scissors,
    Mic,
    Volume,
    Play,
    Pause,
    Prev,
    Next,
    CheckSquare,
    LayersPlus,
    Heart,
    HeartFilled,
    Info,
    File,
}

/// Crisp 16x16 monochrome linear icons matching DesignSystem.xaml (zero font glyph fallback issues)
pub fn draw_icon(c: &Canvas<'_>, icon: IconKind, r: RectF, color: Rgba) {
    let s = r.w.min(r.h) / 16.0;
    let ox = r.x + (r.w - 16.0 * s) * 0.5;
    let oy = r.y + (r.h - 16.0 * s) * 0.5;
    let st = (1.35 * s).max(1.1);

    let p = |x: f32, y: f32| (ox + x * s, oy + y * s);
    let line = |x1: f32, y1: f32, x2: f32, y2: f32| {
        let (ax, ay) = p(x1, y1);
        let (bx, by) = p(x2, y2);
        c.draw_line(ax, ay, bx, by, st, color);
    };
    let rect_s = |x: f32, y: f32, w: f32, h: f32, rad: f32| {
        c.stroke_rounded(
            RectF::new(ox + x * s, oy + y * s, w * s, h * s),
            rad * s,
            st,
            color,
        );
    };

    match icon {
        IconKind::Clipboard => {
            rect_s(5.2, 2.2, 5.6, 2.2, 0.8);
            rect_s(3.4, 3.6, 9.2, 10.2, 1.4);
        }
        IconKind::Grid => {
            rect_s(2.4, 2.4, 4.5, 4.5, 1.0);
            rect_s(9.1, 2.4, 4.5, 4.5, 1.0);
            rect_s(2.4, 9.1, 4.5, 4.5, 1.0);
            rect_s(9.1, 9.1, 4.5, 4.5, 1.0);
        }
        IconKind::Search => {
            let (cx, cy) = p(7.0, 7.0);
            c.stroke_circle(cx, cy, 4.3 * s, st, color);
            line(10.3, 10.3, 13.7, 13.7);
        }
        IconKind::Phone => {
            rect_s(4.6, 1.8, 6.8, 12.4, 1.3);
            line(7.0, 12.2, 9.0, 12.2);
        }
        IconKind::Pin => {
            line(5.5, 2.5, 10.5, 2.5);
            line(6.2, 2.5, 5.4, 8.2);
            line(9.8, 2.5, 10.6, 8.2);
            line(4.2, 8.4, 11.8, 8.4);
            line(8.0, 8.4, 8.0, 14.0);
        }
        IconKind::Settings => {
            // Unmistakable Settings sliders/preferences icon (3 horizontal rails + offset circular knobs)
            // Completely distinct from Sun/Theme toggle!
            line(2.2, 4.2, 4.4, 4.2);
            line(8.2, 4.2, 13.8, 4.2);
            let (c1x, c1y) = p(6.3, 4.2);
            c.stroke_circle(c1x, c1y, 1.7 * s, st, color);

            line(2.2, 8.0, 8.4, 8.0);
            line(12.2, 8.0, 13.8, 8.0);
            let (c2x, c2y) = p(10.3, 8.0);
            c.stroke_circle(c2x, c2y, 1.7 * s, st, color);

            line(2.2, 11.8, 4.4, 11.8);
            line(8.2, 11.8, 13.8, 11.8);
            let (c3x, c3y) = p(6.3, 11.8);
            c.stroke_circle(c3x, c3y, 1.7 * s, st, color);
        }
        IconKind::Close => {
            line(4.0, 4.0, 12.0, 12.0);
            line(12.0, 4.0, 4.0, 12.0);
        }
        IconKind::Minimize => {
            line(3.4, 8.0, 12.6, 8.0);
        }
        IconKind::Back => {
            line(10.2, 3.4, 5.4, 8.0);
            line(5.4, 8.0, 10.2, 12.6);
        }
        IconKind::Plus => {
            line(8.0, 3.2, 8.0, 12.8);
            line(3.2, 8.0, 12.8, 8.0);
        }
        IconKind::Copy => {
            rect_s(5.2, 5.2, 7.8, 7.8, 1.2);
            line(3.0, 10.8, 3.0, 3.0);
            line(3.0, 3.0, 10.8, 3.0);
        }
        IconKind::Trash => {
            line(3.0, 4.5, 13.0, 4.5);
            rect_s(6.0, 2.4, 4.0, 2.0, 0.5);
            rect_s(4.6, 4.6, 6.8, 8.8, 1.0);
        }
        IconKind::Tag => {
            line(2.8, 7.8, 2.8, 3.0);
            line(2.8, 3.0, 7.6, 3.0);
            line(7.6, 3.0, 13.4, 8.8);
            line(13.4, 8.8, 8.6, 13.6);
            line(8.6, 13.6, 2.8, 7.8);
            let (cx, cy) = p(5.6, 5.6);
            c.fill_circle(cx, cy, 0.95 * s, color);
        }
        IconKind::Ocr => {
            line(2.8, 5.5, 2.8, 2.8);
            line(2.8, 2.8, 5.5, 2.8);
            line(10.5, 2.8, 13.2, 2.8);
            line(13.2, 2.8, 13.2, 5.5);
            line(13.2, 10.5, 13.2, 13.2);
            line(13.2, 13.2, 10.5, 13.2);
            line(5.5, 13.2, 2.8, 13.2);
            line(2.8, 13.2, 2.8, 10.5);
            line(5.2, 7.0, 10.8, 7.0);
            line(5.2, 9.6, 9.2, 9.6);
        }
        IconKind::PinScreen => {
            rect_s(2.4, 2.8, 11.2, 8.4, 1.2);
            line(8.0, 11.2, 8.0, 13.6);
            line(5.6, 13.6, 10.4, 13.6);
        }
        IconKind::Link => {
            line(6.2, 9.8, 9.8, 6.2);
            rect_s(2.4, 7.6, 5.6, 5.6, 2.4);
            rect_s(8.0, 2.8, 5.6, 5.6, 2.4);
        }
        IconKind::Eye => {
            let (cx, cy) = p(8.0, 8.0);
            c.stroke_circle(cx, cy, 2.1 * s, st, color);
            line(2.0, 8.0, 5.2, 4.8);
            line(5.2, 4.8, 10.8, 4.8);
            line(10.8, 4.8, 14.0, 8.0);
            line(14.0, 8.0, 10.8, 11.2);
            line(10.8, 11.2, 5.2, 11.2);
            line(5.2, 11.2, 2.0, 8.0);
        }
        IconKind::More => {
            let (c1x, c1y) = p(3.8, 8.0);
            let (c2x, c2y) = p(8.0, 8.0);
            let (c3x, c3y) = p(12.2, 8.0);
            c.fill_circle(c1x, c1y, 1.15 * s, color);
            c.fill_circle(c2x, c2y, 1.15 * s, color);
            c.fill_circle(c3x, c3y, 1.15 * s, color);
        }
        IconKind::Sun => {
            let (cx, cy) = p(8.0, 8.0);
            c.stroke_circle(cx, cy, 2.9 * s, st, color);
            line(8.0, 1.6, 8.0, 3.2);
            line(8.0, 12.8, 8.0, 14.4);
            line(1.6, 8.0, 3.2, 8.0);
            line(12.8, 8.0, 14.4, 8.0);
            line(3.4, 3.4, 4.5, 4.5);
            line(11.5, 11.5, 12.6, 12.6);
            line(12.6, 3.4, 11.5, 4.5);
            line(4.5, 11.5, 3.4, 12.6);
        }
        IconKind::Moon => {
            // Crisp crescent moon polygon outline
            let pts = [
                (11.8, 10.6),
                (9.6, 12.6),
                (6.4, 12.6),
                (4.0, 10.2),
                (3.6, 7.0),
                (5.2, 4.0),
                (8.0, 2.8),
                (6.8, 5.4),
                (7.2, 8.2),
                (9.4, 10.2),
                (11.8, 10.6),
            ];
            for w in pts.windows(2) {
                line(w[0].0, w[0].1, w[1].0, w[1].1);
            }
        }
        IconKind::Note => {
            line(11.0, 2.6, 13.4, 5.0);
            line(13.4, 5.0, 5.4, 13.0);
            line(5.4, 13.0, 3.0, 13.0);
            line(3.0, 13.0, 3.0, 10.6);
            line(3.0, 10.6, 11.0, 2.6);
        }
        IconKind::Wifi => {
            line(2.4, 6.2, 8.0, 3.8);
            line(8.0, 3.8, 13.6, 6.2);
            line(4.6, 9.0, 8.0, 7.2);
            line(8.0, 7.2, 11.4, 9.0);
            let (cx, cy) = p(8.0, 12.0);
            c.fill_circle(cx, cy, 1.2 * s, color);
        }
        IconKind::Bluetooth => {
            line(8.0, 2.2, 8.0, 13.8);
            line(8.0, 2.2, 11.8, 5.4);
            line(11.8, 5.4, 4.5, 10.8);
            line(4.5, 5.2, 11.8, 10.6);
            line(11.8, 10.6, 8.0, 13.8);
        }
        IconKind::Scissors => {
            let (c1x, c1y) = p(4.5, 11.5);
            let (c2x, c2y) = p(4.5, 4.5);
            c.stroke_circle(c1x, c1y, 1.8 * s, st, color);
            c.stroke_circle(c2x, c2y, 1.8 * s, st, color);
            line(6.0, 5.6, 13.2, 11.2);
            line(6.0, 10.4, 13.2, 4.8);
        }
        IconKind::Mic => {
            rect_s(5.8, 2.0, 4.4, 6.8, 2.2);
            line(4.0, 7.8, 4.0, 9.2);
            line(12.0, 7.8, 12.0, 9.2);
            line(4.0, 9.2, 8.0, 11.4);
            line(12.0, 9.2, 8.0, 11.4);
            line(8.0, 11.4, 8.0, 13.8);
            line(5.8, 13.8, 10.2, 13.8);
        }
        IconKind::Volume => {
            line(3.0, 6.2, 5.6, 6.2);
            line(5.6, 6.2, 9.2, 3.2);
            line(9.2, 3.2, 9.2, 12.8);
            line(9.2, 12.8, 5.6, 9.8);
            line(5.6, 9.8, 3.0, 9.8);
            line(3.0, 9.8, 3.0, 6.2);
            line(11.6, 5.6, 12.8, 8.0);
            line(12.8, 8.0, 11.6, 10.4);
        }
        IconKind::Play => {
            line(5.2, 3.4, 12.6, 8.0);
            line(12.6, 8.0, 5.2, 12.6);
            line(5.2, 12.6, 5.2, 3.4);
        }
        IconKind::Pause => {
            line(5.4, 3.6, 5.4, 12.4);
            line(10.6, 3.6, 10.6, 12.4);
        }
        IconKind::Prev => {
            line(4.0, 4.0, 4.0, 12.0);
            line(12.0, 4.0, 6.0, 8.0);
            line(6.0, 8.0, 12.0, 12.0);
            line(12.0, 12.0, 12.0, 4.0);
        }
        IconKind::Next => {
            line(12.0, 4.0, 12.0, 12.0);
            line(4.0, 4.0, 10.0, 8.0);
            line(10.0, 8.0, 4.0, 12.0);
            line(4.0, 12.0, 4.0, 4.0);
        }
        IconKind::CheckSquare => {
            rect_s(2.6, 2.6, 10.8, 10.8, 2.2);
            line(5.2, 8.2, 7.2, 10.4);
            line(7.2, 10.4, 11.2, 5.8);
        }
        IconKind::LayersPlus => {
            // Back stack corner + front card + top-right '+' badge (external batch accumulate)
            rect_s(2.4, 5.8, 7.6, 7.6, 1.4);
            line(5.0, 3.6, 8.4, 3.6);
            line(12.2, 8.4, 12.2, 11.0);
            line(11.8, 2.2, 11.8, 6.4);
            line(9.7, 4.3, 13.9, 4.3);
        }
        IconKind::Heart => {
            // Symmetric 16x16 hollow heart outline matching HeartFilled silhouette
            let pts = [
                (8.00, 4.87),
                (7.29, 3.66),
                (6.06, 2.94),
                (4.64, 2.94),
                (3.41, 3.66),
                (2.69, 4.89),
                (2.69, 6.31),
                (3.22, 7.34),
                (8.00, 13.20),
                (12.78, 7.34),
                (13.31, 6.31),
                (13.31, 4.89),
                (12.59, 3.66),
                (11.36, 2.94),
                (9.94, 2.94),
                (8.71, 3.66),
                (8.00, 4.87),
            ];
            for w in pts.windows(2) {
                line(w[0].0, w[0].1, w[1].0, w[1].1);
            }
        }
        IconKind::HeartFilled => {
            // Symmetric 16x16 solid heart: two upper lobes + tangent lower V polygon
            let (lx, ly) = p(5.35, 5.6);
            let (rx, ry) = p(10.65, 5.6);
            let lobe_r = 2.75 * s;
            c.fill_circle(lx, ly, lobe_r, color);
            c.fill_circle(rx, ry, lobe_r, color);
            let body = [
                p(3.22, 7.34),
                p(5.35, 5.6),
                p(8.0, 6.2),
                p(10.65, 5.6),
                p(12.78, 7.34),
                p(8.0, 13.2),
            ];
            c.fill_polygon(&body, color);
        }
        IconKind::Info => {
            let (cx, cy) = p(8.0, 8.0);
            c.stroke_circle(cx, cy, 5.8 * s, st, color);
            let (dx, dy) = p(8.0, 5.2);
            c.fill_circle(dx, dy, 0.85 * s, color);
            line(8.0, 7.3, 8.0, 11.1);
        }
        IconKind::File => {
            line(3.6, 2.2, 9.6, 2.2);
            line(9.6, 2.2, 12.6, 5.2);
            line(12.6, 5.2, 12.6, 13.8);
            line(12.6, 13.8, 3.6, 13.8);
            line(3.6, 13.8, 3.6, 2.2);
            line(9.4, 2.2, 9.4, 5.4);
            line(9.4, 5.4, 12.6, 5.4);
            line(5.8, 8.6, 10.4, 8.6);
            line(5.8, 11.2, 9.0, 11.2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfx::GfxContext;

    #[test]
    fn heart_and_heart_filled_render_cleanly_at_multiple_scales() {
        let _com = win::com::ComGuard::sta();
        let gfx = GfxContext::new().expect("gfx");
        let color = Rgba::new(0xEF, 0x44, 0x44, 255);

        for size in [16u32, 32u32] {
            let (hw, hh, hbuf) = gfx
                .render_offscreen_rgba(size, size, 1.0, |c| {
                    c.clear(Rgba::new(0, 0, 0, 0));
                    draw_icon(
                        c,
                        IconKind::Heart,
                        RectF::new(0.0, 0.0, size as f32, size as f32),
                        color,
                    );
                })
                .expect("draw Heart");
            let alpha =
                |buf: &[u8], w: u32, x: u32, y: u32| -> u8 { buf[((y * w + x) * 4 + 3) as usize] };
            let ink_pixels = |buf: &[u8]| -> usize {
                buf.as_chunks::<4>().0.iter().filter(|px| px[3] > 0).count()
            };
            assert_eq!(
                alpha(&hbuf, hw, 0, 0),
                0,
                "corners outside hollow heart stay clear"
            );
            assert_eq!(
                alpha(&hbuf, hw, hw / 2, hh / 2),
                0,
                "center inside hollow heart stays clear"
            );
            assert!(ink_pixels(&hbuf) > 0, "hollow heart must draw stroke");

            let (fw, fh, fbuf) = gfx
                .render_offscreen_rgba(size, size, 1.0, |c| {
                    c.clear(Rgba::new(0, 0, 0, 0));
                    draw_icon(
                        c,
                        IconKind::HeartFilled,
                        RectF::new(0.0, 0.0, size as f32, size as f32),
                        color,
                    );
                })
                .expect("draw HeartFilled");
            assert_eq!(
                alpha(&fbuf, fw, 0, 0),
                0,
                "corners outside filled heart stay clear"
            );
            assert_eq!(
                alpha(&fbuf, fw, fw / 2, fh / 2),
                255,
                "center inside filled heart is solid"
            );
            assert!(
                ink_pixels(&fbuf) > ink_pixels(&hbuf),
                "filled heart must cover more pixels than hollow heart"
            );
        }
    }
}
