//! Windows DPAPI (`CryptProtectData` / `CryptUnprotectData`) helpers for
//! encrypting per-user local secrets such as `LanPeerPin` before persistence.

use std::ffi::c_void;
use std::ptr;

use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};

const DPAPI_PREFIX: &str = "dpapi:";

struct LocalAllocBlob(CRYPT_INTEGER_BLOB);

impl Drop for LocalAllocBlob {
    fn drop(&mut self) {
        if !self.0.pbData.is_null() {
            unsafe {
                let _ = LocalFree(HLOCAL(self.0.pbData as *mut c_void));
            }
            self.0.pbData = ptr::null_mut();
        }
    }
}

/// Encrypts a plaintext secret using the current Windows user's DPAPI key.
///
/// Empty or whitespace-only inputs return `Some(String::new())`. Inputs that
/// already start with `"dpapi:"` are returned unchanged.
pub fn protect_secret(plain: &str) -> Option<String> {
    if plain.trim().is_empty() {
        return Some(String::new());
    }
    if plain.starts_with(DPAPI_PREFIX) {
        return Some(plain.to_string());
    }
    let mut bytes = plain.as_bytes().to_vec();
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(bytes.len()).ok()?,
        pbData: bytes.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    let ok = unsafe {
        CryptProtectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    }
    .is_ok();
    if !ok || output.pbData.is_null() {
        return None;
    }
    let guard = LocalAllocBlob(output);
    let cipher = unsafe { std::slice::from_raw_parts(guard.0.pbData, guard.0.cbData as usize) };
    Some(format!("{DPAPI_PREFIX}{}", hex::encode(cipher)))
}

/// Decrypts a DPAPI-protected secret produced by [`protect_secret`].
///
/// Legacy plaintext values without the `"dpapi:"` prefix are returned trimmed
/// for smooth migration; corrupted `"dpapi:"` payloads return `None`.
pub fn unprotect_secret(stored: &str) -> Option<String> {
    let trimmed = stored.trim();
    if trimmed.is_empty() {
        return Some(String::new());
    }
    let Some(hex_part) = trimmed.strip_prefix(DPAPI_PREFIX) else {
        // Legacy plaintext storage compatibility.
        return Some(trimmed.to_string());
    };
    let mut cipher = hex::decode(hex_part).ok()?;
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(cipher.len()).ok()?,
        pbData: cipher.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    let ok = unsafe {
        CryptUnprotectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    }
    .is_ok();
    if !ok || output.pbData.is_null() {
        return None;
    }
    let guard = LocalAllocBlob(output);
    let plain = unsafe { std::slice::from_raw_parts(guard.0.pbData, guard.0.cbData as usize) };
    String::from_utf8(plain.to_vec()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protect_and_unprotect_roundtrip() {
        let secret = "ClipVertex-Peer-99!中文";
        let protected = protect_secret(secret).expect("DPAPI protect");
        assert!(protected.starts_with(DPAPI_PREFIX));
        assert_ne!(protected, secret);
        assert!(!protected.contains(secret));

        let unprotected = unprotect_secret(&protected).expect("DPAPI unprotect");
        assert_eq!(unprotected, secret);
    }

    #[test]
    fn empty_and_idempotent_inputs() {
        assert_eq!(protect_secret(""), Some(String::new()));
        assert_eq!(protect_secret("   "), Some(String::new()));
        assert_eq!(unprotect_secret(""), Some(String::new()));
        assert_eq!(unprotect_secret("   "), Some(String::new()));

        let protected = protect_secret("PeerSecret123").expect("protect");
        assert_eq!(protect_secret(&protected), Some(protected));
    }

    #[test]
    fn legacy_plaintext_and_corrupt_dpapi_handling() {
        assert_eq!(
            unprotect_secret("  legacy-plain-pin  "),
            Some("legacy-plain-pin".to_string())
        );
        assert_eq!(unprotect_secret("dpapi:not-valid-hex"), None);
        assert_eq!(unprotect_secret("dpapi:deadbeef"), None);
        assert_eq!(unprotect_secret("dpapi:"), None);
    }
}
