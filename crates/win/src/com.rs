//! COM / OLE / Win32 resource RAII guards.
//!
//! Every module in `win` that touches COM, WIC, WASAPI or WinRT must go
//! through the guards in this file so that unbalanced
//! `CoUninitialize` / `OleUninitialize` / `GlobalFree` / `DestroyMenu` calls can
//! never happen (audit items M-04, M-06 and M-08).

use std::marker::PhantomData;
use std::mem::size_of;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HGLOBAL, HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED,
};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT,
};
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, PostMessageW, TrackPopupMenuEx, HMENU, MF_CHECKED,
    MF_POPUP, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD,
    WM_NULL,
};

/// `RPC_E_CHANGED_MODE`: the thread already lives in a different apartment.
const RPC_E_CHANGED_MODE: u32 = 0x8001_0106;

/// COM apartment model requested by a [`ComGuard`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Apartment {
    SingleThreaded,
    MultiThreaded,
}

impl Apartment {
    fn coinit(self) -> windows::Win32::System::Com::COINIT {
        match self {
            Apartment::SingleThreaded => COINIT_APARTMENTTHREADED,
            Apartment::MultiThreaded => COINIT_MULTITHREADED,
        }
    }
}

/// Balanced COM initialisation guard.
///
/// `CoUninitialize` is only called when this guard actually initialised the
/// apartment (`S_OK` / `S_FALSE`). On `RPC_E_CHANGED_MODE` the thread was
/// already initialised by somebody else with a different model, so tearing the
/// apartment down here would corrupt the host (audit item M-06).
pub struct ComGuard {
    should_uninitialize: bool,
    apartment: Apartment,
    _not_send_sync: PhantomData<*const ()>,
}

impl ComGuard {
    /// Initialises the requested apartment, tolerating `RPC_E_CHANGED_MODE`.
    pub fn new(apartment: Apartment) -> Self {
        let hr = unsafe { CoInitializeEx(None, apartment.coinit()) };
        let raw = hr.0 as u32;
        // `is_ok()` covers S_OK and S_FALSE; S_FALSE still requires a matching
        // CoUninitialize for the successful call.
        let should_uninitialize = hr.is_ok() && raw != RPC_E_CHANGED_MODE;
        Self {
            should_uninitialize,
            apartment,
            _not_send_sync: PhantomData,
        }
    }

    pub fn sta() -> Self {
        Self::new(Apartment::SingleThreaded)
    }

    pub fn mta() -> Self {
        Self::new(Apartment::MultiThreaded)
    }

    /// `true` when this guard owns a matching `CoUninitialize` on drop.
    pub fn is_initialized(&self) -> bool {
        self.should_uninitialize
    }

    pub fn apartment(&self) -> Apartment {
        self.apartment
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninitialize {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// Runs `work` on an MTA thread.
///
/// If the calling thread can be (re-)initialised as MTA the closure runs inline;
/// otherwise (typically a UI STA thread) a short-lived worker is used so a
/// WinRT `IAsyncOperation::get` can never deadlock waiting on a blocked STA
/// message pump. No global lock is held across the join (audit R-09).
pub fn run_in_mta<T, F>(work: F) -> Option<T>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let guard = ComGuard::mta();
    if guard.is_initialized() {
        return Some(work());
    }
    drop(guard);
    std::thread::spawn(move || {
        let _com = ComGuard::mta();
        work()
    })
    .join()
    .ok()
}

/// Balanced OLE initialisation guard (needed by `DoDragDrop` and the shell
/// dialogs). Mirrors [`ComGuard`] semantics for `OleInitialize`.
pub struct OleGuard {
    should_uninitialize: bool,
    _not_send_sync: PhantomData<*const ()>,
}

impl OleGuard {
    pub fn new() -> Self {
        // `OleInitialize` is wrapped as a `Result`: `RPC_E_CHANGED_MODE`
        // arrives as `Err`, and `S_FALSE` as `Ok`, which is exactly the
        // ownership rule we need.
        let result = unsafe { OleInitialize(None) };
        Self {
            should_uninitialize: result.is_ok(),
            _not_send_sync: PhantomData,
        }
    }

    pub fn is_initialized(&self) -> bool {
        self.should_uninitialize
    }
}

impl Default for OleGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for OleGuard {
    fn drop(&mut self) {
        if self.should_uninitialize {
            unsafe {
                OleUninitialize();
            }
        }
    }
}

struct UnlockGuard(HGLOBAL);

impl Drop for UnlockGuard {
    fn drop(&mut self) {
        let _ = unsafe { GlobalUnlock(self.0) };
    }
}

/// RAII wrapper around a `HGLOBAL` allocation.
///
/// The buffer is released on drop unless ownership was explicitly transferred
/// with [`HGlobalGuard::into_raw`] (for example after a successful
/// `SetClipboardData` or when filling a `STGMEDIUM`).
pub struct HGlobalGuard {
    handle: Option<HGLOBAL>,
    len: usize,
}

impl HGlobalGuard {
    /// Allocates a zero-initialised movable global block.
    pub fn alloc(len: usize) -> Option<Self> {
        if len == 0 {
            return None;
        }
        let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, len) }.ok()?;
        Some(Self {
            handle: Some(handle),
            len,
        })
    }

    /// Allocates a global block and copies `bytes` into it.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let mut guard = Self::alloc(bytes.len())?;
        guard.with_locked_bytes(|dst| dst.copy_from_slice(bytes))?;
        Some(guard)
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn as_raw(&self) -> HGLOBAL {
        self.handle.unwrap_or_default()
    }

    /// Relinquishes ownership, e.g. after `SetClipboardData` succeeded.
    pub fn into_raw(mut self) -> HGLOBAL {
        self.handle.take().unwrap_or_default()
    }

    /// Locks the block for the duration of `f` and always unlocks afterwards.
    pub fn with_locked_bytes<T>(&mut self, f: impl FnOnce(&mut [u8]) -> T) -> Option<T> {
        let handle = self.handle?;
        let ptr = unsafe { GlobalLock(handle) } as *mut u8;
        if ptr.is_null() {
            return None;
        }
        let _unlock = UnlockGuard(handle);
        // SAFETY: `len` is the size passed to `GlobalAlloc`, `&mut self`
        // prevents overlapping mutable borrows, and `_unlock` guarantees
        // `GlobalUnlock` runs even if `f` panics.
        let slice = unsafe { std::slice::from_raw_parts_mut(ptr, self.len) };
        Some(f(slice))
    }

    /// Size reported by the allocator (useful when the block was adopted).
    pub fn allocated_size(&self) -> usize {
        match self.handle {
            Some(handle) => unsafe { GlobalSize(handle) },
            None => 0,
        }
    }
}

impl Drop for HGlobalGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = unsafe { windows::Win32::Foundation::GlobalFree(handle) };
        }
    }
}

/// Allocates a global block for a `STGMEDIUM` and copies `bytes` into it.
///
/// Returns the raw handle; the receiver (OLE) becomes the owner. `None` means
/// the allocation failed and nothing leaked.
pub fn hglobal_from_bytes_raw(bytes: &[u8]) -> Option<HGLOBAL> {
    HGlobalGuard::from_bytes(bytes).map(HGlobalGuard::into_raw)
}

/// RAII wrapper around a popup menu (`HMENU`).
///
/// Sub-menus appended with [`OwnedMenu::append_submenu`] are owned by the
/// parent from that point on, and every [`OwnedMenu::track`] call posts
/// `WM_NULL` afterwards to release the menu-mode mouse capture (audit M-08).
pub struct OwnedMenu {
    menu: Option<HMENU>,
}

impl OwnedMenu {
    pub fn new() -> Option<Self> {
        let menu = unsafe { CreatePopupMenu() }.ok()?;
        Some(Self { menu: Some(menu) })
    }

    pub fn as_raw(&self) -> HMENU {
        self.menu.unwrap_or_default()
    }

    /// Relinquishes ownership (used when attaching the menu to a parent).
    pub fn into_raw(mut self) -> HMENU {
        self.menu.take().unwrap_or_default()
    }

    /// Appends a plain command item; `checked` adds a check mark.
    pub fn append_item(&self, id: u32, label: &str, checked: Option<bool>) -> bool {
        let Some(menu) = self.menu else {
            return false;
        };
        let wide: Vec<u16> = label.encode_utf16().chain(Some(0)).collect();
        let mut flags = MF_STRING;
        if let Some(state) = checked {
            flags |= if state { MF_CHECKED } else { MF_UNCHECKED };
        }
        let result = unsafe { AppendMenuW(menu, flags, id as usize, PCWSTR(wide.as_ptr())) };
        result.is_ok()
    }

    pub fn append_separator(&self) -> bool {
        let Some(menu) = self.menu else {
            return false;
        };
        unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, None) }.is_ok()
    }

    /// Attaches `submenu` (ownership transferred on success) as a nested popup.
    pub fn append_submenu(&self, submenu: OwnedMenu, label: &str) -> bool {
        let Some(menu) = self.menu else {
            return false;
        };
        let raw = submenu.as_raw();
        if raw.0.is_null() {
            return false;
        }
        let wide: Vec<u16> = label.encode_utf16().chain(Some(0)).collect();
        let result = unsafe { AppendMenuW(menu, MF_POPUP, raw.0 as usize, PCWSTR(wide.as_ptr())) };
        if result.is_ok() {
            let _ = submenu.into_raw();
            true
        } else {
            false
        }
    }

    /// Runs `TrackPopupMenuEx` at the cursor and always releases menu capture.
    pub fn track(&self, owner: HWND, x: i32, y: i32) -> u32 {
        let Some(menu) = self.menu else {
            return 0;
        };
        let command = unsafe {
            TrackPopupMenuEx(
                menu,
                (TPM_RETURNCMD | TPM_LEFTALIGN | TPM_BOTTOMALIGN).0,
                x,
                y,
                owner,
                None,
            )
        };
        // Required: without WM_NULL the tray/context menu can stay sticky.
        unsafe {
            let _ = PostMessageW(owner, WM_NULL, WPARAM(0), LPARAM(0));
        }
        command.0 as u32
    }
}

impl Drop for OwnedMenu {
    fn drop(&mut self) {
        if let Some(menu) = self.menu.take() {
            let _ = unsafe { DestroyMenu(menu) };
        }
    }
}

/// Convenience for `ptr::null` typed access in callers without importing it.
const _: () = {
    // Compile-time sanity check that the header size we rely on is stable.
    assert!(size_of::<windows::Win32::Graphics::Gdi::BITMAPINFOHEADER>() == 40);
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn com_guard_nesting_is_balanced() {
        // Two nested STA guards on the same thread: both may initialise, and
        // both must release exactly their own reference on drop.
        let outer = ComGuard::sta();
        assert!(outer.is_initialized(), "first STA init must succeed");
        let inner = ComGuard::sta();
        assert!(
            inner.is_initialized(),
            "second STA init on the same thread is S_FALSE, still balanced"
        );
        drop(inner);
        drop(outer);
    }

    #[test]
    fn com_guard_tolerates_mode_switch() {
        // STA first, then MTA: the MTA guard reports RPC_E_CHANGED_MODE and must
        // not uninitialise the already-initialised apartment.
        let sta = ComGuard::sta();
        let mta = ComGuard::mta();
        assert!(sta.is_initialized());
        assert!(
            !mta.is_initialized(),
            "mode switch must not claim ownership of CoUninitialize"
        );
        drop(mta);
        drop(sta);
    }

    #[test]
    fn hglobal_guard_roundtrip_and_free() {
        let mut guard = HGlobalGuard::from_bytes(b"clipvertex").expect("alloc");
        assert_eq!(guard.len(), 10);
        let copy = guard
            .with_locked_bytes(|bytes| bytes.to_vec())
            .expect("lock");
        assert_eq!(copy, b"clipvertex");
        assert!(guard.allocated_size() >= 10);
    }

    #[test]
    fn hglobal_guard_rejects_empty_allocation() {
        assert!(HGlobalGuard::alloc(0).is_none());
    }

    #[test]
    fn owned_menu_builds_and_destroys() {
        let menu = OwnedMenu::new().expect("popup menu");
        assert!(menu.append_item(1, "打开", None));
        assert!(menu.append_item(2, "暂停", Some(true)));
        assert!(menu.append_separator());
        let sub = OwnedMenu::new().expect("submenu");
        assert!(menu.append_submenu(sub, "更多"));
        // No interactive desktop: only verify the tree can be destroyed.
        drop(menu);
    }
}
