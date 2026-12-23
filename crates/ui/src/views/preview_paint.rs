//! Pure hover-preview painting (no window / host dependencies).
//!
//! Ported 1:1 from the reference `preview_window.rs` drawing code. Window
//! creation, placement and layered presentation belong to Wave 2.

use std::path::Path;

use domain::card_meta::{analyze_card_meta, tokenize_code_with_limit, CodeTokenKind};
use domain::i18n::{tr, tr_fmt1, tr_fmt2};
use domain::theme::Rgba;
use windows::core::PCWSTR;
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Imaging::WICDecodeMetadataCacheOnLoad;

use crate::contracts::CardViewItem;
use crate::gfx::{Canvas, FontRole, GfxContext, RectF, TextAlign};
use crate::views::widgets::{format_relative_time, split_url_parts, RgbaAlphaExt, ThemeRuntime};

const SHADOW_PAD: f32 = 5.0;
const CARD_RADIUS: f32 = 12.0;

fn probe_image_dimensions(gfx: &GfxContext, path: &Path) -> Option<(u32, u32)> {
    if !path.exists() {
        return None;
    }
    unsafe {
        let wide: Vec<u16> = path
            .to_string_lossy()
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let dec = gfx
            .wic
            .CreateDecoderFromFilename(
                PCWSTR(wide.as_ptr()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnLoad,
            )
            .ok()?;
        let frame = dec.GetFrame(0).ok()?;
        let (mut w, mut h) = (0u32, 0u32);
        frame.GetSize(&mut w, &mut h).ok()?;
        if w > 0 && h > 0 {
            Some((w, h))
        } else {
            None
        }
    }
}

fn truncate_chars(raw: &str, max_chars: usize) -> String {
    if raw.chars().count() > max_chars {
        let mut s: String = raw.chars().take(max_chars).collect();
        s.push_str("\n...");
        s
    } else {
        raw.to_string()
    }
}

/// Computes optimal DIP dimensions `(width, height)` including the outer
/// `SHADOW_PAD` for a preview popup.
pub fn compute_preview_dip_size(
    gfx: &GfxContext,
    item: &CardViewItem,
    is_masked: bool,
) -> (f32, f32) {
    let note_extra = if !item.note.trim().is_empty() {
        24.0
    } else {
        0.0
    };
    let chrome_overhead = 34.0 + 24.0 + SHADOW_PAD * 2.0 + note_extra;
    let meta = analyze_card_meta(&item.content, item.is_image(), item.is_file());

    if item.is_image() {
        let (iw, ih) =
            probe_image_dimensions(gfx, Path::new(&item.full_image_path)).unwrap_or((360, 240));
        let max_img_w = 400.0f32;
        let max_img_h = if item.has_ocr_text() { 268.0 } else { 320.0 };
        let scale = (max_img_w / iw as f32).min(max_img_h / ih as f32).min(1.0);
        let disp_w = (iw as f32 * scale).clamp(220.0, max_img_w);
        let disp_h = (ih as f32 * scale).clamp(110.0, max_img_h);
        let ocr_h = if item.has_ocr_text() { 54.0 } else { 0.0 };
        let w = (disp_w + 24.0 + SHADOW_PAD * 2.0).clamp(280.0, 440.0);
        let h = (chrome_overhead + disp_h + 20.0 + ocr_h).clamp(170.0, 468.0);
        return (w.round(), h.round());
    }

    if meta.color_swatch.is_some() {
        return (292.0, 154.0);
    }

    if is_masked {
        return (350.0, 134.0);
    }

    if item.is_file() {
        let lines = item
            .content
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .count();
        let visible = lines.clamp(1, 14) + usize::from(lines > 14);
        let h = (chrome_overhead + 18.0 + visible as f32 * 19.0).clamp(124.0, 410.0);
        return (392.0, h.round());
    }

    if item.is_code() || meta.is_json {
        let snippet = truncate_chars(&item.content, 1800);
        let dip_w = 428.0;
        let text_w = dip_w - SHADOW_PAD * 2.0 - 42.0;
        let measured = gfx.measure_text_height(&snippet, FontRole::Mono12, text_w);
        // Body vertical margin (18px) + code box inset (18px) + 8px breathing room.
        let h = (chrome_overhead + 44.0 + measured).clamp(136.0, 468.0);
        return (dip_w, h.round());
    }

    // Plain text / URL
    let snippet = truncate_chars(&item.content, 2000);
    let char_cnt = item.content.chars().count();
    let line_cnt = item.content.lines().count();
    let dip_w = if char_cnt < 90 && line_cnt <= 2 {
        328.0
    } else {
        408.0
    };
    let text_w = dip_w - SHADOW_PAD * 2.0 - 28.0;
    let measured = gfx.measure_text_height(&snippet, FontRole::Ui12, text_w);
    let h = (chrome_overhead + 28.0 + measured).clamp(116.0, 468.0);
    (dip_w, h.round())
}

/// Renders the full hover preview card onto any Direct2D `Canvas`.
pub fn render_preview_card(
    c: &mut Canvas<'_>,
    th: &ThemeRuntime,
    lang: &str,
    item: &CardViewItem,
    is_masked: bool,
    dip_w: f32,
    dip_h: f32,
) {
    c.clear(Rgba::new(0, 0, 0, 0));

    let card_r = RectF::new(
        SHADOW_PAD,
        SHADOW_PAD,
        (dip_w - SHADOW_PAD * 2.0).max(40.0),
        (dip_h - SHADOW_PAD * 2.0).max(40.0),
    );

    // Subtle 2-layer elevation shadow outside the R-corners.
    let sh_alpha_outer = if th.spec.is_light { 24 } else { 52 };
    let sh_alpha_inner = if th.spec.is_light { 36 } else { 78 };
    c.fill_rounded(
        RectF::new(
            card_r.x - 2.0,
            card_r.y + 1.0,
            card_r.w + 4.0,
            card_r.h + 3.0,
        ),
        CARD_RADIUS + 2.0,
        Rgba::new(0, 0, 0, sh_alpha_outer),
    );
    c.fill_rounded(
        RectF::new(
            card_r.x - 1.0,
            card_r.y + 0.5,
            card_r.w + 2.0,
            card_r.h + 1.5,
        ),
        CARD_RADIUS + 1.0,
        Rgba::new(0, 0, 0, sh_alpha_inner),
    );

    let masked_clip = c.push_rounded_clip(card_r, CARD_RADIUS);

    c.fill_rounded(card_r, CARD_RADIUS, th.spec.canvas.with_alpha(248));

    let meta = analyze_card_meta(&item.content, item.is_image(), item.is_file());
    let header_h = 34.0;
    let footer_h = 24.0;

    // 1. Header bar
    let header_r = RectF::new(card_r.x, card_r.y, card_r.w, header_h);
    c.fill_rect(header_r, th.spec.header.with_alpha(245));
    c.draw_line(
        card_r.x,
        card_r.y + header_h - 0.5,
        card_r.x + card_r.w,
        card_r.y + header_h - 0.5,
        1.0,
        th.border,
    );

    let type_label = if item.is_image() {
        tr(lang, "SidebarFilterImage")
    } else if item.is_file() {
        if lang == "en-US" {
            "Files"
        } else {
            "文件"
        }
    } else if meta.color_swatch.is_some() {
        if lang == "en-US" {
            "Color"
        } else {
            "色值"
        }
    } else if item.is_code() || meta.is_json {
        tr(lang, "SidebarFilterCode")
    } else {
        tr(lang, "SidebarFilterText")
    };
    let pill_w =
        (c.gfx.measure_text_width(type_label, FontRole::Ui105Med) + 16.0).clamp(40.0, 78.0);
    let pill_r = RectF::new(card_r.x + 12.0, card_r.y + 7.0, pill_w, 20.0);
    c.fill_rounded(pill_r, 5.0, th.accent_soft);
    c.draw_text(
        type_label,
        pill_r,
        FontRole::Ui105Med,
        th.accent,
        TextAlign::Center,
        true,
    );

    let app_x = pill_r.x + pill_r.w + 8.0;
    let rel_time = format_relative_time(lang, item);
    let time_w = (c.gfx.measure_text_width(&rel_time, FontRole::Ui10) + 8.0).clamp(44.0, 84.0);
    if !item.source_app.is_empty() {
        let app_w = (card_r.x + card_r.w - 12.0 - time_w - app_x).max(20.0);
        c.draw_text(
            &item.source_app,
            RectF::new(app_x, card_r.y, app_w, header_h),
            FontRole::Ui115Med,
            th.text_primary,
            TextAlign::Left,
            true,
        );
    }
    c.draw_text(
        &rel_time,
        RectF::new(
            card_r.x + card_r.w - 12.0 - time_w,
            card_r.y,
            time_w,
            header_h,
        ),
        FontRole::Ui10,
        th.text_secondary,
        TextAlign::Right,
        true,
    );

    // 2. Body area
    let note_text = item.note.trim();
    let note_reserve = if !note_text.is_empty() { 24.0 } else { 0.0 };
    let body = RectF::new(
        card_r.x + 12.0,
        card_r.y + header_h + 9.0,
        (card_r.w - 24.0).max(20.0),
        (card_r.h - header_h - footer_h - 18.0 - note_reserve).max(20.0),
    );

    let mut img_dims: Option<(u32, u32)> = None;

    if item.is_image() {
        img_dims = probe_image_dimensions(c.gfx, Path::new(&item.full_image_path));
        let has_ocr = item.has_ocr_text();
        let img_r = if has_ocr {
            RectF::new(body.x, body.y, body.w, (body.h - 52.0).max(60.0))
        } else {
            body
        };
        c.fill_rounded(img_r, 8.0, th.input_bg);
        let ok = c.draw_image_fit(&item.full_image_path, img_r.inset(3.0), 640);
        if !ok {
            c.draw_text(
                &item.summary,
                img_r,
                FontRole::Ui115,
                th.text_secondary,
                TextAlign::Center,
                true,
            );
        }
        if has_ocr {
            let ocr_box = RectF::new(body.x, img_r.y + img_r.h + 6.0, body.w, 46.0);
            c.fill_rounded(ocr_box, 6.0, th.card_bg);
            c.stroke_rounded(
                ocr_box.inset(0.5),
                6.0,
                1.0,
                th.border.with_alpha_override(130),
            );
            c.draw_text(
                tr(lang, "PreviewOcrLabel"),
                RectF::new(ocr_box.x + 8.0, ocr_box.y + 3.0, ocr_box.w - 16.0, 14.0),
                FontRole::Ui10,
                th.accent,
                TextAlign::Left,
                true,
            );
            let ocr_clean = item.ocr_text.replace(['\r', '\n'], " ");
            c.draw_text(
                &ocr_clean,
                RectF::new(ocr_box.x + 8.0, ocr_box.y + 17.0, ocr_box.w - 16.0, 26.0),
                FontRole::Ui105,
                th.text_primary,
                TextAlign::Left,
                false,
            );
        }
    } else if let Some(swatch) = meta.color_swatch {
        let sw = RectF::new(body.x, body.y + 2.0, 62.0, 62.0);
        c.fill_rounded(sw, 10.0, swatch);
        c.stroke_rounded(sw.inset(0.5), 10.0, 1.0, th.border);
        c.stroke_rounded(
            sw.inset(1.5),
            9.0,
            1.0,
            Rgba::new(255, 255, 255, if th.spec.is_light { 70 } else { 42 }),
        );
        let info_x = sw.x + sw.w + 14.0;
        let info_w = (body.x + body.w - info_x).max(40.0);
        c.draw_text(
            item.content.trim(),
            RectF::new(info_x, body.y + 4.0, info_w, 22.0),
            FontRole::Mono13Semi,
            th.text_primary,
            TextAlign::Left,
            true,
        );
        c.draw_text(
            &format!("RGB({}, {}, {})", swatch.r, swatch.g, swatch.b),
            RectF::new(info_x, body.y + 28.0, info_w, 16.0),
            FontRole::Mono11,
            th.text_secondary,
            TextAlign::Left,
            true,
        );
        c.draw_text(
            &format!("HEX #{:02X}{:02X}{:02X}", swatch.r, swatch.g, swatch.b),
            RectF::new(info_x, body.y + 46.0, info_w, 16.0),
            FontRole::Mono10,
            th.text_secondary,
            TextAlign::Left,
            true,
        );
    } else if is_masked {
        let masked = item
            .sensitive
            .as_ref()
            .map(|s| s.masked_text.as_str())
            .unwrap_or("");
        let box_r = RectF::new(body.x, body.y, body.w, body.h);
        c.fill_rounded(box_r, 7.0, th.warning_soft);
        c.stroke_rounded(
            box_r.inset(0.5),
            7.0,
            1.0,
            th.warning
                .with_alpha_override(if th.spec.is_light { 95 } else { 90 }),
        );
        c.draw_text(
            masked,
            box_r.inset(9.0),
            FontRole::Mono11,
            th.text_primary,
            TextAlign::Left,
            false,
        );
    } else if item.is_file() {
        let files: Vec<&str> = item
            .content
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        let max_show = 14usize;
        let mut fy = body.y;
        for (idx, path_str) in files.iter().take(max_show).enumerate() {
            let row_missing = item.missing_files.get(idx).copied().unwrap_or(false);
            let row_icon_path = item
                .file_icon_paths
                .get(idx)
                .map(String::as_str)
                .unwrap_or("");
            let file_name = Path::new(path_str)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(path_str);
            let truncated = domain::card_meta::middle_truncate_filename(file_name, 40);
            let display_name = if row_missing {
                format!("{truncated} ({})", tr(lang, "FileMissingLabel"))
            } else {
                truncated
            };
            let icon_rect = RectF::new(body.x, fy + 2.5, 13.0, 13.0);
            if row_icon_path.is_empty() || !c.draw_image_fit(row_icon_path, icon_rect, 32) {
                c.fill_circle(
                    body.x + 5.0,
                    fy + 9.0,
                    2.5,
                    if row_missing {
                        th.text_secondary
                    } else {
                        th.accent
                    },
                );
            }
            let name_rect = RectF::new(body.x + 17.0, fy, (body.w - 17.0).max(20.0), 18.0);
            c.draw_text(
                &display_name,
                name_rect,
                FontRole::Ui115,
                if row_missing {
                    th.text_secondary
                } else {
                    th.text_primary
                },
                TextAlign::Left,
                true,
            );
            if row_missing {
                let text_w = c
                    .gfx
                    .measure_text_width(&display_name, FontRole::Ui115)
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
            fy += 19.0;
            if fy + 16.0 > body.y + body.h {
                break;
            }
        }
        if files.len() > max_show && fy + 16.0 <= body.y + body.h + 4.0 {
            let more = if lang == "en-US" {
                format!("+{} more files...", files.len() - max_show)
            } else {
                format!("以及另外 {} 个文件...", files.len() - max_show)
            };
            c.draw_text(
                &more,
                RectF::new(body.x + 12.0, fy, body.w - 12.0, 16.0),
                FontRole::Ui105,
                th.text_secondary,
                TextAlign::Left,
                true,
            );
        }
    } else if item.is_code() || meta.is_json {
        c.fill_rounded(body, 7.0, th.code_bg);
        c.stroke_rounded(
            body.inset(0.5),
            7.0,
            1.0,
            th.border.with_alpha_override(130),
        );
        let tokens = tokenize_code_with_limit(&item.content, 1800);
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
        c.draw_colored_runs(&runs, body.inset(9.0), FontRole::Mono12);
    } else if let Some(ref url) = meta.extracted_url {
        let (scheme, host, rest) = split_url_parts(url);
        let mut runs: Vec<(&str, Rgba)> = Vec::with_capacity(3);
        if !scheme.is_empty() {
            runs.push((scheme, th.text_secondary));
        }
        if !host.is_empty() {
            runs.push((host, th.link));
        }
        if !rest.is_empty() {
            runs.push((rest, th.text_primary.with_alpha_override(225)));
        }
        c.draw_colored_runs_wrapped(&runs, body, FontRole::Mono11);
    } else {
        let snippet = truncate_chars(&item.content, 2000);
        c.draw_text(
            &snippet,
            body,
            FontRole::Ui12,
            th.text_primary,
            TextAlign::Left,
            false,
        );
    }

    // 3. Footer bar
    let footer_r = RectF::new(card_r.x, card_r.y + card_r.h - footer_h, card_r.w, footer_h);
    c.fill_rect(footer_r, th.spec.header.with_alpha(230));
    c.draw_line(
        card_r.x,
        footer_r.y + 0.5,
        card_r.x + card_r.w,
        footer_r.y + 0.5,
        1.0,
        th.border.with_alpha_override(160),
    );

    let meta_left = if item.is_image() {
        if let Some((w, h)) = img_dims {
            format!("{w} × {h} px")
        } else {
            item.summary.clone()
        }
    } else if item.is_file() {
        let count = item
            .content
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .count();
        tr_fmt1(lang, "PreviewFilesCount", count)
    } else {
        let chars = item.content.chars().count();
        let lines = item.content.lines().count().max(1);
        tr_fmt2(lang, "PreviewCharsLines", chars, lines)
    };
    c.draw_text(
        &meta_left,
        RectF::new(footer_r.x + 12.0, footer_r.y, footer_r.w * 0.65, footer_h),
        FontRole::Ui105,
        th.text_secondary,
        TextAlign::Left,
        true,
    );

    if !note_text.is_empty() {
        let nr = RectF::new(
            card_r.x + 12.0,
            footer_r.y - 22.0,
            (card_r.w - 24.0).max(20.0),
            18.0,
        );
        c.fill_rounded(nr, 4.0, th.accent_soft);
        let one_line = note_text.replace(['\r', '\n'], " ");
        c.draw_text(
            &one_line,
            RectF::new(nr.x + 6.0, nr.y, (nr.w - 12.0).max(16.0), nr.h),
            FontRole::Ui105,
            th.accent,
            TextAlign::Left,
            true,
        );
    }

    if item.has_custom_tag() {
        c.draw_text(
            &format!("#{}", item.custom_tag),
            RectF::new(footer_r.x + footer_r.w - 112.0, footer_r.y, 100.0, footer_h),
            FontRole::Ui105Med,
            th.accent,
            TextAlign::Right,
            true,
        );
    }

    if masked_clip {
        c.pop_rounded_clip();
    }

    c.stroke_rounded(
        card_r.inset(0.5),
        CARD_RADIUS,
        1.0,
        th.accent.with_alpha_override(115),
    );
}
