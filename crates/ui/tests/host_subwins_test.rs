//! Contract tests for the Wave 2-C sub-windows and menus.
//!
//! These tests never depend on real desktop interaction: they exercise the
//! public state machines, the cancel/confirm semantics and the path guard.
//! Any native window that could be created is destroyed before the test ends.

use std::path::{Path, PathBuf};

use domain::models::ThemeKind;
use domain::theme::Rgba;
use ui::contracts::RectF;
use ui::gfx::GfxContext;
use ui::host::context_menu::show_tag_assign_menu_for_card;
use ui::host::pin_window::PinWindowManager;
use ui::host::preview_window::{compute_placement_in_work, PreviewWindow};
use ui::host::state::card_view_item;
use ui::host::template_dialog::{
    dialog_dip_size, next_focus_index, show_template_dialog, visible_field_count,
    MAX_VISIBLE_FIELDS,
};
use ui::host::types::{safe_image_path, TemplateDialogResult};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, IsWindow};

fn temp_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(name)
}

struct ComGuard(bool);

impl ComGuard {
    fn init() -> Self {
        let ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
        Self(ok)
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[test]
fn pin_manager_starts_empty_and_destroy_all_is_safe() {
    let mut manager = PinWindowManager::new();
    assert!(manager.active().is_empty());

    // Destroying nothing must be a no-op, and repeating it must stay safe.
    manager.destroy_all();
    assert!(manager.active().is_empty());
    manager.destroy_all();
    assert!(manager.active().is_empty());
}

#[test]
fn pin_manager_ignores_missing_image() {
    let mut manager = PinWindowManager::new();
    let missing = temp_path("clipvertex_w2c_missing_image.png");
    let _ = std::fs::remove_file(&missing);
    assert!(!missing.exists());

    assert!(manager.spawn_image(&missing).is_none());
    assert!(manager.active().is_empty());
    manager.destroy_all();
}

#[test]
fn pin_manager_ignores_non_image_file_and_leaves_no_window() {
    let mut manager = PinWindowManager::new();
    let not_image = temp_path("clipvertex_w2c_not_an_image.txt");
    std::fs::write(&not_image, b"not an image").expect("write temp fixture");

    // The window creation path must either fail or clean up after itself.
    assert!(manager.spawn_image(&not_image).is_none());
    assert!(manager.active().is_empty());
    manager.destroy_all();

    let _ = std::fs::remove_file(&not_image);
}

#[test]
fn preview_window_reports_hidden_state_before_show() {
    let mut preview = PreviewWindow::new();
    assert!(!preview.is_visible());
    assert_eq!(preview.shown_card_id(), None);

    // Hiding and destroying an unused popup must be safe and idempotent.
    preview.hide();
    assert!(!preview.is_visible());
    preview.destroy();
    preview.destroy();
    assert!(!preview.is_visible());
    assert_eq!(preview.shown_card_id(), None);
}

#[test]
fn template_dialog_cancelled_result_is_unconfirmed_and_empty() {
    let cancelled = TemplateDialogResult::cancelled();
    assert!(!cancelled.confirmed);
    assert!(cancelled.values.is_empty());

    let default = TemplateDialogResult::default();
    assert!(!default.confirmed);
    assert!(default.values.is_empty());
}

#[test]
fn template_dialog_without_prompts_confirms_an_empty_result() {
    // No prompts means nothing to ask: the reference accepted immediately and
    // must not create a window.
    let result = show_template_dialog(&[], ThemeKind::Dark, "zh-CN");
    assert!(result.confirmed);
    assert!(result.values.is_empty());
}

#[test]
fn tag_assign_menu_for_card_without_hwnd_returns_none() {
    // With a null HWND TrackPopupMenuEx immediately returns 0 without blocking.
    let card = card_view_item(&domain::models::ClipboardItem::default());
    assert_eq!(
        show_tag_assign_menu_for_card(HWND::default(), "zh-CN", &card, &[]),
        None
    );
}

#[test]
fn safe_image_path_accepts_plain_names_and_rejects_escapes() {
    let root = Path::new("C:/clipvertex/images");
    assert_eq!(
        safe_image_path(root, " 2024-05-01.png "),
        Some(root.join("2024-05-01.png"))
    );

    for rejected in [
        "",
        "   ",
        "..",
        "../escape.png",
        "nested/escape.png",
        "nested\\escape.png",
        "C:/Windows/system32/escape.png",
    ] {
        assert!(
            safe_image_path(root, rejected).is_none(),
            "path {rejected:?} must be rejected"
        );
    }
}

#[test]
fn preview_placement_computes_owner_right_from_left_plus_width() {
    let primary = RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };
    let card_left_half = RectF::new(40.0, 120.0, 260.0, 80.0);
    let card_right_half = RectF::new(420.0, 120.0, 260.0, 80.0);

    // Primary monitor, left-docked sidebar: owner_right = 0 + 360 = 360 -> 368.
    assert_eq!(
        compute_placement_in_work(
            primary,
            (0, 0, 360, 1040),
            card_left_half,
            true,
            false,
            (320, 200),
            1.0,
        ),
        (368, 115)
    );

    // Primary monitor, right-docked sidebar: places to the left of owner_left=1560.
    assert_eq!(
        compute_placement_in_work(
            primary,
            (1560, 0, 360, 1040),
            card_left_half,
            false,
            false,
            (320, 200),
            1.0,
        ),
        (1232, 115)
    );

    // Secondary monitor on the right: owner_right = 1920 + 360 = 2280 (NOT 360!).
    let right_mon = RECT {
        left: 1920,
        top: 0,
        right: 3840,
        bottom: 1040,
    };
    assert_eq!(
        compute_placement_in_work(
            right_mon,
            (1920, 0, 360, 1040),
            card_left_half,
            true,
            false,
            (320, 200),
            1.0,
        ),
        (2288, 115)
    );

    // Negative monitor on the left, centered mode preferring right side:
    // owner_right = -1390 + 860 = -530 -> -522.
    let left_mon = RECT {
        left: -1920,
        top: 0,
        right: 0,
        bottom: 1080,
    };
    assert_eq!(
        compute_placement_in_work(
            left_mon,
            (-1390, 200, 860, 580),
            card_right_half,
            false,
            true,
            (340, 220),
            1.0,
        ),
        (-522, 315)
    );

    // Primary monitor, centered mode preferring left side: place_left = 530 - 340 - 8 = 182.
    assert_eq!(
        compute_placement_in_work(
            primary,
            (530, 230, 860, 580),
            card_left_half,
            false,
            true,
            (340, 220),
            1.0,
        ),
        (182, 345)
    );
}

#[test]
fn preview_placement_clamps_to_work_area_and_scales_with_dpi() {
    let work = RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };

    // Vertical top clamp: card_y=0, shadow=5 -> -5 clamped to work.top + margin (= 8).
    assert_eq!(
        compute_placement_in_work(
            work,
            (0, 0, 360, 1040),
            RectF::new(10.0, 0.0, 200.0, 80.0),
            true,
            false,
            (300, 200),
            1.0,
        ),
        (368, 8)
    );

    // Vertical bottom clamp: max_y = 1040 - 240 - 8 = 792.
    assert_eq!(
        compute_placement_in_work(
            work,
            (0, 0, 360, 1040),
            RectF::new(10.0, 1020.0, 200.0, 80.0),
            true,
            false,
            (300, 240),
            1.0,
        ),
        (368, 792)
    );

    // Horizontal clamp when left-docked window pushes popup past work.right - margin.
    assert_eq!(
        compute_placement_in_work(
            work,
            (1650, 0, 270, 1040),
            RectF::new(10.0, 100.0, 200.0, 80.0),
            true,
            false,
            (320, 200),
            1.0,
        ),
        (1592, 95)
    );

    // Centered prefer-right overflows right edge -> flips to place_left = 1050 - 320 - 8 = 722.
    assert_eq!(
        compute_placement_in_work(
            work,
            (1050, 100, 860, 580),
            RectF::new(420.0, 100.0, 260.0, 80.0),
            false,
            true,
            (320, 200),
            1.0,
        ),
        (722, 195)
    );

    // 1.5x DPI: gap=12, shadow_pad=8 -> x = 360 + 12 = 372, y = 0 + 150 - 8 = 142.
    assert_eq!(
        compute_placement_in_work(
            work,
            (0, 0, 360, 1040),
            RectF::new(10.0, 100.0, 200.0, 80.0),
            true,
            false,
            (450, 300),
            1.5,
        ),
        (372, 142)
    );
}

#[test]
fn template_dialog_caps_visible_fields_and_focus_at_max_visible_fields() {
    assert_eq!(MAX_VISIBLE_FIELDS, 7);

    assert_eq!(visible_field_count(0), 0);
    assert_eq!(visible_field_count(3), 3);
    assert_eq!(visible_field_count(7), 7);
    assert_eq!(visible_field_count(8), 7);
    assert_eq!(visible_field_count(25), 7);

    let (w6, h6) = dialog_dip_size(6);
    let (w7, h7) = dialog_dip_size(7);
    let (w8, h8) = dialog_dip_size(8);
    let (w20, h20) = dialog_dip_size(20);
    assert_eq!((w6, w7, w8, w20), (380.0, 380.0, 380.0, 380.0));
    assert!(h7 > h6);
    assert_eq!(h7, h8);
    assert_eq!(h7, h20);

    // Focus cycling stays strictly within 0..MAX_VISIBLE_FIELDS even with 10 prompts.
    assert_eq!(next_focus_index(0, 0, false), 0);
    assert_eq!(next_focus_index(5, 10, false), 6);
    assert_eq!(next_focus_index(6, 10, false), 0);
    assert_eq!(next_focus_index(0, 10, true), 6);
    assert_eq!(next_focus_index(9, 10, true), 5);
}

#[test]
fn pin_manager_spawns_and_destroys_real_1x1_png_window() {
    let _com = ComGuard::init();
    let png_path = temp_path(&format!(
        "clipvertex_w1c_pin_1x1_{}.png",
        std::process::id()
    ));
    let _file_guard = TempFileGuard(png_path.clone());

    let gfx = GfxContext::new().expect("GfxContext::new");
    gfx.render_offscreen_png(1, 1, 1.0, &png_path, |canvas| {
        canvas.clear(Rgba::new(0x3B, 0x82, 0xF6, 255));
    })
    .expect("render 1x1 png fixture");
    assert!(png_path.exists());

    let mut manager = PinWindowManager::new();
    let handle = manager
        .spawn_image(&png_path)
        .expect("spawn pin window from 1x1 png");
    assert!(unsafe { IsWindow(handle.hwnd).as_bool() });
    assert_eq!(manager.active(), &[handle]);

    // Closing the native window directly must be pruned by active().
    unsafe {
        let _ = DestroyWindow(handle.hwnd);
    }
    assert!(!unsafe { IsWindow(handle.hwnd).as_bool() });
    assert!(manager.active().is_empty());

    // Respawn and verify destroy_all() destroys live pin windows cleanly.
    let handle2 = manager
        .spawn_image(&png_path)
        .expect("respawn pin window from 1x1 png");
    assert!(unsafe { IsWindow(handle2.hwnd).as_bool() });
    assert_eq!(manager.active(), &[handle2]);

    manager.destroy_all();
    assert!(!unsafe { IsWindow(handle2.hwnd).as_bool() });
    assert!(manager.active().is_empty());
}
