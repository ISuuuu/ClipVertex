//! `IFileOpenDialog` / `IFileSaveDialog` wrappers.
//!
//! Every dialog uses the modern shell picker (never the legacy `GetOpenFileName`)
//! and releases its COM objects through the `windows` crate, so no dialog handle
//! survives a cancelled selection.

use std::path::PathBuf;

use windows::core::PCWSTR;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FileOpenDialog, FileSaveDialog, IFileDialog, IFileOpenDialog, IShellItem, FOS_ALLOWMULTISELECT,
    FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST,
    FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
};

use crate::com::OleGuard;

/// One `"Description|*.ext"` filter pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDialogFilter {
    pub name: String,
    pub pattern: String,
}

impl FileDialogFilter {
    pub fn new(name: impl Into<String>, pattern: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            pattern: pattern.into(),
        }
    }
}

/// Options for [`pick_open_file`] / [`pick_open_files`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpenFileDialogOptions {
    pub title: String,
    pub filters: Vec<FileDialogFilter>,
    /// Show a folder picker instead of a file picker.
    pub pick_folders: bool,
}

/// Converts filters into NUL-terminated UTF-16 pairs that live as long as the
/// returned struct.
struct WideFilters {
    _names: Vec<Vec<u16>>,
    _patterns: Vec<Vec<u16>>,
    spec: Vec<COMDLG_FILTERSPEC>,
}

impl WideFilters {
    fn build(filters: &[FileDialogFilter]) -> Self {
        let mut names = Vec::with_capacity(filters.len());
        let mut patterns = Vec::with_capacity(filters.len());
        let mut spec = Vec::with_capacity(filters.len());
        for filter in filters {
            let name: Vec<u16> = filter.name.encode_utf16().chain(Some(0)).collect();
            let pattern: Vec<u16> = filter.pattern.encode_utf16().chain(Some(0)).collect();
            names.push(name);
            patterns.push(pattern);
        }
        for (name, pattern) in names.iter().zip(patterns.iter()) {
            spec.push(COMDLG_FILTERSPEC {
                pszName: PCWSTR(name.as_ptr()),
                pszSpec: PCWSTR(pattern.as_ptr()),
            });
        }
        Self {
            _names: names,
            _patterns: patterns,
            spec,
        }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

fn shell_item_path(item: &IShellItem) -> Option<PathBuf> {
    unsafe {
        let raw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = raw.to_string().ok().map(PathBuf::from);
        windows::Win32::System::Com::CoTaskMemFree(Some(raw.0 as *const core::ffi::c_void));
        path
    }
}

fn show_dialog(dialog: &IFileDialog, owner: HWND) -> bool {
    unsafe { dialog.Show(owner).is_ok() }
}

fn configure(
    dialog: &IFileDialog,
    title: &str,
    filters: &WideFilters,
    extra_flags: windows::Win32::UI::Shell::FILEOPENDIALOGOPTIONS,
) {
    unsafe {
        if !title.is_empty() {
            let title_wide = wide(title);
            let _ = dialog.SetTitle(PCWSTR(title_wide.as_ptr()));
        }
        if !filters.spec.is_empty() {
            let _ = dialog.SetFileTypes(&filters.spec);
        }
        let mut options = dialog
            .GetOptions()
            .unwrap_or(FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST);
        options |= FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | extra_flags;
        let _ = dialog.SetOptions(options);
    }
}

fn create_open_dialog() -> Option<IFileOpenDialog> {
    unsafe {
        CoCreateInstance::<_, IFileOpenDialog>(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()
    }
}

fn create_save_dialog() -> Option<IFileDialog> {
    unsafe { CoCreateInstance::<_, IFileDialog>(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).ok() }
}

/// Shows a file/folder picker; `None` when the user cancels.
pub fn pick_open_file(owner: HWND, options: &OpenFileDialogOptions) -> Option<PathBuf> {
    let _ole = OleGuard::new();
    let dialog = create_open_dialog()?;
    let base: &IFileDialog = &dialog;
    let filters = WideFilters::build(&options.filters);
    let extra = if options.pick_folders {
        FOS_PICKFOLDERS
    } else {
        FOS_FILEMUSTEXIST
    };
    configure(base, &options.title, &filters, extra);
    if !show_dialog(base, owner) {
        return None;
    }
    let item = unsafe { dialog.GetResult() }.ok()?;
    shell_item_path(&item)
}

/// Multi-select variant of [`pick_open_file`].
pub fn pick_open_files(owner: HWND, options: &OpenFileDialogOptions) -> Vec<PathBuf> {
    let _ole = OleGuard::new();
    let Some(dialog) = create_open_dialog() else {
        return Vec::new();
    };
    let base: &IFileDialog = &dialog;
    let filters = WideFilters::build(&options.filters);
    configure(base, &options.title, &filters, FOS_FILEMUSTEXIST);
    unsafe {
        if let Ok(mut options) = base.GetOptions() {
            options |= FOS_FILEMUSTEXIST | FOS_ALLOWMULTISELECT;
            let _ = base.SetOptions(options);
        }
    }
    if !show_dialog(base, owner) {
        return Vec::new();
    }

    let mut paths = Vec::new();
    if let Ok(items) = unsafe { dialog.GetResults() } {
        let count = unsafe { items.GetCount() }.unwrap_or(0);
        for index in 0..count {
            if let Ok(item) = unsafe { items.GetItemAt(index) } {
                if let Some(path) = shell_item_path(&item) {
                    paths.push(path);
                }
            }
        }
    }
    paths
}

/// Shows a save dialog; `None` when the user cancels.
pub fn pick_save_file(
    owner: HWND,
    options: &OpenFileDialogOptions,
    default_file_name: Option<&str>,
    default_extension: Option<&str>,
) -> Option<PathBuf> {
    let _ole = OleGuard::new();
    let dialog = create_save_dialog()?;
    let filters = WideFilters::build(&options.filters);
    configure(&dialog, &options.title, &filters, FOS_OVERWRITEPROMPT);
    unsafe {
        if let Some(name) = default_file_name {
            let name_wide = wide(name);
            let _ = dialog.SetFileName(PCWSTR(name_wide.as_ptr()));
        }
        if let Some(extension) = default_extension {
            let extension_wide = wide(extension);
            let _ = dialog.SetDefaultExtension(PCWSTR(extension_wide.as_ptr()));
        }
    }
    if !show_dialog(&dialog, owner) {
        return None;
    }
    let item = unsafe { dialog.GetResult() }.ok()?;
    shell_item_path(&item)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_build_produces_nul_terminated_pairs() {
        let filters = vec![
            FileDialogFilter::new("PNG 图片", "*.png"),
            FileDialogFilter::new("所有文件", "*.*"),
        ];
        let wide = WideFilters::build(&filters);
        assert_eq!(wide.spec.len(), 2);
        assert_eq!(wide._names.len(), 2);
        // Each backing buffer ends with a NUL terminator.
        assert_eq!(wide._names[0].last(), Some(&0));
        assert_eq!(wide._patterns[0].last(), Some(&0));
    }

    #[test]
    fn empty_options_are_valid() {
        let options = OpenFileDialogOptions::default();
        assert!(options.filters.is_empty());
        assert!(!options.pick_folders);
    }
}
