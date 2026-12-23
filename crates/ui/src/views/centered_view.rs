use domain::i18n::{tr, tr_fmt1};
use domain::theme::Rgba;

use crate::contracts::{ActiveOverlay, FocusedField, UiCommand};
use crate::gfx::{Canvas, FontRole, RectF, TextAlign};
use crate::views::icons::IconKind;
use crate::views::settings_view::{draw_settings_back_button, draw_settings_view};
use crate::views::sidebar_view::{draw_active_overlay, draw_category_pills};
use crate::views::widgets::{
    draw_brand_logo, draw_card, draw_external_batch_bar, draw_icon_btn, draw_multi_select_bar,
    draw_pill_btn, draw_scrollbar, draw_search_input, draw_text_input, draw_toast,
    draw_update_blink_dot, draw_window_chrome, multi_select_bar_height, ThemeRuntime,
};
use crate::views::ViewCtx;

pub const CENTERED_CARD_H: f32 = 114.0;
pub const CENTERED_CARD_GAP: f32 = 10.0;

pub fn centered_card_height_for_density(density: domain::models::CardDensity) -> f32 {
    match density {
        domain::models::CardDensity::Compact => 84.0,
        domain::models::CardDensity::Standard => CENTERED_CARD_H,
        domain::models::CardDensity::Comfortable => 156.0,
    }
}

/// Computes the responsive card grid column count (1..=4) for Centered mode.
pub fn centered_grid_cols(dip_w: f32) -> usize {
    if dip_w < 640.0 {
        1
    } else if dip_w < 1040.0 {
        2
    } else if dip_w < 1420.0 {
        3
    } else {
        4
    }
}

pub fn render_centered(
    c: &mut Canvas<'_>,
    model: &crate::contracts::UiRenderModel<'_>,
    out: &mut crate::contracts::FrameLayoutOutput,
    dip_w: f32,
    dip_h: f32,
    hover_pt: Option<(f32, f32)>,
) {
    let mut st = ViewCtx::new(model, out);
    render_centered_inner(c, &mut st, dip_w, dip_h, hover_pt);
    st.finish();
}

fn render_centered_inner(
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
    let lang = st.lang().to_string();
    let corner_r = 12.0;

    // Clear outside R-corners to true alpha=0 transparency, then clip ALL content (every theme + wallpaper + header + footer + overlays!) to crisp 12px R-corners!
    c.clear(Rgba::new(0, 0, 0, 0));
    let masked = c.push_rounded_clip(bounds, corner_r);
    draw_window_chrome(c, st, &th, bounds, corner_r);

    // 1. Header bar (46px)
    let header_h = 46.0;
    c.fill_rect(RectF::new(0.0, 0.0, dip_w, header_h), th.header_bg);
    c.draw_line(0.0, header_h - 0.5, dip_w, header_h - 0.5, 1.0, th.border);

    if st.overlay == ActiveOverlay::CenteredSettings {
        let by = 10.0;
        let bs = 26.0;
        let close_r = RectF::new(dip_w - 12.0 - bs, by, bs, bs);
        let min_r = RectF::new(close_r.x - 4.0 - bs, by, bs, bs);
        let ver_badge = format!("v{}", domain::APP_VERSION);
        let ver_r = RectF::new(min_r.x - 80.0, 9.0, 74.0, 28.0);
        let drag_r = RectF::new(86.0, 0.0, (ver_r.x - 92.0).max(40.0), header_h);
        st.push_hit(drag_r, UiCommand::DragWindowHeader, false);

        draw_settings_back_button(
            c,
            st,
            &th,
            RectF::new(12.0, 9.0, 68.0, 28.0),
            &lang,
            hover_pt,
        );
        c.draw_text(
            tr(&lang, "SettingsTitle"),
            RectF::new(90.0, 0.0, (ver_r.x - 96.0).max(60.0), header_h),
            FontRole::Title13Semi,
            th.text_primary,
            TextAlign::Left,
            true,
        );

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

        draw_icon_btn(
            c,
            st,
            &th,
            min_r,
            IconKind::Minimize,
            false,
            false,
            hover_pt.map(|(x, y)| min_r.contains(x, y)).unwrap_or(false),
            UiCommand::MinimizeWindow,
        );
        draw_icon_btn(
            c,
            st,
            &th,
            close_r,
            IconKind::Close,
            false,
            true,
            hover_pt
                .map(|(x, y)| close_r.contains(x, y))
                .unwrap_or(false),
            UiCommand::CloseWindow,
        );

        let settings_area = RectF::new(0.0, header_h, dip_w, (dip_h - header_h).max(40.0));
        draw_settings_view(c, st, &th, settings_area, hover_pt);

        draw_active_overlay(c, st, &th, bounds, hover_pt);
        draw_toast(c, st, &th, bounds);

        if masked {
            c.pop_rounded_clip();
        }
        c.stroke_rounded(bounds.inset(0.5), corner_r - 0.5, 1.0, th.border);
        return;
    }

    // Right controls: Pin, LAN, Quick Theme, Settings, Minimize, Close
    let by = 10.0;
    let bs = 26.0;
    let mut rx = dip_w - 12.0;
    let close_r = RectF::new(rx - bs, by, bs, bs);
    rx -= bs + 4.0;
    let min_r = RectF::new(rx - bs, by, bs, bs);
    rx -= bs + 4.0;
    let set_r = RectF::new(rx - bs, by, bs, bs);
    rx -= bs + 4.0;
    let thm_r = RectF::new(rx - bs, by, bs, bs);
    rx -= bs + 4.0;
    let lan_r = RectF::new(rx - bs, by, bs, bs);
    let pin_r = RectF::new(lan_r.x - bs - 4.0, by, bs, bs);

    // Draggable header area (excluding right icon buttons)
    let drag_r = RectF::new(0.0, 0.0, (pin_r.x - 6.0).max(80.0), header_h);
    st.push_hit(drag_r, UiCommand::DragWindowHeader, false);

    // Unified Azure Fluent V layered glass clipboard logo mark + title
    draw_brand_logo(c, 14.0, 13.0);
    c.draw_text(
        tr(&lang, "AppTitle"),
        RectF::new(42.0, 0.0, 120.0, header_h),
        FontRole::Title13Semi,
        th.text_primary,
        TextAlign::Left,
        true,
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
        set_r,
        IconKind::Settings,
        st.overlay == ActiveOverlay::CenteredSettings,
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
    draw_icon_btn(
        c,
        st,
        &th,
        min_r,
        IconKind::Minimize,
        false,
        false,
        hover_pt.map(|(x, y)| min_r.contains(x, y)).unwrap_or(false),
        UiCommand::MinimizeWindow,
    );
    draw_icon_btn(
        c,
        st,
        &th,
        close_r,
        IconKind::Close,
        false,
        true,
        hover_pt
            .map(|(x, y)| close_r.contains(x, y))
            .unwrap_or(false),
        UiCommand::CloseWindow,
    );

    // 2. Toolbar: Search + Category Pills + Scratchpad (wraps onto 2 rows when narrow)
    let pad = 16.0;
    let mut y = header_h + 12.0;
    let btn_w = 30.0;
    let btn_gap = 5.0;
    let right_btns_w = btn_w * 3.0 + btn_gap * 2.0;
    let compact_toolbar = dip_w < 1040.0;
    let search_w = if compact_toolbar {
        (dip_w - pad * 2.0 - right_btns_w - 10.0).max(120.0)
    } else {
        (dip_w * 0.34).clamp(220.0, 340.0)
    };
    let search_r = RectF::new(pad, y, search_w, 32.0);
    let search_state = st.search_input;
    draw_search_input(
        c,
        st,
        &th,
        search_r,
        &search_state,
        tr(&lang, "SearchPlaceholder"),
        hover_pt,
    );

    let note_r = RectF::new(dip_w - pad - btn_w, y, btn_w, 32.0);
    let ext_r = RectF::new(note_r.x - btn_gap - btn_w, y, btn_w, 32.0);
    let multi_r = RectF::new(ext_r.x - btn_gap - btn_w, y, btn_w, 32.0);

    let multi_active = st.multi_select_mode || !st.selected_card_ids.is_empty();
    draw_icon_btn(
        c,
        st,
        &th,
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
        &th,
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
        &th,
        note_r,
        IconKind::Note,
        st.scratchpad_expanded,
        false,
        hover_pt
            .map(|(x, y)| note_r.contains(x, y))
            .unwrap_or(false),
        UiCommand::ToggleScratchpad,
    );

    if compact_toolbar {
        y += 40.0;
        let pills_r = RectF::new(pad, y, (dip_w - pad * 2.0).max(80.0), 26.0);
        draw_category_pills(c, st, &th, pills_r, hover_pt);
        y += 34.0;
    } else {
        let pills_x = search_r.x + search_r.w + 12.0;
        let pills_r = RectF::new(
            pills_x,
            y + 3.0,
            (multi_r.x - 10.0 - pills_x).max(80.0),
            26.0,
        );
        draw_category_pills(c, st, &th, pills_r, hover_pt);
        y += 42.0;
    }

    // External Batch Copy active status banner
    if st.external_batch_active {
        let eb_h = 32.0;
        let eb_r = RectF::new(pad, y, dip_w - pad * 2.0, eb_h);
        draw_external_batch_bar(c, st, &th, eb_r, hover_pt);
        y += eb_h + 8.0;
    }

    // In-app Multi-Select action bar
    if st.multi_select_mode || !st.selected_card_ids.is_empty() {
        let bar_w = dip_w - pad * 2.0;
        let ms_h = multi_select_bar_height(bar_w);
        let ms_r = RectF::new(pad, y, bar_w, ms_h);
        draw_multi_select_bar(c, st, &th, ms_r, hover_pt);
        y += ms_h + 8.0;
    }

    // Optional Scratchpad
    if st.scratchpad_expanded {
        let sp_h = 74.0;
        let sp_r = RectF::new(pad, y, dip_w - pad * 2.0, sp_h);
        c.fill_rounded(sp_r, 8.0, th.card_bg);
        c.stroke_rounded(sp_r.inset(0.5), 8.0, 1.0, th.border);
        let sp_hdr_r = RectF::new(sp_r.x, sp_r.y, sp_r.w - 98.0, 24.0);
        st.push_hit(sp_hdr_r, UiCommand::ToggleScratchpad, true);
        let copy_r = RectF::new(sp_r.x + sp_r.w - 94.0, sp_r.y + 6.0, 42.0, 20.0);
        let clr_r = RectF::new(sp_r.x + sp_r.w - 48.0, sp_r.y + 6.0, 40.0, 20.0);
        c.draw_text(
            tr(&lang, "ScratchpadTitle"),
            RectF::new(sp_r.x + 10.0, sp_r.y + 6.0, 80.0, 20.0),
            FontRole::Ui105,
            th.text_secondary,
            TextAlign::Left,
            true,
        );
        draw_pill_btn(
            c,
            st,
            &th,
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
            &th,
            clr_r,
            tr(&lang, "ScratchpadClear"),
            false,
            false,
            false,
            hover_pt.map(|(x, y)| clr_r.contains(x, y)).unwrap_or(false),
            UiCommand::ClearScratchpad,
        );
        let sp_state = st.scratchpad_input;
        draw_text_input(
            c,
            st,
            &th,
            RectF::new(sp_r.x + 8.0, sp_r.y + 28.0, sp_r.w - 16.0, sp_h - 34.0),
            FocusedField::Scratchpad,
            &sp_state,
            tr(&lang, "ScratchpadPlaceholder"),
            None,
            true,
        );
        y += sp_h + 10.0;
    }

    // Optional Paste Queue Bar
    if !st.paste_queue.is_empty() {
        let q_r = RectF::new(pad, y, dip_w - pad * 2.0, 30.0);
        c.fill_rounded(q_r, 7.0, th.accent_soft);
        let q_lbl = tr_fmt1(&lang, "QueueCount", st.paste_queue.len());
        c.draw_text(
            &q_lbl,
            RectF::new(q_r.x + 12.0, q_r.y, 160.0, 30.0),
            FontRole::Ui115Med,
            th.accent,
            TextAlign::Left,
            true,
        );
        let next_r = RectF::new(q_r.x + q_r.w - 116.0, q_r.y + 4.0, 64.0, 22.0);
        let clr_r = RectF::new(q_r.x + q_r.w - 48.0, q_r.y + 4.0, 40.0, 22.0);
        draw_pill_btn(
            c,
            st,
            &th,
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
            &th,
            clr_r,
            tr(&lang, "QueueClear"),
            false,
            false,
            false,
            hover_pt.map(|(x, y)| clr_r.contains(x, y)).unwrap_or(false),
            UiCommand::ClearQueue,
        );
        y += 38.0;
    }

    // 3. Responsive 1..=4 Column Virtualized Card Grid
    let footer_h = 30.0;
    let grid_r = RectF::new(0.0, y, dip_w, (dip_h - footer_h - y).max(60.0));
    let cols = centered_grid_cols(dip_w);
    let gap = CENTERED_CARD_GAP;
    let col_w = (dip_w - pad * 2.0 - gap * (cols.saturating_sub(1) as f32)) / cols as f32;
    let card_h = centered_card_height_for_density(st.settings.card_density);
    let rows = st.cards.len().div_ceil(cols);
    let total_h = rows as f32 * (card_h + gap) + 12.0;
    st.list_max_scroll = (total_h - grid_r.h).max(0.0);
    st.list_scroll_y = st.list_scroll_y.clamp(0.0, st.list_max_scroll);

    c.push_clip(grid_r);
    st.push_hit_clip(grid_r);
    let grid_hover = hover_pt.filter(|&(hx, hy)| grid_r.contains(hx, hy));
    let count = st.cards.len();
    let row_stride = card_h + gap;
    let first_row = ((st.list_scroll_y - 22.0) / row_stride).floor().max(0.0) as usize;
    let last_row = ((st.list_scroll_y + grid_r.h + 20.0) / row_stride)
        .floor()
        .max(0.0) as usize;
    let start_idx = first_row.saturating_mul(cols).min(count);
    let end_idx = last_row.saturating_add(1).saturating_mul(cols).min(count);
    for idx in start_idx..end_idx {
        let row = idx / cols;
        let col = idx % cols;
        let cy = grid_r.y + 2.0 + row as f32 * row_stride - st.list_scroll_y;
        if cy + card_h < grid_r.y - 20.0 || cy > grid_r.y + grid_r.h + 20.0 {
            continue;
        }
        let cx = pad + col as f32 * (col_w + gap);
        draw_card(
            c,
            st,
            &th,
            RectF::new(cx, cy, col_w, card_h),
            idx,
            grid_hover,
            true,
        );
    }
    st.pop_hit_clip();
    c.pop_clip();
    draw_scrollbar(c, &th, grid_r, st.list_scroll_y, st.list_max_scroll);

    // 4. Footer Bar (30px)
    let footer_r = RectF::new(0.0, dip_h - footer_h, dip_w, footer_h);
    c.fill_rect(footer_r, th.header_bg);
    c.draw_line(
        0.0,
        footer_r.y + 0.5,
        dip_w,
        footer_r.y + 0.5,
        1.0,
        th.border,
    );

    let mem_str = st.memory_text;
    let mem_w = c.gfx.measure_text_width(mem_str, FontRole::Mono10) + 12.0;
    let mem_r = RectF::new(
        dip_w - 16.0 - mem_w,
        footer_r.y + 4.0,
        mem_w,
        footer_h - 8.0,
    );
    let tips_w = (dip_w - 200.0).min((mem_r.x - 86.0 - 20.0).max(60.0));
    c.draw_text(
        tr(&lang, "BottomTips"),
        RectF::new(16.0, footer_r.y, tips_w, footer_h),
        FontRole::Ui105,
        th.text_secondary,
        TextAlign::Left,
        true,
    );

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

    let count_str = format!("{} ·", tr_fmt1(&lang, "SidebarRecordCount", st.cards.len()));
    c.draw_text(
        &count_str,
        RectF::new(mem_r.x - 86.0, footer_r.y, 82.0, footer_h),
        FontRole::Ui105,
        th.text_secondary,
        TextAlign::Right,
        true,
    );

    draw_active_overlay(c, st, &th, bounds, hover_pt);
    draw_toast(c, st, &th, bounds);

    if masked {
        c.pop_rounded_clip();
    }
    // Crisp anti-aliased 1px outer border along the true 12px R-corner perimeter (concentric radius = corner_r - 0.5)
    c.stroke_rounded(bounds.inset(0.5), corner_r - 0.5, 1.0, th.border);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::{
        FrameLayoutOutput, MediaView, SidebarView, TextBufferView, UiRenderModel, UpdateView,
    };
    use crate::gfx::GfxContext;
    use domain::models::{AppSettings, DbStats, ItemType, OcrStatus};

    fn test_cards(count: usize) -> Vec<crate::contracts::CardViewItem> {
        (0..count)
            .map(|i| crate::contracts::CardViewItem {
                id: (i + 1) as i64,
                item_type: ItemType::Text,
                content: format!("card-{i}"),
                summary: format!("card-{i}"),
                source_app: "Test".to_string(),
                created_at: "2026-01-01T00:00:00".to_string(),
                is_pinned: false,
                is_favorite: false,
                char_count: 6,
                custom_tag: String::new(),
                ocr_text: String::new(),
                note: String::new(),
                full_image_path: String::new(),
                full_source_icon_path: String::new(),
                is_ocr_keyword_matched: false,
                sensitive: None,
                sha256: String::new(),
                ocr_status: OcrStatus::Done,
                missing_files: Vec::new(),
                file_icon_paths: Vec::new(),
            })
            .collect()
    }

    fn render_at(
        dip_w: f32,
        dip_h: f32,
        cards: &[crate::contracts::CardViewItem],
    ) -> FrameLayoutOutput {
        let settings = AppSettings::default();
        let stats = DbStats::default();
        let empty = TextBufferView::default();
        let model = UiRenderModel {
            settings: &settings,
            lang: "zh-CN",
            cards,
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
            search_input: empty,
            scratchpad_input: empty,
            scratchpad_expanded: false,
            blacklist_input: empty,
            add_tag_name: empty,
            add_tag_icon: empty,
            add_tag_template: empty,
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
            brightness: 100,
            volume: 50,
            vol_muted: false,
            media: MediaView::default(),
            memory_text: "12 MB",
            toast: None,
            lan: None,
            ocr_backfill_progress: None,
            update: UpdateView::default(),
            switch_anims: &[],
            caret_anchor_dip: (0.0, 0.0),
        };
        let gfx = GfxContext::new().expect("gfx");
        let mut out = FrameLayoutOutput::default();
        gfx.render_offscreen_rgba(dip_w as u32, dip_h as u32, 1.0, |c| {
            render_centered(c, &model, &mut out, dip_w, dip_h, None);
        })
        .expect("render");
        out
    }

    #[test]
    fn centered_grid_cols_scales_between_one_and_four_columns() {
        assert_eq!(centered_grid_cols(380.0), 1);
        assert_eq!(centered_grid_cols(639.0), 1);
        assert_eq!(centered_grid_cols(640.0), 2);
        assert_eq!(centered_grid_cols(860.0), 2);
        assert_eq!(centered_grid_cols(1039.0), 2);
        assert_eq!(centered_grid_cols(1040.0), 3);
        assert_eq!(centered_grid_cols(1419.0), 3);
        assert_eq!(centered_grid_cols(1420.0), 4);
        assert_eq!(centered_grid_cols(1920.0), 4);
    }

    #[test]
    fn centered_layout_wraps_toolbar_and_arranges_1_to_4_columns() {
        let _com = win::com::ComGuard::sta();
        let cards = test_cards(5);
        let card_rects = |out: &FrameLayoutOutput| -> Vec<RectF> {
            out.hit_zones
                .iter()
                .filter_map(|z| match z.command {
                    UiCommand::SelectCard(_) => Some(z.rect),
                    _ => None,
                })
                .collect()
        };

        // 1 column + wrapped pills row
        let narrow = render_at(380.0, 760.0, &cards);
        assert!(
            narrow.pills_bar_rect.y > 90.0,
            "pills must wrap onto second row"
        );
        let r1 = card_rects(&narrow);
        assert_eq!(r1.len(), 5);
        assert_eq!(r1[0].x, r1[1].x, "narrow mode must stack cards in 1 column");

        // 2 columns + two-row toolbar so category pills expand cleanly at 860px
        let medium = render_at(860.0, 580.0, &cards);
        assert!(
            medium.pills_bar_rect.y > 90.0,
            "medium mode wraps pills onto second row"
        );
        let r2 = card_rects(&medium);
        assert_eq!(
            r2[0].y, r2[1].y,
            "first two cards share row 0 in 2-col mode"
        );
        assert!(r2[2].y > r2[0].y, "third card wraps to row 1 in 2-col mode");

        // 3 columns + single-row toolbar
        let wide3 = render_at(1280.0, 720.0, &cards);
        assert!(
            wide3.pills_bar_rect.y < 70.0,
            "wide mode uses single-row toolbar"
        );
        let r3 = card_rects(&wide3);
        assert_eq!(r3[0].y, r3[1].y);
        assert_eq!(
            r3[1].y, r3[2].y,
            "first three cards share row 0 in 3-col mode"
        );
        assert!(
            r3[3].y > r3[0].y,
            "fourth card wraps to row 1 in 3-col mode"
        );

        // 4 columns (capped at 4)
        let wide4 = render_at(1600.0, 720.0, &cards);
        let r4 = card_rects(&wide4);
        assert_eq!(r4[0].y, r4[1].y);
        assert_eq!(r4[1].y, r4[2].y);
        assert_eq!(
            r4[2].y, r4[3].y,
            "first four cards share row 0 in 4-col mode"
        );
        assert!(r4[4].y > r4[0].y, "fifth card wraps to row 1 in 4-col mode");
    }

    #[test]
    fn centered_header_places_pin_left_of_lan_without_drag_overlap() {
        let _com = win::com::ComGuard::sta();
        let cards = test_cards(1);
        for dip_w in [380.0_f32, 860.0_f32] {
            let out = render_at(dip_w, 600.0, &cards);
            let find_cmd = |cmd: UiCommand| -> RectF {
                out.hit_zones
                    .iter()
                    .find(|z| z.command == cmd)
                    .map(|z| z.rect)
                    .expect("expected header hit zone")
            };
            let drag = find_cmd(UiCommand::DragWindowHeader);
            let pin = find_cmd(UiCommand::TogglePinWindow);
            let lan = find_cmd(UiCommand::ToggleLanOverlay);
            let theme = find_cmd(UiCommand::QuickToggleTheme);
            let settings = find_cmd(UiCommand::OpenSettings);
            let minimize = find_cmd(UiCommand::MinimizeWindow);
            let close = find_cmd(UiCommand::CloseWindow);

            assert!(
                pin.x + pin.w <= lan.x,
                "pin button must sit to the left of LAN button at dip_w={dip_w}"
            );
            assert!(
                drag.x + drag.w <= pin.x,
                "drag header must not overlap pin button at dip_w={dip_w}"
            );
            assert!(lan.x < theme.x);
            assert!(theme.x < settings.x);
            assert!(settings.x < minimize.x);
            assert!(minimize.x < close.x);
        }
    }

    #[test]
    fn centered_settings_renders_full_page_with_responsive_tabs() {
        let _com = win::com::ComGuard::sta();
        let gfx = GfxContext::new().expect("gfx");
        let settings = AppSettings {
            window_mode: domain::models::WindowMode::Centered,
            ..Default::default()
        };
        let stats = DbStats::default();
        let empty = TextBufferView::default();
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
            overlay: ActiveOverlay::CenteredSettings,
            focused: FocusedField::None,
            is_pinned: false,
            search_input: empty,
            scratchpad_input: empty,
            scratchpad_expanded: false,
            blacklist_input: empty,
            add_tag_name: empty,
            add_tag_icon: empty,
            add_tag_template: empty,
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
            brightness: 100,
            volume: 50,
            vol_muted: false,
            media: MediaView::default(),
            memory_text: "12 MB",
            toast: None,
            lan: None,
            ocr_backfill_progress: None,
            update: UpdateView::default(),
            switch_anims: &[],
            caret_anchor_dip: (0.0, 0.0),
        };

        for dip_w in [460.0_f32, 860.0_f32] {
            let mut out = FrameLayoutOutput::default();
            gfx.render_offscreen_rgba(dip_w as u32, 600, 1.0, |c| {
                render_centered(c, &model, &mut out, dip_w, 600.0, None);
            })
            .expect("render centered settings");
            assert!(out
                .hit_zones
                .iter()
                .any(|z| z.command == UiCommand::CloseSettings));
            assert!(out
                .hit_zones
                .iter()
                .any(|z| z.command == UiCommand::DragWindowHeader));
            assert!(out
                .hit_zones
                .iter()
                .any(|z| z.command == UiCommand::MinimizeWindow));
            assert!(out
                .hit_zones
                .iter()
                .any(|z| z.command == UiCommand::CloseWindow));
            assert!(
                !out.hit_zones
                    .iter()
                    .any(|z| z.command == UiCommand::OpenSettings),
                "clipboard header gear must not appear in full-page centered settings"
            );
            let tabs: Vec<RectF> = out
                .hit_zones
                .iter()
                .filter(|z| matches!(z.command, UiCommand::SelectSettingsTab(_)))
                .map(|z| z.rect)
                .collect();
            assert_eq!(tabs.len(), 5);
            if dip_w < 640.0 {
                assert!(tabs.windows(2).all(|w| (w[0].y - w[1].y).abs() < 0.5));
            } else {
                assert!(tabs.windows(2).all(|w| (w[0].x - w[1].x).abs() < 0.5));
            }
        }
    }

    #[test]
    fn centered_shortcut_help_overlay_renders_in_zh_and_en_with_cancel_hit_zone() {
        let _com = win::com::ComGuard::sta();
        let gfx = GfxContext::new().expect("gfx");
        let settings = AppSettings {
            window_mode: domain::models::WindowMode::Centered,
            hotkey_modifiers: "Ctrl+Alt".to_string(),
            hotkey_key: "C".to_string(),
            ..Default::default()
        };
        let stats = DbStats::default();
        let empty = TextBufferView::default();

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
                search_input: empty,
                scratchpad_input: empty,
                scratchpad_expanded: false,
                blacklist_input: empty,
                add_tag_name: empty,
                add_tag_icon: empty,
                add_tag_template: empty,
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
                brightness: 100,
                volume: 50,
                vol_muted: false,
                media: MediaView::default(),
                memory_text: "12 MB",
                toast: None,
                lan: None,
                ocr_backfill_progress: None,
                update: UpdateView::default(),
                switch_anims: &[],
                caret_anchor_dip: (0.0, 0.0),
            };
            let mut out = FrameLayoutOutput::default();
            gfx.render_offscreen_rgba(860, 580, 1.0, |c| {
                render_centered(c, &model, &mut out, 860.0, 580.0, None);
            })
            .expect("render centered shortcut help overlay");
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
    fn centered_card_height_scales_monotonically_with_density() {
        use domain::models::CardDensity;
        let compact = centered_card_height_for_density(CardDensity::Compact);
        let standard = centered_card_height_for_density(CardDensity::Standard);
        let comfortable = centered_card_height_for_density(CardDensity::Comfortable);
        assert_eq!(compact, 84.0);
        assert_eq!(standard, CENTERED_CARD_H);
        assert_eq!(standard, 114.0);
        assert_eq!(comfortable, 156.0);
        assert!(compact < standard && standard < comfortable);
    }
}
