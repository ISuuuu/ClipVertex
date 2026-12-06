use domain::i18n::{tr, tr_fmt1, tr_fmt2, tr_fmt3};
use domain::models::{BackdropMode, MonitorStrategy, ThemeKind, WindowMode};
use domain::theme::Rgba;

use crate::contracts::{
    ActiveOverlay, CardViewItem, FocusedField, SettingPatch, SidebarView, SystemUri, UiCommand,
    UpdateUiPhase,
};
use crate::gfx::{Canvas, FontRole, RectF, TextAlign};
use crate::views::icons::{draw_icon, IconKind};
use crate::views::widgets::{
    draw_card, draw_external_batch_bar, draw_icon_btn, draw_multi_select_bar, draw_pill_btn,
    draw_scrollbar, draw_search_input, draw_segmented, draw_slider_row, draw_text_input,
    draw_toast, draw_toggle_row, draw_update_blink_dot, draw_window_chrome,
    multi_select_bar_height, RgbaAlphaExt, ThemeRuntime,
};
use crate::views::ViewCtx;

pub fn card_height_sidebar(item: &CardViewItem) -> f32 {
    if item.is_image() {
        if item.has_ocr_text() {
            136.0
        } else {
            118.0
        }
    } else if domain::card_meta::parse_color_swatch(&item.content).is_some() {
        80.0
    } else if item.is_code() {
        98.0
    } else {
        let lines = item.content.lines().count();
        if lines >= 3 || item.content.chars().count() > 86 {
            92.0
        } else if lines == 2 || item.content.chars().count() > 38 {
            76.0
        } else {
            66.0
        }
    }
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
        let back_lbl = if lang == "en-US" { "Back" } else { "返回" };
        let back_r = RectF::new(10.0, 9.0, 66.0, 28.0);
        let back_h = hover_pt
            .map(|(x, y)| back_r.contains(x, y))
            .unwrap_or(false);
        c.fill_rounded(back_r, 7.0, if back_h { th.card_hover } else { th.card_bg });
        c.stroke_rounded(
            back_r.inset(0.5),
            7.0,
            1.0,
            if back_h {
                th.accent.with_alpha_override(130)
            } else {
                th.border
            },
        );
        draw_icon(
            c,
            IconKind::Back,
            RectF::new(back_r.x + 8.0, back_r.y + 7.0, 14.0, 14.0),
            if back_h { th.accent } else { th.text_primary },
        );
        c.draw_text(
            back_lbl,
            RectF::new(back_r.x + 24.0, back_r.y, back_r.w - 28.0, back_r.h),
            FontRole::Ui115Med,
            if back_h { th.accent } else { th.text_primary },
            TextAlign::Left,
            true,
        );
        st.push_hit(back_r, UiCommand::CloseSettings, true);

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
        // Tactile segmented button capsule for [Clipboard | Actions] with full half-zone hitboxes
        let right_tools_w = 118.0;
        let seg_r = RectF::new(10.0, 7.0, (dip_w - right_tools_w - 14.0).max(142.0), 32.0);
        c.fill_rounded(seg_r, 8.0, th.input_bg);
        c.stroke_rounded(seg_r.inset(0.5), 8.0, 1.0, th.border);

        let inner_pad = 3.0;
        let half_w = (seg_r.w - inner_pad * 2.0) * 0.5;
        let btn_h = seg_r.h - inner_pad * 2.0;

        let tab_defs = [
            (
                RectF::new(seg_r.x + inner_pad, seg_r.y + inner_pad, half_w, btn_h),
                SidebarView::Clipboard,
                IconKind::Clipboard,
                tr(&lang, "SidebarClipboard"),
            ),
            (
                RectF::new(
                    seg_r.x + inner_pad + half_w,
                    seg_r.y + inner_pad,
                    half_w,
                    btn_h,
                ),
                SidebarView::Actions,
                IconKind::Grid,
                tr(&lang, "SidebarActions"),
            ),
        ];

        for (tr_rect, view, ic, label) in tab_defs {
            let active = st.sidebar_view == view;
            let hov = hover_pt
                .map(|(x, y)| tr_rect.contains(x, y))
                .unwrap_or(false);
            if active {
                c.fill_rounded(tr_rect, 6.0, th.card_bg);
                c.stroke_rounded(
                    tr_rect.inset(0.5),
                    6.0,
                    1.0,
                    th.accent.with_alpha_override(125),
                );
            } else if hov {
                c.fill_rounded(tr_rect, 6.0, th.card_hover);
            }
            let fg = if active {
                th.accent
            } else if hov {
                th.text_primary
            } else {
                th.text_secondary
            };
            let tw = c.gfx.measure_text_width(label, FontRole::Ui115Med);
            let total_w = 14.0 + 6.0 + tw;
            let sx = tr_rect.x + (tr_rect.w - total_w) * 0.5;
            draw_icon(
                c,
                ic,
                RectF::new(sx, tr_rect.y + (tr_rect.h - 14.0) * 0.5, 14.0, 14.0),
                fg,
            );
            c.draw_text(
                label,
                RectF::new(sx + 20.0, tr_rect.y, tw + 4.0, tr_rect.h),
                if active {
                    FontRole::Ui115Med
                } else {
                    FontRole::Ui115
                },
                if active { th.text_primary } else { fg },
                TextAlign::Left,
                true,
            );
            st.push_hit(tr_rect, UiCommand::SwitchTab(view), true);
        }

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
        SidebarView::Actions => draw_sidebar_actions(c, st, &th, content_r, hover_pt),
        SidebarView::Settings => draw_settings_content(c, st, &th, content_r, hover_pt),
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
    let pills_r = RectF::new(area.x + pad, y, area.w - pad * 2.0, 24.0);
    draw_category_pills(c, st, th, pills_r, hover_pt);
    y += 32.0;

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
    let gap = 7.0;
    let total_h: f32 = st
        .cards
        .iter()
        .map(|it| card_height_sidebar(it) + gap)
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
        let ch = card_height_sidebar(&st.cards[idx]);
        let next_y = cur_y + ch + gap;
        if cur_y + ch >= list_r.y - 20.0 && cur_y <= list_r.y + list_r.h + 20.0 {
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
                        th.accent_soft,
                        th.accent.with_alpha_override(115),
                        Rgba::new(0xF4, 0x3F, 0x5E, 255),
                    )
                } else if hov {
                    (th.card_hover, th.border, Rgba::new(0xF4, 0x3F, 0x5E, 220))
                } else {
                    (th.card_bg, th.border, th.text_secondary)
                };
                c.fill_rounded(r, 6.0, bg);
                c.stroke_rounded(r.inset(0.5), 6.0, 1.0, border);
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

fn draw_sidebar_actions(
    c: &Canvas<'_>,
    st: &mut ViewCtx<'_, '_>,
    th: &ThemeRuntime,
    area: RectF,
    hover_pt: Option<(f32, f32)>,
) {
    let lang = st.lang().to_string();
    let pad = 12.0;
    let w = area.w - pad * 2.0;

    c.push_clip(area);
    st.push_hit_clip(area);
    let hover_in = hover_pt.filter(|&(hx, hy)| area.contains(hx, hy));
    let start_y = area.y + 12.0 - st.actions_scroll_y;
    let mut y = start_y;

    // Now Playing Media Bar
    if st.media.has_media {
        let mr = RectF::new(area.x + pad, y, w, 52.0);
        c.fill_rounded(mr, 8.0, th.card_bg);
        c.stroke_rounded(mr.inset(0.5), 8.0, 1.0, th.border);
        let title = if st.media.title.is_empty() {
            "Media".to_string()
        } else {
            st.media.title.to_string()
        };
        let artist = st.media.artist;
        c.draw_text(
            &title,
            RectF::new(mr.x + 10.0, mr.y + 7.0, mr.w - 102.0, 18.0),
            FontRole::Ui115Med,
            th.text_primary,
            TextAlign::Left,
            true,
        );
        c.draw_text(
            artist,
            RectF::new(mr.x + 10.0, mr.y + 27.0, mr.w - 102.0, 16.0),
            FontRole::Ui10,
            th.text_secondary,
            TextAlign::Left,
            true,
        );
        let b1 = RectF::new(mr.x + mr.w - 86.0, mr.y + 13.0, 24.0, 26.0);
        let b2 = RectF::new(mr.x + mr.w - 58.0, mr.y + 13.0, 24.0, 26.0);
        let b3 = RectF::new(mr.x + mr.w - 30.0, mr.y + 13.0, 24.0, 26.0);
        let play_ic = if st.media.is_playing {
            IconKind::Pause
        } else {
            IconKind::Play
        };
        draw_icon_btn(
            c,
            st,
            th,
            b1,
            IconKind::Prev,
            false,
            false,
            hover_in.map(|(x, y)| b1.contains(x, y)).unwrap_or(false),
            UiCommand::MediaPrev,
        );
        draw_icon_btn(
            c,
            st,
            th,
            b2,
            play_ic,
            st.media.is_playing,
            false,
            hover_in.map(|(x, y)| b2.contains(x, y)).unwrap_or(false),
            UiCommand::MediaPlayPause,
        );
        draw_icon_btn(
            c,
            st,
            th,
            b3,
            IconKind::Next,
            false,
            false,
            hover_in.map(|(x, y)| b3.contains(x, y)).unwrap_or(false),
            UiCommand::MediaNext,
        );
        y += 62.0;
    }

    // Section: System Core Controls
    c.draw_text(
        tr(&lang, "SidebarCoreActions"),
        RectF::new(area.x + pad + 2.0, y, w, 18.0),
        FontRole::Ui105,
        th.text_secondary,
        TextAlign::Left,
        true,
    );
    y += 22.0;

    let tiles = [
        (
            IconKind::Wifi,
            "Wi-Fi",
            UiCommand::OpenSystemUri(SystemUri::WifiSettings),
        ),
        (
            IconKind::Bluetooth,
            if lang == "en-US" {
                "Bluetooth"
            } else {
                "蓝牙"
            },
            UiCommand::OpenSystemUri(SystemUri::BluetoothSettings),
        ),
        (
            IconKind::Settings,
            tr(&lang, "ToolTipSettings"),
            UiCommand::OpenSystemUri(SystemUri::SystemSettings),
        ),
        (
            IconKind::Scissors,
            if lang == "en-US" { "Snip" } else { "截图" },
            UiCommand::OpenSystemUri(SystemUri::ScreenClip),
        ),
        (
            IconKind::Moon,
            tr(&lang, "TileWinTheme"),
            UiCommand::SysToggleWinTheme,
        ),
        (
            IconKind::Mic,
            tr(&lang, "TileMicMute"),
            UiCommand::SysToggleMicMute,
        ),
    ];

    let cols = 3;
    let gap = 7.0;
    let tile_w = (w - gap * (cols as f32 - 1.0)) / cols as f32;
    let tile_h = 54.0;
    for (i, (ic, lbl, act)) in tiles.into_iter().enumerate() {
        let col = i % cols;
        let row = i / cols;
        let tr_rect = RectF::new(
            area.x + pad + col as f32 * (tile_w + gap),
            y + row as f32 * (tile_h + gap),
            tile_w,
            tile_h,
        );
        let hov = hover_in
            .map(|(x, y)| tr_rect.contains(x, y))
            .unwrap_or(false);
        c.fill_rounded(tr_rect, 8.0, if hov { th.card_hover } else { th.card_bg });
        c.stroke_rounded(tr_rect.inset(0.5), 8.0, 1.0, th.border);
        draw_icon(
            c,
            ic,
            RectF::new(
                tr_rect.x + (tr_rect.w - 16.0) * 0.5,
                tr_rect.y + 10.0,
                16.0,
                16.0,
            ),
            if hov { th.accent } else { th.text_primary },
        );
        c.draw_text(
            lbl,
            RectF::new(tr_rect.x + 4.0, tr_rect.y + 30.0, tr_rect.w - 8.0, 16.0),
            FontRole::Ui105,
            if hov {
                th.text_primary
            } else {
                th.text_secondary
            },
            TextAlign::Center,
            true,
        );
        st.push_hit(tr_rect, act, true);
    }
    y += 2.0 * (tile_h + gap) + 2.0;

    // Clear system clipboard sleek button
    let clr_clip_r = RectF::new(area.x + pad, y, w, 30.0);
    draw_pill_btn(
        c,
        st,
        th,
        clr_clip_r,
        tr(&lang, "TileClearClip"),
        false,
        false,
        false,
        hover_in
            .map(|(x, y)| clr_clip_r.contains(x, y))
            .unwrap_or(false),
        UiCommand::SysClearClipboard,
    );
    y += 38.0;

    // Hardware Sliders Card (Brightness + Volume)
    let sl_card = RectF::new(area.x + pad, y, w, 92.0);
    c.fill_rounded(sl_card, 8.0, th.card_bg);
    c.stroke_rounded(sl_card.inset(0.5), 8.0, 1.0, th.border);
    let br_val = st.brightness;
    let vol_val = st.volume;
    let vol_muted = st.vol_muted;
    let _ = draw_slider_row(
        c,
        st,
        th,
        RectF::new(sl_card.x + 8.0, sl_card.y + 6.0, sl_card.w - 16.0, 38.0),
        Some(IconKind::Sun),
        tr(&lang, "SidebarBrightness"),
        &format!("{br_val}%"),
        br_val as f32 / 100.0,
        UiCommand::SliderBrightness,
    );
    let vol_lbl = if vol_muted {
        format!("{} (M)", tr(&lang, "SidebarVolume"))
    } else {
        tr(&lang, "SidebarVolume").to_string()
    };
    let _ = draw_slider_row(
        c,
        st,
        th,
        RectF::new(sl_card.x + 8.0, sl_card.y + 46.0, sl_card.w - 16.0, 38.0),
        Some(IconKind::Volume),
        &vol_lbl,
        &format!("{vol_val}%"),
        vol_val as f32 / 100.0,
        UiCommand::SliderVolume,
    );
    // Click volume icon to toggle mute
    st.push_hit(
        RectF::new(sl_card.x + 8.0, sl_card.y + 46.0, 26.0, 22.0),
        UiCommand::ToggleVolumeMute,
        true,
    );
    y += 102.0;

    // Section: Custom Actions
    c.draw_text(
        tr(&lang, "SidebarCustomActions"),
        RectF::new(area.x + pad + 2.0, y, w - 70.0, 24.0),
        FontRole::Ui105,
        th.text_secondary,
        TextAlign::Left,
        true,
    );
    let add_r = RectF::new(area.x + pad + w - 58.0, y, 58.0, 24.0);
    draw_pill_btn(
        c,
        st,
        th,
        add_r,
        &format!("+ {}", tr(&lang, "SidebarAddAction")),
        false,
        false,
        false,
        hover_in.map(|(x, y)| add_r.contains(x, y)).unwrap_or(false),
        UiCommand::OpenAddActionOverlay,
    );
    y += 30.0;

    let actions = st.settings.custom_actions.clone();
    for (i, act) in actions.iter().enumerate() {
        let row_r = RectF::new(area.x + pad, y, w, 36.0);
        y += 42.0;
        if row_r.y + row_r.h < area.y || row_r.y > area.y + area.h {
            continue;
        }
        let hov = hover_in.map(|(x, y)| row_r.contains(x, y)).unwrap_or(false);
        c.fill_rounded(row_r, 7.0, if hov { th.card_hover } else { th.card_bg });
        c.stroke_rounded(row_r.inset(0.5), 7.0, 1.0, th.border);
        c.draw_text(
            &act.name,
            RectF::new(row_r.x + 12.0, row_r.y, row_r.w - 96.0, row_r.h),
            FontRole::Ui115Med,
            th.text_primary,
            TextAlign::Left,
            true,
        );
        if !act.hotkey.is_empty() {
            c.draw_text(
                &act.hotkey,
                RectF::new(row_r.x + row_r.w - 92.0, row_r.y, 60.0, row_r.h),
                FontRole::Mono10,
                th.text_secondary,
                TextAlign::Right,
                true,
            );
        }
        st.push_hit(row_r, UiCommand::RunCustomAction(i), true);

        if hov {
            let del_r = RectF::new(row_r.x + row_r.w - 28.0, row_r.y + 7.0, 22.0, 22.0);
            let dh = hover_in.map(|(x, y)| del_r.contains(x, y)).unwrap_or(false);
            draw_icon_btn(
                c,
                st,
                th,
                del_r,
                IconKind::Trash,
                false,
                true,
                dh,
                UiCommand::DeleteCustomAction(i),
            );
        }
    }

    let total_content_h = y - start_y + 8.0;
    st.actions_max_scroll = (total_content_h - area.h).max(0.0);
    st.actions_scroll_y = st.actions_scroll_y.clamp(0.0, st.actions_max_scroll);

    st.pop_hit_clip();
    c.pop_clip();
    draw_scrollbar(c, th, area, st.actions_scroll_y, st.actions_max_scroll);
}

/// Shared Settings scroll view used by both SidebarWindow and CenteredWindow overlay.
pub fn draw_settings_content(
    c: &Canvas<'_>,
    st: &mut ViewCtx<'_, '_>,
    th: &ThemeRuntime,
    area: RectF,
    hover_pt: Option<(f32, f32)>,
) {
    let lang = st.lang().to_string();
    let s = st.settings.clone();
    let pad = 14.0;
    let w = area.w - pad * 2.0;

    c.push_clip(area);
    st.push_hit_clip(area);
    let hover_in = hover_pt.filter(|&(hx, hy)| area.contains(hx, hy));
    let start_y = area.y + 10.0 - st.settings_scroll_y;
    let mut y = start_y;

    let section_title = |c: &Canvas<'_>, y: &mut f32, title: &str| {
        c.draw_text(
            title,
            RectF::new(area.x + pad + 2.0, *y, w, 18.0),
            FontRole::Ui105,
            th.text_secondary,
            TextAlign::Left,
            true,
        );
        *y += 22.0;
    };

    // 1. General
    section_title(c, &mut y, tr(&lang, "WindowModeTitle"));
    draw_segmented(
        c,
        st,
        th,
        RectF::new(area.x + pad, y, w, 28.0),
        &[
            (
                tr(&lang, "WindowModeSidebar"),
                s.window_mode.as_str().eq_ignore_ascii_case("Sidebar"),
                UiCommand::UpdateSetting(SettingPatch::WindowMode(WindowMode::Sidebar)),
            ),
            (
                tr(&lang, "WindowModeCentered"),
                s.window_mode.as_str().eq_ignore_ascii_case("Centered"),
                UiCommand::UpdateSetting(SettingPatch::WindowMode(WindowMode::Centered)),
            ),
        ],
        hover_in,
    );
    y += 34.0;

    // Main Hotkey quick presets
    let cur_hk = format!("{}+{}", s.hotkey_modifiers, s.hotkey_key);
    draw_segmented(
        c,
        st,
        th,
        RectF::new(area.x + pad, y, w, 26.0),
        &[
            (
                "Alt+V",
                cur_hk.eq_ignore_ascii_case("Alt+V"),
                UiCommand::UpdateSetting(SettingPatch::Hotkey {
                    modifiers: "Alt".to_string(),
                    key: "V".to_string(),
                }),
            ),
            (
                "Ctrl+Shift+V",
                cur_hk.eq_ignore_ascii_case("Ctrl+Shift+V")
                    || cur_hk.eq_ignore_ascii_case("Control+Shift+V"),
                UiCommand::UpdateSetting(SettingPatch::Hotkey {
                    modifiers: "Ctrl+Shift".to_string(),
                    key: "V".to_string(),
                }),
            ),
            (
                "Alt+Q",
                cur_hk.eq_ignore_ascii_case("Alt+Q"),
                UiCommand::UpdateSetting(SettingPatch::Hotkey {
                    modifiers: "Alt".to_string(),
                    key: "Q".to_string(),
                }),
            ),
        ],
        hover_in,
    );
    y += 32.0;

    // Language
    draw_segmented(
        c,
        st,
        th,
        RectF::new(area.x + pad, y, w, 28.0),
        &[
            (
                tr(&lang, "LangZh"),
                s.language != "en-US",
                UiCommand::UpdateSetting(SettingPatch::Language("zh-CN".to_string())),
            ),
            (
                tr(&lang, "LangEn"),
                s.language == "en-US",
                UiCommand::UpdateSetting(SettingPatch::Language("en-US".to_string())),
            ),
        ],
        hover_in,
    );
    y += 34.0;

    // Dock Edge (Left / Right / Auto cursor-follow)
    let half = (w - 8.0) * 0.5;
    c.draw_text(
        tr(&lang, "DockEdgeLabel"),
        RectF::new(area.x + pad + 2.0, y, w, 16.0),
        FontRole::Ui10,
        th.text_secondary,
        TextAlign::Left,
        true,
    );
    y += 18.0;
    let is_left = s.dock_edge.eq_ignore_ascii_case("Left");
    let is_auto = s.dock_edge.eq_ignore_ascii_case("Auto");
    let is_right = !is_left && !is_auto;
    draw_segmented(
        c,
        st,
        th,
        RectF::new(area.x + pad, y, w, 26.0),
        &[
            (
                tr(&lang, "DockEdgeLeft"),
                is_left,
                UiCommand::UpdateSetting(SettingPatch::DockEdge("Left".to_string())),
            ),
            (
                tr(&lang, "DockEdgeRight"),
                is_right,
                UiCommand::UpdateSetting(SettingPatch::DockEdge("Right".to_string())),
            ),
            (
                tr(&lang, "DockEdgeAuto"),
                is_auto,
                UiCommand::UpdateSetting(SettingPatch::DockEdge("Auto".to_string())),
            ),
        ],
        hover_in,
    );
    y += 32.0;

    // Monitor Strategy
    c.draw_text(
        tr(&lang, "MonitorStrategyLabel"),
        RectF::new(area.x + pad + 2.0, y, w, 16.0),
        FontRole::Ui10,
        th.text_secondary,
        TextAlign::Left,
        true,
    );
    y += 18.0;
    draw_segmented(
        c,
        st,
        th,
        RectF::new(area.x + pad, y, w, 26.0),
        &[
            (
                tr(&lang, "MonitorFollowCursor"),
                !s.monitor_strategy
                    .as_str()
                    .eq_ignore_ascii_case("PrimaryOnly"),
                UiCommand::UpdateSetting(SettingPatch::MonitorStrategy(
                    MonitorStrategy::FollowCursor,
                )),
            ),
            (
                tr(&lang, "MonitorPrimaryOnly"),
                s.monitor_strategy
                    .as_str()
                    .eq_ignore_ascii_case("PrimaryOnly"),
                UiCommand::UpdateSetting(SettingPatch::MonitorStrategy(
                    MonitorStrategy::PrimaryOnly,
                )),
            ),
        ],
        hover_in,
    );
    y += 32.0;

    // Sidebar custom height slider (45%..100%) + quick presets
    let sb_h_pct = s.sidebar_height_percent.clamp(45, 100);
    let _ = draw_slider_row(
        c,
        st,
        th,
        RectF::new(area.x + pad, y, w, 38.0),
        None,
        tr(&lang, "SidebarHeightLabel"),
        &format!("{sb_h_pct}%"),
        ((sb_h_pct - 45) as f32 / 55.0).clamp(0.0, 1.0),
        UiCommand::SliderSidebarHeight,
    );
    y += 40.0;
    draw_segmented(
        c,
        st,
        th,
        RectF::new(area.x + pad, y, w, 24.0),
        &[
            (
                "60%",
                sb_h_pct == 60,
                UiCommand::UpdateSetting(SettingPatch::SidebarHeight(60)),
            ),
            (
                "75%",
                sb_h_pct == 75,
                UiCommand::UpdateSetting(SettingPatch::SidebarHeight(75)),
            ),
            (
                "90%",
                sb_h_pct == 90,
                UiCommand::UpdateSetting(SettingPatch::SidebarHeight(90)),
            ),
            (
                "100%",
                sb_h_pct == 100,
                UiCommand::UpdateSetting(SettingPatch::SidebarHeight(100)),
            ),
        ],
        hover_in,
    );
    y += 30.0;

    // Sidebar vertical alignment (Top down / Center / Bottom up)
    let is_align_top = s.sidebar_vertical_align.eq_ignore_ascii_case("Top");
    let is_align_bottom = s.sidebar_vertical_align.eq_ignore_ascii_case("Bottom");
    let is_align_center = !is_align_top && !is_align_bottom;
    draw_segmented(
        c,
        st,
        th,
        RectF::new(area.x + pad, y, w, 26.0),
        &[
            (
                tr(&lang, "SidebarAlignTop"),
                is_align_top,
                UiCommand::UpdateSetting(SettingPatch::SidebarVerticalAlign("Top".to_string())),
            ),
            (
                tr(&lang, "SidebarAlignCenter"),
                is_align_center,
                UiCommand::UpdateSetting(SettingPatch::SidebarVerticalAlign("Center".to_string())),
            ),
            (
                tr(&lang, "SidebarAlignBottom"),
                is_align_bottom,
                UiCommand::UpdateSetting(SettingPatch::SidebarVerticalAlign("Bottom".to_string())),
            ),
        ],
        hover_in,
    );
    y += 32.0;

    draw_toggle_row(
        c,
        st,
        th,
        RectF::new(area.x + pad, y, w, 28.0),
        tr(&lang, "ChkHoverPreview"),
        s.enable_hover_preview,
        hover_in,
        UiCommand::UpdateSetting(SettingPatch::HoverPreview(!s.enable_hover_preview)),
    );
    y += 30.0;

    draw_toggle_row(
        c,
        st,
        th,
        RectF::new(area.x + pad, y, w, 28.0),
        tr(&lang, "StartWithWindows"),
        s.start_with_windows,
        hover_in,
        UiCommand::UpdateSetting(SettingPatch::StartWithWindows(!s.start_with_windows)),
    );
    y += 30.0;

    draw_toggle_row(
        c,
        st,
        th,
        RectF::new(area.x + pad, y, w, 28.0),
        tr(&lang, "ChkHideTrayTaskbar"),
        s.hide_tray_and_taskbar,
        hover_in,
        UiCommand::UpdateSetting(SettingPatch::HideTrayAndTaskbar(!s.hide_tray_and_taskbar)),
    );
    y += 36.0;

    // 2. Appearance
    section_title(c, &mut y, tr(&lang, "AppearanceTitle"));
    let themes: [(&'static str, &str); 6] = [
        ("Dark", tr(&lang, "ThemeDarkShort")),
        ("Light", tr(&lang, "ThemeLightShort")),
        ("Aurora", tr(&lang, "ThemeAuroraShort")),
        ("Sunset", tr(&lang, "ThemeSunsetShort")),
        ("Ocean", tr(&lang, "ThemeOceanShort")),
        ("Custom", tr(&lang, "ThemeCustomShort")),
    ];
    let t_gap = 6.0;
    let t_w = (w - t_gap * 2.0) / 3.0;
    for (i, (id, lbl)) in themes.into_iter().enumerate() {
        let r = RectF::new(
            area.x + pad + (i % 3) as f32 * (t_w + t_gap),
            y + (i / 3) as f32 * 32.0,
            t_w,
            26.0,
        );
        let active = s.theme_mode.as_str().eq_ignore_ascii_case(id);
        let hov = hover_in.map(|(x, y)| r.contains(x, y)).unwrap_or(false);
        let act = if id == "Custom" {
            UiCommand::BrowseWallpaper
        } else {
            UiCommand::UpdateSetting(SettingPatch::Theme(theme_kind(id)))
        };
        draw_pill_btn(c, st, th, r, lbl, active, false, false, hov, act);
    }
    y += 68.0;

    // Transparency slider (0% = opaque 1.0, 85% = 0.15)
    let op_norm = domain::theme::normalize_window_opacity(s.window_opacity);
    let transp_pct = ((1.0 - op_norm) * 100.0).round().clamp(0.0, 85.0) as i32;
    let _ = draw_slider_row(
        c,
        st,
        th,
        RectF::new(area.x + pad, y, w, 38.0),
        None,
        tr(&lang, "OpacityLabel"),
        &format!("{transp_pct}%"),
        (transp_pct as f32 / 85.0).clamp(0.0, 1.0),
        UiCommand::SliderOpacity,
    );
    y += 44.0;

    // Backdrop material
    draw_segmented(
        c,
        st,
        th,
        RectF::new(area.x + pad, y, w, 26.0),
        &[
            (
                tr(&lang, "BackdropDefault"),
                !s.backdrop_material.as_str().eq_ignore_ascii_case("Mica")
                    && !s.backdrop_material.as_str().eq_ignore_ascii_case("Acrylic"),
                UiCommand::UpdateSetting(SettingPatch::Backdrop(BackdropMode::Default)),
            ),
            (
                tr(&lang, "BackdropMica"),
                s.backdrop_material.as_str().eq_ignore_ascii_case("Mica"),
                UiCommand::UpdateSetting(SettingPatch::Backdrop(BackdropMode::Mica)),
            ),
            (
                tr(&lang, "BackdropAcrylic"),
                s.backdrop_material.as_str().eq_ignore_ascii_case("Acrylic"),
                UiCommand::UpdateSetting(SettingPatch::Backdrop(BackdropMode::Acrylic)),
            ),
        ],
        hover_in,
    );
    y += 32.0;

    draw_toggle_row(
        c,
        st,
        th,
        RectF::new(area.x + pad, y, w, 28.0),
        tr(&lang, "ChkSoundEffects"),
        s.enable_sound_effects,
        hover_in,
        UiCommand::UpdateSetting(SettingPatch::SoundEffects(!s.enable_sound_effects)),
    );
    y += 36.0;

    // 3. Privacy & DND
    section_title(c, &mut y, tr(&lang, "SmartGuardTitle"));
    draw_toggle_row(
        c,
        st,
        th,
        RectF::new(area.x + pad, y, w, 28.0),
        tr(&lang, "ChkFullscreenDnd"),
        s.enable_fullscreen_dnd,
        hover_in,
        UiCommand::UpdateSetting(SettingPatch::FullscreenDnd(!s.enable_fullscreen_dnd)),
    );
    y += 30.0;
    draw_toggle_row(
        c,
        st,
        th,
        RectF::new(area.x + pad, y, w, 28.0),
        tr(&lang, "ChkManualDnd"),
        s.is_manual_dnd_mode,
        hover_in,
        UiCommand::UpdateSetting(SettingPatch::ManualDnd(!s.is_manual_dnd_mode)),
    );
    y += 30.0;
    draw_toggle_row(
        c,
        st,
        th,
        RectF::new(area.x + pad, y, w, 28.0),
        tr(&lang, "ChkAutoMaskSensitive"),
        s.auto_mask_sensitive_data,
        hover_in,
        UiCommand::UpdateSetting(SettingPatch::AutoMask(!s.auto_mask_sensitive_data)),
    );
    y += 30.0;
    draw_toggle_row(
        c,
        st,
        th,
        RectF::new(area.x + pad, y, w, 28.0),
        tr(&lang, "ChkIgnorePasswordManagers"),
        s.ignore_password_managers,
        hover_in,
        UiCommand::UpdateSetting(SettingPatch::IgnorePasswordManagers(
            !s.ignore_password_managers,
        )),
    );
    y += 32.0;
    let bl_state = st.blacklist_input;
    draw_text_input(
        c,
        st,
        th,
        RectF::new(area.x + pad, y, w, 28.0),
        FocusedField::Blacklist,
        &bl_state,
        &format!(
            "{} (e.g. keepass, 1password)",
            tr(&lang, "PrivacyBlacklistLabel")
        ),
        None,
        false,
    );
    y += 38.0;

    // 4. Storage & Behavior
    section_title(c, &mut y, tr(&lang, "StoragePathTitle"));
    draw_toggle_row(
        c,
        st,
        th,
        RectF::new(area.x + pad, y, w, 28.0),
        tr(&lang, "ChkDeduplicateOnCopy"),
        s.deduplicate_on_copy,
        hover_in,
        UiCommand::UpdateSetting(SettingPatch::Deduplicate(!s.deduplicate_on_copy)),
    );
    y += 32.0;

    draw_segmented(
        c,
        st,
        th,
        RectF::new(area.x + pad, y, w, 26.0),
        &[
            (
                "200",
                s.max_history_count == 200,
                UiCommand::UpdateSetting(SettingPatch::MaxHistory(200)),
            ),
            (
                "500",
                s.max_history_count == 500,
                UiCommand::UpdateSetting(SettingPatch::MaxHistory(500)),
            ),
            (
                "1000",
                s.max_history_count == 1000,
                UiCommand::UpdateSetting(SettingPatch::MaxHistory(1000)),
            ),
            (
                tr(&lang, "MaxHistoryUnlimited"),
                s.max_history_count <= 0,
                UiCommand::UpdateSetting(SettingPatch::MaxHistory(0)),
            ),
        ],
        hover_in,
    );
    y += 32.0;

    c.draw_text(
        tr(&lang, "RetentionLabel"),
        RectF::new(area.x + pad + 2.0, y, w, 16.0),
        FontRole::Ui10,
        th.text_secondary,
        TextAlign::Left,
        true,
    );
    y += 18.0;
    let ret = s.history_retention_days;
    draw_segmented(
        c,
        st,
        th,
        RectF::new(area.x + pad, y, w, 26.0),
        &[
            (
                tr(&lang, "Retention30Days"),
                ret == 30,
                UiCommand::UpdateSetting(SettingPatch::HistoryRetentionDays(30)),
            ),
            (
                tr(&lang, "Retention90Days"),
                ret == 90,
                UiCommand::UpdateSetting(SettingPatch::HistoryRetentionDays(90)),
            ),
            (
                tr(&lang, "Retention180Days"),
                ret == 180,
                UiCommand::UpdateSetting(SettingPatch::HistoryRetentionDays(180)),
            ),
            (
                tr(&lang, "RetentionNever"),
                ret <= 0,
                UiCommand::UpdateSetting(SettingPatch::HistoryRetentionDays(0)),
            ),
        ],
        hover_in,
    );
    y += 34.0;

    draw_segmented(
        c,
        st,
        th,
        RectF::new(area.x + pad, y, w, 26.0),
        &[
            (
                tr(&lang, "DoubleClickCopy"),
                !s.double_click_action.eq_ignore_ascii_case("PasteAndHide"),
                UiCommand::UpdateSetting(SettingPatch::DoubleClickAction("CopyOnly".to_string())),
            ),
            (
                tr(&lang, "DoubleClickPaste"),
                s.double_click_action.eq_ignore_ascii_case("PasteAndHide"),
                UiCommand::UpdateSetting(SettingPatch::DoubleClickAction(
                    "PasteAndHide".to_string(),
                )),
            ),
        ],
        hover_in,
    );
    y += 32.0;

    let is_exit_close = s.close_action.eq_ignore_ascii_case("Exit")
        || s.close_action.eq_ignore_ascii_case("ExitApp");
    draw_segmented(
        c,
        st,
        th,
        RectF::new(area.x + pad, y, w, 26.0),
        &[
            (
                tr(&lang, "CloseActionTray"),
                !is_exit_close,
                UiCommand::UpdateSetting(SettingPatch::CloseAction("MinimizeToTray".to_string())),
            ),
            (
                tr(&lang, "CloseActionExit"),
                is_exit_close,
                UiCommand::UpdateSetting(SettingPatch::CloseAction("ExitApp".to_string())),
            ),
        ],
        hover_in,
    );
    y += 32.0;

    draw_toggle_row(
        c,
        st,
        th,
        RectF::new(area.x + pad, y, w, 28.0),
        tr(&lang, "DeactivateTitle"),
        s.hide_on_deactivate,
        hover_in,
        UiCommand::UpdateSetting(SettingPatch::HideOnDeactivate(!s.hide_on_deactivate)),
    );
    y += 30.0;

    draw_toggle_row(
        c,
        st,
        th,
        RectF::new(area.x + pad, y, w, 28.0),
        tr(&lang, "FollowAppDirCheck"),
        s.follow_app_directory,
        hover_in,
        UiCommand::UpdateSetting(SettingPatch::FollowAppDir(!s.follow_app_directory)),
    );
    y += 30.0;

    // Storage path display + Change button
    let path_r = RectF::new(area.x + pad, y, w - 66.0, 26.0);
    c.fill_rounded(path_r, 6.0, th.input_bg);
    c.draw_text(
        &s.storage_directory,
        RectF::new(path_r.x + 8.0, path_r.y, path_r.w - 16.0, path_r.h),
        FontRole::Mono10,
        th.text_secondary,
        TextAlign::Left,
        true,
    );
    let br_r = RectF::new(area.x + pad + w - 60.0, y, 60.0, 26.0);
    draw_pill_btn(
        c,
        st,
        th,
        br_r,
        tr(&lang, "BrowseButton"),
        false,
        false,
        false,
        hover_in.map(|(x, y)| br_r.contains(x, y)).unwrap_or(false),
        UiCommand::BrowseStorageDir,
    );
    y += 36.0;

    // 5. Tools: OCR Backfill, Backup Export/Import, Stats, Clear & Exit
    let ocr_lbl = if let Some((done, total)) = st.ocr_backfill_progress {
        tr_fmt2(&lang, "BtnBackfillOcrWorking", done, total)
    } else {
        tr(&lang, "BtnBackfillOcr").to_string()
    };
    let ocr_r = RectF::new(area.x + pad, y, w, 28.0);
    draw_pill_btn(
        c,
        st,
        th,
        ocr_r,
        &ocr_lbl,
        st.ocr_backfill_progress.is_some(),
        false,
        false,
        hover_in.map(|(x, y)| ocr_r.contains(x, y)).unwrap_or(false),
        UiCommand::StartBackfillOcr,
    );
    y += 34.0;

    let exp_r = RectF::new(area.x + pad, y, half, 28.0);
    let imp_r = RectF::new(area.x + pad + half + 8.0, y, half, 28.0);
    draw_pill_btn(
        c,
        st,
        th,
        exp_r,
        tr(&lang, "BtnExportBackup"),
        false,
        false,
        false,
        hover_in.map(|(x, y)| exp_r.contains(x, y)).unwrap_or(false),
        UiCommand::ExportBackup,
    );
    draw_pill_btn(
        c,
        st,
        th,
        imp_r,
        tr(&lang, "BtnImportBackup"),
        false,
        false,
        false,
        hover_in.map(|(x, y)| imp_r.contains(x, y)).unwrap_or(false),
        UiCommand::ImportBackup,
    );
    y += 36.0;

    // 6. Software Updates
    section_title(c, &mut y, tr(&lang, "UpdateSectionTitle"));
    draw_toggle_row(
        c,
        st,
        th,
        RectF::new(area.x + pad, y, w, 28.0),
        tr(&lang, "ChkAutoCheckUpdate"),
        s.auto_check_update,
        hover_in,
        UiCommand::UpdateSetting(SettingPatch::AutoCheckUpdate(!s.auto_check_update)),
    );
    y += 32.0;

    let upd_lbl = if st.update.has_available {
        tr_fmt1(&lang, "UpdateAvailableFmt", st.update.version)
    } else if st.update.phase == UpdateUiPhase::Checking {
        tr(&lang, "UpdateChecking").to_string()
    } else {
        tr(&lang, "BtnCheckUpdate").to_string()
    };
    let upd_r = RectF::new(area.x + pad, y, half, 28.0);
    let rel_r = RectF::new(area.x + pad + half + 8.0, y, half, 28.0);
    draw_pill_btn(
        c,
        st,
        th,
        upd_r,
        &upd_lbl,
        st.update.has_available,
        false,
        false,
        hover_in.map(|(x, y)| upd_r.contains(x, y)).unwrap_or(false),
        UiCommand::OpenUpdateOverlay,
    );
    if st.update.has_available {
        draw_update_blink_dot(
            c,
            upd_r.x + upd_r.w - 10.0,
            upd_r.y + 14.0,
            st.update.blink_on,
        );
    }
    draw_pill_btn(
        c,
        st,
        th,
        rel_r,
        tr(&lang, "BtnGithubReleases"),
        false,
        false,
        false,
        hover_in.map(|(x, y)| rel_r.contains(x, y)).unwrap_or(false),
        UiCommand::OpenUpdateInBrowser,
    );
    y += 36.0;

    let stats_str = tr_fmt3(
        &lang,
        "StatusInfoFormat",
        st.stats.total_count,
        st.stats.pinned_count,
        st.stats.image_count,
    );
    c.draw_text(
        &stats_str,
        RectF::new(area.x + pad, y, w, 18.0),
        FontRole::Ui105,
        th.text_secondary,
        TextAlign::Center,
        true,
    );
    y += 24.0;

    let clr_r = RectF::new(area.x + pad, y, half, 28.0);
    let exit_r = RectF::new(area.x + pad + half + 8.0, y, half, 28.0);
    draw_pill_btn(
        c,
        st,
        th,
        clr_r,
        tr(&lang, "TrayClear"),
        false,
        false,
        true,
        hover_in.map(|(x, y)| clr_r.contains(x, y)).unwrap_or(false),
        UiCommand::ClearHistoryConfirm,
    );
    draw_pill_btn(
        c,
        st,
        th,
        exit_r,
        tr(&lang, "BtnExitApp"),
        false,
        false,
        true,
        hover_in
            .map(|(x, y)| exit_r.contains(x, y))
            .unwrap_or(false),
        UiCommand::ExitApp,
    );
    y += 40.0;

    let total_content_h = y - start_y;
    st.settings_max_scroll = (total_content_h - area.h).max(0.0);
    st.settings_scroll_y = st.settings_scroll_y.clamp(0.0, st.settings_max_scroll);

    st.pop_hit_clip();
    c.pop_clip();
    draw_scrollbar(c, th, area, st.settings_scroll_y, st.settings_max_scroll);
}

/// Maps the six frozen theme ids to the typed `ThemeKind`.
fn theme_kind(id: &str) -> ThemeKind {
    match id {
        "Light" => ThemeKind::Light,
        "Aurora" => ThemeKind::Aurora,
        "Sunset" => ThemeKind::Sunset,
        "Ocean" => ThemeKind::Ocean,
        "Custom" => ThemeKind::Custom,
        _ => ThemeKind::Dark,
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
            let mw = (bounds.w - 36.0).clamp(240.0, 312.0);
            let mh = 344.0;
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

            // Render crisp QR vector matrix inside white frame
            let qr_box_s = 164.0;
            let qr_box = RectF::new(
                mr.x + (mw - qr_box_s) * 0.5,
                mr.y + 64.0,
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
                RectF::new(mr.x + 14.0, mr.y + 238.0, mw - 28.0, 20.0),
                FontRole::Mono10,
                th.accent,
                TextAlign::Center,
                true,
            );

            let btn_y1 = mr.y + 266.0;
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
            let btn_y2 = mr.y + 302.0;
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
        ActiveOverlay::AddAction => {
            let mw = (bounds.w - 36.0).clamp(260.0, 324.0);
            let mh = 244.0;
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
                tr(&lang, "SidebarAddAction"),
                RectF::new(mr.x + 16.0, mr.y + 14.0, mw - 32.0, 22.0),
                FontRole::Title13Semi,
                th.text_primary,
                TextAlign::Left,
                true,
            );
            let name_s = st.add_action_name;
            let cmd_s = st.add_action_cmd;
            let hk_s = st.add_action_hotkey;
            draw_text_input(
                c,
                st,
                th,
                RectF::new(mr.x + 16.0, mr.y + 46.0, mw - 32.0, 30.0),
                FocusedField::AddActionName,
                &name_s,
                if lang == "en-US" {
                    "Action name"
                } else {
                    "动作名称"
                },
                None,
                false,
            );
            draw_text_input(
                c,
                st,
                th,
                RectF::new(mr.x + 16.0, mr.y + 84.0, mw - 32.0, 30.0),
                FocusedField::AddActionCmd,
                &cmd_s,
                if lang == "en-US" {
                    "Command / EXE path / URL"
                } else {
                    "命令 / 程序路径 / 网址"
                },
                None,
                false,
            );
            draw_text_input(
                c,
                st,
                th,
                RectF::new(mr.x + 16.0, mr.y + 122.0, mw - 32.0, 30.0),
                FocusedField::AddActionHotkey,
                &hk_s,
                if lang == "en-US" {
                    "Optional global hotkey (e.g. Ctrl+Alt+T)"
                } else {
                    "可选全局快捷键（如 Ctrl+Alt+T）"
                },
                None,
                false,
            );
            draw_toggle_row(
                c,
                st,
                th,
                RectF::new(mr.x + 16.0, mr.y + 160.0, mw - 32.0, 28.0),
                if lang == "en-US" {
                    "Activate running window"
                } else {
                    "优先唤醒已运行窗口"
                },
                st.add_action_activate,
                hover_pt,
                UiCommand::AddActionToggleActivate,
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
                UiCommand::AddActionSave,
            );
        }
        ActiveOverlay::Update => {
            draw_update_overlay(c, st, th, bounds, hover_pt, &lang);
        }
        ActiveOverlay::None | ActiveOverlay::CenteredSettings => {}
    }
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
        c.draw_text(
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
    use domain::models::{AppSettings, CustomActionItem, DbStats};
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
    fn actions_panel_computes_scroll_range_and_shifts_rows_when_scrolled() {
        let _com = ComGuard::sta();
        let gfx = GfxContext::new().expect("gfx");
        let settings = AppSettings {
            custom_actions: (0..10)
                .map(|idx| CustomActionItem {
                    name: format!("Action {idx}"),
                    command_or_path: format!("echo {idx}"),
                    ..CustomActionItem::default()
                })
                .collect(),
            ..AppSettings::default()
        };
        let stats = DbStats::default();
        let make_model = |scroll_y: f32| UiRenderModel {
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
            sidebar_view: SidebarView::Actions,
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
            add_action_name: TextBufferView::default(),
            add_action_cmd: TextBufferView::default(),
            add_action_hotkey: TextBufferView::default(),
            add_action_activate: false,
            list_scroll_y: 0.0,
            list_max_scroll: 0.0,
            settings_scroll_y: 0.0,
            settings_max_scroll: 0.0,
            actions_scroll_y: scroll_y,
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
            caret_anchor_dip: (0.0, 0.0),
        };

        let mut out_top = FrameLayoutOutput::default();
        let m_top = make_model(0.0);
        gfx.render_offscreen_rgba(360, 620, 1.0, |c| {
            render_sidebar(c, &m_top, &mut out_top, 360.0, 620.0, None);
        })
        .expect("render actions top");
        assert!(
            out_top.actions_max_scroll > 50.0,
            "10 custom actions should overflow 620px sidebar height"
        );

        let mut out_scrolled = FrameLayoutOutput::default();
        let m_scrolled = make_model(out_top.actions_max_scroll);
        gfx.render_offscreen_rgba(360, 620, 1.0, |c| {
            render_sidebar(c, &m_scrolled, &mut out_scrolled, 360.0, 620.0, None);
        })
        .expect("render actions bottom");
        assert!(
            out_scrolled
                .hit_zones
                .iter()
                .any(|z| matches!(z.command, UiCommand::RunCustomAction(9))),
            "last custom action must become hit-testable when scrolled to bottom"
        );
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
            overlay: ActiveOverlay::None,
            focused: FocusedField::Search,
            is_pinned: false,
            search_input: TextBufferView {
                text: long_query,
                cursor: long_query.chars().count(),
            },
            scratchpad_input: TextBufferView::default(),
            scratchpad_expanded: false,
            blacklist_input: TextBufferView::default(),
            add_tag_name: TextBufferView::default(),
            add_tag_icon: TextBufferView::default(),
            add_tag_template: TextBufferView::default(),
            add_action_name: TextBufferView::default(),
            add_action_cmd: TextBufferView::default(),
            add_action_hotkey: TextBufferView::default(),
            add_action_activate: false,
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
            add_action_name: TextBufferView::default(),
            add_action_cmd: TextBufferView::default(),
            add_action_hotkey: TextBufferView::default(),
            add_action_activate: false,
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
}
