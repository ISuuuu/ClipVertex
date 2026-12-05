//! Contract tests for the Wave 2-C sub-windows and menus.
//!
//! These tests never depend on real desktop interaction: they exercise the
//! public state machines, the cancel/confirm semantics and the path guard.
//! Any native window that could be created is destroyed before the test ends.

use std::path::{Path, PathBuf};

use copybox_core::models::ThemeKind;
use copybox_ui::host::context_menu::show_tag_assign_menu;
use copybox_ui::host::pin_window::PinWindowManager;
use copybox_ui::host::preview_window::PreviewWindow;
use copybox_ui::host::template_dialog::show_template_dialog;
use copybox_ui::host::types::{safe_image_path, TemplateDialogResult};
use windows::Win32::Foundation::HWND;

fn temp_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(name)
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
    let missing = temp_path("copybox_w2c_missing_image.png");
    let _ = std::fs::remove_file(&missing);
    assert!(!missing.exists());

    assert!(manager.spawn_image(&missing).is_none());
    assert!(manager.active().is_empty());
    manager.destroy_all();
}

#[test]
fn pin_manager_ignores_non_image_file_and_leaves_no_window() {
    let mut manager = PinWindowManager::new();
    let not_image = temp_path("copybox_w2c_not_an_image.txt");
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
fn tag_assign_menu_without_tags_returns_none() {
    // Early-return path: no popup menu is created for an empty tag list.
    assert_eq!(show_tag_assign_menu(HWND::default(), "zh-CN", &[]), None);
}

#[test]
fn safe_image_path_accepts_plain_names_and_rejects_escapes() {
    let root = Path::new("C:/copybox/images");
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
