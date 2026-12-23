use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::Path;

use domain::app_policy::{friendly_app_name, normalize_process_name};
use domain::i18n::{tr, tr_fmt1, tr_fmt2, tr_fmt3};
use domain::models::{
    AppPolicyFlags, AppPolicyOrigin, AppPolicyRule, BackdropMode, CardClickBehavior, CardDensity,
    MonitorStrategy, ThemeKind, WindowMode,
};
use domain::theme::{get_spec, Rgba};

use crate::contracts::{
    BoolSetting, FocusedField, FrameLayoutOutput, SettingPatch, SettingsTab, TextBufferView,
    UiCommand, UiRenderModel, UpdateUiPhase,
};
use crate::gfx::{Canvas, FontRole, RectF, TextAlign};
use crate::views::icons::{draw_icon, IconKind};
use crate::views::widgets::{
    draw_brand_logo, draw_icon_btn, draw_pill_btn, draw_scrollbar, draw_segmented, draw_slider_row,
    draw_text_input, draw_toast, draw_update_blink_dot, RgbaAlphaExt, ThemeRuntime,
};
use crate::views::ViewCtx;

/// Default DIP width of the standalone settings window.
pub const SETTINGS_WIN_DIP_W: f32 = 760.0;
/// Default DIP height of the standalone settings window.
pub const SETTINGS_WIN_DIP_H: f32 = 540.0;

/// Viewport width threshold switching between top segmented tabs and left nav rail.
pub const SETTINGS_WIDE_BREAKPOINT: f32 = 640.0;

const WIDE_NAV_W: f32 = 164.0;
const MAX_CONTENT_W: f32 = 600.0;
const CARD_RADIUS: f32 = 10.0;
const CARD_INNER_PAD_X: f32 = 10.0;
const CARD_PAD_Y: f32 = 4.0;
const SECTION_GAP: f32 = 14.0;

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

/// Shared `[< Back]` pill button for Sidebar and Centered settings headers.
pub fn draw_settings_back_button(
    c: &Canvas<'_>,
    st: &mut ViewCtx<'_, '_>,
    th: &ThemeRuntime,
    rect: RectF,
    lang: &str,
    hover_pt: Option<(f32, f32)>,
) {
    let hov = hover_pt.map(|(x, y)| rect.contains(x, y)).unwrap_or(false);
    c.fill_rounded(rect, 7.0, if hov { th.card_hover } else { th.card_bg });
    c.stroke_rounded(
        rect.inset(0.5),
        7.0,
        1.0,
        if hov {
            th.accent.with_alpha_override(130)
        } else {
            th.border
        },
    );
    draw_icon(
        c,
        IconKind::Back,
        RectF::new(rect.x + 8.0, rect.y + (rect.h - 14.0) * 0.5, 14.0, 14.0),
        if hov { th.accent } else { th.text_primary },
    );
    c.draw_text(
        tr(lang, "BtnBack"),
        RectF::new(rect.x + 24.0, rect.y, rect.w - 28.0, rect.h),
        FontRole::Ui115Med,
        if hov { th.accent } else { th.text_primary },
        TextAlign::Left,
        true,
    );
    st.push_hit(rect, UiCommand::CloseSettings, true);
}

/// Full-window renderer for the standalone QQ-style two-column Settings window.
pub fn render_settings_window(
    c: &mut Canvas<'_>,
    model: &UiRenderModel<'_>,
    out: &mut FrameLayoutOutput,
    dip_w: f32,
    dip_h: f32,
    hover_pt: Option<(f32, f32)>,
) {
    render_settings_window_with_policies(c, model, out, dip_w, dip_h, hover_pt, &[], &[]);
}

/// Full-window renderer that explicitly supplies per-app policy rules and
/// discovered source applications without widening `UiRenderModel`.
pub fn render_settings_window_with_policies(
    c: &mut Canvas<'_>,
    model: &UiRenderModel<'_>,
    out: &mut FrameLayoutOutput,
    dip_w: f32,
    dip_h: f32,
    hover_pt: Option<(f32, f32)>,
    policy_rules: &[AppPolicyRule],
    known_source_apps: &[(String, String)],
) {
    let mut st = ViewCtx::new(model, out);
    st.begin_frame();
    let th = ThemeRuntime::from_state(&st);
    let bounds = RectF::new(0.0, 0.0, dip_w, dip_h);
    let lang = st.lang().to_string();
    let corner_r = 12.0;

    c.clear(Rgba::new(0, 0, 0, 0));
    let masked = c.push_rounded_clip(bounds, corner_r);

    let is_custom = st.settings.theme_mode == ThemeKind::Custom
        && !st.settings.custom_background_image_path.trim().is_empty();
    if is_custom {
        c.fill_rounded(bounds, corner_r, th.spec.canvas.with_alpha(255));
        c.push_clip(bounds);
        let _ = c.draw_image_cover(&st.settings.custom_background_image_path, bounds, 1280);
        let ov_a = (st.settings.background_overlay_opacity.clamp(0.15, 0.92) * 255.0).round() as u8;
        c.fill_rect(bounds, Rgba::new(0x10, 0x10, 0x14, ov_a.max(150)));
        c.pop_clip();
    } else {
        c.fill_rounded(bounds, corner_r, th.spec.canvas.with_alpha(250));
    }

    let header_h = 46.0;
    c.fill_rect(
        RectF::new(0.0, 0.0, dip_w, header_h),
        th.header_bg.with_alpha_override(245),
    );
    c.draw_line(0.0, header_h - 0.5, dip_w, header_h - 0.5, 1.0, th.border);

    let by = 10.0;
    let bs = 26.0;
    let close_r = RectF::new(dip_w - 12.0 - bs, by, bs, bs);
    let min_r = RectF::new(close_r.x - 4.0 - bs, by, bs, bs);
    let ver_r = RectF::new(min_r.x - 82.0, 9.0, 74.0, 28.0);
    let drag_r = RectF::new(0.0, 0.0, (ver_r.x - 6.0).max(80.0), header_h);
    st.push_hit(drag_r, UiCommand::DragWindowHeader, false);

    draw_brand_logo(c, 14.0, 13.0);
    c.draw_text(
        tr(&lang, "SettingsTitle"),
        RectF::new(42.0, 0.0, (ver_r.x - 48.0).max(80.0), header_h),
        FontRole::Title13Semi,
        th.text_primary,
        TextAlign::Left,
        true,
    );

    let ver_badge = format!("v{}", domain::APP_VERSION);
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
        &mut st,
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
        &mut st,
        &th,
        close_r,
        IconKind::Close,
        false,
        true,
        hover_pt
            .map(|(x, y)| close_r.contains(x, y))
            .unwrap_or(false),
        UiCommand::CloseSettings,
    );

    let body_r = RectF::new(0.0, header_h, dip_w, (dip_h - header_h).max(40.0));
    draw_settings_view_inner(
        c,
        &mut st,
        &th,
        body_r,
        hover_pt,
        true,
        policy_rules,
        known_source_apps,
    );

    draw_toast(c, &mut st, &th, bounds);

    if masked {
        c.pop_rounded_clip();
    }
    c.stroke_rounded(bounds.inset(0.5), corner_r - 0.5, 1.0, th.border);
    st.finish();
}

/// Responsive settings view shared by SidebarWindow and CenteredWindow.
pub fn draw_settings_view(
    c: &mut Canvas<'_>,
    st: &mut ViewCtx<'_, '_>,
    th: &ThemeRuntime,
    area: RectF,
    hover_pt: Option<(f32, f32)>,
) {
    draw_settings_view_inner(c, st, th, area, hover_pt, false, &[], &[]);
}

fn draw_settings_view_inner(
    c: &mut Canvas<'_>,
    st: &mut ViewCtx<'_, '_>,
    th: &ThemeRuntime,
    area: RectF,
    hover_pt: Option<(f32, f32)>,
    standalone: bool,
    policy_rules: &[AppPolicyRule],
    known_source_apps: &[(String, String)],
) {
    let lang = st.lang().to_string();
    let active_tab = st.settings_tab;
    let wide = area.w >= SETTINGS_WIDE_BREAKPOINT;

    let tabs = [
        (SettingsTab::General, tr(&lang, "SettingsTabGeneral")),
        (SettingsTab::Appearance, tr(&lang, "SettingsTabAppearance")),
        (SettingsTab::Privacy, tr(&lang, "SettingsTabPrivacy")),
        (SettingsTab::Data, tr(&lang, "SettingsTabData")),
        (SettingsTab::About, tr(&lang, "SettingsTabAbout")),
    ];

    let scroll_area = if wide {
        let nav_r = RectF::new(area.x, area.y, WIDE_NAV_W, area.h);
        draw_wide_nav_rail(c, st, th, nav_r, &lang, &tabs, active_tab, hover_pt);
        RectF::new(
            area.x + WIDE_NAV_W,
            area.y,
            (area.w - WIDE_NAV_W).max(40.0),
            area.h,
        )
    } else {
        let bar_h = 42.0;
        let bar_r = RectF::new(area.x, area.y, area.w, bar_h);
        draw_narrow_tab_bar(c, st, th, bar_r, &tabs, active_tab, hover_pt);
        RectF::new(area.x, area.y + bar_h, area.w, (area.h - bar_h).max(40.0))
    };

    c.push_clip(scroll_area);
    st.push_hit_clip(scroll_area);
    let hover_in = hover_pt.filter(|&(hx, hy)| scroll_area.contains(hx, hy));

    let pad_x = if wide { 18.0 } else { 14.0 };
    let col_w = if wide {
        (scroll_area.w - pad_x * 2.0).clamp(160.0, MAX_CONTENT_W)
    } else {
        (scroll_area.w - pad_x * 2.0).max(120.0)
    };
    let col_x = scroll_area.x + pad_x;
    let inner_w = (col_w - CARD_INNER_PAD_X * 2.0).max(80.0);

    let cards = build_tab_cards(
        c,
        st,
        &lang,
        active_tab,
        inner_w,
        wide,
        standalone,
        policy_rules,
        known_source_apps,
    );
    let start_y = scroll_area.y + 12.0 - st.settings_scroll_y;
    let mut y = start_y;

    for card in &cards {
        y = draw_card_group(c, st, th, col_x, y, col_w, card, hover_in);
        y += SECTION_GAP;
    }

    let total_content_h = (y - start_y + 4.0).max(0.0);
    st.settings_max_scroll = (total_content_h - scroll_area.h).max(0.0);
    st.settings_scroll_y = st.settings_scroll_y.clamp(0.0, st.settings_max_scroll);

    st.pop_hit_clip();
    c.pop_clip();
    draw_scrollbar(
        c,
        th,
        scroll_area,
        st.settings_scroll_y,
        st.settings_max_scroll,
    );
}

fn draw_narrow_tab_bar(
    c: &Canvas<'_>,
    st: &mut ViewCtx<'_, '_>,
    th: &ThemeRuntime,
    bar_r: RectF,
    tabs: &[(SettingsTab, &str); 5],
    active_tab: SettingsTab,
    hover_pt: Option<(f32, f32)>,
) {
    c.fill_rect(bar_r, th.header_bg.with_alpha_override(205));
    c.draw_line(
        bar_r.x,
        bar_r.bottom() - 0.5,
        bar_r.right(),
        bar_r.bottom() - 0.5,
        1.0,
        th.border,
    );

    let seg_r = RectF::new(
        bar_r.x + 14.0,
        bar_r.y + 7.0,
        (bar_r.w - 28.0).max(120.0),
        28.0,
    );
    let items: [(&str, bool, UiCommand); 5] = [
        (
            tabs[0].1,
            active_tab == tabs[0].0,
            UiCommand::SelectSettingsTab(tabs[0].0),
        ),
        (
            tabs[1].1,
            active_tab == tabs[1].0,
            UiCommand::SelectSettingsTab(tabs[1].0),
        ),
        (
            tabs[2].1,
            active_tab == tabs[2].0,
            UiCommand::SelectSettingsTab(tabs[2].0),
        ),
        (
            tabs[3].1,
            active_tab == tabs[3].0,
            UiCommand::SelectSettingsTab(tabs[3].0),
        ),
        (
            tabs[4].1,
            active_tab == tabs[4].0,
            UiCommand::SelectSettingsTab(tabs[4].0),
        ),
    ];
    draw_segmented(c, st, th, seg_r, &items, hover_pt);

    if st.update.has_available {
        draw_update_blink_dot(c, seg_r.right() - 8.0, seg_r.y + 8.0, st.update.blink_on);
    }
}

fn draw_wide_nav_rail(
    c: &Canvas<'_>,
    st: &mut ViewCtx<'_, '_>,
    th: &ThemeRuntime,
    nav_r: RectF,
    lang: &str,
    tabs: &[(SettingsTab, &str); 5],
    active_tab: SettingsTab,
    hover_pt: Option<(f32, f32)>,
) {
    c.fill_rect(nav_r, th.header_bg);
    c.draw_line(
        nav_r.right() - 0.5,
        nav_r.y,
        nav_r.right() - 0.5,
        nav_r.bottom(),
        1.0,
        th.border,
    );

    let mut ny = nav_r.y + 14.0;
    let item_w = nav_r.w - 20.0;
    let item_h = 34.0;
    for &(tab, label) in tabs {
        let r = RectF::new(nav_r.x + 10.0, ny, item_w, item_h);
        let active = active_tab == tab;
        let hov = hover_pt.map(|(x, y)| r.contains(x, y)).unwrap_or(false);
        if active {
            c.fill_rounded(r, 7.0, th.accent_soft);
            c.fill_rounded(
                RectF::new(r.x + 4.0, r.y + 8.0, 3.0, r.h - 16.0),
                1.5,
                th.accent,
            );
        } else if hov {
            c.fill_rounded(r, 7.0, th.card_hover);
        }
        let fg_col = if active {
            th.accent
        } else if hov {
            th.text_primary
        } else {
            th.text_secondary
        };
        let icon = match tab {
            SettingsTab::General => IconKind::Settings,
            SettingsTab::Appearance => IconKind::Sun,
            SettingsTab::Privacy => IconKind::Eye,
            SettingsTab::Data => IconKind::Clipboard,
            SettingsTab::About => IconKind::Info,
        };
        draw_icon(
            c,
            icon,
            RectF::new(r.x + 14.0, r.y + (r.h - 14.0) * 0.5, 14.0, 14.0),
            fg_col,
        );
        c.draw_text(
            label,
            RectF::new(r.x + 34.0, r.y, r.w - 42.0, r.h),
            if active {
                FontRole::Ui115Med
            } else {
                FontRole::Ui115
            },
            fg_col,
            TextAlign::Left,
            true,
        );
        if tab == SettingsTab::About && st.update.has_available {
            draw_update_blink_dot(c, r.right() - 12.0, r.y + r.h * 0.5, st.update.blink_on);
        }
        st.push_hit(r, UiCommand::SelectSettingsTab(tab), true);
        ny += item_h + 4.0;
    }

    let show_exit = st.settings.hide_tray_and_taskbar;
    if show_exit && nav_r.h >= 270.0 {
        let foot_y = nav_r.bottom() - 74.0;
        c.draw_line(
            nav_r.x + 12.0,
            foot_y,
            nav_r.right() - 12.0,
            foot_y,
            1.0,
            th.border,
        );
        let summary = format!(
            "{} · {}",
            tr_fmt1(lang, "SidebarRecordCount", st.stats.total_count),
            st.memory_text
        );
        c.draw_text(
            &summary,
            RectF::new(nav_r.x + 12.0, foot_y + 8.0, nav_r.w - 24.0, 16.0),
            FontRole::Ui10,
            th.text_secondary,
            TextAlign::Center,
            true,
        );
        let exit_r = RectF::new(nav_r.x + 10.0, foot_y + 32.0, nav_r.w - 20.0, 28.0);
        let exit_hov = hover_pt
            .map(|(x, y)| exit_r.contains(x, y))
            .unwrap_or(false);
        let (bg, border, fg) = if exit_hov {
            (
                Rgba::new(0xEF, 0x44, 0x44, 34),
                Rgba::new(0xEF, 0x44, 0x44, 115),
                th.danger,
            )
        } else {
            (th.card_bg, th.border, th.text_secondary)
        };
        c.fill_rounded(exit_r, 6.0, bg);
        c.stroke_rounded(exit_r.inset(0.5), 6.0, 1.0, border);
        c.draw_text(
            tr(lang, "BtnExitApp"),
            RectF::new(exit_r.x + 6.0, exit_r.y, exit_r.w - 12.0, exit_r.h),
            if exit_hov {
                FontRole::Ui115Med
            } else {
                FontRole::Ui115
            },
            fg,
            TextAlign::Center,
            true,
        );
        st.push_hit(exit_r, UiCommand::ExitApp, true);
    } else if !show_exit && nav_r.h >= 240.0 {
        let foot_y = nav_r.bottom() - 48.0;
        c.draw_line(
            nav_r.x + 12.0,
            foot_y,
            nav_r.right() - 12.0,
            foot_y,
            1.0,
            th.border,
        );
        let count_str = tr_fmt1(lang, "SidebarRecordCount", st.stats.total_count);
        c.draw_text(
            &count_str,
            RectF::new(nav_r.x + 14.0, foot_y + 8.0, nav_r.w - 28.0, 16.0),
            FontRole::Ui105,
            th.text_secondary,
            TextAlign::Left,
            true,
        );
        c.draw_text(
            st.memory_text,
            RectF::new(nav_r.x + 14.0, foot_y + 24.0, nav_r.w - 28.0, 16.0),
            FontRole::Mono10,
            th.text_secondary.with_alpha_override(180),
            TextAlign::Left,
            true,
        );
    }
}

struct CardGroup<'a> {
    title: &'a str,
    danger: bool,
    rows: Vec<CardRow<'a>>,
}

struct SegRowData<'a> {
    label: &'a str,
    inline: bool,
    seg_w: f32,
    items: Vec<(&'a str, bool, UiCommand)>,
}

struct ActionSpec<'a> {
    label: Cow<'a, str>,
    active: bool,
    danger: bool,
    blink: bool,
    action: UiCommand,
}

enum CardRow<'a> {
    Toggle {
        label: &'a str,
        hint: Option<&'a str>,
        checked: bool,
        setting: BoolSetting,
    },
    PatchToggle {
        label: &'a str,
        checked: bool,
        command: UiCommand,
    },
    Segmented(SegRowData<'a>),
    SliderWithPresets {
        label: &'a str,
        value_text: String,
        ratio: f32,
        slider_cmd: UiCommand,
        presets: Vec<(&'a str, bool, UiCommand)>,
    },
    TextInput {
        label: &'a str,
        field: FocusedField,
        state: TextBufferView<'a>,
        placeholder: String,
    },
    StoragePath {
        label: &'a str,
        path: String,
        locked: bool,
        locked_tip: &'a str,
        btn_label: &'a str,
    },
    PrimaryAction {
        label: String,
        active: bool,
        danger: bool,
        action: UiCommand,
    },
    DualActions {
        left: ActionSpec<'a>,
        right: ActionSpec<'a>,
    },
    ThemeGrid {
        current_mode: ThemeKind,
        wallpaper_path: String,
        lang: String,
    },
    AboutSummary {
        version_text: String,
        install_kind: &'a str,
        stats_text: String,
    },
    InlineUpdate {
        height: f32,
        status_h: f32,
    },
    MarkdownNotes {
        height: f32,
        blocks: Vec<MeasuredMdBlock>,
    },
    PolicyHint {
        text: &'a str,
    },
    PolicyHeader {
        lang: &'a str,
    },
    PolicyAppRow {
        rule: AppPolicyRule,
        lang: &'a str,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MdRunStyle {
    Normal,
    Bold,
    Code,
    Link,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MdRun {
    text: String,
    style: MdRunStyle,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum MdBlockKind {
    Heading { level: u8, text: String },
    BulletItem { runs: Vec<MdRun> },
    OrderedItem { marker: String, runs: Vec<MdRun> },
    Quote { runs: Vec<MdRun> },
    CodeBlock { text: String },
    Divider,
    Paragraph { runs: Vec<MdRun> },
}

struct MeasuredMdBlock {
    kind: MdBlockKind,
    text_h: f32,
    total_h: f32,
}

fn seg_row<'a>(
    c: &Canvas<'_>,
    label: &'a str,
    inner_w: f32,
    items: Vec<(&'a str, bool, UiCommand)>,
) -> CardRow<'a> {
    let label_w = c.gfx.measure_text_width(label, FontRole::Ui115);
    let max_cell_w = items
        .iter()
        .map(|(txt, _, _)| c.gfx.measure_text_width(txt, FontRole::Ui115Med) + 16.0)
        .fold(0.0_f32, f32::max);
    let seg_min_w = max_cell_w * items.len() as f32 + 4.0;
    let inline_avail = inner_w - (label_w + 18.0);
    let inline = inline_avail >= seg_min_w && seg_min_w <= inner_w * 0.68;
    let seg_w = if inline {
        seg_min_w.max(132.0).min(inline_avail)
    } else {
        inner_w
    };
    CardRow::Segmented(SegRowData {
        label,
        inline,
        seg_w,
        items,
    })
}

fn row_height(row: &CardRow<'_>) -> f32 {
    match row {
        CardRow::Toggle { hint, .. } => {
            if hint.is_some() {
                52.0
            } else {
                38.0
            }
        }
        CardRow::PatchToggle { .. } => 38.0,
        CardRow::Segmented(seg) => {
            if seg.inline {
                40.0
            } else {
                60.0
            }
        }
        CardRow::SliderWithPresets { presets, .. } => {
            if presets.is_empty() {
                48.0
            } else {
                78.0
            }
        }
        CardRow::TextInput { .. } => 64.0,
        CardRow::StoragePath { locked, .. } => {
            if *locked {
                80.0
            } else {
                64.0
            }
        }
        CardRow::PrimaryAction { .. } | CardRow::DualActions { .. } => 44.0,
        CardRow::ThemeGrid { current_mode, .. } => {
            let base = 68.0 * 2.0 + 8.0 + 12.0;
            if *current_mode == ThemeKind::Custom {
                base + 36.0
            } else {
                base
            }
        }
        CardRow::AboutSummary { .. } => 42.0,
        CardRow::InlineUpdate { height, .. } | CardRow::MarkdownNotes { height, .. } => *height,
        CardRow::PolicyHint { .. } => 34.0,
        CardRow::PolicyHeader { .. } => 26.0,
        CardRow::PolicyAppRow { .. } => 40.0,
    }
}

const POLICY_FLAG_COLUMNS: [(AppPolicyFlags, &str); 5] = [
    (AppPolicyFlags::BLOCK_CAPTURE, "AppPolicyBlockCapture"),
    (AppPolicyFlags::BLOCK_WAKE, "AppPolicyBlockWake"),
    (AppPolicyFlags::COPY_PLAIN, "AppPolicyCopyPlain"),
    (AppPolicyFlags::PASTE_PLAIN, "AppPolicyPastePlain"),
    (AppPolicyFlags::SKIP_SENSITIVE, "AppPolicySkipSensitive"),
];

fn merged_app_policy_rules(
    policy_rules: &[AppPolicyRule],
    known_source_apps: &[(String, String)],
) -> Vec<AppPolicyRule> {
    let mut map: BTreeMap<String, (AppPolicyRule, bool)> = BTreeMap::new();
    for rule in policy_rules {
        let key = normalize_process_name(&rule.process_name);
        if key.is_empty() {
            continue;
        }
        let had_explicit = !rule.display_name.trim().is_empty();
        map.insert(
            key.clone(),
            (
                AppPolicyRule {
                    display_name: rule.display_name.trim().to_string(),
                    process_name: key,
                    flags: AppPolicyFlags::from_bits_truncate(rule.flags.bits()),
                    origin: rule.origin,
                    updated_at: rule.updated_at.clone(),
                },
                had_explicit,
            ),
        );
    }
    for (raw_proc, raw_display) in known_source_apps {
        let key = normalize_process_name(raw_proc);
        if key.is_empty() {
            continue;
        }
        let cleaned_display = friendly_app_name(&key, raw_display);
        map.entry(key.clone())
            .and_modify(|(existing, had_explicit)| {
                if !*had_explicit && !cleaned_display.is_empty() {
                    existing.display_name = cleaned_display.clone();
                    *had_explicit = true;
                }
            })
            .or_insert_with(|| {
                (
                    AppPolicyRule {
                        process_name: key,
                        display_name: cleaned_display,
                        flags: AppPolicyFlags::NONE,
                        origin: AppPolicyOrigin::User,
                        updated_at: String::new(),
                    },
                    true,
                )
            });
    }
    let mut out: Vec<AppPolicyRule> = map
        .into_values()
        .map(|(mut rule, _)| {
            rule.display_name = friendly_app_name(&rule.process_name, &rule.display_name);
            rule
        })
        .collect();
    out.sort_by(|a, b| {
        let a_active = !a.flags.is_empty();
        let b_active = !b.flags.is_empty();
        b_active
            .cmp(&a_active)
            .then_with(|| a.process_name.cmp(&b.process_name))
    });
    out
}

fn build_tab_cards<'a>(
    c: &Canvas<'_>,
    st: &ViewCtx<'_, 'a>,
    lang: &'a str,
    tab: SettingsTab,
    inner_w: f32,
    wide: bool,
    standalone: bool,
    policy_rules: &[AppPolicyRule],
    known_source_apps: &[(String, String)],
) -> Vec<CardGroup<'a>> {
    let s = st.settings;
    match tab {
        SettingsTab::General => {
            let mut groups = Vec::new();
            let cur_hk = format!("{}+{}", s.hotkey_modifiers, s.hotkey_key);
            let mut window_rows = vec![
                seg_row(
                    c,
                    tr(lang, "WindowModeLabel"),
                    inner_w,
                    vec![
                        (
                            tr(lang, "WindowModeSidebar"),
                            s.window_mode == WindowMode::Sidebar,
                            UiCommand::UpdateSetting(SettingPatch::WindowMode(WindowMode::Sidebar)),
                        ),
                        (
                            tr(lang, "WindowModeCentered"),
                            s.window_mode == WindowMode::Centered,
                            UiCommand::UpdateSetting(SettingPatch::WindowMode(
                                WindowMode::Centered,
                            )),
                        ),
                    ],
                ),
                seg_row(
                    c,
                    tr(lang, "LangSectionTitle"),
                    inner_w,
                    vec![
                        (
                            tr(lang, "LangZh"),
                            s.language != "en-US",
                            UiCommand::UpdateSetting(SettingPatch::Language("zh-CN".to_string())),
                        ),
                        (
                            tr(lang, "LangEn"),
                            s.language == "en-US",
                            UiCommand::UpdateSetting(SettingPatch::Language("en-US".to_string())),
                        ),
                    ],
                ),
                seg_row(
                    c,
                    tr(lang, "MonitorStrategyLabel"),
                    inner_w,
                    vec![
                        (
                            tr(lang, "MonitorFollowCursor"),
                            s.monitor_strategy != MonitorStrategy::PrimaryOnly,
                            UiCommand::UpdateSetting(SettingPatch::MonitorStrategy(
                                MonitorStrategy::FollowCursor,
                            )),
                        ),
                        (
                            tr(lang, "MonitorPrimaryOnly"),
                            s.monitor_strategy == MonitorStrategy::PrimaryOnly,
                            UiCommand::UpdateSetting(SettingPatch::MonitorStrategy(
                                MonitorStrategy::PrimaryOnly,
                            )),
                        ),
                    ],
                ),
                seg_row(
                    c,
                    tr(lang, "HotkeyLabel"),
                    inner_w,
                    vec![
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
                ),
            ];
            if standalone {
                window_rows.push(CardRow::Toggle {
                    label: tr(lang, "TakeoverWinV"),
                    hint: Some(tr(lang, "TakeoverWinVHint")),
                    checked: s.takeover_win_v,
                    setting: BoolSetting::TakeoverWinV,
                });
            }
            window_rows.push(CardRow::Toggle {
                label: tr(lang, "StartWithWindows"),
                hint: None,
                checked: s.start_with_windows,
                setting: BoolSetting::StartWithWindows,
            });
            window_rows.push(CardRow::Toggle {
                label: tr(lang, "ChkHideTrayTaskbar"),
                hint: None,
                checked: s.hide_tray_and_taskbar,
                setting: BoolSetting::HideTrayAndTaskbar,
            });
            groups.push(CardGroup {
                title: tr(lang, "SettingsCardWindow"),
                danger: false,
                rows: window_rows,
            });

            if s.window_mode == WindowMode::Sidebar {
                let is_left = s.dock_edge.eq_ignore_ascii_case("Left");
                let is_auto = s.dock_edge.eq_ignore_ascii_case("Auto");
                let is_right = !is_left && !is_auto;
                let sb_h_pct = s.sidebar_height_percent.clamp(45, 100);
                let is_align_top = s.sidebar_vertical_align.eq_ignore_ascii_case("Top");
                let is_align_bottom = s.sidebar_vertical_align.eq_ignore_ascii_case("Bottom");
                let is_align_center = !is_align_top && !is_align_bottom;

                groups.push(CardGroup {
                    title: tr(lang, "SettingsCardSidebarLayout"),
                    danger: false,
                    rows: vec![
                        seg_row(
                            c,
                            tr(lang, "DockEdgeLabel"),
                            inner_w,
                            vec![
                                (
                                    tr(lang, "DockEdgeLeft"),
                                    is_left,
                                    UiCommand::UpdateSetting(SettingPatch::DockEdge(
                                        "Left".to_string(),
                                    )),
                                ),
                                (
                                    tr(lang, "DockEdgeRight"),
                                    is_right,
                                    UiCommand::UpdateSetting(SettingPatch::DockEdge(
                                        "Right".to_string(),
                                    )),
                                ),
                                (
                                    tr(lang, "DockEdgeAuto"),
                                    is_auto,
                                    UiCommand::UpdateSetting(SettingPatch::DockEdge(
                                        "Auto".to_string(),
                                    )),
                                ),
                            ],
                        ),
                        CardRow::SliderWithPresets {
                            label: tr(lang, "SidebarHeightLabel"),
                            value_text: format!("{sb_h_pct}%"),
                            ratio: ((sb_h_pct - 45) as f32 / 55.0).clamp(0.0, 1.0),
                            slider_cmd: UiCommand::SliderSidebarHeight,
                            presets: vec![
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
                        },
                        seg_row(
                            c,
                            tr(lang, "SidebarAlignLabel"),
                            inner_w,
                            vec![
                                (
                                    tr(lang, "SidebarAlignTop"),
                                    is_align_top,
                                    UiCommand::UpdateSetting(SettingPatch::SidebarVerticalAlign(
                                        "Top".to_string(),
                                    )),
                                ),
                                (
                                    tr(lang, "SidebarAlignCenter"),
                                    is_align_center,
                                    UiCommand::UpdateSetting(SettingPatch::SidebarVerticalAlign(
                                        "Center".to_string(),
                                    )),
                                ),
                                (
                                    tr(lang, "SidebarAlignBottom"),
                                    is_align_bottom,
                                    UiCommand::UpdateSetting(SettingPatch::SidebarVerticalAlign(
                                        "Bottom".to_string(),
                                    )),
                                ),
                            ],
                        ),
                    ],
                });
            }

            let is_exit_close = s.close_action.eq_ignore_ascii_case("Exit")
                || s.close_action.eq_ignore_ascii_case("ExitApp");
            let click_behavior = s.effective_click_behavior();
            groups.push(CardGroup {
                title: tr(lang, "SettingsCardBehavior"),
                danger: false,
                rows: vec![
                    CardRow::Toggle {
                        label: tr(lang, "ChkHoverPreview"),
                        hint: None,
                        checked: s.enable_hover_preview,
                        setting: BoolSetting::HoverPreview,
                    },
                    seg_row(
                        c,
                        tr(lang, "DoubleClickTitle"),
                        inner_w,
                        vec![
                            (
                                tr(lang, "ClickDisabled"),
                                click_behavior == CardClickBehavior::Disabled,
                                UiCommand::UpdateSetting(SettingPatch::DoubleClickAction(
                                    CardClickBehavior::Disabled.as_str().to_string(),
                                )),
                            ),
                            (
                                tr(lang, "ClickSinglePaste"),
                                click_behavior == CardClickBehavior::SingleClickPaste,
                                UiCommand::UpdateSetting(SettingPatch::DoubleClickAction(
                                    CardClickBehavior::SingleClickPaste.as_str().to_string(),
                                )),
                            ),
                            (
                                tr(lang, "ClickDoublePaste"),
                                click_behavior == CardClickBehavior::DoubleClickPaste,
                                UiCommand::UpdateSetting(SettingPatch::DoubleClickAction(
                                    CardClickBehavior::DoubleClickPaste.as_str().to_string(),
                                )),
                            ),
                            (
                                tr(lang, "ClickSingleCopy"),
                                click_behavior == CardClickBehavior::SingleClickCopy,
                                UiCommand::UpdateSetting(SettingPatch::DoubleClickAction(
                                    CardClickBehavior::SingleClickCopy.as_str().to_string(),
                                )),
                            ),
                            (
                                tr(lang, "ClickDoubleCopy"),
                                click_behavior == CardClickBehavior::DoubleClickCopy,
                                UiCommand::UpdateSetting(SettingPatch::DoubleClickAction(
                                    CardClickBehavior::DoubleClickCopy.as_str().to_string(),
                                )),
                            ),
                        ],
                    ),
                    CardRow::PatchToggle {
                        label: tr(lang, "ChkCopyThenHide"),
                        checked: s.copy_then_hide,
                        command: UiCommand::UpdateSetting(SettingPatch::CopyThenHide(
                            !s.copy_then_hide,
                        )),
                    },
                    CardRow::PatchToggle {
                        label: tr(lang, "ChkClearFiltersOnOpen"),
                        checked: s.clear_filters_on_open,
                        command: UiCommand::UpdateSetting(SettingPatch::ClearFiltersOnOpen(
                            !s.clear_filters_on_open,
                        )),
                    },
                    CardRow::PatchToggle {
                        label: tr(lang, "ChkScrollToTopOnOpen"),
                        checked: s.scroll_to_top_on_open,
                        command: UiCommand::UpdateSetting(SettingPatch::ScrollToTopOnOpen(
                            !s.scroll_to_top_on_open,
                        )),
                    },
                    seg_row(
                        c,
                        tr(lang, "CloseActionTitle"),
                        inner_w,
                        vec![
                            (
                                tr(lang, "CloseActionTray"),
                                !is_exit_close,
                                UiCommand::UpdateSetting(SettingPatch::CloseAction(
                                    "MinimizeToTray".to_string(),
                                )),
                            ),
                            (
                                tr(lang, "CloseActionExit"),
                                is_exit_close,
                                UiCommand::UpdateSetting(SettingPatch::CloseAction(
                                    "ExitApp".to_string(),
                                )),
                            ),
                        ],
                    ),
                    CardRow::Toggle {
                        label: tr(lang, "DeactivateTitle"),
                        hint: None,
                        checked: s.hide_on_deactivate,
                        setting: BoolSetting::HideOnDeactivate,
                    },
                    seg_row(
                        c,
                        tr(lang, "SortModeLabel"),
                        inner_w,
                        vec![
                            (
                                tr(lang, "SortModeUpdatedAt"),
                                s.sort_mode == domain::models::SortMode::UpdatedAtDesc,
                                UiCommand::UpdateSetting(SettingPatch::SortMode(
                                    domain::models::SortMode::UpdatedAtDesc,
                                )),
                            ),
                            (
                                tr(lang, "SortModeCreatedAt"),
                                s.sort_mode == domain::models::SortMode::CreatedAtDesc,
                                UiCommand::UpdateSetting(SettingPatch::SortMode(
                                    domain::models::SortMode::CreatedAtDesc,
                                )),
                            ),
                            (
                                tr(lang, "SortModeUseCount"),
                                s.sort_mode == domain::models::SortMode::UseCountDesc,
                                UiCommand::UpdateSetting(SettingPatch::SortMode(
                                    domain::models::SortMode::UseCountDesc,
                                )),
                            ),
                        ],
                    ),
                ],
            });
            groups
        }

        SettingsTab::Appearance => {
            let op_norm = domain::theme::normalize_window_opacity(s.window_opacity);
            let transp_pct = ((1.0 - op_norm) * 100.0).round().clamp(0.0, 85.0) as i32;
            let copy_snd = s.effective_copy_sound_enabled();
            let paste_snd = s.effective_paste_sound_enabled();
            vec![
                CardGroup {
                    title: tr(lang, "SettingsCardTheme"),
                    danger: false,
                    rows: vec![CardRow::ThemeGrid {
                        current_mode: s.theme_mode,
                        wallpaper_path: s.custom_background_image_path.clone(),
                        lang: lang.to_string(),
                    }],
                },
                CardGroup {
                    title: tr(lang, "SettingsCardMaterial"),
                    danger: false,
                    rows: vec![
                        CardRow::SliderWithPresets {
                            label: tr(lang, "OpacityLabel"),
                            value_text: format!("{transp_pct}%"),
                            ratio: (transp_pct as f32 / 85.0).clamp(0.0, 1.0),
                            slider_cmd: UiCommand::SliderOpacity,
                            presets: Vec::new(),
                        },
                        seg_row(
                            c,
                            tr(lang, "BackdropLabel"),
                            inner_w,
                            vec![
                                (
                                    tr(lang, "BackdropDefault"),
                                    s.backdrop_material == BackdropMode::Default,
                                    UiCommand::UpdateSetting(SettingPatch::Backdrop(
                                        BackdropMode::Default,
                                    )),
                                ),
                                (
                                    tr(lang, "BackdropMica"),
                                    s.backdrop_material == BackdropMode::Mica,
                                    UiCommand::UpdateSetting(SettingPatch::Backdrop(
                                        BackdropMode::Mica,
                                    )),
                                ),
                                (
                                    tr(lang, "BackdropAcrylic"),
                                    s.backdrop_material == BackdropMode::Acrylic,
                                    UiCommand::UpdateSetting(SettingPatch::Backdrop(
                                        BackdropMode::Acrylic,
                                    )),
                                ),
                            ],
                        ),
                    ],
                },
                CardGroup {
                    title: tr(lang, "SettingsCardSound"),
                    danger: false,
                    rows: vec![
                        CardRow::PatchToggle {
                            label: tr(lang, "ChkCopySound"),
                            checked: copy_snd,
                            command: UiCommand::UpdateSetting(SettingPatch::CopySoundEnabled(
                                !copy_snd,
                            )),
                        },
                        CardRow::PatchToggle {
                            label: tr(lang, "ChkPasteSound"),
                            checked: paste_snd,
                            command: UiCommand::UpdateSetting(SettingPatch::PasteSoundEnabled(
                                !paste_snd,
                            )),
                        },
                        seg_row(
                            c,
                            tr(lang, "SoundPresetLabel"),
                            inner_w,
                            vec![
                                (
                                    tr(lang, "SoundPresetTap"),
                                    s.sound_preset == domain::models::SoundPreset::Tap,
                                    UiCommand::UpdateSetting(SettingPatch::SoundPreset(
                                        domain::models::SoundPreset::Tap,
                                    )),
                                ),
                                (
                                    tr(lang, "SoundPresetDrop"),
                                    s.sound_preset == domain::models::SoundPreset::Drop,
                                    UiCommand::UpdateSetting(SettingPatch::SoundPreset(
                                        domain::models::SoundPreset::Drop,
                                    )),
                                ),
                                (
                                    tr(lang, "SoundPresetChime"),
                                    s.sound_preset == domain::models::SoundPreset::Chime,
                                    UiCommand::UpdateSetting(SettingPatch::SoundPreset(
                                        domain::models::SoundPreset::Chime,
                                    )),
                                ),
                                (
                                    tr(lang, "SoundPresetCustom"),
                                    s.sound_preset == domain::models::SoundPreset::Custom,
                                    UiCommand::UpdateSetting(SettingPatch::SoundPreset(
                                        domain::models::SoundPreset::Custom,
                                    )),
                                ),
                            ],
                        ),
                        CardRow::PrimaryAction {
                            label: tr(lang, "BtnImportCustomWav").to_string(),
                            active: !s.custom_sound_path.trim().is_empty(),
                            danger: false,
                            action: UiCommand::ImportCustomSoundWav,
                        },
                    ],
                },
                CardGroup {
                    title: tr(lang, "CardDensityLabel"),
                    danger: false,
                    rows: vec![seg_row(
                        c,
                        tr(lang, "CardDensityLabel"),
                        inner_w,
                        vec![
                            (
                                tr(lang, "DensityCompact"),
                                s.card_density == CardDensity::Compact,
                                UiCommand::UpdateSetting(SettingPatch::CardDensity(
                                    CardDensity::Compact,
                                )),
                            ),
                            (
                                tr(lang, "DensityStandard"),
                                s.card_density == CardDensity::Standard,
                                UiCommand::UpdateSetting(SettingPatch::CardDensity(
                                    CardDensity::Standard,
                                )),
                            ),
                            (
                                tr(lang, "DensityComfortable"),
                                s.card_density == CardDensity::Comfortable,
                                UiCommand::UpdateSetting(SettingPatch::CardDensity(
                                    CardDensity::Comfortable,
                                )),
                            ),
                        ],
                    )],
                },
            ]
        }

        SettingsTab::Privacy => {
            let merged_policies = merged_app_policy_rules(policy_rules, known_source_apps);
            let mut policy_rows = vec![CardRow::PolicyHint {
                text: tr(lang, "AppPolicyHint"),
            }];
            if merged_policies.is_empty() {
                policy_rows.push(CardRow::PolicyHint {
                    text: tr(lang, "AppPolicyEmpty"),
                });
            } else {
                policy_rows.push(CardRow::PolicyHeader { lang });
                for rule in merged_policies {
                    policy_rows.push(CardRow::PolicyAppRow { rule, lang });
                }
            }
            policy_rows.push(CardRow::PrimaryAction {
                label: tr(lang, "BtnAddAppPolicy").to_string(),
                active: false,
                danger: false,
                action: UiCommand::AddAppPolicyManual,
            });
            vec![
                CardGroup {
                    title: tr(lang, "SettingsCardDnd"),
                    danger: false,
                    rows: vec![
                        CardRow::Toggle {
                            label: tr(lang, "ChkFullscreenDnd"),
                            hint: None,
                            checked: s.enable_fullscreen_dnd,
                            setting: BoolSetting::FullscreenDnd,
                        },
                        CardRow::Toggle {
                            label: tr(lang, "ChkManualDnd"),
                            hint: None,
                            checked: s.is_manual_dnd_mode,
                            setting: BoolSetting::ManualDnd,
                        },
                    ],
                },
                CardGroup {
                    title: tr(lang, "SettingsCardSensitive"),
                    danger: false,
                    rows: vec![
                        seg_row(
                            c,
                            tr(lang, "SensitiveModeLabel"),
                            inner_w,
                            vec![
                                (
                                    tr(lang, "SensitiveModeSkip"),
                                    s.effective_sensitive_handling()
                                        == domain::models::SensitiveHandling::Skip,
                                    UiCommand::UpdateSetting(SettingPatch::SensitiveHandling(
                                        domain::models::SensitiveHandling::Skip,
                                    )),
                                ),
                                (
                                    tr(lang, "SensitiveModeMask"),
                                    s.effective_sensitive_handling()
                                        == domain::models::SensitiveHandling::Mask,
                                    UiCommand::UpdateSetting(SettingPatch::SensitiveHandling(
                                        domain::models::SensitiveHandling::Mask,
                                    )),
                                ),
                                (
                                    tr(lang, "SensitiveModeShow"),
                                    s.effective_sensitive_handling()
                                        == domain::models::SensitiveHandling::Show,
                                    UiCommand::UpdateSetting(SettingPatch::SensitiveHandling(
                                        domain::models::SensitiveHandling::Show,
                                    )),
                                ),
                            ],
                        ),
                        CardRow::Toggle {
                            label: tr(lang, "ChkIgnorePasswordManagers"),
                            hint: None,
                            checked: s.ignore_password_managers,
                            setting: BoolSetting::IgnorePasswordManagers,
                        },
                        CardRow::TextInput {
                            label: tr(lang, "PrivacyBlacklistLabel"),
                            field: FocusedField::Blacklist,
                            state: st.blacklist_input,
                            placeholder: format!(
                                "{} (e.g. keepass, 1password)",
                                tr(lang, "PrivacyBlacklistLabel")
                            ),
                        },
                    ],
                },
                CardGroup {
                    title: tr(lang, "SettingsCardAppPolicies"),
                    danger: false,
                    rows: policy_rows,
                },
            ]
        }

        SettingsTab::Data => {
            let ret = s.history_retention_days;
            let ocr_lbl = if let Some((done, total)) = st.ocr_backfill_progress {
                tr_fmt2(lang, "BtnBackfillOcrWorking", done, total)
            } else {
                tr(lang, "BtnBackfillOcr").to_string()
            };
            vec![
                CardGroup {
                    title: tr(lang, "SettingsCardHistory"),
                    danger: false,
                    rows: vec![
                        CardRow::Toggle {
                            label: tr(lang, "ChkDeduplicateOnCopy"),
                            hint: None,
                            checked: s.deduplicate_on_copy,
                            setting: BoolSetting::Deduplicate,
                        },
                        seg_row(
                            c,
                            tr(lang, "MaxHistoryLabel"),
                            inner_w,
                            vec![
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
                                    tr(lang, "MaxHistoryUnlimited"),
                                    s.max_history_count <= 0,
                                    UiCommand::UpdateSetting(SettingPatch::MaxHistory(0)),
                                ),
                            ],
                        ),
                        seg_row(
                            c,
                            tr(lang, "RetentionLabel"),
                            inner_w,
                            vec![
                                (
                                    tr(lang, "Retention30Days"),
                                    ret == 30,
                                    UiCommand::UpdateSetting(SettingPatch::HistoryRetentionDays(
                                        30,
                                    )),
                                ),
                                (
                                    tr(lang, "Retention90Days"),
                                    ret == 90,
                                    UiCommand::UpdateSetting(SettingPatch::HistoryRetentionDays(
                                        90,
                                    )),
                                ),
                                (
                                    tr(lang, "Retention180Days"),
                                    ret == 180,
                                    UiCommand::UpdateSetting(SettingPatch::HistoryRetentionDays(
                                        180,
                                    )),
                                ),
                                (
                                    tr(lang, "RetentionNever"),
                                    ret <= 0,
                                    UiCommand::UpdateSetting(SettingPatch::HistoryRetentionDays(0)),
                                ),
                            ],
                        ),
                        seg_row(
                            c,
                            tr(lang, "MaxStorageLabel"),
                            inner_w,
                            vec![
                                (
                                    tr(lang, "MaxStorageUnlimited"),
                                    s.max_storage_mb == 0,
                                    UiCommand::UpdateSetting(SettingPatch::MaxStorageMb(0)),
                                ),
                                (
                                    "512M",
                                    s.max_storage_mb == 512,
                                    UiCommand::UpdateSetting(SettingPatch::MaxStorageMb(512)),
                                ),
                                (
                                    "1G",
                                    s.max_storage_mb == 1024,
                                    UiCommand::UpdateSetting(SettingPatch::MaxStorageMb(1024)),
                                ),
                                (
                                    "2G",
                                    s.max_storage_mb == 2048,
                                    UiCommand::UpdateSetting(SettingPatch::MaxStorageMb(2048)),
                                ),
                                (
                                    "4G",
                                    s.max_storage_mb == 4096,
                                    UiCommand::UpdateSetting(SettingPatch::MaxStorageMb(4096)),
                                ),
                                (
                                    "8G",
                                    s.max_storage_mb == 8192,
                                    UiCommand::UpdateSetting(SettingPatch::MaxStorageMb(8192)),
                                ),
                            ],
                        ),
                        seg_row(
                            c,
                            tr(lang, "MaxTextLabel"),
                            inner_w,
                            vec![
                                (
                                    "2 MB",
                                    s.max_text_mb == 2,
                                    UiCommand::UpdateSetting(SettingPatch::MaxTextMb(2)),
                                ),
                                (
                                    "8 MB",
                                    s.max_text_mb == 8,
                                    UiCommand::UpdateSetting(SettingPatch::MaxTextMb(8)),
                                ),
                                (
                                    "16 MB",
                                    s.max_text_mb == 16,
                                    UiCommand::UpdateSetting(SettingPatch::MaxTextMb(16)),
                                ),
                            ],
                        ),
                        seg_row(
                            c,
                            tr(lang, "MaxImageLabel"),
                            inner_w,
                            vec![
                                (
                                    tr(lang, "MaxImageUnlimited"),
                                    s.max_image_mb == 0,
                                    UiCommand::UpdateSetting(SettingPatch::MaxImageMb(0)),
                                ),
                                (
                                    "4 MB",
                                    s.max_image_mb == 4,
                                    UiCommand::UpdateSetting(SettingPatch::MaxImageMb(4)),
                                ),
                                (
                                    "8 MB",
                                    s.max_image_mb == 8,
                                    UiCommand::UpdateSetting(SettingPatch::MaxImageMb(8)),
                                ),
                                (
                                    "16 MB",
                                    s.max_image_mb == 16,
                                    UiCommand::UpdateSetting(SettingPatch::MaxImageMb(16)),
                                ),
                                (
                                    "32 MB",
                                    s.max_image_mb == 32,
                                    UiCommand::UpdateSetting(SettingPatch::MaxImageMb(32)),
                                ),
                            ],
                        ),
                    ],
                },
                CardGroup {
                    title: tr(lang, "SettingsCardStorage"),
                    danger: false,
                    rows: vec![
                        CardRow::Toggle {
                            label: tr(lang, "FollowAppDirCheck"),
                            hint: None,
                            checked: s.follow_app_directory,
                            setting: BoolSetting::FollowAppDir,
                        },
                        CardRow::StoragePath {
                            label: tr(lang, "StoragePathLabel"),
                            path: s.storage_directory.clone(),
                            locked: s.follow_app_directory,
                            locked_tip: tr(lang, "FollowAppDirLockedTip"),
                            btn_label: tr(lang, "BrowseButton"),
                        },
                        CardRow::PrimaryAction {
                            label: ocr_lbl,
                            active: st.ocr_backfill_progress.is_some(),
                            danger: false,
                            action: UiCommand::StartBackfillOcr,
                        },
                        CardRow::DualActions {
                            left: ActionSpec {
                                label: Cow::Borrowed(tr(lang, "BtnExportBackup")),
                                active: false,
                                danger: false,
                                blink: false,
                                action: UiCommand::ExportBackup,
                            },
                            right: ActionSpec {
                                label: Cow::Borrowed(tr(lang, "BtnImportBackup")),
                                active: false,
                                danger: false,
                                blink: false,
                                action: UiCommand::ImportBackup,
                            },
                        },
                    ],
                },
                CardGroup {
                    title: tr(lang, "SettingsCardDanger"),
                    danger: true,
                    rows: vec![CardRow::PrimaryAction {
                        label: tr(lang, "TrayClear").to_string(),
                        active: false,
                        danger: true,
                        action: UiCommand::ClearHistoryConfirm,
                    }],
                },
            ]
        }

        SettingsTab::About => {
            let stats_str = tr_fmt3(
                lang,
                "StatusInfoFormat",
                st.stats.total_count,
                st.stats.pinned_count,
                st.stats.image_count,
            );
            let install_kind = tr(lang, st.update.install_kind_key);
            let upd = st.update;
            let status_line = inline_update_status_line(lang, &upd);
            let show_status =
                upd.has_available || upd.phase != UpdateUiPhase::Idle || !status_line.is_empty();
            let status_h = if !show_status {
                0.0
            } else if status_line.is_empty() {
                20.0
            } else if upd.phase == UpdateUiPhase::Available && !upd.version.is_empty() {
                let ver_diff = format!("v{} -> v{}", domain::APP_VERSION, upd.version);
                let ver_w = c
                    .gfx
                    .measure_text_width(&ver_diff, FontRole::Mono10)
                    .min(inner_w * 0.45);
                let avail_w = (inner_w - ver_w - 8.0).max(40.0);
                c.gfx
                    .measure_text_height(&status_line, FontRole::Ui115Med, avail_w)
                    .max(20.0)
            } else {
                let role = if matches!(
                    upd.phase,
                    UpdateUiPhase::UpToDate | UpdateUiPhase::ReadyToInstall
                ) {
                    FontRole::Ui115Med
                } else {
                    FontRole::Ui105
                };
                c.gfx
                    .measure_text_height(&status_line, role, inner_w)
                    .max(20.0)
            };
            let show_bar = matches!(
                upd.phase,
                UpdateUiPhase::Downloading
                    | UpdateUiPhase::Reconnecting
                    | UpdateUiPhase::Verifying
                    | UpdateUiPhase::ReadyToInstall
                    | UpdateUiPhase::Failed
            ) && (upd.downloaded_bytes > 0 || upd.phase != UpdateUiPhase::Failed);
            let mut inline_h = 8.0 + 28.0 + 8.0;
            if show_status {
                inline_h += status_h + 6.0;
            }
            if show_bar {
                inline_h += 22.0;
            }

            let mut groups = vec![CardGroup {
                title: tr(lang, "UpdateSectionTitle"),
                danger: false,
                rows: vec![
                    CardRow::AboutSummary {
                        version_text: format!("{} v{}", tr(lang, "AppTitle"), domain::APP_VERSION),
                        install_kind,
                        stats_text: stats_str,
                    },
                    CardRow::Toggle {
                        label: tr(lang, "ChkAutoCheckUpdate"),
                        hint: None,
                        checked: s.auto_check_update,
                        setting: BoolSetting::AutoCheckUpdate,
                    },
                    CardRow::InlineUpdate {
                        height: inline_h,
                        status_h,
                    },
                    CardRow::PrimaryAction {
                        label: tr(lang, "BtnCopyDiagnostics").to_string(),
                        active: false,
                        danger: false,
                        action: UiCommand::CopyDiagnostics,
                    },
                ],
            }];

            if !upd.notes.trim().is_empty() {
                let blocks = measure_markdown_blocks(c, upd.notes, inner_w);
                let notes_h: f32 = blocks.iter().map(|b| b.total_h).sum::<f32>() + 12.0;
                groups.push(CardGroup {
                    title: tr(lang, "UpdateReleaseNotesTitle"),
                    danger: false,
                    rows: vec![CardRow::MarkdownNotes {
                        height: notes_h.max(36.0),
                        blocks,
                    }],
                });
            }

            if !wide && s.hide_tray_and_taskbar {
                groups.push(CardGroup {
                    title: "",
                    danger: false,
                    rows: vec![CardRow::PrimaryAction {
                        label: tr(lang, "BtnExitApp").to_string(),
                        active: false,
                        danger: false,
                        action: UiCommand::ExitApp,
                    }],
                });
            }
            groups
        }
    }
}

fn draw_card_group(
    c: &mut Canvas<'_>,
    st: &mut ViewCtx<'_, '_>,
    th: &ThemeRuntime,
    x: f32,
    mut y: f32,
    w: f32,
    card: &CardGroup<'_>,
    hover_pt: Option<(f32, f32)>,
) -> f32 {
    if !card.title.is_empty() {
        c.draw_text(
            card.title,
            RectF::new(x + 2.0, y, w - 4.0, 18.0),
            FontRole::Ui105Med,
            if card.danger {
                th.danger.with_alpha_override(220)
            } else {
                th.text_secondary
            },
            TextAlign::Left,
            true,
        );
        y += 22.0;
    }

    let rows_h: f32 = card.rows.iter().map(row_height).sum();
    let card_h = CARD_PAD_Y * 2.0 + rows_h;
    let card_r = RectF::new(x, y, w, card_h);

    let (bg, border) = if card.danger {
        (th.danger_soft, th.danger.with_alpha_override(95))
    } else {
        (th.card_bg, th.border)
    };
    c.fill_rounded(card_r, CARD_RADIUS, bg);
    c.stroke_rounded(card_r.inset(0.5), CARD_RADIUS, 1.0, border);

    let inner_x = x + CARD_INNER_PAD_X;
    let inner_w = (w - CARD_INNER_PAD_X * 2.0).max(60.0);
    let mut ry = y + CARD_PAD_Y;

    for (idx, row) in card.rows.iter().enumerate() {
        let rh = row_height(row);
        if idx > 0 {
            c.draw_line(
                x + 12.0,
                ry,
                x + w - 12.0,
                ry,
                1.0,
                th.border.with_alpha_override(115),
            );
        }
        draw_card_row(
            c,
            st,
            th,
            card_r,
            RectF::new(inner_x, ry, inner_w, rh),
            row,
            hover_pt,
        );
        ry += rh;
    }

    card_r.bottom()
}

fn draw_card_row(
    c: &mut Canvas<'_>,
    st: &mut ViewCtx<'_, '_>,
    th: &ThemeRuntime,
    card_r: RectF,
    row_r: RectF,
    row: &CardRow<'_>,
    hover_pt: Option<(f32, f32)>,
) {
    match row {
        CardRow::Toggle {
            label,
            hint,
            checked,
            setting,
        } => {
            let hit_r = RectF::new(card_r.x + 4.0, row_r.y + 2.0, card_r.w - 8.0, row_r.h - 4.0);
            let hov = hover_pt
                .map(|(px, py)| hit_r.contains(px, py))
                .unwrap_or(false);
            if hov {
                c.fill_rounded(hit_r, 6.0, th.card_hover);
            }
            let text_w = (row_r.w - 46.0).max(20.0);
            if let Some(sub) = hint {
                c.draw_text(
                    label,
                    RectF::new(row_r.x, row_r.y + 7.0, text_w, 19.0),
                    FontRole::Ui115,
                    th.text_primary,
                    TextAlign::Left,
                    true,
                );
                c.draw_text(
                    sub,
                    RectF::new(row_r.x, row_r.y + 27.0, text_w, 16.0),
                    FontRole::Ui10,
                    th.text_secondary,
                    TextAlign::Left,
                    true,
                );
            } else {
                c.draw_text(
                    label,
                    RectF::new(row_r.x, row_r.y, text_w, row_r.h),
                    FontRole::Ui115,
                    th.text_primary,
                    TextAlign::Left,
                    true,
                );
            }
            let progress = st
                .switch_anims
                .iter()
                .find(|(s, _)| *s == *setting)
                .map(|(_, t)| *t)
                .unwrap_or(if *checked { 1.0 } else { 0.0 });
            draw_switch(
                c,
                th,
                RectF::new(
                    row_r.right() - 34.0,
                    row_r.y + (row_r.h - 18.0) * 0.5,
                    32.0,
                    18.0,
                ),
                progress,
            );
            st.push_hit(hit_r, UiCommand::ToggleSetting(*setting), true);
        }

        CardRow::PatchToggle {
            label,
            checked,
            command,
        } => {
            let hit_r = RectF::new(card_r.x + 4.0, row_r.y + 2.0, card_r.w - 8.0, row_r.h - 4.0);
            let hov = hover_pt
                .map(|(px, py)| hit_r.contains(px, py))
                .unwrap_or(false);
            if hov {
                c.fill_rounded(hit_r, 6.0, th.card_hover);
            }
            let text_w = (row_r.w - 46.0).max(20.0);
            c.draw_text(
                label,
                RectF::new(row_r.x, row_r.y, text_w, row_r.h),
                FontRole::Ui115,
                th.text_primary,
                TextAlign::Left,
                true,
            );
            draw_switch(
                c,
                th,
                RectF::new(
                    row_r.right() - 34.0,
                    row_r.y + (row_r.h - 18.0) * 0.5,
                    32.0,
                    18.0,
                ),
                if *checked { 1.0 } else { 0.0 },
            );
            st.push_hit(hit_r, command.clone(), true);
        }

        CardRow::Segmented(seg) => {
            if seg.inline {
                let label_w = (row_r.w - seg.seg_w - 12.0).max(40.0);
                c.draw_text(
                    seg.label,
                    RectF::new(row_r.x, row_r.y, label_w, row_r.h),
                    FontRole::Ui115,
                    th.text_primary,
                    TextAlign::Left,
                    true,
                );
                let seg_r = RectF::new(
                    row_r.right() - seg.seg_w,
                    row_r.y + (row_r.h - 26.0) * 0.5,
                    seg.seg_w,
                    26.0,
                );
                draw_segmented(c, st, th, seg_r, &seg.items, hover_pt);
            } else {
                c.draw_text(
                    seg.label,
                    RectF::new(row_r.x, row_r.y + 6.0, row_r.w, 18.0),
                    FontRole::Ui115,
                    th.text_primary,
                    TextAlign::Left,
                    true,
                );
                let seg_r = RectF::new(row_r.x, row_r.y + 27.0, row_r.w, 26.0);
                draw_segmented(c, st, th, seg_r, &seg.items, hover_pt);
            }
        }

        CardRow::SliderWithPresets {
            label,
            value_text,
            ratio,
            slider_cmd,
            presets,
        } => {
            let _ = draw_slider_row(
                c,
                st,
                th,
                RectF::new(row_r.x - 2.0, row_r.y + 5.0, row_r.w + 4.0, 38.0),
                None,
                label,
                value_text,
                *ratio,
                slider_cmd.clone(),
            );
            if !presets.is_empty() {
                draw_segmented(
                    c,
                    st,
                    th,
                    RectF::new(row_r.x, row_r.y + 46.0, row_r.w, 24.0),
                    presets,
                    hover_pt,
                );
            }
        }

        CardRow::TextInput {
            label,
            field,
            state,
            placeholder,
        } => {
            c.draw_text(
                label,
                RectF::new(row_r.x, row_r.y + 6.0, row_r.w, 18.0),
                FontRole::Ui115,
                th.text_primary,
                TextAlign::Left,
                true,
            );
            draw_text_input(
                c,
                st,
                th,
                RectF::new(row_r.x, row_r.y + 28.0, row_r.w, 28.0),
                *field,
                state,
                placeholder,
                None,
                false,
            );
        }

        CardRow::StoragePath {
            label,
            path,
            locked,
            locked_tip,
            btn_label,
        } => {
            c.draw_text(
                label,
                RectF::new(row_r.x, row_r.y + 6.0, row_r.w, 18.0),
                FontRole::Ui115,
                th.text_primary,
                TextAlign::Left,
                true,
            );
            let btn_w = 62.0;
            let path_r = RectF::new(
                row_r.x,
                row_r.y + 28.0,
                (row_r.w - btn_w - 8.0).max(60.0),
                28.0,
            );
            let path_bg = if *locked {
                th.input_bg.with_alpha_override(95)
            } else {
                th.input_bg
            };
            let path_fg = if *locked {
                th.text_secondary.with_alpha_override(135)
            } else {
                th.text_secondary
            };
            c.fill_rounded(path_r, 6.0, path_bg);
            c.stroke_rounded(path_r.inset(0.5), 6.0, 1.0, th.border);
            c.draw_text(
                path,
                RectF::new(
                    path_r.x + 8.0,
                    path_r.y,
                    (path_r.w - 16.0).max(10.0),
                    path_r.h,
                ),
                FontRole::Mono10,
                path_fg,
                TextAlign::Left,
                true,
            );
            let br_r = RectF::new(row_r.right() - btn_w, row_r.y + 28.0, btn_w, 28.0);
            draw_pill_btn(
                c,
                st,
                th,
                br_r,
                btn_label,
                false,
                false,
                false,
                hover_pt
                    .map(|(px, py)| br_r.contains(px, py))
                    .unwrap_or(false),
                UiCommand::BrowseStorageDir,
            );
            if *locked {
                c.draw_text(
                    locked_tip,
                    RectF::new(row_r.x, row_r.y + 59.0, row_r.w, 16.0),
                    FontRole::Ui10,
                    th.text_secondary.with_alpha_override(175),
                    TextAlign::Left,
                    true,
                );
            }
        }

        CardRow::PrimaryAction {
            label,
            active,
            danger,
            action,
        } => {
            let btn_r = RectF::new(row_r.x, row_r.y + 8.0, row_r.w, 28.0);
            draw_pill_btn(
                c,
                st,
                th,
                btn_r,
                label,
                *active,
                false,
                *danger,
                hover_pt
                    .map(|(px, py)| btn_r.contains(px, py))
                    .unwrap_or(false),
                action.clone(),
            );
        }

        CardRow::DualActions { left, right } => {
            let gap = 8.0;
            let half = (row_r.w - gap) * 0.5;
            let lr = RectF::new(row_r.x, row_r.y + 8.0, half, 28.0);
            let rr = RectF::new(row_r.x + half + gap, row_r.y + 8.0, half, 28.0);
            draw_pill_btn(
                c,
                st,
                th,
                lr,
                &left.label,
                left.active,
                false,
                left.danger,
                hover_pt
                    .map(|(px, py)| lr.contains(px, py))
                    .unwrap_or(false),
                left.action.clone(),
            );
            if left.blink {
                draw_update_blink_dot(c, lr.right() - 10.0, lr.y + lr.h * 0.5, st.update.blink_on);
            }
            draw_pill_btn(
                c,
                st,
                th,
                rr,
                &right.label,
                right.active,
                false,
                right.danger,
                hover_pt
                    .map(|(px, py)| rr.contains(px, py))
                    .unwrap_or(false),
                right.action.clone(),
            );
            if right.blink {
                draw_update_blink_dot(c, rr.right() - 10.0, rr.y + rr.h * 0.5, st.update.blink_on);
            }
        }

        CardRow::ThemeGrid {
            current_mode,
            wallpaper_path,
            lang,
        } => {
            draw_theme_grid(
                c,
                st,
                th,
                row_r,
                *current_mode,
                wallpaper_path,
                lang,
                hover_pt,
            );
        }

        CardRow::AboutSummary {
            version_text,
            install_kind,
            stats_text,
        } => {
            let left_w = c
                .gfx
                .measure_text_width(version_text, FontRole::Ui115Med)
                .min(row_r.w * 0.42);
            c.draw_text(
                version_text,
                RectF::new(row_r.x, row_r.y, left_w + 4.0, row_r.h),
                FontRole::Ui115Med,
                th.text_primary,
                TextAlign::Left,
                true,
            );
            let kind_w =
                (c.gfx.measure_text_width(install_kind, FontRole::Ui10) + 14.0).clamp(40.0, 74.0);
            let kind_x = row_r.x + left_w + 10.0;
            let stats_w = c
                .gfx
                .measure_text_width(stats_text, FontRole::Ui105)
                .min(row_r.w * 0.48);
            let badge_right_limit = row_r.right() - stats_w - 10.0;
            let used_left = if kind_x + kind_w <= badge_right_limit {
                let kind_r = RectF::new(kind_x, row_r.y + (row_r.h - 18.0) * 0.5, kind_w, 18.0);
                c.fill_rounded(kind_r, 5.0, th.accent_soft);
                c.draw_text(
                    install_kind,
                    kind_r,
                    FontRole::Ui10,
                    th.accent,
                    TextAlign::Center,
                    true,
                );
                kind_r.right() + 8.0 - row_r.x
            } else {
                left_w + 8.0
            };
            c.draw_text(
                stats_text,
                RectF::new(
                    row_r.x + used_left,
                    row_r.y,
                    (row_r.w - used_left).max(20.0),
                    row_r.h,
                ),
                FontRole::Ui105,
                th.text_secondary,
                TextAlign::Right,
                true,
            );
        }

        CardRow::InlineUpdate { status_h, .. } => {
            draw_inline_update_row(c, st, th, row_r, *status_h, hover_pt);
        }

        CardRow::MarkdownNotes { blocks, .. } => {
            draw_markdown_blocks(c, th, row_r, blocks);
        }

        CardRow::PolicyHint { text } => {
            c.draw_text(
                text,
                row_r,
                FontRole::Ui10,
                th.text_secondary,
                TextAlign::Left,
                true,
            );
        }

        CardRow::PolicyHeader { lang } => {
            let col_w = if row_r.w >= 460.0 { 48.0 } else { 36.0 };
            let matrix_w = col_w * POLICY_FLAG_COLUMNS.len() as f32;
            let name_w = (row_r.w - matrix_w - 6.0).max(40.0);
            c.draw_text(
                tr(lang, "AppPolicyAppCol"),
                RectF::new(row_r.x, row_r.y, name_w, row_r.h),
                FontRole::Ui10,
                th.text_secondary,
                TextAlign::Left,
                true,
            );
            let mut cx = row_r.right() - matrix_w;
            for &(_, key) in &POLICY_FLAG_COLUMNS {
                c.draw_text(
                    tr(lang, key),
                    RectF::new(cx, row_r.y, col_w, row_r.h),
                    FontRole::Ui10,
                    th.text_secondary,
                    TextAlign::Center,
                    true,
                );
                cx += col_w;
            }
        }

        CardRow::PolicyAppRow { rule, lang } => {
            let col_w = if row_r.w >= 460.0 { 48.0 } else { 36.0 };
            let matrix_w = col_w * POLICY_FLAG_COLUMNS.len() as f32;
            let name_w = (row_r.w - matrix_w - 8.0).max(40.0);
            let display = if rule.display_name.trim().is_empty() {
                rule.process_name.as_str()
            } else {
                rule.display_name.as_str()
            };
            let show_sub = !rule.display_name.trim().is_empty()
                && !rule
                    .display_name
                    .trim()
                    .eq_ignore_ascii_case(&rule.process_name);
            let is_system = rule.origin == AppPolicyOrigin::System;
            let label_w = if is_system {
                (name_w - 34.0).max(24.0)
            } else {
                name_w
            };
            if show_sub {
                c.draw_text(
                    display,
                    RectF::new(row_r.x, row_r.y + 4.0, label_w, 17.0),
                    FontRole::Ui115,
                    th.text_primary,
                    TextAlign::Left,
                    true,
                );
                c.draw_text(
                    &rule.process_name,
                    RectF::new(row_r.x, row_r.y + 21.0, name_w, 15.0),
                    FontRole::Mono10,
                    th.text_secondary,
                    TextAlign::Left,
                    true,
                );
            } else {
                c.draw_text(
                    display,
                    RectF::new(row_r.x, row_r.y, label_w, row_r.h),
                    FontRole::Ui115,
                    th.text_primary,
                    TextAlign::Left,
                    true,
                );
            }
            if is_system && name_w >= 64.0 {
                let badge_r = RectF::new(
                    row_r.x + name_w - 30.0,
                    row_r.y
                        + if show_sub {
                            5.0
                        } else {
                            (row_r.h - 15.0) * 0.5
                        },
                    28.0,
                    15.0,
                );
                c.fill_rounded(badge_r, 4.0, th.accent_soft);
                c.draw_text(
                    tr(lang, "AppPolicySystemBadge"),
                    badge_r,
                    FontRole::Ui10,
                    th.accent,
                    TextAlign::Center,
                    true,
                );
            }

            let disabled_flags = rule.flags.disabled_rules();
            let mut cx = row_r.right() - matrix_w;
            for &(flag, _) in &POLICY_FLAG_COLUMNS {
                let cell_r = RectF::new(cx, row_r.y, col_w, row_r.h);
                let box_s = 16.0;
                let cb_r = RectF::new(
                    cx + (col_w - box_s) * 0.5,
                    row_r.y + (row_r.h - box_s) * 0.5,
                    box_s,
                    box_s,
                );
                let checked = rule.flags.contains(flag);
                let disabled = disabled_flags.contains(flag);
                let hov = !disabled
                    && hover_pt
                        .map(|(px, py)| cell_r.contains(px, py))
                        .unwrap_or(false);

                let (bg, border) = if disabled {
                    (
                        th.input_bg.with_alpha_override(70),
                        th.border.with_alpha_override(80),
                    )
                } else if checked {
                    (th.accent, th.accent)
                } else if hov {
                    (th.card_hover, th.accent.with_alpha_override(150))
                } else {
                    (th.input_bg, th.border)
                };
                c.fill_rounded(cb_r, 4.0, bg);
                c.stroke_rounded(cb_r.inset(0.5), 4.0, 1.0, border);
                if checked {
                    let fg = if disabled {
                        th.text_secondary.with_alpha_override(95)
                    } else {
                        Rgba::new(255, 255, 255, 255)
                    };
                    c.draw_line(
                        cb_r.x + 3.8,
                        cb_r.y + 8.3,
                        cb_r.x + 6.8,
                        cb_r.y + 11.4,
                        1.6,
                        fg,
                    );
                    c.draw_line(
                        cb_r.x + 6.8,
                        cb_r.y + 11.4,
                        cb_r.x + 12.2,
                        cb_r.y + 4.9,
                        1.6,
                        fg,
                    );
                }

                if !disabled {
                    let mut next_flags = rule.flags;
                    next_flags.toggle(flag);
                    let cmd = if next_flags.is_empty() {
                        UiCommand::DeleteAppPolicy(rule.process_name.clone())
                    } else {
                        UiCommand::UpsertAppPolicy(AppPolicyRule {
                            process_name: rule.process_name.clone(),
                            display_name: rule.display_name.clone(),
                            flags: next_flags,
                            origin: AppPolicyOrigin::User,
                            updated_at: String::new(),
                        })
                    };
                    st.push_hit(cell_r, cmd, true);
                }
                cx += col_w;
            }
        }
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

fn inline_update_status_line(lang: &str, upd: &crate::contracts::UpdateView<'_>) -> String {
    match upd.phase {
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
        UpdateUiPhase::Available => tr_fmt1(lang, "UpdateAvailableFmt", upd.version),
        _ if !upd.status_message.is_empty() => upd.status_message.to_string(),
        _ => String::new(),
    }
}

fn draw_inline_update_row(
    c: &Canvas<'_>,
    st: &mut ViewCtx<'_, '_>,
    th: &ThemeRuntime,
    row_r: RectF,
    status_h: f32,
    hover_pt: Option<(f32, f32)>,
) {
    let lang = st.lang().to_string();
    let upd = st.update;
    let mut y = row_r.y + 8.0;

    if status_h > 0.0 {
        let status_line = inline_update_status_line(&lang, &upd);
        let status_col = match upd.phase {
            UpdateUiPhase::Failed => th.danger,
            UpdateUiPhase::Available | UpdateUiPhase::UpToDate | UpdateUiPhase::ReadyToInstall => {
                th.accent
            }
            _ => th.text_secondary,
        };
        if upd.phase == UpdateUiPhase::Available && !upd.version.is_empty() {
            let ver_diff = format!("v{} -> v{}", domain::APP_VERSION, upd.version);
            let ver_w = c
                .gfx
                .measure_text_width(&ver_diff, FontRole::Mono10)
                .min(row_r.w * 0.45);
            c.draw_text(
                &status_line,
                RectF::new(row_r.x, y, (row_r.w - ver_w - 8.0).max(40.0), status_h),
                FontRole::Ui115Med,
                status_col,
                TextAlign::Left,
                false,
            );
            c.draw_text(
                &ver_diff,
                RectF::new(row_r.right() - ver_w, y + 1.0, ver_w, status_h),
                FontRole::Mono10,
                th.text_secondary,
                TextAlign::Right,
                false,
            );
        } else if !status_line.is_empty() {
            c.draw_text(
                &status_line,
                RectF::new(row_r.x, y, row_r.w, status_h),
                if matches!(
                    upd.phase,
                    UpdateUiPhase::UpToDate | UpdateUiPhase::ReadyToInstall
                ) {
                    FontRole::Ui115Med
                } else {
                    FontRole::Ui105
                },
                status_col,
                TextAlign::Left,
                false,
            );
        }
        y += status_h + 6.0;
    }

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
        let bar_r = RectF::new(row_r.x, y + 4.0, (row_r.w - 44.0).max(40.0), 8.0);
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
            RectF::new(row_r.right() - 38.0, y, 38.0, 16.0),
            FontRole::Mono10,
            th.text_secondary,
            TextAlign::Right,
            true,
        );
        y += 22.0;
    }

    let gap = 8.0;
    let half = (row_r.w - gap) * 0.5;
    let lr = RectF::new(row_r.x, y, half, 28.0);
    let rr = RectF::new(row_r.x + half + gap, y, half, 28.0);
    let hov = |r: RectF| hover_pt.map(|(px, py)| r.contains(px, py)).unwrap_or(false);

    let (left_lbl, left_active, left_primary, left_danger, left_cmd, right_lbl) = match upd.phase {
        UpdateUiPhase::Idle | UpdateUiPhase::UpToDate => (
            tr(&lang, "BtnCheckUpdate"),
            false,
            false,
            false,
            UiCommand::CheckForUpdates,
            tr(&lang, "BtnGithubReleases"),
        ),
        UpdateUiPhase::Checking => (
            tr(&lang, "UpdateChecking"),
            true,
            false,
            false,
            UiCommand::CheckForUpdates,
            tr(&lang, "BtnGithubReleases"),
        ),
        UpdateUiPhase::Available => (
            if upd.can_resume {
                tr(&lang, "BtnResumeDownload")
            } else {
                tr(&lang, "BtnUpdateNow")
            },
            false,
            true,
            false,
            UiCommand::StartUpdateDownload,
            tr(&lang, "BtnOpenBrowser"),
        ),
        UpdateUiPhase::Downloading | UpdateUiPhase::Reconnecting | UpdateUiPhase::Verifying => (
            tr(&lang, "BtnCancelDownload"),
            false,
            false,
            true,
            UiCommand::CancelUpdateDownload,
            tr(&lang, "BtnOpenBrowser"),
        ),
        UpdateUiPhase::ReadyToInstall => (
            tr(&lang, "BtnInstallAndRestart"),
            false,
            true,
            false,
            UiCommand::InstallUpdateAndRestart,
            tr(&lang, "BtnOpenBrowser"),
        ),
        UpdateUiPhase::Failed => {
            let cmd = if upd.has_available {
                UiCommand::StartUpdateDownload
            } else {
                UiCommand::CheckForUpdates
            };
            let lbl = if upd.can_resume && upd.has_available {
                tr(&lang, "BtnResumeDownload")
            } else if upd.has_available {
                tr(&lang, "BtnUpdateNow")
            } else {
                tr(&lang, "BtnCheckUpdate")
            };
            (lbl, false, true, false, cmd, tr(&lang, "BtnOpenBrowser"))
        }
    };

    draw_pill_btn(
        c,
        st,
        th,
        lr,
        left_lbl,
        left_active,
        left_primary,
        left_danger,
        hov(lr),
        left_cmd,
    );
    draw_pill_btn(
        c,
        st,
        th,
        rr,
        right_lbl,
        false,
        false,
        false,
        hov(rr),
        UiCommand::OpenUpdateInBrowser,
    );
}

fn push_md_run(runs: &mut Vec<MdRun>, text: &str, style: MdRunStyle) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = runs.last_mut() {
        if last.style == style {
            last.text.push_str(text);
            return;
        }
    }
    runs.push(MdRun {
        text: text.to_string(),
        style,
    });
}

fn parse_inline_markdown(input: &str) -> Vec<MdRun> {
    let mut runs = Vec::new();
    let mut normal_buf = String::new();
    let mut rest = input;

    while !rest.is_empty() {
        if rest.starts_with('`') {
            if let Some(end) = rest[1..].find('`') {
                if end > 0 {
                    push_md_run(&mut runs, &normal_buf, MdRunStyle::Normal);
                    normal_buf.clear();
                    push_md_run(&mut runs, &rest[1..1 + end], MdRunStyle::Code);
                    rest = &rest[1 + end + 1..];
                    continue;
                }
            }
        } else if rest.starts_with("**") || rest.starts_with("__") {
            let delim = &rest[..2];
            if let Some(end) = rest[2..].find(delim) {
                if end > 0 {
                    push_md_run(&mut runs, &normal_buf, MdRunStyle::Normal);
                    normal_buf.clear();
                    push_md_run(&mut runs, &rest[2..2 + end], MdRunStyle::Bold);
                    rest = &rest[2 + end + 2..];
                    continue;
                }
            }
        } else if rest.starts_with('[') {
            if let Some(mid) = rest[1..].find("](") {
                let after_mid = &rest[1 + mid + 2..];
                if let Some(url_end) = after_mid.find(')') {
                    let label = &rest[1..1 + mid];
                    let display = if label.is_empty() {
                        &after_mid[..url_end]
                    } else {
                        label
                    };
                    push_md_run(&mut runs, &normal_buf, MdRunStyle::Normal);
                    normal_buf.clear();
                    push_md_run(&mut runs, display, MdRunStyle::Link);
                    rest = &after_mid[url_end + 1..];
                    continue;
                }
            }
        } else if rest.starts_with("~~") {
            if let Some(end) = rest[2..].find("~~") {
                if end > 0 {
                    push_md_run(&mut runs, &normal_buf, MdRunStyle::Normal);
                    normal_buf.clear();
                    push_md_run(&mut runs, &rest[2..2 + end], MdRunStyle::Normal);
                    rest = &rest[2 + end + 2..];
                    continue;
                }
            }
        } else if rest.starts_with('*') && !rest[1..].starts_with(' ') {
            if let Some(end) = rest[1..].find('*') {
                if end > 0 {
                    push_md_run(&mut runs, &normal_buf, MdRunStyle::Normal);
                    normal_buf.clear();
                    push_md_run(&mut runs, &rest[1..1 + end], MdRunStyle::Normal);
                    rest = &rest[1 + end + 1..];
                    continue;
                }
            }
        }

        if let Some(ch) = rest.chars().next() {
            normal_buf.push(ch);
            rest = &rest[ch.len_utf8()..];
        } else {
            break;
        }
    }

    push_md_run(&mut runs, &normal_buf, MdRunStyle::Normal);
    runs
}

fn plain_text_from_runs(runs: &[MdRun]) -> String {
    let mut out = String::new();
    for r in runs {
        out.push_str(&r.text);
    }
    out
}

fn parse_ordered_prefix(trimmed: &str) -> Option<(String, &str)> {
    let digits_len = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits_len == 0 || digits_len > 4 {
        return None;
    }
    let after = &trimmed[digits_len..];
    let body = after.strip_prefix(". ")?;
    Some((format!("{}.", &trimmed[..digits_len]), body.trim()))
}

fn is_md_divider(trimmed: &str) -> bool {
    if trimmed.len() < 3 {
        return false;
    }
    trimmed.chars().all(|c| c == '-')
        || trimmed.chars().all(|c| c == '*')
        || trimmed.chars().all(|c| c == '_')
}

fn parse_markdown_blocks(src: &str) -> Vec<MdBlockKind> {
    let mut blocks = Vec::new();
    let mut para_lines: Vec<&str> = Vec::new();
    let mut code_lines: Vec<&str> = Vec::new();
    let mut in_code = false;

    let flush_para = |blocks: &mut Vec<MdBlockKind>, para_lines: &mut Vec<&str>| {
        if !para_lines.is_empty() {
            let joined = para_lines.join(" ");
            para_lines.clear();
            let runs = parse_inline_markdown(&joined);
            if !runs.is_empty() {
                blocks.push(MdBlockKind::Paragraph { runs });
            }
        }
    };

    for raw_line in src.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();

        if trimmed.starts_with("```") {
            if in_code {
                blocks.push(MdBlockKind::CodeBlock {
                    text: code_lines.join("\n"),
                });
                code_lines.clear();
                in_code = false;
            } else {
                flush_para(&mut blocks, &mut para_lines);
                in_code = true;
            }
            continue;
        }

        if in_code {
            code_lines.push(line);
            continue;
        }

        if trimmed.is_empty() {
            flush_para(&mut blocks, &mut para_lines);
            continue;
        }

        if is_md_divider(trimmed) {
            flush_para(&mut blocks, &mut para_lines);
            blocks.push(MdBlockKind::Divider);
            continue;
        }

        let hash_count = trimmed.bytes().take_while(|&b| b == b'#').count();
        if (1..=6).contains(&hash_count) {
            let after_hash = &trimmed[hash_count..];
            if let Some(rest) = after_hash.strip_prefix(' ') {
                flush_para(&mut blocks, &mut para_lines);
                let text = plain_text_from_runs(&parse_inline_markdown(rest.trim()));
                blocks.push(MdBlockKind::Heading {
                    level: hash_count as u8,
                    text,
                });
                continue;
            }
        }

        if let Some(after_q) = trimmed.strip_prefix('>') {
            flush_para(&mut blocks, &mut para_lines);
            let body = after_q.strip_prefix(' ').unwrap_or(after_q).trim();
            blocks.push(MdBlockKind::Quote {
                runs: parse_inline_markdown(body),
            });
            continue;
        }

        if let Some(body) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .or_else(|| trimmed.strip_prefix("+ "))
        {
            flush_para(&mut blocks, &mut para_lines);
            blocks.push(MdBlockKind::BulletItem {
                runs: parse_inline_markdown(body.trim()),
            });
            continue;
        }

        if let Some((marker, body)) = parse_ordered_prefix(trimmed) {
            flush_para(&mut blocks, &mut para_lines);
            blocks.push(MdBlockKind::OrderedItem {
                marker,
                runs: parse_inline_markdown(body),
            });
            continue;
        }

        para_lines.push(trimmed);
    }

    if in_code && !code_lines.is_empty() {
        blocks.push(MdBlockKind::CodeBlock {
            text: code_lines.join("\n"),
        });
    }
    flush_para(&mut blocks, &mut para_lines);
    blocks
}

fn measure_markdown_blocks(c: &Canvas<'_>, src: &str, inner_w: f32) -> Vec<MeasuredMdBlock> {
    parse_markdown_blocks(src)
        .into_iter()
        .map(|kind| {
            let (text_h, total_h) = match &kind {
                MdBlockKind::Heading { level, text } => {
                    let role = if *level <= 2 {
                        FontRole::Ui115Med
                    } else {
                        FontRole::Ui105
                    };
                    let th = c.gfx.measure_text_height_wrapped(text, role, inner_w);
                    let pad = if *level <= 2 { 8.0 } else { 5.0 };
                    (th, th + pad)
                }
                MdBlockKind::BulletItem { runs } => {
                    let plain = plain_text_from_runs(runs);
                    let th = c.gfx.measure_text_height_wrapped(
                        &plain,
                        FontRole::Ui105,
                        (inner_w - 14.0).max(40.0),
                    );
                    (th, th + 5.0)
                }
                MdBlockKind::OrderedItem { runs, .. } => {
                    let plain = plain_text_from_runs(runs);
                    let th = c.gfx.measure_text_height_wrapped(
                        &plain,
                        FontRole::Ui105,
                        (inner_w - 22.0).max(40.0),
                    );
                    (th, th + 5.0)
                }
                MdBlockKind::Quote { runs } => {
                    let plain = plain_text_from_runs(runs);
                    let th = c.gfx.measure_text_height_wrapped(
                        &plain,
                        FontRole::Ui105,
                        (inner_w - 12.0).max(40.0),
                    );
                    (th, th + 7.0)
                }
                MdBlockKind::CodeBlock { text } => {
                    let th = c.gfx.measure_text_height_wrapped(
                        text,
                        FontRole::Mono10,
                        (inner_w - 16.0).max(40.0),
                    );
                    (th, th + 18.0)
                }
                MdBlockKind::Divider => (0.0, 10.0),
                MdBlockKind::Paragraph { runs } => {
                    let plain = plain_text_from_runs(runs);
                    let th = c
                        .gfx
                        .measure_text_height_wrapped(&plain, FontRole::Ui105, inner_w);
                    (th, th + 6.0)
                }
            };
            MeasuredMdBlock {
                kind,
                text_h,
                total_h,
            }
        })
        .collect()
}

fn md_colored_runs<'a>(th: &ThemeRuntime, runs: &'a [MdRun]) -> Vec<(&'a str, Rgba)> {
    let code_col = th.spec.code_key.with_alpha(255);
    runs.iter()
        .map(|r| {
            let col = match r.style {
                MdRunStyle::Normal => th.text_secondary,
                MdRunStyle::Bold => th.text_primary,
                MdRunStyle::Code => code_col,
                MdRunStyle::Link => th.accent,
            };
            (r.text.as_str(), col)
        })
        .collect()
}

fn draw_markdown_blocks(
    c: &Canvas<'_>,
    th: &ThemeRuntime,
    row_r: RectF,
    blocks: &[MeasuredMdBlock],
) {
    let mut y = row_r.y + 6.0;
    for block in blocks {
        match &block.kind {
            MdBlockKind::Heading { level, text } => {
                let role = if *level <= 2 {
                    FontRole::Ui115Med
                } else {
                    FontRole::Ui105
                };
                let col = if *level <= 2 {
                    th.text_primary
                } else {
                    th.accent
                };
                c.draw_text_wrapped(
                    text,
                    RectF::new(row_r.x, y, row_r.w, block.text_h + 2.0),
                    role,
                    col,
                    TextAlign::Left,
                    false,
                );
            }
            MdBlockKind::BulletItem { runs } => {
                c.fill_circle(row_r.x + 5.0, y + 8.5, 2.3, th.accent);
                let colored = md_colored_runs(th, runs);
                c.draw_colored_runs_wrapped(
                    &colored,
                    RectF::new(
                        row_r.x + 14.0,
                        y,
                        (row_r.w - 14.0).max(20.0),
                        block.text_h + 2.0,
                    ),
                    FontRole::Ui105,
                );
            }
            MdBlockKind::OrderedItem { marker, runs } => {
                c.draw_text(
                    marker,
                    RectF::new(row_r.x, y + 1.0, 20.0, 16.0),
                    FontRole::Mono10,
                    th.accent,
                    TextAlign::Left,
                    false,
                );
                let colored = md_colored_runs(th, runs);
                c.draw_colored_runs_wrapped(
                    &colored,
                    RectF::new(
                        row_r.x + 22.0,
                        y,
                        (row_r.w - 22.0).max(20.0),
                        block.text_h + 2.0,
                    ),
                    FontRole::Ui105,
                );
            }
            MdBlockKind::Quote { runs } => {
                c.fill_rounded(
                    RectF::new(row_r.x + 2.0, y + 1.0, 3.0, block.text_h),
                    1.5,
                    th.accent.with_alpha_override(180),
                );
                let colored = md_colored_runs(th, runs);
                c.draw_colored_runs_wrapped(
                    &colored,
                    RectF::new(
                        row_r.x + 12.0,
                        y,
                        (row_r.w - 12.0).max(20.0),
                        block.text_h + 2.0,
                    ),
                    FontRole::Ui105,
                );
            }
            MdBlockKind::CodeBlock { text } => {
                let box_r = RectF::new(row_r.x, y + 2.0, row_r.w, block.text_h + 10.0);
                c.fill_rounded(box_r, 6.0, th.code_bg);
                c.stroke_rounded(box_r.inset(0.5), 6.0, 1.0, th.border);
                c.draw_text_wrapped(
                    text,
                    RectF::new(
                        box_r.x + 8.0,
                        box_r.y + 5.0,
                        (box_r.w - 16.0).max(10.0),
                        block.text_h + 2.0,
                    ),
                    FontRole::Mono10,
                    th.spec.code_text.with_alpha(255),
                    TextAlign::Left,
                    false,
                );
            }
            MdBlockKind::Divider => {
                c.draw_line(row_r.x, y + 5.0, row_r.right(), y + 5.0, 1.0, th.border);
            }
            MdBlockKind::Paragraph { runs } => {
                let colored = md_colored_runs(th, runs);
                c.draw_colored_runs_wrapped(
                    &colored,
                    RectF::new(row_r.x, y, row_r.w, block.text_h + 2.0),
                    FontRole::Ui105,
                );
            }
        }
        y += block.total_h;
    }
}

fn lerp_rgba(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let ch = |x: u8, y: u8| -> u8 {
        (x as f32 + (y as f32 - x as f32) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Rgba::new(ch(a.r, b.r), ch(a.g, b.g), ch(a.b, b.b), ch(a.a, b.a))
}

fn draw_switch(c: &Canvas<'_>, th: &ThemeRuntime, sw: RectF, progress: f32) {
    let off_col = if th.spec.is_light {
        Rgba::new(0xCB, 0xCB, 0xD2, 255)
    } else {
        Rgba::new(0x34, 0x34, 0x3E, 255)
    };
    let t = if progress.is_finite() {
        progress.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (track_col, kx) = if t <= 0.0 {
        (off_col, sw.x + 9.0)
    } else if t >= 1.0 {
        (th.accent, sw.x + sw.w - 9.0)
    } else {
        (
            lerp_rgba(off_col, th.accent, t),
            (sw.x + 9.0) + (sw.w - 18.0) * t,
        )
    };
    c.fill_rounded(sw, 9.0, track_col);
    c.fill_circle(kx, sw.y + sw.h * 0.5, 6.5, Rgba::new(255, 255, 255, 255));
}

fn draw_theme_grid(
    c: &mut Canvas<'_>,
    st: &mut ViewCtx<'_, '_>,
    th: &ThemeRuntime,
    row_r: RectF,
    current_mode: ThemeKind,
    wallpaper_path: &str,
    lang: &str,
    hover_pt: Option<(f32, f32)>,
) {
    let themes: [(&'static str, &str); 6] = [
        ("Dark", tr(lang, "ThemeDarkShort")),
        ("Light", tr(lang, "ThemeLightShort")),
        ("Aurora", tr(lang, "ThemeAuroraShort")),
        ("Sunset", tr(lang, "ThemeSunsetShort")),
        ("Ocean", tr(lang, "ThemeOceanShort")),
        ("Custom", tr(lang, "ThemeCustomShort")),
    ];

    let gap = 8.0;
    let tile_w = (row_r.w - gap * 2.0) / 3.0;
    let tile_h = 68.0;
    let top_y = row_r.y + 6.0;

    for (i, (id, lbl)) in themes.into_iter().enumerate() {
        let tr_rect = RectF::new(
            row_r.x + (i % 3) as f32 * (tile_w + gap),
            top_y + (i / 3) as f32 * (tile_h + gap),
            tile_w,
            tile_h,
        );
        let active = current_mode.as_str().eq_ignore_ascii_case(id);
        let hov = hover_pt
            .map(|(px, py)| tr_rect.contains(px, py))
            .unwrap_or(false);

        let tile_bg = if active {
            th.accent_soft
        } else if hov {
            th.card_hover
        } else {
            th.input_bg
        };
        let tile_border = if active { th.accent } else { th.border };
        c.fill_rounded(tr_rect, 8.0, tile_bg);
        c.stroke_rounded(
            tr_rect.inset(0.5),
            8.0,
            if active { 1.5 } else { 1.0 },
            tile_border,
        );

        let prev_r = RectF::new(tr_rect.x + 6.0, tr_rect.y + 6.0, tr_rect.w - 12.0, 36.0);
        if id == "Custom" {
            let has_img = !wallpaper_path.trim().is_empty();
            if has_img {
                let clipped = c.push_rounded_clip(prev_r, 5.0);
                let drawn = c.draw_image_cover(wallpaper_path, prev_r, 256);
                if !drawn {
                    c.fill_rounded(prev_r, 5.0, th.card_bg);
                }
                if clipped {
                    c.pop_rounded_clip();
                }
            } else {
                c.fill_rounded(prev_r, 5.0, th.card_bg);
                c.fill_circle(prev_r.x + prev_r.w * 0.30, prev_r.y + 13.0, 3.0, th.accent);
                c.fill_polygon(
                    &[
                        (prev_r.x + 7.0, prev_r.bottom() - 5.0),
                        (prev_r.x + prev_r.w * 0.44, prev_r.y + 15.0),
                        (prev_r.x + prev_r.w * 0.68, prev_r.bottom() - 5.0),
                    ],
                    th.text_secondary.with_alpha_override(140),
                );
                c.fill_polygon(
                    &[
                        (prev_r.x + prev_r.w * 0.48, prev_r.bottom() - 5.0),
                        (prev_r.x + prev_r.w * 0.70, prev_r.y + 18.0),
                        (prev_r.right() - 7.0, prev_r.bottom() - 5.0),
                    ],
                    th.accent.with_alpha_override(175),
                );
            }
            c.stroke_rounded(prev_r.inset(0.5), 5.0, 0.9, th.border);
        } else {
            let spec = get_spec(id);
            c.fill_rounded(prev_r, 5.0, spec.canvas.with_alpha(255));
            c.fill_rounded(
                RectF::new(prev_r.x + 1.0, prev_r.y + 1.0, prev_r.w - 2.0, 9.0),
                4.0,
                spec.header.with_alpha(255),
            );
            c.fill_circle(
                prev_r.x + 6.0,
                prev_r.y + 5.5,
                2.0,
                spec.accent.with_alpha(255),
            );
            let card1 = RectF::new(prev_r.x + 5.0, prev_r.y + 13.0, prev_r.w - 10.0, 8.0);
            c.fill_rounded(card1, 2.5, spec.surface.with_alpha(255));
            c.fill_rounded(
                RectF::new(card1.x + 2.0, card1.y + 2.0, 2.5, 4.0),
                1.0,
                spec.accent.with_alpha(255),
            );
            let card2 = RectF::new(
                prev_r.x + 5.0,
                prev_r.y + 24.0,
                (prev_r.w - 10.0) * 0.70,
                7.0,
            );
            c.fill_rounded(card2, 2.5, spec.surface.with_alpha(255));
            c.stroke_rounded(prev_r.inset(0.5), 5.0, 0.9, spec.border.with_alpha(220));
        }

        if active {
            c.fill_circle(prev_r.right() - 6.0, prev_r.y + 6.0, 3.0, th.accent);
        }

        c.draw_text(
            lbl,
            RectF::new(
                tr_rect.x + 4.0,
                prev_r.bottom() + 2.0,
                tr_rect.w - 8.0,
                22.0,
            ),
            if active {
                FontRole::Ui105
            } else {
                FontRole::Ui10
            },
            if active {
                th.accent
            } else if hov {
                th.text_primary
            } else {
                th.text_secondary
            },
            TextAlign::Center,
            true,
        );

        let act = if id == "Custom" {
            UiCommand::BrowseWallpaper
        } else {
            UiCommand::UpdateSetting(SettingPatch::Theme(theme_kind(id)))
        };
        st.push_hit(tr_rect, act, true);
    }

    if current_mode == ThemeKind::Custom {
        let bar_y = top_y + tile_h * 2.0 + gap + 8.0;
        let btn_w = 64.0;
        let info_r = RectF::new(row_r.x, bar_y, (row_r.w - btn_w - 8.0).max(60.0), 26.0);
        let btn_r = RectF::new(row_r.right() - btn_w, bar_y, btn_w, 26.0);
        let name = Path::new(wallpaper_path.trim())
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| tr(lang, "WallpaperNotSet"));

        c.fill_rounded(info_r, 6.0, th.input_bg);
        c.stroke_rounded(info_r.inset(0.5), 6.0, 1.0, th.border);
        c.draw_text(
            name,
            RectF::new(
                info_r.x + 8.0,
                info_r.y,
                (info_r.w - 16.0).max(10.0),
                info_r.h,
            ),
            FontRole::Ui105,
            th.text_secondary,
            TextAlign::Left,
            true,
        );
        draw_pill_btn(
            c,
            st,
            th,
            btn_r,
            tr(lang, "BtnChangeWallpaper"),
            false,
            false,
            false,
            hover_pt
                .map(|(px, py)| btn_r.contains(px, py))
                .unwrap_or(false),
            UiCommand::BrowseWallpaper,
        );
    }
}

#[cfg(test)]
mod tests {
    use domain::models::{AppSettings, DbStats};
    use win::com::ComGuard;

    use super::*;
    use crate::contracts::{
        ActiveOverlay, FrameLayoutOutput, MediaView, SidebarView, UiRenderModel, UpdateView,
    };
    use crate::gfx::GfxContext;

    fn settings_model<'a>(
        settings: &'a AppSettings,
        stats: &'a DbStats,
        lang: &'a str,
        tab: SettingsTab,
    ) -> UiRenderModel<'a> {
        UiRenderModel {
            settings,
            lang,
            cards: &[],
            custom_tags: &[],
            stats,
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
            sidebar_view: SidebarView::Settings,
            settings_tab: tab,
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
            brightness: 100,
            volume: 50,
            vol_muted: false,
            media: MediaView::default(),
            memory_text: "4.8 MB",
            toast: None,
            lan: None,
            ocr_backfill_progress: None,
            update: UpdateView::default(),
            switch_anims: &[],
            caret_anchor_dip: (0.0, 0.0),
        }
    }

    fn render_settings_at(
        gfx: &GfxContext,
        model: &UiRenderModel<'_>,
        dip_w: f32,
        dip_h: f32,
    ) -> FrameLayoutOutput {
        let mut out = FrameLayoutOutput::default();
        gfx.render_offscreen_rgba(dip_w as u32, dip_h as u32, 1.0, |c| {
            let mut st = ViewCtx::new(model, &mut out);
            st.begin_frame();
            let th = ThemeRuntime::from_state(&st);
            draw_settings_view(c, &mut st, &th, RectF::new(0.0, 0.0, dip_w, dip_h), None);
            st.finish();
        })
        .expect("render settings view");
        out
    }

    #[test]
    fn responsive_tabs_switch_between_horizontal_bar_and_vertical_nav_rail() {
        let _com = ComGuard::sta();
        let gfx = GfxContext::new().expect("gfx");
        let settings = AppSettings::default();
        let stats = DbStats::default();
        let model = settings_model(&settings, &stats, "zh-CN", SettingsTab::General);

        for narrow_w in [360.0_f32, 480.0_f32] {
            let out = render_settings_at(&gfx, &model, narrow_w, 600.0);
            let tab_rects: Vec<RectF> = out
                .hit_zones
                .iter()
                .filter(|z| matches!(z.command, UiCommand::SelectSettingsTab(_)))
                .map(|z| z.rect)
                .collect();
            assert_eq!(tab_rects.len(), 5);
            for w in tab_rects.windows(2) {
                assert!((w[0].y - w[1].y).abs() < 0.5, "narrow tabs share row");
                assert!(w[0].x < w[1].x, "narrow tabs increase horizontally");
            }
        }

        for wide_w in [860.0_f32, 1200.0_f32] {
            let out = render_settings_at(&gfx, &model, wide_w, 560.0);
            let tab_rects: Vec<RectF> = out
                .hit_zones
                .iter()
                .filter(|z| matches!(z.command, UiCommand::SelectSettingsTab(_)))
                .map(|z| z.rect)
                .collect();
            assert_eq!(tab_rects.len(), 5);
            for w in tab_rects.windows(2) {
                assert!((w[0].x - w[1].x).abs() < 0.5, "wide nav tabs align x");
                assert!(w[0].y < w[1].y, "wide nav tabs stack vertically");
            }
        }
    }

    #[test]
    fn all_four_tabs_emit_expected_commands_in_zh_and_en() {
        let _com = ComGuard::sta();
        let gfx = GfxContext::new().expect("gfx");
        let stats = DbStats::default();

        for lang in ["zh-CN", "en-US"] {
            let sidebar_settings = AppSettings {
                window_mode: WindowMode::Sidebar,
                ..Default::default()
            };
            let out_gen = render_settings_at(
                &gfx,
                &settings_model(&sidebar_settings, &stats, lang, SettingsTab::General),
                360.0,
                900.0,
            );
            assert!(out_gen
                .hit_zones
                .iter()
                .any(|z| z.command == UiCommand::SliderSidebarHeight));
            assert!(out_gen
                .hit_zones
                .iter()
                .any(|z| z.command == UiCommand::ToggleSetting(BoolSetting::HoverPreview)));

            let centered_settings = AppSettings {
                window_mode: WindowMode::Centered,
                ..Default::default()
            };
            let out_centered = render_settings_at(
                &gfx,
                &settings_model(&centered_settings, &stats, lang, SettingsTab::General),
                860.0,
                640.0,
            );
            assert!(
                !out_centered
                    .hit_zones
                    .iter()
                    .any(|z| z.command == UiCommand::SliderSidebarHeight),
                "centered mode hides sidebar layout card"
            );
            assert!(
                !out_centered.hit_zones.iter().any(|z| matches!(
                    z.command,
                    UiCommand::UpdateSetting(SettingPatch::DockEdge(_))
                )),
                "centered mode hides dock edge"
            );

            let out_app = render_settings_at(
                &gfx,
                &settings_model(&sidebar_settings, &stats, lang, SettingsTab::Appearance),
                360.0,
                640.0,
            );
            assert!(out_app
                .hit_zones
                .iter()
                .any(|z| z.command == UiCommand::BrowseWallpaper));
            assert!(out_app
                .hit_zones
                .iter()
                .any(|z| z.command == UiCommand::SliderOpacity));
            assert!(out_app.hit_zones.iter().any(
                |z| z.command == UiCommand::UpdateSetting(SettingPatch::CopySoundEnabled(true))
            ));
            assert!(out_app
                .hit_zones
                .iter()
                .any(|z| z.command
                    == UiCommand::UpdateSetting(SettingPatch::PasteSoundEnabled(true))));
            assert!(out_app
                .hit_zones
                .iter()
                .any(|z| z.command == UiCommand::ImportCustomSoundWav));

            let out_priv = render_settings_at(
                &gfx,
                &settings_model(&sidebar_settings, &stats, lang, SettingsTab::Privacy),
                360.0,
                640.0,
            );
            assert!(out_priv
                .hit_zones
                .iter()
                .any(|z| z.command == UiCommand::FocusField(FocusedField::Blacklist)));
            assert!(out_priv
                .hit_zones
                .iter()
                .any(|z| z.command == UiCommand::AddAppPolicyManual));
            assert!(out_priv.hit_zones.iter().any(|z| z.command
                == UiCommand::UpdateSetting(SettingPatch::SensitiveHandling(
                    domain::models::SensitiveHandling::Skip
                ))));
            assert!(out_priv.hit_zones.iter().any(|z| z.command
                == UiCommand::UpdateSetting(SettingPatch::SensitiveHandling(
                    domain::models::SensitiveHandling::Mask
                ))));
            assert!(out_priv.hit_zones.iter().any(|z| z.command
                == UiCommand::UpdateSetting(SettingPatch::SensitiveHandling(
                    domain::models::SensitiveHandling::Show
                ))));

            let out_data = render_settings_at(
                &gfx,
                &settings_model(&sidebar_settings, &stats, lang, SettingsTab::Data),
                360.0,
                900.0,
            );
            assert!(out_data
                .hit_zones
                .iter()
                .any(|z| z.command == UiCommand::StartBackfillOcr));
            assert!(out_data
                .hit_zones
                .iter()
                .any(|z| z.command == UiCommand::ExportBackup));
            assert!(!out_data
                .hit_zones
                .iter()
                .any(|z| z.command == UiCommand::OpenUpdateInBrowser));
            assert!(out_data
                .hit_zones
                .iter()
                .any(|z| z.command == UiCommand::ClearHistoryConfirm));

            let out_about = render_settings_at(
                &gfx,
                &settings_model(&sidebar_settings, &stats, lang, SettingsTab::About),
                360.0,
                640.0,
            );
            assert!(out_about
                .hit_zones
                .iter()
                .any(|z| z.command == UiCommand::CheckForUpdates));
            assert!(out_about
                .hit_zones
                .iter()
                .any(|z| z.command == UiCommand::CopyDiagnostics));
            assert!(out_about
                .hit_zones
                .iter()
                .any(|z| z.command == UiCommand::OpenUpdateInBrowser));
            assert!(
                !out_about
                    .hit_zones
                    .iter()
                    .any(|z| z.command == UiCommand::ExitApp),
                "exit button stays hidden when tray icon is visible"
            );

            let tray_hidden_settings = AppSettings {
                window_mode: WindowMode::Sidebar,
                hide_tray_and_taskbar: true,
                ..Default::default()
            };
            let out_about_hidden_tray = render_settings_at(
                &gfx,
                &settings_model(&tray_hidden_settings, &stats, lang, SettingsTab::About),
                360.0,
                640.0,
            );
            assert!(out_about_hidden_tray
                .hit_zones
                .iter()
                .any(|z| z.command == UiCommand::ExitApp));
        }
    }

    #[test]
    fn markdown_parser_handles_blocks_inline_styles_and_multibyte_utf8() {
        let md = "\
## [0.2.2] 更新说明

> 重要提示：请查看 [发布页](https://github.com/ISuuuu/ClipVertex/releases)

### 修复与优化
- **局域网快传**：支持 `ETag` 与 `304 Not Modified`
* 中文混合 *斜体* 与 ~~删除线~~ 测试
1. 第一步：运行 `cargo test`
2. 第二步：重启应用

```
let ok = true;
```
---
未闭合`反引号和**粗体符号
";
        let blocks = parse_markdown_blocks(md);
        assert!(matches!(
            &blocks[0],
            MdBlockKind::Heading { level: 2, text } if text == "[0.2.2] 更新说明"
        ));
        assert!(
            matches!(&blocks[1], MdBlockKind::Quote { runs } if runs.iter().any(|r| r.style == MdRunStyle::Link && r.text == "发布页"))
        );
        assert!(matches!(
            &blocks[2],
            MdBlockKind::Heading { level: 3, text } if text == "修复与优化"
        ));
        assert!(
            matches!(&blocks[3], MdBlockKind::BulletItem { runs } if runs.iter().any(|r| r.style == MdRunStyle::Bold && r.text == "局域网快传") && runs.iter().any(|r| r.style == MdRunStyle::Code && r.text == "ETag"))
        );
        assert!(matches!(&blocks[5], MdBlockKind::OrderedItem { marker, .. } if marker == "1."));
        assert!(
            matches!(&blocks[7], MdBlockKind::CodeBlock { text } if text.contains("let ok = true;"))
        );
        assert!(matches!(&blocks[8], MdBlockKind::Divider));
        assert!(matches!(&blocks[9], MdBlockKind::Paragraph { runs } if !runs.is_empty()));
    }

    #[test]
    fn about_tab_renders_inline_update_phases_and_markdown_notes() {
        let _com = ComGuard::sta();
        let gfx = GfxContext::new().expect("gfx");
        let settings = AppSettings::default();
        let stats = DbStats::default();
        let notes = "## 更新内容\n- **新增**：支持 `Markdown` 日志展示\n- 查看 [Releases](https://example.com)";

        let phases = [
            (UpdateUiPhase::Idle, UiCommand::CheckForUpdates, ""),
            (
                UpdateUiPhase::Available,
                UiCommand::StartUpdateDownload,
                notes,
            ),
            (
                UpdateUiPhase::Downloading,
                UiCommand::CancelUpdateDownload,
                notes,
            ),
            (
                UpdateUiPhase::ReadyToInstall,
                UiCommand::InstallUpdateAndRestart,
                notes,
            ),
            (UpdateUiPhase::Failed, UiCommand::CheckForUpdates, ""),
        ];

        for (phase, expected_cmd, phase_notes) in phases {
            let mut model = settings_model(&settings, &stats, "zh-CN", SettingsTab::About);
            model.update = UpdateView {
                phase,
                has_available: matches!(
                    phase,
                    UpdateUiPhase::Available
                        | UpdateUiPhase::Downloading
                        | UpdateUiPhase::ReadyToInstall
                ),
                version: "0.2.3",
                install_kind_key: "UpdateInstallKindPortable",
                notes: phase_notes,
                downloaded_bytes: 512 * 1024,
                total_bytes: Some(1024 * 1024),
                speed_bps: 128 * 1024,
                status_message: if phase == UpdateUiPhase::Failed {
                    "网络异常"
                } else {
                    "就绪"
                },
                ..UpdateView::default()
            };
            let mut out = FrameLayoutOutput::default();
            gfx.render_offscreen_rgba(
                SETTINGS_WIN_DIP_W as u32,
                SETTINGS_WIN_DIP_H as u32,
                1.0,
                |c| {
                    render_settings_window(
                        c,
                        &model,
                        &mut out,
                        SETTINGS_WIN_DIP_W,
                        SETTINGS_WIN_DIP_H,
                        None,
                    );
                },
            )
            .expect("render inline update phase");
            assert!(
                out.hit_zones.iter().any(|z| z.command == expected_cmd),
                "expected command {expected_cmd:?} for phase {phase:?}"
            );
            assert!(out
                .hit_zones
                .iter()
                .any(|z| z.command == UiCommand::OpenUpdateInBrowser));
            assert!(
                !out.hit_zones
                    .iter()
                    .any(|z| z.command == UiCommand::OverlayCancel),
                "inline update must not render modal OverlayCancel"
            );
            if !phase_notes.is_empty() {
                assert!(out.settings_max_scroll >= 0.0);
            }
        }
    }

    #[test]
    fn standalone_settings_window_renders_two_columns_header_and_inline_about() {
        let _com = ComGuard::sta();
        let gfx = GfxContext::new().expect("gfx");
        let settings = AppSettings::default();
        let stats = DbStats::default();

        for tab in [
            SettingsTab::General,
            SettingsTab::Appearance,
            SettingsTab::Privacy,
            SettingsTab::Data,
            SettingsTab::About,
        ] {
            let model = settings_model(&settings, &stats, "zh-CN", tab);
            let mut out = FrameLayoutOutput::default();
            gfx.render_offscreen_rgba(
                SETTINGS_WIN_DIP_W as u32,
                SETTINGS_WIN_DIP_H as u32,
                1.0,
                |c| {
                    render_settings_window(
                        c,
                        &model,
                        &mut out,
                        SETTINGS_WIN_DIP_W,
                        SETTINGS_WIN_DIP_H,
                        None,
                    );
                },
            )
            .expect("render standalone settings window");

            assert!(out
                .hit_zones
                .iter()
                .any(|z| z.command == UiCommand::DragWindowHeader));
            assert!(out
                .hit_zones
                .iter()
                .any(|z| z.command == UiCommand::OpenUpdateOverlay));
            assert!(out
                .hit_zones
                .iter()
                .any(|z| z.command == UiCommand::MinimizeWindow));
            assert!(out
                .hit_zones
                .iter()
                .any(|z| z.command == UiCommand::CloseSettings));
            assert!(
                !out.hit_zones
                    .iter()
                    .any(|z| z.command == UiCommand::ExitApp),
                "standalone left rail hides exit button unless tray is hidden"
            );

            let tray_hidden = AppSettings {
                hide_tray_and_taskbar: true,
                ..Default::default()
            };
            let hidden_model = settings_model(&tray_hidden, &stats, "zh-CN", tab);
            let mut out_hidden = FrameLayoutOutput::default();
            gfx.render_offscreen_rgba(
                SETTINGS_WIN_DIP_W as u32,
                SETTINGS_WIN_DIP_H as u32,
                1.0,
                |c| {
                    render_settings_window(
                        c,
                        &hidden_model,
                        &mut out_hidden,
                        SETTINGS_WIN_DIP_W,
                        SETTINGS_WIN_DIP_H,
                        None,
                    );
                },
            )
            .expect("render standalone settings window with hidden tray");
            assert!(out_hidden
                .hit_zones
                .iter()
                .any(|z| z.command == UiCommand::ExitApp));

            let tabs: Vec<RectF> = out
                .hit_zones
                .iter()
                .filter(|z| matches!(z.command, UiCommand::SelectSettingsTab(_)))
                .map(|z| z.rect)
                .collect();
            assert_eq!(tabs.len(), 5);
            assert!(tabs.windows(2).all(|w| (w[0].x - w[1].x).abs() < 0.5));
            assert!(tabs.windows(2).all(|w| w[0].y < w[1].y));
        }

        let mut upd_model = settings_model(&settings, &stats, "zh-CN", SettingsTab::About);
        upd_model.update = UpdateView {
            phase: UpdateUiPhase::UpToDate,
            status_message: "Up to date",
            ..UpdateView::default()
        };
        let mut out_upd = FrameLayoutOutput::default();
        gfx.render_offscreen_rgba(
            SETTINGS_WIN_DIP_W as u32,
            SETTINGS_WIN_DIP_H as u32,
            1.0,
            |c| {
                render_settings_window(
                    c,
                    &upd_model,
                    &mut out_upd,
                    SETTINGS_WIN_DIP_W,
                    SETTINGS_WIN_DIP_H,
                    None,
                );
            },
        )
        .expect("render standalone settings window with inline update");
        assert!(out_upd
            .hit_zones
            .iter()
            .any(|z| z.command == UiCommand::CheckForUpdates));
        assert!(!out_upd
            .hit_zones
            .iter()
            .any(|z| z.command == UiCommand::OverlayCancel));
    }

    #[test]
    fn all_12_bool_settings_emit_toggle_commands() {
        let _com = ComGuard::sta();
        let gfx = GfxContext::new().expect("gfx");
        let stats = DbStats::default();
        let settings = AppSettings {
            window_mode: WindowMode::Sidebar,
            ..Default::default()
        };

        let expected: [(SettingsTab, &[BoolSetting]); 4] = [
            (
                SettingsTab::General,
                &[
                    BoolSetting::TakeoverWinV,
                    BoolSetting::StartWithWindows,
                    BoolSetting::HideTrayAndTaskbar,
                    BoolSetting::HoverPreview,
                    BoolSetting::HideOnDeactivate,
                ],
            ),
            (
                SettingsTab::Privacy,
                &[
                    BoolSetting::FullscreenDnd,
                    BoolSetting::ManualDnd,
                    BoolSetting::IgnorePasswordManagers,
                ],
            ),
            (
                SettingsTab::Data,
                &[BoolSetting::Deduplicate, BoolSetting::FollowAppDir],
            ),
            (SettingsTab::About, &[BoolSetting::AutoCheckUpdate]),
        ];

        let mut total_checked = 0;
        for (tab, bool_settings) in expected {
            let model = settings_model(&settings, &stats, "zh-CN", tab);
            let mut out = FrameLayoutOutput::default();
            gfx.render_offscreen_rgba(SETTINGS_WIN_DIP_W as u32, 900, 1.0, |c| {
                render_settings_window(c, &model, &mut out, SETTINGS_WIN_DIP_W, 900.0, None);
            })
            .expect("render standalone settings window");
            for &setting in bool_settings {
                assert!(
                    out.hit_zones
                        .iter()
                        .any(|z| z.command == UiCommand::ToggleSetting(setting)),
                    "missing ToggleSetting({setting:?}) in {tab:?}"
                );
                total_checked += 1;
            }
        }
        assert_eq!(total_checked, 11);
    }

    #[test]
    fn switch_animation_progress_renders_in_light_and_dark_themes() {
        let _com = ComGuard::sta();
        let gfx = GfxContext::new().expect("gfx");
        let stats = DbStats::default();

        let anims = [
            (BoolSetting::StartWithWindows, 0.25),
            (BoolSetting::HideTrayAndTaskbar, 0.5),
            (BoolSetting::HoverPreview, 0.75),
            (BoolSetting::HideOnDeactivate, 0.0),
        ];

        for theme in [ThemeKind::Light, ThemeKind::Dark] {
            let settings = AppSettings {
                theme_mode: theme,
                window_mode: WindowMode::Centered,
                ..Default::default()
            };
            let mut model = settings_model(&settings, &stats, "zh-CN", SettingsTab::General);
            model.switch_anims = &anims;

            let mut out = FrameLayoutOutput::default();
            gfx.render_offscreen_rgba(SETTINGS_WIN_DIP_W as u32, 760, 1.0, |c| {
                render_settings_window(c, &model, &mut out, SETTINGS_WIN_DIP_W, 760.0, None);
            })
            .expect("render animated switches");

            for setting in [
                BoolSetting::StartWithWindows,
                BoolSetting::HideTrayAndTaskbar,
                BoolSetting::HoverPreview,
                BoolSetting::HideOnDeactivate,
            ] {
                let zone = out
                    .hit_zones
                    .iter()
                    .find(|z| z.command == UiCommand::ToggleSetting(setting))
                    .unwrap_or_else(|| panic!("missing hit zone for {setting:?} in {theme:?}"));
                assert!(zone.rect.w > 0.0 && zone.rect.h > 0.0);
                assert!(zone.hand_cursor);
            }
        }
    }

    #[test]
    fn available_update_status_height_accounts_for_version_diff_and_font_role() {
        let _com = ComGuard::sta();
        let gfx = GfxContext::new().expect("gfx");
        let settings = AppSettings::default();
        let stats = DbStats::default();

        let mut model = settings_model(&settings, &stats, "zh-CN", SettingsTab::About);
        model.update = UpdateView {
            phase: UpdateUiPhase::Available,
            has_available: true,
            version: "99.99.99-rc.12345",
            install_kind_key: "UpdateInstallKindPortable",
            ..UpdateView::default()
        };

        let mut out = FrameLayoutOutput::default();
        let inner_w = 240.0_f32;
        gfx.render_offscreen_rgba(320, 600, 1.0, |c| {
            let st = ViewCtx::new(&model, &mut out);
            let cards = build_tab_cards(
                c,
                &st,
                "zh-CN",
                SettingsTab::About,
                inner_w,
                false,
                true,
                &[],
                &[],
            );
            let inline_status_h = cards[0]
                .rows
                .iter()
                .find_map(|r| match r {
                    CardRow::InlineUpdate { status_h, .. } => Some(*status_h),
                    _ => None,
                })
                .expect("inline update row");

            let status_line = inline_update_status_line("zh-CN", &model.update);
            let ver_diff = format!("v{} -> v{}", domain::APP_VERSION, model.update.version);
            let ver_w = c
                .gfx
                .measure_text_width(&ver_diff, FontRole::Mono10)
                .min(inner_w * 0.45);
            let expected_h = c
                .gfx
                .measure_text_height(
                    &status_line,
                    FontRole::Ui115Med,
                    (inner_w - ver_w - 8.0).max(40.0),
                )
                .max(20.0);
            assert!((inline_status_h - expected_h).abs() < 0.01);
        })
        .expect("measure available update status height");
    }

    #[test]
    fn markdown_notes_wrap_long_lines_and_grow_height() {
        let _com = ComGuard::sta();
        let gfx = GfxContext::new().expect("gfx");
        let long_zh = "这是一段非常非常长的中文更新日志内容，用于验证在窄宽度容器下是否会自动换行而不会在行末被直接截断导致用户无法看到完整说明信息。";
        let long_url = "https://github.com/ISuuuu/ClipVertex/releases/download/v0.2.3/ClipVertex-0.2.3-x86_64-pc-windows-msvc-portable-very-long-suffix.zip";

        for role in [FontRole::Ui105, FontRole::Ui115Med, FontRole::Mono10] {
            let single_h = gfx.measure_text_height("单", role, 200.0);
            let non_wrap_zh = gfx.measure_text_height(long_zh, role, 200.0);
            let wrap_zh = gfx.measure_text_height_wrapped(long_zh, role, 200.0);
            assert!(
                non_wrap_zh <= single_h + 0.5,
                "existing measure_text_height must remain single-line for {role:?}"
            );
            assert!(
                wrap_zh > single_h * 1.8,
                "wrapped Chinese text should span multiple lines for {role:?}: {wrap_zh} vs single {single_h}"
            );

            let wrap_url = gfx.measure_text_height_wrapped(long_url, role, 200.0);
            assert!(
                wrap_url > single_h * 1.8,
                "wrapped unbroken URL should emergency-break for {role:?}: {wrap_url} vs single {single_h}"
            );
        }

        let long_md = format!(
            "## {long_zh}\n\
             - **更新项**：{long_zh} `code_identifier_example` [链接]({long_url})\n\
             1. {long_zh}\n\
             > {long_zh}\n\
             ```\n\
             {long_url}\n\
             ```\n\
             {long_url}"
        );

        let mut out_short = FrameLayoutOutput::default();
        let mut out_long = FrameLayoutOutput::default();
        let settings = AppSettings::default();
        let stats = DbStats::default();

        let mut short_model = settings_model(&settings, &stats, "zh-CN", SettingsTab::About);
        short_model.update = UpdateView {
            phase: UpdateUiPhase::Available,
            has_available: true,
            version: "0.2.3",
            install_kind_key: "UpdateInstallKindPortable",
            notes: "短日志",
            ..UpdateView::default()
        };
        let mut long_model = settings_model(&settings, &stats, "zh-CN", SettingsTab::About);
        long_model.update = UpdateView {
            notes: &long_md,
            ..short_model.update
        };

        // Use a narrow viewport so wrapped blocks exceed the visible height and scroll.
        let win_w = 360.0_f32;
        let win_h = 540.0_f32;

        let (_, _, short_img) = gfx
            .render_offscreen_rgba(win_w as u32, win_h as u32, 1.0, |c| {
                let blocks = measure_markdown_blocks(c, &long_md, 240.0);
                assert_eq!(blocks.len(), 6);
                for block in &blocks {
                    let role = match &block.kind {
                        MdBlockKind::Heading { .. } => FontRole::Ui115Med,
                        MdBlockKind::CodeBlock { .. } => FontRole::Mono10,
                        _ => FontRole::Ui105,
                    };
                    let single = c.gfx.measure_text_height("单", role, 240.0);
                    assert!(
                        block.text_h > single * 1.5,
                        "block {:?} did not wrap: text_h={} single={single}",
                        block.kind,
                        block.text_h
                    );
                }
                render_settings_window(c, &short_model, &mut out_short, win_w, win_h, None);
            })
            .expect("render short notes");

        let (_, _, long_img) = gfx
            .render_offscreen_rgba(win_w as u32, win_h as u32, 1.0, |c| {
                render_settings_window(c, &long_model, &mut out_long, win_w, win_h, None);
            })
            .expect("render long notes");

        assert!(
            out_long.settings_max_scroll > out_short.settings_max_scroll + 50.0,
            "long wrapped notes should significantly increase scroll height: {} vs {}",
            out_long.settings_max_scroll,
            out_short.settings_max_scroll
        );
        let stride = (win_w as usize) * 4;
        let diff_below: usize = (340..win_h as usize)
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
            diff_below > 100,
            "expected wrapped markdown rendering below single-line height, diff_below={diff_below}"
        );
    }

    #[test]
    fn privacy_app_policy_matrix_disables_copy_plain_and_skip_sensitive_when_block_capture_set() {
        let _com = ComGuard::sta();
        let gfx = GfxContext::new().expect("gfx");
        let settings = AppSettings::default();
        let stats = DbStats::default();
        let model = settings_model(&settings, &stats, "zh-CN", SettingsTab::Privacy);
        let rules = vec![AppPolicyRule {
            process_name: "keepass".to_string(),
            display_name: "KeePass".to_string(),
            flags: AppPolicyFlags::BLOCK_CAPTURE | AppPolicyFlags::COPY_PLAIN,
            origin: AppPolicyOrigin::System,
            updated_at: String::new(),
        }];
        let known_apps = vec![
            ("keepass.exe".to_string(), "KeePass".to_string()),
            ("code.exe".to_string(), "VS Code".to_string()),
        ];

        let mut out = FrameLayoutOutput::default();
        gfx.render_offscreen_rgba(SETTINGS_WIN_DIP_W as u32, 900, 1.0, |c| {
            render_settings_window_with_policies(
                c,
                &model,
                &mut out,
                SETTINGS_WIN_DIP_W,
                900.0,
                None,
                &rules,
                &known_apps,
            );
        })
        .expect("render privacy policy matrix");

        // KeePass has BLOCK_CAPTURE enabled -> COPY_PLAIN & SKIP_SENSITIVE are disabled (only 3 hit zones).
        let keepass_cmds: Vec<_> = out
            .hit_zones
            .iter()
            .filter_map(|z| match &z.command {
                UiCommand::UpsertAppPolicy(r) if r.process_name == "keepass" => Some(r.flags),
                UiCommand::DeleteAppPolicy(p) if p == "keepass" => Some(AppPolicyFlags::NONE),
                _ => None,
            })
            .collect();
        assert_eq!(
            keepass_cmds.len(),
            3,
            "BLOCK_CAPTURE must disable COPY_PLAIN and SKIP_SENSITIVE hit zones"
        );

        // VS Code is unconfigured -> all 5 checkboxes are interactive.
        let code_cmds: Vec<_> = out
            .hit_zones
            .iter()
            .filter_map(|z| match &z.command {
                UiCommand::UpsertAppPolicy(r) if r.process_name == "code" => Some(r.flags),
                _ => None,
            })
            .collect();
        assert_eq!(code_cmds.len(), 5);
    }

    #[test]
    fn data_tab_emits_storage_and_size_limit_patches() {
        let _com = ComGuard::sta();
        let gfx = GfxContext::new().expect("gfx");
        let settings = AppSettings::default();
        let stats = DbStats::default();
        let model = settings_model(&settings, &stats, "zh-CN", SettingsTab::Data);
        let mut out = FrameLayoutOutput::default();
        gfx.render_offscreen_rgba(SETTINGS_WIN_DIP_W as u32, 900, 1.0, |c| {
            render_settings_window(c, &model, &mut out, SETTINGS_WIN_DIP_W, 900.0, None);
        })
        .expect("render data tab");

        for expected in [
            SettingPatch::MaxStorageMb(0),
            SettingPatch::MaxStorageMb(512),
            SettingPatch::MaxStorageMb(1024),
            SettingPatch::MaxStorageMb(2048),
            SettingPatch::MaxStorageMb(4096),
            SettingPatch::MaxTextMb(2),
            SettingPatch::MaxTextMb(8),
            SettingPatch::MaxTextMb(16),
            SettingPatch::MaxImageMb(0),
            SettingPatch::MaxImageMb(4),
            SettingPatch::MaxImageMb(8),
            SettingPatch::MaxImageMb(16),
        ] {
            assert!(
                out.hit_zones
                    .iter()
                    .any(|z| z.command == UiCommand::UpdateSetting(expected.clone())),
                "missing setting patch {expected:?}"
            );
        }
    }

    #[test]
    fn appearance_tab_emits_density_click_behavior_and_open_reset_patches() {
        let _com = ComGuard::sta();
        let gfx = GfxContext::new().expect("gfx");
        let settings = AppSettings::default();
        let stats = DbStats::default();

        // Density and sound preset controls live in Appearance (no duplicate behavior card).
        let app_model = settings_model(&settings, &stats, "zh-CN", SettingsTab::Appearance);
        let mut out_app = FrameLayoutOutput::default();
        gfx.render_offscreen_rgba(SETTINGS_WIN_DIP_W as u32, 1000, 1.0, |c| {
            render_settings_window(
                c,
                &app_model,
                &mut out_app,
                SETTINGS_WIN_DIP_W,
                1000.0,
                None,
            );
        })
        .expect("render appearance tab");

        for expected in [
            SettingPatch::CardDensity(CardDensity::Compact),
            SettingPatch::CardDensity(CardDensity::Standard),
            SettingPatch::CardDensity(CardDensity::Comfortable),
            SettingPatch::CopySoundEnabled(true),
            SettingPatch::PasteSoundEnabled(true),
            SettingPatch::SoundPreset(domain::models::SoundPreset::Tap),
            SettingPatch::SoundPreset(domain::models::SoundPreset::Drop),
            SettingPatch::SoundPreset(domain::models::SoundPreset::Chime),
            SettingPatch::SoundPreset(domain::models::SoundPreset::Custom),
        ] {
            assert!(
                out_app
                    .hit_zones
                    .iter()
                    .any(|z| z.command == UiCommand::UpdateSetting(expected.clone())),
                "missing setting patch {expected:?} in Appearance"
            );
        }
        assert!(
            out_app
                .hit_zones
                .iter()
                .any(|z| z.command == UiCommand::ImportCustomSoundWav),
            "missing ImportCustomSoundWav in Appearance"
        );
        assert!(
            !out_app.hit_zones.iter().any(|z| matches!(
                z.command,
                UiCommand::UpdateSetting(SettingPatch::DoubleClickAction(_))
            )),
            "Appearance must not duplicate the click-behavior card from General"
        );

        // Single consolidated 5-way click behavior + open reset switches live in General.
        let gen_model = settings_model(&settings, &stats, "zh-CN", SettingsTab::General);
        let mut out_gen = FrameLayoutOutput::default();
        gfx.render_offscreen_rgba(SETTINGS_WIN_DIP_W as u32, 1000, 1.0, |c| {
            render_settings_window(
                c,
                &gen_model,
                &mut out_gen,
                SETTINGS_WIN_DIP_W,
                1000.0,
                None,
            );
        })
        .expect("render general tab");

        for expected in [
            SettingPatch::DoubleClickAction("Disabled".to_string()),
            SettingPatch::DoubleClickAction("SingleClickPaste".to_string()),
            SettingPatch::DoubleClickAction("DoubleClickPaste".to_string()),
            SettingPatch::DoubleClickAction("SingleClickCopy".to_string()),
            SettingPatch::DoubleClickAction("DoubleClickCopy".to_string()),
            SettingPatch::CopyThenHide(true),
            SettingPatch::ClearFiltersOnOpen(true),
            SettingPatch::ScrollToTopOnOpen(true),
        ] {
            assert!(
                out_gen
                    .hit_zones
                    .iter()
                    .any(|z| z.command == UiCommand::UpdateSetting(expected.clone())),
                "missing setting patch {expected:?} in General"
            );
        }
    }
}
