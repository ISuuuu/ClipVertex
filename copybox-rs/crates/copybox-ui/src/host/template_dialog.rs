//! Template input dialog (Wave 2-C). Stub only.

use copybox_core::macros::TemplateInputPrompt;
use copybox_core::models::ThemeKind;

use crate::host::types::TemplateDialogResult;

/// Shows the modal input dialog for `{{input:Field=Default}}` prompts.
pub fn show_template_dialog(
    _prompts: &[TemplateInputPrompt],
    _theme: ThemeKind,
    _lang: &str,
) -> TemplateDialogResult {
    TemplateDialogResult::cancelled()
}
