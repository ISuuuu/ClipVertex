//! OLE drag & drop data object.
//!
//! Audit items addressed here:
//! - **M-04** every `GlobalAlloc` is owned by [`HGlobalGuard`] until the
//!   `STGMEDIUM` takes over;
//! - **M-07** `GetCanonicalFormatEtc` copies the input structure and
//!   `EnumFormatEtc` returns a real `IEnumFORMATETC` via
//!   `SHCreateStdEnumFmtEtc`, so Explorer / Chromium / Office accept the drop.

use std::mem::{size_of, ManuallyDrop};
use std::ptr;

use windows::core::{implement, HRESULT};
use windows::Win32::Foundation::{
    BOOL, DATA_S_SAMEFORMATETC, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS,
    DV_E_FORMATETC, E_INVALIDARG, E_NOTIMPL, S_OK,
};
use windows::Win32::System::Com::{
    IAdviseSink, IDataObject, IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, DATADIR_GET,
    DVASPECT_CONTENT, FORMATETC, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows::Win32::System::Ole::{
    DoDragDrop, IDropSource, IDropSource_Impl, CF_HDROP, CF_UNICODETEXT, DROPEFFECT,
    DROPEFFECT_COPY,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::{SHCreateStdEnumFmtEtc, DROPFILES};

use crate::com::{hglobal_from_bytes_raw, OleGuard};

fn format_etc(cf_format: u16) -> FORMATETC {
    FORMATETC {
        cfFormat: cf_format,
        ptd: ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

#[implement(IDataObject)]
struct ClipVertexDragData {
    text_utf16: Option<Vec<u16>>,
    file_paths_utf16: Option<Vec<u16>>,
}

impl IDataObject_Impl for ClipVertexDragData_Impl {
    fn GetData(&self, pformatetcin: *const FORMATETC) -> windows::core::Result<STGMEDIUM> {
        if pformatetcin.is_null() {
            return Err(E_INVALIDARG.into());
        }
        let format = unsafe { &*pformatetcin };
        if (format.tymed & TYMED_HGLOBAL.0 as u32) == 0 {
            return Err(DV_E_FORMATETC.into());
        }

        let bytes: Option<Vec<u8>> = if format.cfFormat == CF_UNICODETEXT.0 {
            self.text_utf16.as_ref().map(|utf16| {
                let mut bytes = Vec::with_capacity(utf16.len() * 2);
                for unit in utf16 {
                    bytes.extend_from_slice(&unit.to_le_bytes());
                }
                bytes
            })
        } else if format.cfFormat == CF_HDROP.0 {
            self.file_paths_utf16.as_ref().map(|wide| {
                let mut bytes = vec![0u8; size_of::<DROPFILES>()];
                let dropfiles = DROPFILES {
                    pFiles: size_of::<DROPFILES>() as u32,
                    pt: Default::default(),
                    fNC: BOOL(0),
                    fWide: BOOL(1),
                };
                let header = unsafe {
                    std::slice::from_raw_parts(
                        (&dropfiles as *const DROPFILES).cast::<u8>(),
                        size_of::<DROPFILES>(),
                    )
                };
                bytes.copy_from_slice(header);
                for unit in wide {
                    bytes.extend_from_slice(&unit.to_le_bytes());
                }
                bytes
            })
        } else {
            None
        };

        let bytes = bytes.ok_or(DV_E_FORMATETC)?;
        let handle = hglobal_from_bytes_raw(&bytes).ok_or(E_INVALIDARG)?;
        // Ownership moves to the caller through STGMEDIUM; `hGlobal` is freed
        // by OLE with ReleaseStgMedium.
        Ok(STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 { hGlobal: handle },
            pUnkForRelease: ManuallyDrop::new(None),
        })
    }

    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn QueryGetData(&self, pformatetc: *const FORMATETC) -> HRESULT {
        if pformatetc.is_null() {
            return E_INVALIDARG;
        }
        let format = unsafe { &*pformatetc };
        if (format.tymed & TYMED_HGLOBAL.0 as u32) == 0 {
            return DV_E_FORMATETC;
        }
        let available = if format.cfFormat == CF_UNICODETEXT.0 {
            self.text_utf16.is_some()
        } else if format.cfFormat == CF_HDROP.0 {
            self.file_paths_utf16.is_some()
        } else {
            false
        };
        if available {
            S_OK
        } else {
            DV_E_FORMATETC
        }
    }

    fn GetCanonicalFormatEtc(
        &self,
        pformatectin: *const FORMATETC,
        pformatetcout: *mut FORMATETC,
    ) -> HRESULT {
        if pformatectin.is_null() {
            return E_INVALIDARG;
        }
        unsafe {
            if !pformatetcout.is_null() {
                // Must be a real copy of the request, with no DVTARGETDEVICE.
                let mut canonical = *pformatectin;
                canonical.ptd = ptr::null_mut();
                *pformatetcout = canonical;
            }
        }
        DATA_S_SAMEFORMATETC
    }

    fn SetData(
        &self,
        _: *const FORMATETC,
        _: *const STGMEDIUM,
        _: BOOL,
    ) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn EnumFormatEtc(&self, dwdirection: u32) -> windows::core::Result<IEnumFORMATETC> {
        if dwdirection != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        let mut formats = Vec::with_capacity(2);
        if self.text_utf16.is_some() {
            formats.push(format_etc(CF_UNICODETEXT.0));
        }
        if self.file_paths_utf16.is_some() {
            formats.push(format_etc(CF_HDROP.0));
        }
        if formats.is_empty() {
            return Err(E_NOTIMPL.into());
        }
        unsafe { SHCreateStdEnumFmtEtc(&formats) }
    }

    fn DAdvise(
        &self,
        _: *const FORMATETC,
        _: u32,
        _: Option<&IAdviseSink>,
    ) -> windows::core::Result<u32> {
        Err(E_NOTIMPL.into())
    }

    fn DUnadvise(&self, _: u32) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn EnumDAdvise(&self) -> windows::core::Result<IEnumSTATDATA> {
        Err(E_NOTIMPL.into())
    }
}

#[implement(IDropSource)]
struct ClipVertexDropSource;

impl IDropSource_Impl for ClipVertexDropSource_Impl {
    fn QueryContinueDrag(&self, escape_pressed: BOOL, key_state: MODIFIERKEYS_FLAGS) -> HRESULT {
        if escape_pressed.as_bool() {
            DRAGDROP_S_CANCEL
        } else if (key_state.0 & 1) == 0 {
            // MK_LBUTTON released -> drop.
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }

    fn GiveFeedback(&self, _: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// Builds the `IDataObject` used for dragging text and/or files out of ClipVertex.
pub fn build_data_object(text: Option<&str>, file_paths: Option<&[String]>) -> IDataObject {
    let text_utf16 = text.map(|value| value.encode_utf16().chain(Some(0)).collect());
    let file_paths_utf16 = file_paths.and_then(|paths| {
        if paths.is_empty() {
            return None;
        }
        let mut buffer = Vec::new();
        for path in paths {
            buffer.extend(path.encode_utf16());
            buffer.push(0);
        }
        buffer.push(0);
        Some(buffer)
    });
    ClipVertexDragData {
        text_utf16,
        file_paths_utf16,
    }
    .into()
}

/// Runs `DoDragDrop` for the given payload; `true` when the drop completed.
pub fn start_ole_drag(text: Option<&str>, file_paths: Option<&[String]>) -> bool {
    let data = build_data_object(text, file_paths);
    let source: IDropSource = ClipVertexDropSource.into();
    let mut effect = DROPEFFECT(0);
    let _ole = OleGuard::new();
    unsafe {
        let result = DoDragDrop(&data, &source, DROPEFFECT_COPY, &mut effect);
        result == DRAGDROP_S_DROP
    }
}

/// Verifies that the data object advertises the expected formats and returns a
/// canonical format description (used by unit tests).
pub fn verify_data_object_roundtrip(text: &str, file_path: &str) -> bool {
    let files = [file_path.to_string()];
    let object = build_data_object(Some(text), Some(&files));

    let text_format = format_etc(CF_UNICODETEXT.0);
    let file_format = format_etc(CF_HDROP.0);
    let query_ok = unsafe {
        object.QueryGetData(&text_format) == S_OK && object.QueryGetData(&file_format) == S_OK
    };

    let mut canonical = FORMATETC::default();
    let canonical_result = unsafe { object.GetCanonicalFormatEtc(&text_format, &mut canonical) };
    let canonical_ok = canonical_result == DATA_S_SAMEFORMATETC && canonical.ptd.is_null();

    let enum_ok = match unsafe { object.EnumFormatEtc(DATADIR_GET.0 as u32) } {
        Ok(enumerator) => {
            let mut buffer = [FORMATETC::default(); 4];
            let mut fetched = 0u32;
            let next = unsafe { enumerator.Next(&mut buffer, Some(&mut fetched)) };
            next.is_ok() && fetched == 2
        }
        Err(_) => false,
    };

    query_ok && canonical_ok && enum_ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_object_advertises_text_and_files() {
        assert!(verify_data_object_roundtrip(
            "ClipVertex OLE test",
            r"C:\test.png"
        ));
    }

    #[test]
    fn data_object_with_only_text_has_single_format() {
        let object = build_data_object(Some("hello"), None);
        let text_format = format_etc(CF_UNICODETEXT.0);
        let file_format = format_etc(CF_HDROP.0);
        assert_eq!(unsafe { object.QueryGetData(&text_format) }, S_OK);
        assert_eq!(unsafe { object.QueryGetData(&file_format) }, DV_E_FORMATETC);
    }

    #[test]
    fn canonical_format_copies_the_request() {
        let object = build_data_object(Some("hello"), None);
        let request = format_etc(CF_UNICODETEXT.0);
        let mut output = FORMATETC::default();
        let result = unsafe { object.GetCanonicalFormatEtc(&request, &mut output) };
        assert_eq!(result, DATA_S_SAMEFORMATETC);
        assert_eq!(output.cfFormat, request.cfFormat);
        assert_eq!(output.dwAspect, request.dwAspect);
        assert_eq!(output.lindex, request.lindex);
        assert_eq!(output.tymed, request.tymed);
        assert!(output.ptd.is_null());
    }

    #[test]
    fn enum_format_etc_rejects_setdata_direction() {
        let object = build_data_object(Some("hello"), None);
        assert!(unsafe { object.EnumFormatEtc(2) }.is_err());
    }

    #[test]
    fn get_data_rejects_missing_format() {
        let object = build_data_object(None, None);
        let request = format_etc(CF_UNICODETEXT.0);
        assert!(unsafe { object.GetData(&request) }.is_err());
    }
}
