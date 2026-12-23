use domain::i18n::{tr, tr_fmt1, tr_fmt2};
use domain::theme::Rgba;

use crate::contracts::{
    ActiveOverlay, CardViewItem, FocusedField, SidebarView, UiCommand, UpdateUiPhase,
};
use crate::gfx::{Canvas, FontRole, RectF, TextAlign};
use crate::views::icons::{draw_icon, IconKind};
use crate::views::settings_view::{draw_settings_back_button, draw_settings_view};
use crate::views::widgets::{
    draw_brand_logo, draw_card, draw_external_batch_bar, draw_icon_btn, draw_multi_select_bar,
    draw_pill_btn, draw_scrollbar, draw_search_input, draw_text_input, draw_toast,
    draw_update_blink_dot, draw_window_chrome, multi_select_bar_height, RgbaAlphaExt, ThemeRuntime,
};
use crate::views::ViewCtx;

pub const SIDEBAR_CARD_GAP: f32 = 8.0;

fn sidebar_visual_lines(content: &str, max_lines: usize) -> usize {
    let mut visual_lines = 0usize;
    for line in content.lines() {
        let units: f32 = line
            .chars()
            .map(|ch| if ch.is_ascii() { 1.0 } else { 1.85 })
            .sum();
        visual_lines += (units / 42.0).ceil().max(1.0) as usize;
        if visual_lines >= max_lines {
            break;
        }
    }
    visual_lines.max(1).min(max_lines)
}

pub fn card_height_sidebar_for_density(
    item: &CardViewItem,
    density: domain::models::CardDensity,
) -> f32 {
    use domain::models::CardDensity;
    let base = match density {
        CardDensity::Compact => {
            if item.is_image() {
                if item.has_ocr_text() {
                    96.0
                } else {
                    84.0
                }
            } else if item.is_file() {
                76.0
            } else if domain::card_meta::parse_color_swatch(&item.content).is_some() {
                82.0
            } else if item.sensitive.is_some()
                || domain::card_meta::extract_single_line_url(&item.content).is_some()
            {
                70.0
            } else if item.is_code() {
                84.0
            } else {
                64.0
            }
        }
        CardDensity::Standard => {
            if item.is_image() {
                if item.has_ocr_text() {
                    144.0
                } else {
                    124.0
                }
            } else if item.is_file() {
                78.0
            } else if domain::card_meta::parse_color_swatch(&item.content).is_some() {
                86.0
            } else if item.sensitive.is_some()
                || domain::card_meta::extract_single_line_url(&item.content).is_some()
            {
                76.0
            } else if item.is_code() {
                110.0
            } else {
                match sidebar_visual_lines(&item.content, 3) {
                    1 => 70.0,
                    2 => 86.0,
                    _ => 104.0,
                }
            }
        }
        CardDensity::Comfortable => {
            if item.is_image() {
                if item.has_ocr_text() {
                    164.0
                } else {
                    146.0
                }
            } else if item.is_file() {
                122.0
            } else if domain::card_meta::parse_color_swatch(&item.content).is_some() {
                100.0
            } else if item.sensitive.is_some()
                || domain::card_meta::extract_single_line_url(&item.content).is_some()
            {
                90.0
            } else if item.is_code() {
                142.0
            } else {
                match sidebar_visual_lines(&item.content, 5) {
                    1 => 78.0,
                    2 => 94.0,
                    3 => 110.0,
                    4 => 124.0,
                    _ => 136.0,
                }
            }
        }
    };
    if !item.note.trim().is_empty() {
        base + 20.0
    } else {
        base
    }
}

pub fn card_height_sidebar(item: &CardViewItem) -> f32 {
    card_height_sidebar_for_density(item, domain::models::CardDensity::Standard)
}

pub fn render_sidebar(
    c: &mut Canvas<'_>,
    model: &crate::contracts::UiRenderModel<'_>,
    out: &mut crate::contracts::FrameLayoutOutput,
    dip_w: f32,
    dip_h: f32,
    hover_pt: Option<(f32, f32)>,
) {
    let mut st = ViewCtx::new(model, out);
    render_sidebar_inner(c, &mut st, dip_w, dip_h, hover_pt);
    st.finish();
}

fn render_sidebar_inner(
    c: &mut Canvas<'_>,
    st: &mut ViewCtx<'_, '_>,
    dip_w: f32,
    dip_h: f32,
    hover_pt: Option<(f32, f32)>,
) {
    st.begin_frame();
    st.hovered_card_idx = None;
    st.hovered_card_rect = None;
    let th = ThemeRuntime::from_state(st);
    let bounds = RectF::new(0.0, 0.0, dip_w, dip_h);

    draw_window_chrome(c, st, &th, bounds, 0.0);

    // Top bar (46px)
    let header_h = 46.0;
    let header_r = RectF::new(0.0, 0.0, dip_w, header_h);
    c.fill_rect(header_r, th.header_bg);
    c.draw_line(0.0, header_h - 0.5, dip_w, header_h - 0.5, 1.0, th.border);

    let lang = st.lang().to_string();
    if st.sidebar_view == SidebarView::Settings {
        // Settings header: tactile [< 返回] pill button + Title + live APP_VERSION
        let back_r = RectF::new(10.0, 9.0, 66.0, 28.0);
        draw_settings_back_button(c, st, &th, back_r, &lang, hover_pt);

        c.draw_text(
            tr(&lang, "SettingsTitle"),
            RectF::new(86.0, 0.0, 140.0, header_h),
            FontRole::Title13Semi,
            th.text_primary,
            TextAlign::Left,
            true,
        );
        let ver_badge = format!("v{}", domain::APP_VERSION);
        let ver_r = RectF::new(dip_w - 86.0, 9.0, 74.0, 28.0);
        let ver_hov = hover_pt.map(|(x, y)| ver_r.contains(x, y)).unwrap_or(false);
        if ver_hov {
            c.fill_rounded(ver_r, 6.0, th.card_hover);
        }
        c.draw_text(
            &ver_badge,
            RectF::new(ver_r.x, ver_r.y, ver_r.w - 12.0, ver_r.h),
            FontRole::Mono10,
            if ver_hov {
                th.accent
            } else {
                th.text_secondary
            },
            TextAlign::Right,
            true,
        );
        if st.update.has_available {
            draw_update_blink_dot(
                c,
                ver_r.x + ver_r.w - 5.0,
                ver_r.y + ver_r.h * 0.5,
                st.update.blink_on,
            );
        }
        st.push_hit(ver_r, UiCommand::OpenUpdateOverlay, true);
    } else {
        // Unified brand mark + title (matches Centered & Settings headers)
        draw_brand_logo(c, 12.0, 13.0);
        let label = tr(&lang, "SidebarClipboard");
        c.draw_text(
            label,
            RectF::new(40.0, 0.0, (dip_w - 160.0).max(60.0), header_h),
            FontRole::Title13Semi,
            th.text_primary,
            TextAlign::Left,
            true,
        );

        // Right chrome buttons: LAN Phone, Quick Theme (Light/Dark), Pin, Settings (sliders icon)
        let btn_y = 11.0;
        let bs = 24.0;
        let gap = 3.0;
        let set_r = RectF::new(dip_w - 8.0 - bs, btn_y, bs, bs);
        let pin_r = RectF::new(set_r.x - gap - bs, btn_y, bs, bs);
        let thm_r = RectF::new(pin_r.x - gap - bs, btn_y, bs, bs);
        let lan_r = RectF::new(thm_r.x - gap - bs, btn_y, bs, bs);

        draw_icon_btn(
            c,
            st,
            &th,
            lan_r,
            IconKind::Phone,
            st.lan.is_some_and(|l| l.port != 0),
            false,
            hover_pt.map(|(x, y)| lan_r.contains(x, y)).unwrap_or(false),
            UiCommand::ToggleLanOverlay,
        );
        draw_icon_btn(
            c,
            st,
            &th,
            thm_r,
            if th.spec.is_light {
                IconKind::Moon
            } else {
                IconKind::Sun
            },
            false,
            false,
            hover_pt.map(|(x, y)| thm_r.contains(x, y)).unwrap_or(false),
            UiCommand::QuickToggleTheme,
        );
        draw_icon_btn(
            c,
            st,
            &th,
            pin_r,
            IconKind::Pin,
            st.is_pinned,
            false,
            hover_pt.map(|(x, y)| pin_r.contains(x, y)).unwrap_or(false),
            UiCommand::TogglePinWindow,
        );
        draw_icon_btn(
            c,
            st,
            &th,
            set_r,
            IconKind::Settings,
            false,
            false,
            hover_pt.map(|(x, y)| set_r.contains(x, y)).unwrap_or(false),
            UiCommand::OpenSettings,
        );
        if st.update.has_available {
            draw_update_blink_dot(
                c,
                set_r.x + set_r.w - 3.5,
                set_r.y + 3.5,
                st.update.blink_on,
            );
        }
    }

    // Footer (30px)
    let footer_h = 30.0;
    let footer_r = RectF::new(0.0, dip_h - footer_h, dip_w, footer_h);
    let content_r = RectF::new(
        0.0,
        header_h,
        dip_w,
        (dip_h - header_h - footer_h).max(40.0),
    );

    match st.sidebar_view {
        SidebarView::Clipboard => draw_sidebar_clipboard(c, st, &th, content_r, hover_pt),
        SidebarView::Settings => draw_settings_view(c, st, &th, content_r, hover_pt),
    }

    // Footer bar
    c.fill_rect(footer_r, th.header_bg);
    c.draw_line(
        0.0,
        footer_r.y + 0.5,
        dip_w,
        footer_r.y + 0.5,
        1.0,
        th.border,
    );
    let count_str = tr_fmt1(&lang, "SidebarRecordCount", st.cards.len());
    let count_w = c.gfx.measure_text_width(&count_str, FontRole::Ui105);
    c.draw_text(
        &count_str,
        RectF::new(12.0, footer_r.y, count_w + 4.0, footer_h),
        FontRole::Ui105,
        th.text_secondary,
        TextAlign::Left,
        true,
    );
    let dot_x = 12.0 + count_w + 6.0;
    c.draw_text(
        "·",
        RectF::new(dot_x, footer_r.y, 10.0, footer_h),
        FontRole::Ui105,
        th.text_secondary,
        TextAlign::Center,
        true,
    );
    let mem_str = st.memory_text;
    let mem_w = c.gfx.measure_text_width(mem_str, FontRole::Mono10) + 10.0;
    let mem_r = RectF::new(dot_x + 10.0, footer_r.y + 4.0, mem_w, footer_h - 8.0);
    let mem_h = hover_pt.map(|(x, y)| mem_r.contains(x, y)).unwrap_or(false);
    if mem_h {
        c.fill_rounded(mem_r, 4.0, th.card_hover);
    }
    c.draw_text(
        mem_str,
        mem_r,
        FontRole::Mono10,
        if mem_h { th.accent } else { th.text_secondary },
        TextAlign::Center,
        true,
    );
    st.push_hit(mem_r, UiCommand::TrimMemoryNow, true);

    let hk_label = format_toggle_hotkey_label(st.settings, &lang);
    let hk_w = (c.gfx.measure_text_width(&hk_label, FontRole::Mono10) + 4.0).max(52.0);
    c.draw_text(
        &hk_label,
        RectF::new(dip_w - 12.0 - hk_w, footer_r.y, hk_w, footer_h),
        FontRole::Mono10,
        th.text_secondary.with_alpha_override(170),
        TextAlign::Right,
        true,
    );

    // Modals / Overlays
    draw_active_overlay(c, st, &th, bounds, hover_pt);

    // Floating Toast
    draw_toast(c, st, &th, bounds);
}

fn draw_sidebar_clipboard(
    c: &mut Canvas<'_>,
    st: &mut ViewCtx<'_, '_>,
    th: &ThemeRuntime,
    area: RectF,
    hover_pt: Option<(f32, f32)>,
) {
    let lang = st.lang().to_string();
    let pad = 12.0;
    let mut y = area.y + 10.0;

    // Search row + [In-app Multi-Select] + [External Batch Collect] + [Scratchpad]
    let search_h = 32.0;
    let btn_w = 28.0;
    let btn_gap = 4.0;
    let tools_w = btn_w * 3.0 + btn_gap * 2.0;
    let search_r = RectF::new(
        area.x + pad,
        y,
        (area.w - pad * 2.0 - tools_w - 6.0).max(110.0),
        search_h,
    );
    let search_state = st.search_input;
    draw_search_input(
        c,
        st,
        th,
        search_r,
        &search_state,
        tr(&lang, "SidebarSearchPlaceholder"),
        hover_pt,
    );

    let multi_r = RectF::new(search_r.x + search_r.w + 6.0, y, btn_w, search_h);
    let ext_r = RectF::new(multi_r.x + btn_w + btn_gap, y, btn_w, search_h);
    let note_r = RectF::new(ext_r.x + btn_w + btn_gap, y, btn_w, search_h);

    let multi_active = st.multi_select_mode || !st.selected_card_ids.is_empty();
    draw_icon_btn(
        c,
        st,
        th,
        multi_r,
        IconKind::CheckSquare,
        multi_active,
        false,
        hover_pt
            .map(|(x, y)| multi_r.contains(x, y))
            .unwrap_or(false),
        UiCommand::ToggleMultiSelectMode,
    );
    draw_icon_btn(
        c,
        st,
        th,
        ext_r,
        IconKind::LayersPlus,
        st.external_batch_active,
        false,
        hover_pt.map(|(x, y)| ext_r.contains(x, y)).unwrap_or(false),
        UiCommand::ToggleExternalBatch,
    );
    draw_icon_btn(
        c,
        st,
        th,
        note_r,
        IconKind::Note,
        st.scratchpad_expanded,
        false,
        hover_pt
            .map(|(x, y)| note_r.contains(x, y))
            .unwrap_or(false),
        UiCommand::ToggleScratchpad,
    );
    y += search_h + 8.0;

    // Filter pills row
    let pills_r = RectF::new(area.x + pad, y, area.w - pad * 2.0, 26.0);
    draw_category_pills(c, st, th, pills_r, hover_pt);
    y += 34.0;

    // External Batch Copy active status banner
    if st.external_batch_active {
        let eb_h = 32.0;
        let eb_r = RectF::new(area.x + pad, y, area.w - pad * 2.0, eb_h);
        draw_external_batch_bar(c, st, th, eb_r, hover_pt);
        y += eb_h + 8.0;
    }

    // In-app Multi-Select action bar
    if st.multi_select_mode || !st.selected_card_ids.is_empty() {
        let bar_w = area.w - pad * 2.0;
        let ms_h = multi_select_bar_height(bar_w);
        let ms_r = RectF::new(area.x + pad, y, bar_w, ms_h);
        draw_multi_select_bar(c, st, th, ms_r, hover_pt);
        y += ms_h + 8.0;
    }

    // Collapsible Scratchpad
    if st.scratchpad_expanded {
        let sp_h = 84.0;
        let sp_r = RectF::new(area.x + pad, y, area.w - pad * 2.0, sp_h);
        c.fill_rounded(sp_r, 8.0, th.card_bg);
        c.stroke_rounded(sp_r.inset(0.5), 8.0, 1.0, th.border);
        let sp_hdr_r = RectF::new(sp_r.x, sp_r.y, sp_r.w - 96.0, 24.0);
        st.push_hit(sp_hdr_r, UiCommand::ToggleScratchpad, true);
        c.draw_text(
            tr(&lang, "ScratchpadTitle"),
            RectF::new(sp_r.x + 10.0, sp_r.y + 4.0, 80.0, 20.0),
            FontRole::Ui105,
            th.text_secondary,
            TextAlign::Left,
            true,
        );
        let copy_r = RectF::new(sp_r.x + sp_r.w - 92.0, sp_r.y + 4.0, 42.0, 19.0);
        let clr_r = RectF::new(sp_r.x + sp_r.w - 46.0, sp_r.y + 4.0, 40.0, 19.0);
        draw_pill_btn(
            c,
            st,
            th,
            copy_r,
            tr(&lang, "ScratchpadCopy"),
            false,
            false,
            false,
            hover_pt
                .map(|(x, y)| copy_r.contains(x, y))
                .unwrap_or(false),
            UiCommand::CopyScratchpad,
        );
        draw_pill_btn(
            c,
            st,
            th,
            clr_r,
            tr(&lang, "ScratchpadClear"),
            false,
            false,
            false,
            hover_pt.map(|(x, y)| clr_r.contains(x, y)).unwrap_or(false),
            UiCommand::ClearScratchpad,
        );
        let input_r = RectF::new(sp_r.x + 6.0, sp_r.y + 26.0, sp_r.w - 12.0, sp_h - 32.0);
        let sp_state = st.scratchpad_input;
        draw_text_input(
            c,
            st,
            th,
            input_r,
            FocusedField::Scratchpad,
            &sp_state,
            tr(&lang, "ScratchpadPlaceholder"),
            None,
            true,
        );
        y += sp_h + 8.0;
    }

    // Paste Queue bar
    if !st.paste_queue.is_empty() {
        let q_h = 30.0;
        let q_r = RectF::new(area.x + pad, y, area.w - pad * 2.0, q_h);
        c.fill_rounded(q_r, 7.0, th.accent_soft);
        c.stroke_rounded(q_r.inset(0.5), 7.0, 1.0, th.accent.with_alpha_override(90));
        let q_lbl = tr_fmt1(&lang, "QueueCount", st.paste_queue.len());
        c.draw_text(
            &q_lbl,
            RectF::new(q_r.x + 10.0, q_r.y, 110.0, q_h),
            FontRole::Ui115Med,
            th.accent,
            TextAlign::Left,
            true,
        );
        let next_r = RectF::new(q_r.x + q_r.w - 108.0, q_r.y + 4.0, 58.0, 22.0);
        let clr_r = RectF::new(q_r.x + q_r.w - 46.0, q_r.y + 4.0, 40.0, 22.0);
        draw_pill_btn(
            c,
            st,
            th,
            next_r,
            tr(&lang, "QueuePasteNext"),
            false,
            true,
            false,
            hover_pt
                .map(|(x, y)| next_r.contains(x, y))
                .unwrap_or(false),
            UiCommand::PasteNextQueue,
        );
        draw_pill_btn(
            c,
            st,
            th,
            clr_r,
            tr(&lang, "QueueClear"),
            false,
            false,
            false,
            hover_pt.map(|(x, y)| clr_r.contains(x, y)).unwrap_or(false),
            UiCommand::ClearQueue,
        );
        y += q_h + 8.0;
    }

    // Virtualized Card List
    let list_r = RectF::new(area.x, y, area.w, (area.y + area.h - y).max(40.0));
    let gap = SIDEBAR_CARD_GAP;
    let density = st.settings.card_density;
    let total_h: f32 = st
        .cards
        .iter()
        .map(|it| card_height_sidebar_for_density(it, density) + gap)
        .sum::<f32>()
        + 10.0;
    st.list_max_scroll = (total_h - list_r.h).max(0.0);
    st.list_scroll_y = st.list_scroll_y.clamp(0.0, st.list_max_scroll);

    c.push_clip(list_r);
    st.push_hit_clip(list_r);
    let mut cur_y = list_r.y + 2.0 - st.list_scroll_y;
    let card_w = list_r.w - pad * 2.0;
    let count = st.cards.len();
    for idx in 0..count {
        let ch = card_height_sidebar_for_density(&st.cards[idx], density);
        let next_y = cur_y + ch + gap;
        if cur_y > list_r.y + list_r.h + 20.0 {
            break;
        }
        if cur_y + ch >= list_r.y - 20.0 {
            let cr = RectF::new(list_r.x + pad, cur_y, card_w, ch);
            let card_hover = hover_pt.filter(|&(hx, hy)| list_r.contains(hx, hy));
            draw_card(c, st, th, cr, idx, card_hover, false);
        }
        cur_y = next_y;
    }
    st.pop_hit_clip();
    c.pop_clip();
    draw_scrollbar(c, th, list_r, st.list_scroll_y, st.list_max_scroll);
}

pub fn draw_category_pills(
    c: &Canvas<'_>,
    st: &mut ViewCtx<'_, '_>,
    th: &ThemeRuntime,
    area: RectF,
    hover_pt: Option<(f32, f32)>,
) {
    let lang = st.lang().to_string();
    let built_ins = [
        ("all", tr(&lang, "SidebarFilterAll").to_string()),
        ("favorite", String::new()),
        ("text", tr(&lang, "SidebarFilterText").to_string()),
        ("image", tr(&lang, "SidebarFilterImage").to_string()),
        ("code", tr(&lang, "SidebarFilterCode").to_string()),
        ("pinned", tr(&lang, "SidebarFilterPinned").to_string()),
    ];
    let tags: Vec<String> = st
        .custom_tags
        .iter()
        .map(|t| t.tag_name.to_string())
        .collect();
    let active_cat = st.active_category;

    let plus_w = 24.0;
    let clip_area = RectF::new(area.x, area.y, (area.w - plus_w - 4.0).max(40.0), area.h);
    c.push_clip(clip_area);
    st.push_hit_clip(clip_area);
    let mut x = clip_area.x - st.pills_scroll_x;
    for (cat_id, label) in built_ins {
        if cat_id == "favorite" {
            let pw = 30.0;
            let r = RectF::new(x, clip_area.y, pw, clip_area.h);
            if r.x + r.w >= clip_area.x && r.x <= clip_area.x + clip_area.w {
                let active = active_cat == cat_id;
                let hov = hover_pt
                    .filter(|&(hx, hy)| clip_area.contains(hx, hy))
                    .map(|(hx, hy)| r.contains(hx, hy))
                    .unwrap_or(false);
                let (bg, border, fg) = if active {
                    (
                        th.favorite_soft,
                        th.favorite.with_alpha_override(125),
                        th.favorite,
                    )
                } else if hov {
                    (
                        th.card_hover,
                        th.border,
                        th.favorite.with_alpha_override(220),
                    )
                } else {
                    (th.card_bg, th.border, th.text_secondary)
                };
                c.fill_rounded(r, 7.0, bg);
                c.stroke_rounded(r.inset(0.5), 7.0, 1.0, border);
                draw_icon(
                    c,
                    if active {
                        IconKind::HeartFilled
                    } else {
                        IconKind::Heart
                    },
                    RectF::new(
                        r.x + (r.w - 13.0) * 0.5,
                        r.y + (r.h - 13.0) * 0.5,
                        13.0,
                        13.0,
                    ),
                    fg,
                );
                st.push_hit(r, UiCommand::SelectCategory(cat_id.to_string()), true);
            }
            x += pw + 5.0;
            continue;
        }
        let pw = (c.gfx.measure_text_width(&label, FontRole::Ui115) + 18.0).max(40.0);
        let r = RectF::new(x, clip_area.y, pw, clip_area.h);
        if r.x + r.w >= clip_area.x && r.x <= clip_area.x + clip_area.w {
            let hov = hover_pt
                .filter(|&(hx, hy)| clip_area.contains(hx, hy))
                .map(|(hx, hy)| r.contains(hx, hy))
                .unwrap_or(false);
            draw_pill_btn(
                c,
                st,
                th,
                r,
                &label,
                active_cat == cat_id,
                false,
                false,
                hov,
                UiCommand::SelectCategory(cat_id.to_string()),
            );
        }
        x += pw + 5.0;
    }

    for tag_name in tags {
        let cat_key = format!("tag:{tag_name}");
        let pw = (c.gfx.measure_text_width(&tag_name, FontRole::Ui115) + 18.0).clamp(42.0, 110.0);
        let r = RectF::new(x, clip_area.y, pw, clip_area.h);
        if r.x + r.w >= clip_area.x && r.x <= clip_area.x + clip_area.w {
            let hov = hover_pt
                .filter(|&(hx, hy)| clip_area.contains(hx, hy))
                .map(|(hx, hy)| r.contains(hx, hy))
                .unwrap_or(false);
            draw_pill_btn(
                c,
                st,
                th,
                r,
                &tag_name,
                active_cat == cat_key,
                false,
                false,
                hov,
                UiCommand::SelectCategory(cat_key),
            );
        }
        x += pw + 5.0;
    }
    st.pills_max_scroll_x = ((x + st.pills_scroll_x) - clip_area.x - clip_area.w).max(0.0);
    let is_custom_bg = st
        .settings
        .theme_mode
        .as_str()
        .eq_ignore_ascii_case("Custom")
        && !st.settings.custom_background_image_path.trim().is_empty();
    if st.pills_max_scroll_x > st.pills_scroll_x + 1.0 && !is_custom_bg {
        let fade_w = 24.0_f32.min(clip_area.w * 0.25);
        let fade_r = RectF::new(clip_area.right() - fade_w, clip_area.y, fade_w, clip_area.h);
        c.fill_horizontal_fade(
            fade_r,
            th.spec.canvas.with_alpha(0),
            th.spec.canvas.with_alpha(250),
        );
    }
    st.out.pills_bar_rect = clip_area;
    st.pop_hit_clip();
    c.pop_clip();

    // Pinned '+' add-group button on right edge (always accessible)
    let plus_r = RectF::new(area.x + area.w - plus_w, area.y, plus_w, area.h);
    let plus_hov = hover_pt
        .map(|(hx, hy)| plus_r.contains(hx, hy))
        .unwrap_or(false);
    draw_icon_btn(
        c,
        st,
        th,
        plus_r,
        IconKind::Plus,
        false,
        false,
        plus_hov,
        UiCommand::OpenAddTagOverlay,
    );
}

fn format_toggle_hotkey_label(settings: &domain::models::AppSettings, lang: &str) -> String {
    let modifiers = settings.hotkey_modifiers.trim();
    let key = settings.hotkey_key.trim();
    if modifiers.is_empty() || key.is_empty() {
        tr(lang, "SidebarAltVTip").to_string()
    } else {
        format!("{modifiers}+{key}")
    }
}

pub fn draw_active_overlay(
    c: &Canvas<'_>,
    st: &mut ViewCtx<'_, '_>,
    th: &ThemeRuntime,
    bounds: RectF,
    hover_pt: Option<(f32, f32)>,
) {
    let ov = st.overlay;
    if ov == ActiveOverlay::None || ov == ActiveOverlay::CenteredSettings {
        return;
    }

    // Dim backdrop (catches clicks outside modal)
    c.fill_rect(bounds, Rgba::new(0, 0, 0, 140));
    st.push_hit(bounds, UiCommand::OverlayCancel, false);

    let lang = st.lang().to_string();
    match ov {
        ActiveOverlay::LanSync => {
            let adapters = st.lan.map(|l| l.adapters).unwrap_or(&[]);
            let active_ip = st.lan.map(|l| l.active_ip).unwrap_or("");
            let shown: &[crate::contracts::LanAdapterView] = if adapters.len() > 1 {
                &adapters[..adapters.len().min(6)]
            } else {
                &[]
            };
            let pill_h = 24.0;
            let row_gap = 6.0;
            let col_gap = 6.0;
            let extra_h = if shown.is_empty() {
                0.0
            } else {
                let rows = shown.len().div_ceil(3);
                rows as f32 * pill_h + (rows.saturating_sub(1)) as f32 * row_gap + 6.0
            };

            let mw = (bounds.w - 36.0).clamp(240.0, 312.0);
            let mh = 344.0 + extra_h;
            let mr = RectF::new(
                bounds.x + (bounds.w - mw) * 0.5,
                bounds.y + (bounds.h - mh) * 0.5,
                mw,
                mh,
            );
            c.fill_rounded(mr, 12.0, th.spec.surface.with_alpha(252));
            c.stroke_rounded(mr.inset(0.5), 12.0, 1.0, th.border);
            st.push_hit(mr, UiCommand::FocusField(FocusedField::None), false);

            c.draw_text(
                tr(&lang, "LanSyncTitle"),
                RectF::new(mr.x + 16.0, mr.y + 14.0, mw - 32.0, 22.0),
                FontRole::Title13Semi,
                th.text_primary,
                TextAlign::Center,
                true,
            );
            c.draw_text(
                tr(&lang, "LanSyncSubTitle"),
                RectF::new(mr.x + 16.0, mr.y + 38.0, mw - 32.0, 18.0),
                FontRole::Ui105,
                th.text_secondary,
                TextAlign::Center,
                true,
            );

            if !shown.is_empty() {
                for (row_idx, row) in shown.chunks(3).enumerate() {
                    let row_y = mr.y + 60.0 + row_idx as f32 * (pill_h + row_gap);
                    let pill_w = (mw - 32.0 - col_gap * (row.len() - 1) as f32) / row.len() as f32;
                    for (col_idx, adapter) in row.iter().enumerate() {
                        let px = mr.x + 16.0 + col_idx as f32 * (pill_w + col_gap);
                        let pr = RectF::new(px, row_y, pill_w, pill_h);
                        draw_pill_btn(
                            c,
                            st,
                            th,
                            pr,
                            &adapter.label,
                            adapter.ip == active_ip,
                            false,
                            false,
                            hover_pt.map(|(x, y)| pr.contains(x, y)).unwrap_or(false),
                            UiCommand::LanSelectAdapter(adapter.ip.clone()),
                        );
                    }
                }
            }

            // Render crisp QR vector matrix inside white frame
            let qr_box_s = 164.0;
            let qr_box = RectF::new(
                mr.x + (mw - qr_box_s) * 0.5,
                mr.y + 64.0 + extra_h,
                qr_box_s,
                qr_box_s,
            );
            c.fill_rounded(qr_box, 10.0, Rgba::new(255, 255, 255, 255));
            if let Some(qr) = st.lan.and_then(|l| l.qr) {
                let quiet = 2;
                let total = (qr.size + quiet * 2) as f32;
                let cell = (qr_box_s - 12.0) / total;
                let ox = qr_box.x + 6.0;
                let oy = qr_box.y + 6.0;
                let dark = Rgba::new(0x11, 0x11, 0x14, 255);
                for row in 0..qr.size {
                    for col in 0..qr.size {
                        if qr.get(col, row) {
                            c.fill_rect(
                                RectF::new(
                                    ox + (col + quiet) as f32 * cell,
                                    oy + (row + quiet) as f32 * cell,
                                    cell + 0.35,
                                    cell + 0.35,
                                ),
                                dark,
                            );
                        }
                    }
                }
            }

            let url_str = st.lan_pairing_url();
            c.draw_text(
                &url_str,
                RectF::new(mr.x + 14.0, mr.y + 238.0 + extra_h, mw - 28.0, 20.0),
                FontRole::Mono10,
                th.accent,
                TextAlign::Center,
                true,
            );

            let btn_y1 = mr.y + 266.0 + extra_h;
            let copy_r = RectF::new(mr.x + 16.0, btn_y1, mw - 32.0, 28.0);
            draw_pill_btn(
                c,
                st,
                th,
                copy_r,
                tr(&lang, "LanSyncCopyUrl"),
                false,
                true,
                false,
                hover_pt
                    .map(|(x, y)| copy_r.contains(x, y))
                    .unwrap_or(false),
                UiCommand::LanCopyUrl,
            );
            let btn_y2 = mr.y + 302.0 + extra_h;
            let hw = (mw - 40.0) * 0.5;
            let hide_r = RectF::new(mr.x + 16.0, btn_y2, hw, 28.0);
            let stop_r = RectF::new(mr.x + 24.0 + hw, btn_y2, hw, 28.0);
            draw_pill_btn(
                c,
                st,
                th,
                hide_r,
                tr(&lang, "BtnDone"),
                false,
                false,
                false,
                hover_pt
                    .map(|(x, y)| hide_r.contains(x, y))
                    .unwrap_or(false),
                UiCommand::LanHideOverlay,
            );
            draw_pill_btn(
                c,
                st,
                th,
                stop_r,
                tr(&lang, "LanSyncStopBtn"),
                false,
                false,
                true,
                hover_pt
                    .map(|(x, y)| stop_r.contains(x, y))
                    .unwrap_or(false),
                UiCommand::LanStopService,
            );
        }
        ActiveOverlay::AddTag => {
            let mw = (bounds.w - 36.0).clamp(260.0, 324.0);
            let mh = 250.0;
            let mr = RectF::new(
                bounds.x + (bounds.w - mw) * 0.5,
                bounds.y + (bounds.h - mh) * 0.5,
                mw,
                mh,
            );
            c.fill_rounded(mr, 12.0, th.spec.surface.with_alpha(252));
            c.stroke_rounded(mr.inset(0.5), 12.0, 1.0, th.border);
            st.push_hit(mr, UiCommand::FocusField(FocusedField::None), false);

            c.draw_text(
                tr(&lang, "AddTagDialogTitle"),
                RectF::new(mr.x + 16.0, mr.y + 14.0, mw - 32.0, 22.0),
                FontRole::Title13Semi,
                th.text_primary,
                TextAlign::Left,
                true,
            );
            let name_s = st.add_tag_name;
            let icon_s = st.add_tag_icon;
            let tpl_s = st.add_tag_template;

            draw_text_input(
                c,
                st,
                th,
                RectF::new(mr.x + 16.0, mr.y + 46.0, mw - 92.0, 30.0),
                FocusedField::AddTagName,
                &name_s,
                if lang == "en-US" {
                    "Group name"
                } else {
                    "分组名称"
                },
                None,
                false,
            );
            draw_text_input(
                c,
                st,
                th,
                RectF::new(mr.x + mw - 68.0, mr.y + 46.0, 52.0, 30.0),
                FocusedField::AddTagIcon,
                &icon_s,
                "#",
                None,
                false,
            );
            draw_text_input(
                c,
                st,
                th,
                RectF::new(mr.x + 16.0, mr.y + 86.0, mw - 32.0, 104.0),
                FocusedField::AddTagTemplate,
                &tpl_s,
                if lang == "en-US" {
                    "Optional snippet template ({{date}}, {{input:Name=Default}})"
                } else {
                    "可选短语模板（支持 {{date}}、{{input:字段=默认}}）"
                },
                None,
                true,
            );

            let cancel_r = RectF::new(mr.x + mw - 148.0, mr.y + mh - 42.0, 62.0, 28.0);
            let save_r = RectF::new(mr.x + mw - 78.0, mr.y + mh - 42.0, 62.0, 28.0);
            draw_pill_btn(
                c,
                st,
                th,
                cancel_r,
                tr(&lang, "BtnCancel"),
                false,
                false,
                false,
                hover_pt
                    .map(|(x, y)| cancel_r.contains(x, y))
                    .unwrap_or(false),
                UiCommand::OverlayCancel,
            );
            draw_pill_btn(
                c,
                st,
                th,
                save_r,
                tr(&lang, "BtnSaveTag"),
                false,
                true,
                false,
                hover_pt
                    .map(|(x, y)| save_r.contains(x, y))
                    .unwrap_or(false),
                UiCommand::AddTagSave,
            );
        }
        ActiveOverlay::Update => {
            draw_update_overlay(c, st, th, bounds, hover_pt, &lang);
        }
        ActiveOverlay::ShortcutHelp => {
            draw_shortcut_help_overlay(c, st, th, bounds, hover_pt, &lang);
        }
        ActiveOverlay::None | ActiveOverlay::CenteredSettings => {}
    }
}

pub fn draw_shortcut_help_overlay(
    c: &Canvas<'_>,
    st: &mut ViewCtx<'_, '_>,
    th: &ThemeRuntime,
    bounds: RectF,
    hover_pt: Option<(f32, f32)>,
    lang: &str,
) {
    let wide = bounds.w >= 540.0;
    let pad_x = 16.0;
    let header_h = 44.0;
    let footer_h = 34.0;
    let cols = 2usize;
    let rows = 6usize;
    let row_gap = 6.0;
    let col_gap = if wide { 20.0 } else { 10.0 };
    let row_h = if wide { 30.0 } else { 44.0 };
    let body_pad_y = 12.0;
    let body_h = rows as f32 * row_h + (rows.saturating_sub(1)) as f32 * row_gap;
    let mw = if wide {
        (bounds.w - 80.0).clamp(480.0, 620.0)
    } else {
        (bounds.w - 24.0).clamp(260.0, 336.0)
    };
    let mh = (header_h + body_pad_y * 2.0 + body_h + footer_h).min((bounds.h - 24.0).max(200.0));
    let mr = RectF::new(
        bounds.x + (bounds.w - mw) * 0.5,
        bounds.y + (bounds.h - mh) * 0.5,
        mw,
        mh,
    );

    c.fill_rounded(mr, 12.0, th.spec.surface.with_alpha(252));
    c.stroke_rounded(mr.inset(0.5), 12.0, 1.0, th.border);
    // Swallow clicks inside the modal so only the backdrop/close button cancels.
    st.push_hit(mr, UiCommand::FocusField(FocusedField::None), false);

    c.draw_text(
        tr(lang, "ShortcutHelpTitle"),
        RectF::new(mr.x + pad_x, mr.y, mw - pad_x * 2.0 - 30.0, header_h),
        FontRole::Title13Semi,
        th.text_primary,
        TextAlign::Left,
        true,
    );
    let close_s = 24.0;
    let close_r = RectF::new(
        mr.right() - pad_x + 2.0 - close_s,
        mr.y + (header_h - close_s) * 0.5,
        close_s,
        close_s,
    );
    draw_icon_btn(
        c,
        st,
        th,
        close_r,
        IconKind::Close,
        false,
        false,
        hover_pt
            .map(|(x, y)| close_r.contains(x, y))
            .unwrap_or(false),
        UiCommand::OverlayCancel,
    );
    c.draw_line(
        mr.x + pad_x,
        mr.y + header_h - 0.5,
        mr.right() - pad_x,
        mr.y + header_h - 0.5,
        1.0,
        th.border,
    );

    let wake_hotkey = format_toggle_hotkey_label(st.settings, lang);
    let items: [(String, &'static str); 12] = [
        (wake_hotkey, "ShortcutWakePanel"),
        ("Enter".to_string(), "ShortcutPaste"),
        ("Shift+Enter".to_string(), "ShortcutPastePlain"),
        ("Ctrl+C".to_string(), "ShortcutCopy"),
        ("Ctrl+F".to_string(), "ShortcutSearch"),
        ("Space".to_string(), "ShortcutPreview"),
        ("Ctrl+M".to_string(), "ShortcutEditNote"),
        ("P".to_string(), "ShortcutPinCard"),
        ("Del".to_string(), "ShortcutDelete"),
        ("Ctrl+Z".to_string(), "ShortcutUndoDelete"),
        ("Ctrl+A".to_string(), "ShortcutMultiSelect"),
        ("Ctrl+K".to_string(), "ShortcutHelpOverlay"),
    ];

    let inner_w = mw - pad_x * 2.0;
    let col_w = (inner_w - col_gap * (cols.saturating_sub(1)) as f32) / cols as f32;
    let body_y = mr.y + header_h + body_pad_y;

    for (idx, (hotkey, desc_key)) in items.iter().enumerate() {
        let col = idx / rows;
        let row = idx % rows;
        let cx = mr.x + pad_x + col as f32 * (col_w + col_gap);
        let cy = body_y + row as f32 * (row_h + row_gap);
        let desc = tr(lang, desc_key);

        if wide {
            let badge_w =
                (c.gfx.measure_text_width(hotkey, FontRole::Mono10) + 14.0).clamp(42.0, 112.0);
            let badge_h = 22.0;
            let badge_r = RectF::new(cx, cy + (row_h - badge_h) * 0.5, badge_w, badge_h);
            c.fill_rounded(badge_r, 5.0, th.input_bg);
            c.stroke_rounded(badge_r.inset(0.5), 5.0, 1.0, th.border);
            c.draw_text(
                hotkey,
                badge_r,
                FontRole::Mono10,
                th.text_primary,
                TextAlign::Center,
                true,
            );
            let label_x = badge_r.right() + 10.0;
            let label_w = (cx + col_w - label_x).max(40.0);
            c.draw_text(
                desc,
                RectF::new(label_x, cy, label_w, row_h),
                FontRole::Ui115,
                th.text_secondary,
                TextAlign::Left,
                true,
            );
        } else {
            let badge_w =
                (c.gfx.measure_text_width(hotkey, FontRole::Mono10) + 12.0).clamp(32.0, col_w);
            let badge_h = 20.0;
            let badge_r = RectF::new(cx, cy + 2.0, badge_w, badge_h);
            c.fill_rounded(badge_r, 5.0, th.input_bg);
            c.stroke_rounded(badge_r.inset(0.5), 5.0, 1.0, th.border);
            c.draw_text(
                hotkey,
                badge_r,
                FontRole::Mono10,
                th.text_primary,
                TextAlign::Center,
                true,
            );
            c.draw_text(
                desc,
                RectF::new(cx, badge_r.bottom() + 2.0, col_w, 18.0),
                FontRole::Ui105,
                th.text_secondary,
                TextAlign::Left,
                true,
            );
        }
    }

    let footer_y = mr.bottom() - footer_h;
    c.draw_line(
        mr.x + pad_x,
        footer_y + 0.5,
        mr.right() - pad_x,
        footer_y + 0.5,
        1.0,
        th.border,
    );
    c.draw_text(
        tr(lang, "ShortcutHelpCloseHint"),
        RectF::new(mr.x + pad_x, footer_y, inner_w, footer_h),
        FontRole::Ui10,
        th.text_secondary,
        TextAlign::Center,
        true,
    );
}

fn format_bytes_human(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn draw_update_overlay(
    c: &Canvas<'_>,
    st: &mut ViewCtx<'_, '_>,
    th: &ThemeRuntime,
    bounds: RectF,
    hover_pt: Option<(f32, f32)>,
    lang: &str,
) {
    let upd = st.update;
    let mw = (bounds.w - 36.0).clamp(260.0, 344.0);
    let has_notes = !upd.notes.trim().is_empty();
    let mh = if has_notes { 276.0 } else { 206.0 };
    let mr = RectF::new(
        bounds.x + (bounds.w - mw) * 0.5,
        bounds.y + (bounds.h - mh) * 0.5,
        mw,
        mh,
    );
    c.fill_rounded(mr, 12.0, th.spec.surface.with_alpha(252));
    c.stroke_rounded(mr.inset(0.5), 12.0, 1.0, th.border);
    st.push_hit(mr, UiCommand::FocusField(FocusedField::None), false);

    let title = if upd.has_available {
        tr_fmt1(lang, "UpdateAvailableFmt", upd.version)
    } else {
        tr(lang, "UpdateSectionTitle").to_string()
    };
    c.draw_text(
        &title,
        RectF::new(mr.x + 16.0, mr.y + 14.0, mw - 96.0, 22.0),
        FontRole::Title13Semi,
        th.text_primary,
        TextAlign::Left,
        true,
    );

    let kind_lbl = tr(lang, upd.install_kind_key);
    let kind_w = (c.gfx.measure_text_width(kind_lbl, FontRole::Ui10) + 14.0).clamp(44.0, 76.0);
    let kind_r = RectF::new(mr.x + mw - 16.0 - kind_w, mr.y + 16.0, kind_w, 18.0);
    c.fill_rounded(kind_r, 5.0, th.accent_soft);
    c.draw_text(
        kind_lbl,
        kind_r,
        FontRole::Ui10,
        th.accent,
        TextAlign::Center,
        true,
    );

    let cur_line = format!(
        "v{} -> {}",
        domain::APP_VERSION,
        if upd.version.is_empty() {
            format!("v{}", domain::APP_VERSION)
        } else {
            format!("v{}", upd.version)
        }
    );
    c.draw_text(
        &cur_line,
        RectF::new(mr.x + 16.0, mr.y + 38.0, mw - 32.0, 16.0),
        FontRole::Mono10,
        th.text_secondary,
        TextAlign::Left,
        true,
    );

    let mut cur_y = mr.y + 60.0;
    if has_notes {
        let notes_r = RectF::new(mr.x + 16.0, cur_y, mw - 32.0, 78.0);
        c.fill_rounded(notes_r, 7.0, th.input_bg);
        c.stroke_rounded(notes_r.inset(0.5), 7.0, 1.0, th.border);
        let preview_notes: String = upd.notes.trim().chars().take(240).collect();
        c.draw_text_wrapped(
            &preview_notes,
            RectF::new(
                notes_r.x + 8.0,
                notes_r.y + 6.0,
                notes_r.w - 16.0,
                notes_r.h - 12.0,
            ),
            FontRole::Ui105,
            th.text_secondary,
            TextAlign::Left,
            false,
        );
        cur_y += 88.0;
    }

    // Status + Progress bar
    let status_line = match upd.phase {
        UpdateUiPhase::Downloading => {
            let dl = format_bytes_human(upd.downloaded_bytes);
            let total_s = upd
                .total_bytes
                .map(format_bytes_human)
                .unwrap_or_else(|| "?".to_string());
            let spd = if upd.speed_bps > 0 {
                format!(" · {}/s", format_bytes_human(upd.speed_bps))
            } else {
                String::new()
            };
            format!("{dl} / {total_s}{spd}")
        }
        UpdateUiPhase::Reconnecting => tr_fmt2(
            lang,
            "UpdateStatusReconnectingFmt",
            upd.reconnect_attempt,
            upd.reconnect_max,
        ),
        _ if !upd.status_message.is_empty() => upd.status_message.to_string(),
        _ => String::new(),
    };
    if !status_line.is_empty() {
        c.draw_text(
            &status_line,
            RectF::new(mr.x + 16.0, cur_y, mw - 32.0, 18.0),
            FontRole::Ui105,
            if upd.phase == UpdateUiPhase::Failed {
                th.danger
            } else {
                th.text_secondary
            },
            TextAlign::Left,
            true,
        );
    }
    cur_y += 22.0;

    let ratio = match upd.phase {
        UpdateUiPhase::ReadyToInstall => 1.0,
        UpdateUiPhase::Downloading | UpdateUiPhase::Reconnecting | UpdateUiPhase::Verifying => {
            match upd.total_bytes {
                Some(total) if total > 0 => {
                    (upd.downloaded_bytes as f32 / total as f32).clamp(0.0, 1.0)
                }
                _ => 0.0,
            }
        }
        _ => 0.0,
    };
    let show_bar = matches!(
        upd.phase,
        UpdateUiPhase::Downloading
            | UpdateUiPhase::Reconnecting
            | UpdateUiPhase::Verifying
            | UpdateUiPhase::ReadyToInstall
            | UpdateUiPhase::Failed
    ) && (upd.downloaded_bytes > 0 || upd.phase != UpdateUiPhase::Failed);
    if show_bar {
        let bar_r = RectF::new(mr.x + 16.0, cur_y + 4.0, mw - 58.0, 8.0);
        c.fill_rounded(bar_r, 4.0, th.input_bg);
        if ratio > 0.0 {
            let fill_w = (bar_r.w * ratio).max(8.0);
            c.fill_rounded(
                RectF::new(bar_r.x, bar_r.y, fill_w, bar_r.h),
                4.0,
                th.accent,
            );
        }
        let pct_str = format!("{}%", (ratio * 100.0).round() as u32);
        c.draw_text(
            &pct_str,
            RectF::new(mr.x + mw - 52.0, cur_y, 36.0, 16.0),
            FontRole::Mono10,
            th.text_secondary,
            TextAlign::Right,
            true,
        );
    }

    // Action buttons row
    let btn_y = mr.y + mh - 42.0;
    let hov = |r: RectF| hover_pt.map(|(x, y)| r.contains(x, y)).unwrap_or(false);
    match upd.phase {
        UpdateUiPhase::Checking => {
            let bw2 = (mw - 40.0) * 0.5;
            let rel_r = RectF::new(mr.x + 16.0, btn_y, bw2, 28.0);
            let close_r = RectF::new(rel_r.x + bw2 + 8.0, btn_y, bw2, 28.0);
            draw_pill_btn(
                c,
                st,
                th,
                rel_r,
                tr(lang, "BtnGithubReleases"),
                false,
                false,
                false,
                hov(rel_r),
                UiCommand::OpenUpdateInBrowser,
            );
            draw_pill_btn(
                c,
                st,
                th,
                close_r,
                tr(lang, "BtnLater"),
                false,
                false,
                false,
                hov(close_r),
                UiCommand::OverlayCancel,
            );
        }
        UpdateUiPhase::Downloading | UpdateUiPhase::Reconnecting | UpdateUiPhase::Verifying => {
            let cancel_r = RectF::new(mr.x + mw - 108.0, btn_y, 92.0, 28.0);
            draw_pill_btn(
                c,
                st,
                th,
                cancel_r,
                tr(lang, "BtnCancelDownload"),
                false,
                false,
                true,
                hov(cancel_r),
                UiCommand::CancelUpdateDownload,
            );
        }
        UpdateUiPhase::ReadyToInstall => {
            let later_r = RectF::new(mr.x + 16.0, btn_y, 76.0, 28.0);
            let install_r = RectF::new(mr.x + 100.0, btn_y, mw - 116.0, 28.0);
            draw_pill_btn(
                c,
                st,
                th,
                later_r,
                tr(lang, "BtnLater"),
                false,
                false,
                false,
                hov(later_r),
                UiCommand::OverlayCancel,
            );
            draw_pill_btn(
                c,
                st,
                th,
                install_r,
                tr(lang, "BtnInstallAndRestart"),
                false,
                true,
                false,
                hov(install_r),
                UiCommand::InstallUpdateAndRestart,
            );
        }
        UpdateUiPhase::Available => {
            let bw3 = (mw - 48.0) / 3.0;
            let r1 = RectF::new(mr.x + 16.0, btn_y, bw3, 28.0);
            let r2 = RectF::new(r1.x + bw3 + 8.0, btn_y, bw3, 28.0);
            let r3 = RectF::new(r2.x + bw3 + 8.0, btn_y, bw3, 28.0);
            draw_pill_btn(
                c,
                st,
                th,
                r1,
                tr(lang, "BtnLater"),
                false,
                false,
                false,
                hov(r1),
                UiCommand::OverlayCancel,
            );
            draw_pill_btn(
                c,
                st,
                th,
                r2,
                tr(lang, "BtnOpenBrowser"),
                false,
                false,
                false,
                hov(r2),
                UiCommand::OpenUpdateInBrowser,
            );
            draw_pill_btn(
                c,
                st,
                th,
                r3,
                if upd.can_resume {
                    tr(lang, "BtnResumeDownload")
                } else {
                    tr(lang, "BtnUpdateNow")
                },
                false,
                true,
                false,
                hov(r3),
                UiCommand::StartUpdateDownload,
            );
        }
        UpdateUiPhase::Failed => {
            let bw3 = (mw - 48.0) / 3.0;
            let r1 = RectF::new(mr.x + 16.0, btn_y, bw3, 28.0);
            let r2 = RectF::new(r1.x + bw3 + 8.0, btn_y, bw3, 28.0);
            let r3 = RectF::new(r2.x + bw3 + 8.0, btn_y, bw3, 28.0);
            draw_pill_btn(
                c,
                st,
                th,
                r1,
                tr(lang, "BtnLater"),
                false,
                false,
                false,
                hov(r1),
                UiCommand::OverlayCancel,
            );
            draw_pill_btn(
                c,
                st,
                th,
                r2,
                tr(lang, "BtnOpenBrowser"),
                false,
                false,
                false,
                hov(r2),
                UiCommand::OpenUpdateInBrowser,
            );
            let primary_cmd = if upd.has_available {
                UiCommand::StartUpdateDownload
            } else {
                UiCommand::CheckForUpdates
            };
            let primary_lbl = if upd.can_resume && upd.has_available {
                tr(lang, "BtnResumeDownload")
            } else if upd.has_available {
                tr(lang, "BtnUpdateNow")
            } else {
                tr(lang, "BtnCheckUpdate")
            };
            draw_pill_btn(
                c,
                st,
                th,
                r3,
                primary_lbl,
                false,
                true,
                false,
                hov(r3),
                primary_cmd,
            );
        }
        UpdateUiPhase::Idle | UpdateUiPhase::UpToDate => {
            let bw3 = (mw - 48.0) / 3.0;
            let later_r = RectF::new(mr.x + 16.0, btn_y, bw3, 28.0);
            let rel_r = RectF::new(later_r.x + bw3 + 8.0, btn_y, bw3, 28.0);
            let check_r = RectF::new(rel_r.x + bw3 + 8.0, btn_y, bw3, 28.0);
            draw_pill_btn(
                c,
                st,
                th,
                later_r,
                tr(lang, "BtnLater"),
                false,
                false,
                false,
                hov(later_r),
                UiCommand::OverlayCancel,
            );
            draw_pill_btn(
                c,
                st,
                th,
                rel_r,
                tr(lang, "BtnGithubReleases"),
                false,
                false,
                false,
                hov(rel_r),
                UiCommand::OpenUpdateInBrowser,
            );
            draw_pill_btn(
                c,
                st,
                th,
                check_r,
                tr(lang, "BtnCheckUpdate"),
                false,
                true,
                false,
                hov(check_r),
                UiCommand::CheckForUpdates,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use domain::models::{AppSettings, DbStats};
    use win::com::ComGuard;

    use super::*;
    use crate::contracts::{
        FrameLayoutOutput, MediaView, TextBufferView, UiRenderModel, UpdateView,
    };
    use crate::gfx::GfxContext;
    use crate::views::centered_view::render_centered;

    #[test]
    fn toggle_hotkey_label_tracks_settings_and_falls_back() {
        let mut settings = AppSettings::default();
        assert_eq!(format_toggle_hotkey_label(&settings, "zh-CN"), "Alt+V");

        settings.hotkey_modifiers = "Ctrl+Shift".to_string();
        settings.hotkey_key = "V".to_string();
        assert_eq!(
            format_toggle_hotkey_label(&settings, "zh-CN"),
            "Ctrl+Shift+V"
        );

        settings.hotkey_modifiers.clear();
        assert_eq!(format_toggle_hotkey_label(&settings, "en-US"), "Alt+V");
    }

    #[test]
    fn search_input_reserves_trailing_clearance_before_clear_button() {
        let _com = ComGuard::sta();
        let gfx = GfxContext::new().expect("gfx");
        let settings = AppSettings::default();
        let stats = DbStats::default();
        let long_query =
            "very_long_search_query_that_would_otherwise_overlap_the_clear_button_12345";
        let model = UiRenderModel {
            settings: &settings,
            lang: "en-US",
            cards: &[],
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
            focused: FocusedField::Search,
            is_pinned: false,
            search_input: TextBufferView {
                text: long_query,
                cursor: long_query.chars().count(),
                selection: None,
            },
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
            brightness: 80,
            volume: 60,
            vol_muted: false,
            media: MediaView::default(),
            memory_text: "4 MB",
            toast: None,
            lan: None,
            ocr_backfill_progress: None,
            update: UpdateView::default(),
            switch_anims: &[],
            caret_anchor_dip: (0.0, 0.0),
        };

        let mut out_side = FrameLayoutOutput::default();
        gfx.render_offscreen_rgba(360, 620, 1.0, |c| {
            render_sidebar(c, &model, &mut out_side, 360.0, 620.0, None);
        })
        .expect("render sidebar");
        let side_clr = out_side
            .hit_zones
            .iter()
            .find(|z| matches!(z.command, UiCommand::ClearSearch))
            .expect("sidebar ClearSearch hit zone");
        assert!(
            out_side.caret_anchor_dip.0 <= side_clr.rect.x,
            "sidebar caret {} must stay left of clear button {}",
            out_side.caret_anchor_dip.0,
            side_clr.rect.x
        );

        let mut out_center = FrameLayoutOutput::default();
        gfx.render_offscreen_rgba(860, 580, 1.0, |c| {
            render_centered(c, &model, &mut out_center, 860.0, 580.0, None);
        })
        .expect("render centered");
        let center_clr = out_center
            .hit_zones
            .iter()
            .find(|z| matches!(z.command, UiCommand::ClearSearch))
            .expect("centered ClearSearch hit zone");
        assert!(
            out_center.caret_anchor_dip.0 <= center_clr.rect.x,
            "centered caret {} must stay left of clear button {}",
            out_center.caret_anchor_dip.0,
            center_clr.rect.x
        );
    }

    #[test]
    fn favorite_pill_sits_between_all_and_text_and_update_overlay_renders() {
        let _com = ComGuard::sta();
        let gfx = GfxContext::new().expect("gfx");
        let settings = AppSettings::default();
        let stats = DbStats::default();
        let update = crate::contracts::UpdateView {
            phase: UpdateUiPhase::Downloading,
            has_available: true,
            blink_on: true,
            version: "0.2.0",
            install_kind_key: "UpdateInstallKindPortable",
            notes: "Bug fixes and improvements",
            downloaded_bytes: 512 * 1024,
            total_bytes: Some(1024 * 1024),
            speed_bps: 256 * 1024,
            reconnect_attempt: 0,
            reconnect_max: 5,
            status_message: "Downloading",
            can_resume: false,
            html_url: "https://github.com/ISuuuu/ClipVertex/releases",
        };
        let model = UiRenderModel {
            settings: &settings,
            lang: "zh-CN",
            cards: &[],
            custom_tags: &[],
            stats: &stats,
            paste_queue: &[],
            external_batch_items: &[],
            revealed_masks: &[],
            active_category: "favorite",
            selected_index: 0,
            hovered_card_idx: None,
            hovered_card_rect: None,
            multi_select_mode: false,
            selected_card_ids: &[],
            external_batch_active: false,
            sidebar_view: SidebarView::Clipboard,
            settings_tab: crate::contracts::SettingsTab::General,
            overlay: ActiveOverlay::Update,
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
            brightness: 80,
            volume: 60,
            vol_muted: false,
            media: MediaView::default(),
            memory_text: "4 MB",
            toast: None,
            lan: None,
            ocr_backfill_progress: None,
            update,
            switch_anims: &[],
            caret_anchor_dip: (0.0, 0.0),
        };

        let mut out = FrameLayoutOutput::default();
        gfx.render_offscreen_rgba(360, 620, 1.0, |c| {
            render_sidebar(c, &model, &mut out, 360.0, 620.0, None);
        })
        .expect("render sidebar with update overlay");

        let find_cat = |name: &str| {
            out.hit_zones
                .iter()
                .find(|z| z.command == UiCommand::SelectCategory(name.to_string()))
                .expect("category hit")
                .rect
        };
        let all_r = find_cat("all");
        let fav_r = find_cat("favorite");
        let text_r = find_cat("text");
        assert!(all_r.x < fav_r.x && fav_r.x < text_r.x);
        assert!(out
            .hit_zones
            .iter()
            .any(|z| z.command == UiCommand::CancelUpdateDownload));

        let mut model_settings = model;
        model_settings.sidebar_view = SidebarView::Settings;
        model_settings.settings_tab = crate::contracts::SettingsTab::About;
        model_settings.overlay = ActiveOverlay::None;
        let mut out_settings_top = FrameLayoutOutput::default();
        gfx.render_offscreen_rgba(360, 620, 1.0, |c| {
            render_sidebar(
                c,
                &model_settings,
                &mut out_settings_top,
                360.0,
                620.0,
                None,
            );
        })
        .expect("render settings top");
        model_settings.settings_scroll_y = out_settings_top.settings_max_scroll;
        let mut out_settings = FrameLayoutOutput::default();
        gfx.render_offscreen_rgba(360, 620, 1.0, |c| {
            render_sidebar(c, &model_settings, &mut out_settings, 360.0, 620.0, None);
        })
        .expect("render settings scrolled");
        assert!(out_settings
            .hit_zones
            .iter()
            .any(|z| z.command == UiCommand::OpenUpdateInBrowser));

        let mut model_up_to_date = model_settings;
        model_up_to_date.sidebar_view = SidebarView::Clipboard;
        model_up_to_date.overlay = ActiveOverlay::Update;
        model_up_to_date.update = crate::contracts::UpdateView {
            phase: UpdateUiPhase::UpToDate,
            status_message: "Up to date",
            ..crate::contracts::UpdateView::default()
        };
        let mut out_up_to_date = FrameLayoutOutput::default();
        gfx.render_offscreen_rgba(360, 620, 1.0, |c| {
            render_sidebar(
                c,
                &model_up_to_date,
                &mut out_up_to_date,
                360.0,
                620.0,
                None,
            );
        })
        .expect("render up-to-date update overlay");
        assert!(out_up_to_date
            .hit_zones
            .iter()
            .any(|z| z.command == UiCommand::OpenUpdateInBrowser));
        assert!(out_up_to_date
            .hit_zones
            .iter()
            .any(|z| z.command == UiCommand::CheckForUpdates));
    }

    #[test]
    fn update_overlay_wraps_long_single_line_notes() {
        let _com = ComGuard::sta();
        let gfx = GfxContext::new().expect("gfx");
        let settings = AppSettings::default();
        let stats = DbStats::default();
        let long_notes = "这是一段非常非常长的单行更新日志内容用于测试侧边栏更新浮层中的预览文本框是否会正确自动换行到第二行与第三行而不会被直接截断导致信息丢失";

        let make_model = |notes: &'static str| UiRenderModel {
            settings: &settings,
            lang: "zh-CN",
            cards: &[],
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
            overlay: ActiveOverlay::Update,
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
            brightness: 80,
            volume: 60,
            vol_muted: false,
            media: MediaView::default(),
            memory_text: "4 MB",
            toast: None,
            lan: None,
            ocr_backfill_progress: None,
            update: crate::contracts::UpdateView {
                phase: UpdateUiPhase::Available,
                has_available: true,
                version: "0.2.3",
                install_kind_key: "UpdateInstallKindPortable",
                notes,
                ..crate::contracts::UpdateView::default()
            },
            switch_anims: &[],
            caret_anchor_dip: (0.0, 0.0),
        };

        let w = 360u32;
        let h = 620u32;
        let mut out_short = FrameLayoutOutput::default();
        let mut out_long = FrameLayoutOutput::default();
        let (_, _, short_img) = gfx
            .render_offscreen_rgba(w, h, 1.0, |c| {
                render_sidebar(
                    c,
                    &make_model("短日志"),
                    &mut out_short,
                    w as f32,
                    h as f32,
                    None,
                );
            })
            .expect("render short overlay notes");
        let (_, _, long_img) = gfx
            .render_offscreen_rgba(w, h, 1.0, |c| {
                render_sidebar(
                    c,
                    &make_model(long_notes),
                    &mut out_long,
                    w as f32,
                    h as f32,
                    None,
                );
            })
            .expect("render long overlay notes");

        // Overlay height is 276 centered in 620 -> mr.y = 172, notes_r starts at 232.
        // Second/third wrapped lines occupy rows y = 256..304.
        let stride = (w as usize) * 4;
        let diff_wrapped_lines: usize = (256..304)
            .map(|y| {
                let row_start = y * stride;
                short_img[row_start..row_start + stride]
                    .iter()
                    .zip(&long_img[row_start..row_start + stride])
                    .filter(|(a, b)| a != b)
                    .count()
            })
            .sum();
        assert!(
            diff_wrapped_lines > 50,
            "expected wrapped lines in update overlay notes box, diff={diff_wrapped_lines}"
        );
    }

    #[test]
    fn lan_overlay_emits_adapter_switcher_hit_zones_when_multiple_adapters() {
        let gfx = crate::gfx::GfxContext::new().expect("GfxContext");
        let settings = AppSettings::default();
        let stats = DbStats::default();
        let adapters = vec![
            crate::contracts::LanAdapterView {
                label: "WLAN".to_string(),
                ip: "192.168.6.133".to_string(),
                is_overlay_vpn: false,
            },
            crate::contracts::LanAdapterView {
                label: "Tailscale".to_string(),
                ip: "100.64.1.2".to_string(),
                is_overlay_vpn: true,
            },
            crate::contracts::LanAdapterView {
                label: "ZeroTier".to_string(),
                ip: "10.147.20.5".to_string(),
                is_overlay_vpn: true,
            },
        ];
        let model = UiRenderModel {
            settings: &settings,
            lang: "zh-CN",
            cards: &[],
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
            overlay: ActiveOverlay::LanSync,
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
            memory_text: "4 MB",
            toast: None,
            lan: Some(crate::contracts::LanView {
                port: 28560,
                session_token: "tok",
                qr: None,
                status: "http://192.168.6.133:28560/?t=tok",
                adapters: &adapters,
                active_ip: "192.168.6.133",
            }),
            ocr_backfill_progress: None,
            update: crate::contracts::UpdateView::default(),
            switch_anims: &[],
            caret_anchor_dip: (0.0, 0.0),
        };

        let mut out = FrameLayoutOutput::default();
        let _ = gfx
            .render_offscreen_rgba(360, 620, 1.0, |c| {
                render_sidebar(c, &model, &mut out, 360.0, 620.0, None);
            })
            .expect("render lan overlay with adapters");

        for expected_ip in ["192.168.6.133", "100.64.1.2", "10.147.20.5"] {
            assert!(
                out.hit_zones.iter().any(|z| {
                    matches!(&z.command, UiCommand::LanSelectAdapter(ip) if ip == expected_ip)
                }),
                "missing LanSelectAdapter hit zone for {expected_ip}"
            );
        }
    }

    #[test]
    fn shortcut_help_overlay_renders_in_zh_and_en_with_cancel_hit_zone() {
        let _com = ComGuard::sta();
        let gfx = crate::gfx::GfxContext::new().expect("GfxContext");
        let settings = AppSettings {
            hotkey_modifiers: "Ctrl+Shift".to_string(),
            hotkey_key: "Y".to_string(),
            ..AppSettings::default()
        };
        let stats = DbStats::default();

        for lang in ["zh-CN", "en-US"] {
            let model = UiRenderModel {
                settings: &settings,
                lang,
                cards: &[],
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
                overlay: ActiveOverlay::ShortcutHelp,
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
                memory_text: "4 MB",
                toast: None,
                lan: None,
                ocr_backfill_progress: None,
                update: crate::contracts::UpdateView::default(),
                switch_anims: &[],
                caret_anchor_dip: (0.0, 0.0),
            };
            let mut out = FrameLayoutOutput::default();
            gfx.render_offscreen_rgba(360, 620, 1.0, |c| {
                render_sidebar(c, &model, &mut out, 360.0, 620.0, None);
            })
            .expect("render sidebar shortcut help overlay");

            let cancel_count = out
                .hit_zones
                .iter()
                .filter(|z| z.command == UiCommand::OverlayCancel)
                .count();
            assert!(
                cancel_count >= 2,
                "expected backdrop + close button OverlayCancel hit zones for {lang}, got {cancel_count}"
            );
        }
    }

    #[test]
    fn card_height_sidebar_scales_monotonically_with_density() {
        use crate::contracts::SensitiveView;
        use domain::models::{CardDensity, ItemType, OcrStatus};

        let make_item = |item_type: ItemType,
                         content: &str,
                         ocr_text: &str,
                         sensitive: Option<SensitiveView>| {
            CardViewItem {
                id: 1,
                item_type,
                content: content.to_string(),
                summary: content.to_string(),
                source_app: "Test".to_string(),
                created_at: "2026-01-01T00:00:00".to_string(),
                is_pinned: false,
                is_favorite: false,
                char_count: content.chars().count() as i64,
                custom_tag: String::new(),
                ocr_text: ocr_text.to_string(),
                note: String::new(),
                full_image_path: String::new(),
                full_source_icon_path: String::new(),
                is_ocr_keyword_matched: false,
                sensitive,
                sha256: String::new(),
                ocr_status: OcrStatus::Done,
                missing_files: Vec::new(),
                file_icon_paths: Vec::new(),
            }
        };

        let cases = [
            make_item(ItemType::Image, "", "hello ocr", None),
            make_item(ItemType::Image, "", "", None),
            make_item(ItemType::File, "C:\\a.txt\nC:\\b.txt", "", None),
            make_item(ItemType::Text, "#3b82f6", "", None),
            make_item(
                ItemType::Text,
                "sk-1234567890",
                "",
                Some(SensitiveView {
                    badge_key: "MaskTagApiKey".to_string(),
                    masked_text: "sk-***7890".to_string(),
                }),
            ),
            make_item(ItemType::Text, "https://example.com/path", "", None),
            make_item(ItemType::Code, "fn main() {}", "", None),
            make_item(ItemType::Text, "single line", "", None),
            make_item(ItemType::Text, "line1\nline2", "", None),
            make_item(ItemType::Text, "line1\nline2\nline3", "", None),
            make_item(ItemType::Text, "l1\nl2\nl3\nl4\nl5", "", None),
        ];

        for item in &cases {
            let compact = card_height_sidebar_for_density(item, CardDensity::Compact);
            let standard = card_height_sidebar_for_density(item, CardDensity::Standard);
            let comfortable = card_height_sidebar_for_density(item, CardDensity::Comfortable);
            assert_eq!(standard, card_height_sidebar(item));
            assert!(
                compact < standard && standard < comfortable,
                "expected compact < standard < comfortable for {:?} ({:?}): {compact} < {standard} < {comfortable}",
                item.item_type,
                item.content
            );
        }

        // Exact Standard compatibility checks
        assert_eq!(card_height_sidebar(&cases[0]), 144.0);
        assert_eq!(card_height_sidebar(&cases[1]), 124.0);
        assert_eq!(card_height_sidebar(&cases[2]), 78.0);
        assert_eq!(card_height_sidebar(&cases[3]), 86.0);
        assert_eq!(card_height_sidebar(&cases[4]), 76.0);
        assert_eq!(card_height_sidebar(&cases[5]), 76.0);
        assert_eq!(card_height_sidebar(&cases[6]), 110.0);
        assert_eq!(card_height_sidebar(&cases[7]), 70.0);
        assert_eq!(card_height_sidebar(&cases[8]), 86.0);
        assert_eq!(card_height_sidebar(&cases[9]), 104.0);
        assert_eq!(
            card_height_sidebar_for_density(&cases[0], CardDensity::Compact),
            96.0
        );
        assert_eq!(
            card_height_sidebar_for_density(&cases[1], CardDensity::Compact),
            84.0
        );
        assert_eq!(
            card_height_sidebar_for_density(&cases[2], CardDensity::Compact),
            76.0
        );
        assert_eq!(
            card_height_sidebar_for_density(&cases[7], CardDensity::Compact),
            64.0
        );
        assert_eq!(
            card_height_sidebar_for_density(&cases[0], CardDensity::Comfortable),
            164.0
        );
        assert_eq!(
            card_height_sidebar_for_density(&cases[1], CardDensity::Comfortable),
            146.0
        );
        assert_eq!(
            card_height_sidebar_for_density(&cases[2], CardDensity::Comfortable),
            122.0
        );
        assert_eq!(
            card_height_sidebar_for_density(&cases[10], CardDensity::Comfortable),
            136.0
        );
    }
}
