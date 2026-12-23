//! `.cvbak` V2 encrypted backup container and safe tar archive helpers.
//!
//! Container binary layout:
//! ```text
//! [6B "CVBAK2"][4B header_len (u32 LE)][header_len B UTF-8 JSON CvbakHeader][payload]
//! ```
//!
//! * When `encryption == "none"`, `payload` is the raw tar archive bytes.
//! * When `encryption == "password"`, `payload` is `AES-256-GCM` ciphertext
//!   with the 16-byte authentication tag appended.
//! * Key derivation uses `PBKDF2-HMAC-SHA256(password, salt, rounds, 32)`.
//! * AEAD Associated Data (AAD) binds `CVBAK2` concatenated with the exact
//!   header JSON bytes stored in the file, so tampering with the manifest,
//!   encryption mode, salt, nonce, or round count fails authentication.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use aes_gcm::aead::{AeadInPlace, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce, Tag};
use hmac::Hmac;
use pbkdf2::pbkdf2;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::error::{CoreError, CoreResult};

/// Container magic prefix (`CVBAK2`).
pub const CVBAK_MAGIC: &[u8; 6] = b"CVBAK2";
/// Current container and manifest format version.
pub const CVBAK_FORMAT_VERSION: u32 = 2;
/// Default PBKDF2-HMAC-SHA256 iteration count.
pub const DEFAULT_PBKDF2_ROUNDS: u32 = 210_000;
/// Minimum accepted PBKDF2 iteration count when parsing headers.
pub const MIN_PBKDF2_ROUNDS: u32 = 10_000;
/// Maximum accepted PBKDF2 iteration count when parsing headers (DoS guard).
pub const MAX_PBKDF2_ROUNDS: u32 = 1_000_000;
/// Maximum accepted JSON header length in bytes (1 MiB).
pub const MAX_CVBAK_HEADER_BYTES: usize = 1024 * 1024;
/// Maximum accepted `.cvbak` file size in bytes (2 GiB).
pub const MAX_CVBAK_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Maximum number of tar archive entries inspected or extracted.
pub const MAX_ARCHIVE_ENTRIES: usize = 50_000;
/// Maximum allowed single file size inside a `.cvbak` archive (1 GiB).
pub const MAX_ARCHIVE_SINGLE_FILE_BYTES: u64 = 1024 * 1024 * 1024;

const HEADER_LEN_FIELD_BYTES: usize = 4;
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;
const ENCRYPTION_NONE: &str = "none";
const ENCRYPTION_PASSWORD: &str = "password";
const MAX_SAFE_NAME_BYTES: usize = 255;
const MAX_ENTRY_PATH_BYTES: usize = 300;
const WINDOWS_TAR_EXE: &str = r"C:\Windows\System32\tar.exe";

const WHITELIST_TOP_FILES: &[&str] = &["manifest.json", "clipboard.db", "settings.json"];
const WHITELIST_TOP_DIRS: &[&str] = &["images", "app-icons", "file-icons", "sounds"];
const WHITELIST_TOP_ALL: &[&str] = &[
    "manifest.json",
    "clipboard.db",
    "settings.json",
    "images",
    "app-icons",
    "file-icons",
    "sounds",
];

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

static CVBAK_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Non-sensitive backup summary embedded in plaintext inside [`CvbakHeader`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FullBackupManifest {
    pub format_version: u32,
    pub app_version: String,
    pub exported_at: String,
    pub encryption: String,
    pub total_count: i64,
    pub text_count: i64,
    pub image_count: i64,
    pub file_count: i64,
    pub resource_bytes: u64,
}

/// Plaintext JSON header stored right after `CVBAK2` + `header_len`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CvbakHeader {
    pub format_version: u32,
    pub encryption: String,
    pub salt: String,
    pub nonce: String,
    pub pbkdf2_rounds: u32,
    pub manifest: FullBackupManifest,
}

/// Preview metadata returned by [`inspect_cvbak_file`] without decrypting payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FullBackupInfo {
    pub encrypted: bool,
    pub header: CvbakHeader,
}

fn resolve_windows_tar_exe() -> Option<PathBuf> {
    for var in ["SystemRoot", "WINDIR"] {
        if let Some(root) = std::env::var_os(var) {
            let candidate = PathBuf::from(root).join("System32").join("tar.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let fallback = PathBuf::from(WINDOWS_TAR_EXE);
    if fallback.is_file() {
        return Some(fallback);
    }
    None
}

/// Returns the resolved Windows built-in `tar.exe` path (`%SystemRoot%\System32\tar.exe`).
pub fn tar_exe_path() -> &'static Path {
    static TAR_PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
    TAR_PATH
        .get_or_init(resolve_windows_tar_exe)
        .as_deref()
        .unwrap_or_else(|| Path::new(WINDOWS_TAR_EXE))
}

/// Validates a tar entry name against the strict `.cvbak` whitelist.
///
/// Rejects empty strings, control characters, NUL, backslashes, `..` traversal,
/// drive prefixes, leading `/` or `\`, colons (NTFS ADS), extra directory
/// nesting, and non-whitelisted top-level names.
///
/// Returns the normalized entry name (with a trailing `/` stripped from
/// whitelisted directory entries like `images/`).
pub fn validate_archive_entry_name(name: &str) -> CoreResult<String> {
    if name.is_empty() {
        return Err(CoreError::InvalidInput(
            "archive entry name is empty".to_string(),
        ));
    }
    if name.len() > MAX_ENTRY_PATH_BYTES {
        return Err(CoreError::InvalidInput(
            "archive entry name exceeds maximum length".to_string(),
        ));
    }
    if name.chars().any(|c| c == '\0' || c.is_control()) {
        return Err(CoreError::InvalidInput(
            "archive entry name contains control characters".to_string(),
        ));
    }
    if name.starts_with('/') || name.starts_with('\\') || name.contains('\\') {
        return Err(CoreError::InvalidInput(format!(
            "archive entry name has forbidden path separator: {name}"
        )));
    }
    if name.contains(':') {
        return Err(CoreError::InvalidInput(format!(
            "archive entry name contains forbidden colon/drive/ADS: {name}"
        )));
    }

    // Reject Windows drive prefix even if somehow bypassed above.
    let bytes = name.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(CoreError::InvalidInput(format!(
            "archive entry name has drive prefix: {name}"
        )));
    }

    if WHITELIST_TOP_FILES.contains(&name) {
        return Ok(name.to_string());
    }

    let trimmed_dir = name.strip_suffix('/').unwrap_or(name);
    if WHITELIST_TOP_DIRS.contains(&trimmed_dir) {
        return Ok(trimmed_dir.to_string());
    }

    let mut parts = name.split('/');
    let (Some(dir), Some(file), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(CoreError::InvalidInput(format!(
            "archive entry is outside allowed whitelist or nesting: {name}"
        )));
    };

    if !WHITELIST_TOP_DIRS.contains(&dir) {
        return Err(CoreError::InvalidInput(format!(
            "archive entry top-level directory is not allowed: {name}"
        )));
    }
    if !is_safe_child_filename(file) {
        return Err(CoreError::InvalidInput(format!(
            "archive entry child filename is invalid: {name}"
        )));
    }
    if !is_allowed_resource_extension(dir, file) {
        return Err(CoreError::InvalidInput(format!(
            "archive entry file extension is not allowed under {dir}: {name}"
        )));
    }

    Ok(format!("{dir}/{file}"))
}

fn is_allowed_resource_extension(dir: &str, file: &str) -> bool {
    let Some(ext) = file.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()) else {
        return false;
    };
    match dir {
        "images" => matches!(
            ext.as_str(),
            "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp"
        ),
        "app-icons" | "file-icons" => matches!(ext.as_str(), "png" | "ico"),
        "sounds" => ext == "wav",
        _ => false,
    }
}

fn is_safe_child_filename(name: &str) -> bool {
    if name.is_empty() || name.len() > MAX_SAFE_NAME_BYTES {
        return false;
    }
    if name == "." || name == ".." {
        return false;
    }
    if name.ends_with('.') || name.ends_with(' ') || name.starts_with(' ') {
        return false;
    }
    if name.contains('/') || name.contains('\\') || name.contains(':') {
        return false;
    }
    if name
        .chars()
        .any(|c| c == '\0' || c.is_control() || matches!(c, '<' | '>' | '"' | '|' | '?' | '*'))
    {
        return false;
    }
    !is_windows_reserved_device_name(name)
}

fn is_windows_reserved_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name);
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn absolutize_path(path: &Path) -> CoreResult<PathBuf> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        Ok(std::env::current_dir()?.join(path))
    }
}

fn tar_command() -> CoreResult<Command> {
    let exe = tar_exe_path();
    if !exe.is_file() {
        return Err(CoreError::InvalidInput(format!(
            "Windows built-in tar.exe not found at {}",
            exe.display()
        )));
    }
    let mut cmd = Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    // Windows 内置 tar.exe 默认按系统 ANSI 代码页转换文件名，非中文/非 UTF-8
    // 区域设置下打包或读取中文条目会失败；固定使用 UTF-8 头字符集。
    cmd.arg("--options").arg("hdrcharset=UTF-8");
    Ok(cmd)
}

fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

fn format_cmd_error(context: &str, stderr: &[u8]) -> CoreError {
    let msg = String::from_utf8_lossy(stderr).trim().to_string();
    let truncated: String = msg.chars().take(500).collect();
    if truncated.is_empty() {
        CoreError::Other(format!("{context} failed"))
    } else {
        CoreError::Other(format!("{context} failed: {truncated}"))
    }
}

fn ensure_parent_dir(path: &Path) -> CoreResult<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    Ok(())
}

fn validate_stage_dir_entry(dir_path: &Path, dir_name: &str, count: &mut usize) -> CoreResult<()> {
    for entry in fs::read_dir(dir_path)? {
        let entry = entry?;
        let meta = fs::symlink_metadata(entry.path())?;
        if is_symlink_or_reparse(&meta) {
            return Err(CoreError::InvalidInput(format!(
                "refusing to archive symlink/reparse point under {dir_name}"
            )));
        }
        if !meta.is_file() {
            return Err(CoreError::InvalidInput(format!(
                "refusing to archive non-regular entry under {dir_name}"
            )));
        }
        let file_name = entry
            .file_name()
            .into_string()
            .map_err(|_| CoreError::InvalidInput(format!("non-UTF-8 filename under {dir_name}")))?;
        validate_archive_entry_name(&format!("{dir_name}/{file_name}"))?;
        *count += 1;
        if *count > MAX_ARCHIVE_ENTRIES {
            return Err(CoreError::InvalidInput(
                "archive entry count exceeds maximum limit".to_string(),
            ));
        }
    }
    Ok(())
}

/// Packs whitelisted entries from `stage_dir` into a tar archive at `out_tar`
/// using Windows built-in `tar.exe` with fixed, safe arguments.
pub fn pack_directory_to_tar(stage_dir: &Path, out_tar: &Path) -> CoreResult<()> {
    let abs_stage = absolutize_path(stage_dir)?;
    let abs_out = absolutize_path(out_tar)?;
    if !abs_stage.is_dir() {
        return Err(CoreError::NotFound(format!(
            "staging directory does not exist: {}",
            abs_stage.display()
        )));
    }
    ensure_parent_dir(&abs_out)?;

    let mut present: Vec<&str> = Vec::new();
    let mut total_entries = 0usize;
    for &item in WHITELIST_TOP_ALL {
        let candidate = abs_stage.join(item);
        match fs::symlink_metadata(&candidate) {
            Ok(meta) => {
                if is_symlink_or_reparse(&meta) {
                    return Err(CoreError::InvalidInput(format!(
                        "refusing to archive symlink/reparse point: {item}"
                    )));
                }
                if WHITELIST_TOP_FILES.contains(&item) {
                    if !meta.is_file() {
                        return Err(CoreError::InvalidInput(format!(
                            "expected regular file for {item}"
                        )));
                    }
                    total_entries += 1;
                } else {
                    if !meta.is_dir() {
                        return Err(CoreError::InvalidInput(format!(
                            "expected directory for {item}"
                        )));
                    }
                    total_entries += 1;
                    validate_stage_dir_entry(&candidate, item, &mut total_entries)?;
                }
                if total_entries > MAX_ARCHIVE_ENTRIES {
                    return Err(CoreError::InvalidInput(
                        "archive entry count exceeds maximum limit".to_string(),
                    ));
                }
                present.push(item);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(CoreError::Io(e)),
        }
    }

    if present.is_empty() {
        return Err(CoreError::InvalidInput(
            "staging directory contains no whitelisted backup entries".to_string(),
        ));
    }

    let mut cmd = tar_command()?;
    cmd.arg("-cf")
        .arg(&abs_out)
        .arg("-C")
        .arg(&abs_stage)
        .args(&present);

    let output = cmd.output()?;
    if !output.status.success() {
        let _ = fs::remove_file(&abs_out);
        return Err(format_cmd_error("tar pack", &output.stderr));
    }
    Ok(())
}

fn validate_uncompressed_tar_header(tar_path: &Path) -> CoreResult<()> {
    let mut file = File::open(tar_path)?;
    let mut hdr = [0u8; 512];
    let n = file.read(&mut hdr)?;
    if n < 512 {
        return Err(CoreError::InvalidInput(
            "tar archive is shorter than a valid 512-byte header".to_string(),
        ));
    }
    // Reject common compressed/non-tar container magics so libarchive cannot
    // transparently decompress a small bomb payload.
    const COMPRESSED_MAGICS: &[&[u8]] = &[
        b"\x1f\x8b",           // gzip
        b"\x28\xb5\x2f\xfd",   // zstd
        b"\xfd7zXZ\x00",       // xz
        b"BZh",                // bzip2
        b"PK\x03\x04",         // zip
        b"PK\x05\x06",         // zip empty
        b"7z\xbc\xaf\x27\x1c", // 7z
        b"\x04\x22\x4d\x18",   // lz4 frame
    ];
    if COMPRESSED_MAGICS.iter().any(|m| hdr.starts_with(m)) {
        return Err(CoreError::InvalidInput(
            "compressed archive payloads are not allowed inside .cvbak".to_string(),
        ));
    }
    // Empty zero-block archive is valid (0 entries) — reject it if not an archive.
    if hdr.iter().all(|&b| b == 0) {
        return Err(CoreError::InvalidInput(
            "tar archive header block is empty".to_string(),
        ));
    }
    // Validate POSIX tar header checksum (bytes 148..156 treated as ASCII spaces).
    let raw_chksum = std::str::from_utf8(&hdr[148..156])
        .map_err(|_| CoreError::InvalidInput("invalid tar header checksum encoding".to_string()))?;
    let trimmed = raw_chksum.trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace());
    let expected = u32::from_str_radix(trimmed, 8)
        .map_err(|_| CoreError::InvalidInput("invalid tar header checksum".to_string()))?;
    let unsigned_sum: u32 = hdr
        .iter()
        .enumerate()
        .map(|(i, &b)| {
            if (148..156).contains(&i) {
                b' ' as u32
            } else {
                b as u32
            }
        })
        .sum();
    if unsigned_sum != expected {
        return Err(CoreError::InvalidInput(
            "tar header checksum mismatch (payload is not a valid uncompressed tar)".to_string(),
        ));
    }
    Ok(())
}

fn validate_tar_verbose_listing(stdout: &[u8], max_total_bytes: u64) -> CoreResult<usize> {
    let mut count = 0usize;
    let mut total_bytes = 0u64;
    let per_file_cap = MAX_ARCHIVE_SINGLE_FILE_BYTES.min(max_total_bytes);

    for raw_line in stdout.split(|&b| b == b'\n') {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        if line.is_empty() {
            continue;
        }
        count += 1;
        if count > MAX_ARCHIVE_ENTRIES {
            return Err(CoreError::InvalidInput(
                "archive exceeds maximum entry count".to_string(),
            ));
        }
        match line[0] {
            b'-' | b'd' => {}
            b'l' => {
                return Err(CoreError::InvalidInput(
                    "archive contains forbidden symlink entry".to_string(),
                ));
            }
            b'h' => {
                return Err(CoreError::InvalidInput(
                    "archive contains forbidden hardlink entry".to_string(),
                ));
            }
            other => {
                return Err(CoreError::InvalidInput(format!(
                    "archive contains unsupported entry type '{}'",
                    other as char
                )));
            }
        }

        if line[0] == b'-' {
            // bsdtar -tvf format: perms nlinks uid gid size month day time name
            let line_str = String::from_utf8_lossy(line);
            let size_token = line_str.split_ascii_whitespace().nth(4).ok_or_else(|| {
                CoreError::InvalidInput("cannot parse file size from tar listing".to_string())
            })?;
            let entry_size = size_token.parse::<u64>().map_err(|_| {
                CoreError::InvalidInput(format!(
                    "invalid entry size token in tar listing: {size_token}"
                ))
            })?;
            if entry_size > per_file_cap {
                return Err(CoreError::InvalidInput(format!(
                    "archive entry exceeds maximum single-file size ({per_file_cap} bytes)"
                )));
            }
            total_bytes = total_bytes.checked_add(entry_size).ok_or_else(|| {
                CoreError::InvalidInput("archive total size overflow".to_string())
            })?;
            if total_bytes > max_total_bytes {
                return Err(CoreError::InvalidInput(format!(
                    "archive uncompressed total exceeds maximum allowed size ({max_total_bytes} bytes)"
                )));
            }
        }
    }
    Ok(count)
}

/// Inspects a tar archive's entries using default [`MAX_CVBAK_BYTES`] limit.
pub fn inspect_tar_entries(tar_path: &Path) -> CoreResult<Vec<String>> {
    inspect_tar_entries_with_limit(tar_path, MAX_CVBAK_BYTES)
}

/// Inspects a tar archive's header, per-entry sizes, cumulative uncompressed size,
/// entry types, counts, and whitelist paths before extraction.
pub fn inspect_tar_entries_with_limit(
    tar_path: &Path,
    max_total_bytes: u64,
) -> CoreResult<Vec<String>> {
    let abs_tar = absolutize_path(tar_path)?;
    let meta = fs::metadata(&abs_tar)?;
    if !meta.is_file() {
        return Err(CoreError::InvalidInput(
            "tar path is not a regular file".to_string(),
        ));
    }
    if meta.len() > MAX_CVBAK_BYTES {
        return Err(CoreError::InvalidInput(
            "tar archive exceeds maximum allowed size".to_string(),
        ));
    }

    validate_uncompressed_tar_header(&abs_tar)?;

    let verbose = tar_command()?.arg("-tvf").arg(&abs_tar).output()?;
    if !verbose.status.success() {
        return Err(format_cmd_error("tar inspect (-tvf)", &verbose.stderr));
    }
    let verbose_count = validate_tar_verbose_listing(&verbose.stdout, max_total_bytes)?;

    let listing = tar_command()?.arg("-tf").arg(&abs_tar).output()?;
    if !listing.status.success() {
        return Err(format_cmd_error("tar inspect (-tf)", &listing.stderr));
    }
    let listing_text = String::from_utf8(listing.stdout)
        .map_err(|_| CoreError::InvalidInput("tar entry listing is not valid UTF-8".to_string()))?;

    let mut entries = Vec::with_capacity(verbose_count);
    for line in listing_text.lines() {
        if line.is_empty() {
            continue;
        }
        if entries.len() >= MAX_ARCHIVE_ENTRIES {
            return Err(CoreError::InvalidInput(
                "archive exceeds maximum entry count".to_string(),
            ));
        }
        entries.push(validate_archive_entry_name(line)?);
    }

    if entries.len() != verbose_count {
        return Err(CoreError::InvalidInput(
            "tar listing mismatch between -tf and -tvf output".to_string(),
        ));
    }

    Ok(entries)
}

fn verify_extracted_dir(
    root: &Path,
    dir: &Path,
    rel_prefix: &str,
    max_total_bytes: u64,
    total_bytes: &mut u64,
    entry_count: &mut usize,
) -> CoreResult<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if is_symlink_or_reparse(&meta) {
            return Err(CoreError::InvalidInput(
                "extracted archive contains forbidden symlink/reparse point".to_string(),
            ));
        }

        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| CoreError::InvalidInput("extracted filename is not UTF-8".to_string()))?;
        let rel = if rel_prefix.is_empty() {
            name
        } else {
            format!("{rel_prefix}/{name}")
        };
        let normalized = validate_archive_entry_name(&rel)?;

        *entry_count += 1;
        if *entry_count > MAX_ARCHIVE_ENTRIES {
            return Err(CoreError::InvalidInput(
                "extracted archive exceeds maximum entry count".to_string(),
            ));
        }

        if meta.is_dir() {
            if !WHITELIST_TOP_DIRS.contains(&normalized.as_str()) {
                return Err(CoreError::InvalidInput(format!(
                    "extracted archive contains unexpected directory: {rel}"
                )));
            }
            verify_extracted_dir(root, &path, &rel, max_total_bytes, total_bytes, entry_count)?;
        } else if meta.is_file() {
            if WHITELIST_TOP_DIRS.contains(&normalized.as_str()) {
                return Err(CoreError::InvalidInput(format!(
                    "expected directory for {normalized}, found file"
                )));
            }
            *total_bytes = total_bytes
                .checked_add(meta.len())
                .ok_or_else(|| CoreError::InvalidInput("extracted size overflow".to_string()))?;
            if *total_bytes > max_total_bytes {
                return Err(CoreError::InvalidInput(format!(
                    "extracted backup exceeds maximum allowed size ({max_total_bytes} bytes)"
                )));
            }
        } else {
            return Err(CoreError::InvalidInput(format!(
                "extracted archive contains unsupported file type: {rel}"
            )));
        }
    }
    let _ = root;
    Ok(())
}

/// Safely extracts `tar_path` into a clean `dest_dir` after validating all
/// entries and verifying total extracted size, symlinks, and whitelist post-extraction.
pub fn extract_tar_safely(
    tar_path: &Path,
    dest_dir: &Path,
    max_total_bytes: u64,
) -> CoreResult<()> {
    let abs_tar = absolutize_path(tar_path)?;
    let abs_dest = absolutize_path(dest_dir)?;

    inspect_tar_entries_with_limit(&abs_tar, max_total_bytes)?;

    if abs_dest.exists() {
        let mut iter = fs::read_dir(&abs_dest)?;
        if iter.next().is_some() {
            return Err(CoreError::InvalidInput(
                "extraction destination directory must be empty".to_string(),
            ));
        }
    } else {
        fs::create_dir_all(&abs_dest)?;
    }

    let output = tar_command()?
        .arg("-xf")
        .arg(&abs_tar)
        .arg("-C")
        .arg(&abs_dest)
        .output();
    let output = match output {
        Ok(out) => out,
        Err(err) => {
            let _ = fs::remove_dir_all(&abs_dest);
            return Err(CoreError::Io(err));
        }
    };
    if !output.status.success() {
        let _ = fs::remove_dir_all(&abs_dest);
        return Err(format_cmd_error("tar extract", &output.stderr));
    }

    let mut total_bytes = 0u64;
    let mut entry_count = 0usize;
    if let Err(err) = verify_extracted_dir(
        &abs_dest,
        &abs_dest,
        "",
        max_total_bytes,
        &mut total_bytes,
        &mut entry_count,
    ) {
        let _ = fs::remove_dir_all(&abs_dest);
        return Err(err);
    }

    Ok(())
}

fn build_aad(header_json: &[u8]) -> Vec<u8> {
    let mut aad = Vec::with_capacity(CVBAK_MAGIC.len() + header_json.len());
    aad.extend_from_slice(CVBAK_MAGIC);
    aad.extend_from_slice(header_json);
    aad
}

fn derive_key(password: &str, salt: &[u8], rounds: u32) -> [u8; 32] {
    let mut key = [0u8; 32];
    pbkdf2::<Hmac<Sha256>>(password.as_bytes(), salt, rounds, &mut key)
        .expect("HMAC-SHA256 PBKDF2 output length 32 is always valid");
    key
}

fn validate_header(header: &CvbakHeader) -> CoreResult<()> {
    if header.format_version != CVBAK_FORMAT_VERSION {
        return Err(CoreError::InvalidInput(format!(
            "unsupported CVBAK format version: {}",
            header.format_version
        )));
    }
    if !(MIN_PBKDF2_ROUNDS..=MAX_PBKDF2_ROUNDS).contains(&header.pbkdf2_rounds) {
        return Err(CoreError::InvalidInput(format!(
            "pbkdf2_rounds {} is outside safe bounds ({MIN_PBKDF2_ROUNDS}..={MAX_PBKDF2_ROUNDS})",
            header.pbkdf2_rounds
        )));
    }
    match header.encryption.as_str() {
        ENCRYPTION_NONE => {
            if !header.salt.is_empty() || !header.nonce.is_empty() {
                return Err(CoreError::InvalidInput(
                    "unencrypted CVBAK header must have empty salt and nonce".to_string(),
                ));
            }
        }
        ENCRYPTION_PASSWORD => {
            let salt = hex::decode(&header.salt)
                .map_err(|_| CoreError::InvalidInput("invalid hex salt in CVBAK header".into()))?;
            if salt.len() != SALT_LEN {
                return Err(CoreError::InvalidInput(
                    "CVBAK header salt must be 16 bytes".to_string(),
                ));
            }
            let nonce = hex::decode(&header.nonce)
                .map_err(|_| CoreError::InvalidInput("invalid hex nonce in CVBAK header".into()))?;
            if nonce.len() != NONCE_LEN {
                return Err(CoreError::InvalidInput(
                    "CVBAK header nonce must be 12 bytes".to_string(),
                ));
            }
        }
        other => {
            return Err(CoreError::InvalidInput(format!(
                "unsupported CVBAK encryption mode: {other}"
            )));
        }
    }
    if header.manifest.format_version != CVBAK_FORMAT_VERSION {
        return Err(CoreError::InvalidInput(format!(
            "unsupported CVBAK manifest version: {}",
            header.manifest.format_version
        )));
    }
    if header.manifest.encryption != header.encryption {
        return Err(CoreError::InvalidInput(
            "CVBAK header and manifest encryption mismatch".to_string(),
        ));
    }
    Ok(())
}

fn open_and_read_header(path: &Path) -> CoreResult<(File, u64, Vec<u8>, CvbakHeader)> {
    let mut file = File::open(path)?;
    let file_len = file.metadata()?.len();
    if file_len > MAX_CVBAK_BYTES {
        return Err(CoreError::InvalidInput(
            "backup file exceeds maximum allowed size".to_string(),
        ));
    }
    let min_prefix = (CVBAK_MAGIC.len() + HEADER_LEN_FIELD_BYTES) as u64;
    if file_len < min_prefix {
        return Err(CoreError::InvalidInput(
            "file is too short to be a CVBAK2 backup".to_string(),
        ));
    }

    let mut magic = [0u8; 6];
    file.read_exact(&mut magic)?;
    if &magic != CVBAK_MAGIC {
        return Err(CoreError::InvalidInput(
            "invalid CVBAK2 magic header".to_string(),
        ));
    }

    let mut len_buf = [0u8; HEADER_LEN_FIELD_BYTES];
    file.read_exact(&mut len_buf)?;
    let header_len = u32::from_le_bytes(len_buf) as usize;
    if header_len == 0 || header_len > MAX_CVBAK_HEADER_BYTES {
        return Err(CoreError::InvalidInput(
            "CVBAK2 header length is outside safe bounds".to_string(),
        ));
    }
    if min_prefix + header_len as u64 > file_len {
        return Err(CoreError::InvalidInput(
            "CVBAK2 header is truncated".to_string(),
        ));
    }

    let mut header_json = vec![0u8; header_len];
    file.read_exact(&mut header_json)?;
    let header: CvbakHeader = serde_json::from_slice(&header_json)?;
    validate_header(&header)?;

    Ok((file, file_len, header_json, header))
}

/// Atomically writes a `.cvbak` V2 container to `out_path` via a sibling
/// temporary file, `sync_all()`, and `rename()`.
pub fn write_cvbak_file(
    out_path: &Path,
    archive_bytes: &[u8],
    mut manifest: FullBackupManifest,
    password: Option<&str>,
) -> CoreResult<()> {
    let (encryption, salt_bytes, nonce_bytes) = match password {
        None => (ENCRYPTION_NONE, None, None),
        Some(pw) => {
            if pw.is_empty() {
                return Err(CoreError::InvalidInput(
                    "backup password cannot be empty".to_string(),
                ));
            }
            let mut salt = [0u8; SALT_LEN];
            rand::thread_rng().fill_bytes(&mut salt);
            let mut nonce = [0u8; NONCE_LEN];
            rand::thread_rng().fill_bytes(&mut nonce);
            (ENCRYPTION_PASSWORD, Some(salt), Some(nonce))
        }
    };

    manifest.format_version = CVBAK_FORMAT_VERSION;
    manifest.encryption = encryption.to_string();

    let header = CvbakHeader {
        format_version: CVBAK_FORMAT_VERSION,
        encryption: encryption.to_string(),
        salt: salt_bytes.map(hex::encode).unwrap_or_default(),
        nonce: nonce_bytes.map(hex::encode).unwrap_or_default(),
        pbkdf2_rounds: DEFAULT_PBKDF2_ROUNDS,
        manifest,
    };

    let header_json = serde_json::to_vec(&header)?;
    if header_json.len() > MAX_CVBAK_HEADER_BYTES {
        return Err(CoreError::InvalidInput(
            "CVBAK2 header exceeds maximum allowed size".to_string(),
        ));
    }

    let extra_tag = if encryption == ENCRYPTION_PASSWORD {
        TAG_LEN as u64
    } else {
        0
    };
    let total_bytes = (CVBAK_MAGIC.len() + HEADER_LEN_FIELD_BYTES) as u64
        + header_json.len() as u64
        + archive_bytes.len() as u64
        + extra_tag;
    if total_bytes > MAX_CVBAK_BYTES {
        return Err(CoreError::InvalidInput(
            "backup file exceeds maximum allowed size".to_string(),
        ));
    }

    let (ciphertext, tag) = match (password, salt_bytes, nonce_bytes) {
        (Some(pw), Some(salt), Some(nonce)) => {
            let mut key = derive_key(pw, &salt, header.pbkdf2_rounds);
            let cipher_res = Aes256Gcm::new_from_slice(&key)
                .map_err(|e| CoreError::Crypto(format!("invalid AES-256-GCM key: {e}")));
            key.fill(0);
            std::hint::black_box(&key);
            let cipher = cipher_res?;
            let aad = build_aad(&header_json);
            let mut buf = archive_bytes.to_vec();
            let tag = cipher
                .encrypt_in_place_detached(Nonce::from_slice(&nonce), &aad, &mut buf)
                .map_err(|e| CoreError::Crypto(format!("backup encryption failed: {e}")))?;
            (Some(buf), Some(tag))
        }
        _ => (None, None),
    };

    ensure_parent_dir(out_path)?;
    let name = out_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "backup.cvbak".to_string());
    let seq = CVBAK_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = out_path.with_file_name(format!("{name}.tmp.{}.{seq}", std::process::id()));

    let write_res = (|| -> std::io::Result<()> {
        let mut file = File::create(&tmp_path)?;
        file.write_all(CVBAK_MAGIC)?;
        file.write_all(&(header_json.len() as u32).to_le_bytes())?;
        file.write_all(&header_json)?;
        match (&ciphertext, &tag) {
            (Some(ct), Some(t)) => {
                file.write_all(ct)?;
                file.write_all(t.as_slice())?;
            }
            _ => {
                file.write_all(archive_bytes)?;
            }
        }
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(CoreError::Io(err));
    }
    if let Err(err) = fs::rename(&tmp_path, out_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(CoreError::Io(err));
    }
    Ok(())
}

/// Reads and validates only the magic prefix and JSON header without loading
/// the backup payload into memory.
pub fn inspect_cvbak_file(path: &Path) -> CoreResult<FullBackupInfo> {
    let (_file, _file_len, _header_json, header) = open_and_read_header(path)?;
    Ok(FullBackupInfo {
        encrypted: header.encryption == ENCRYPTION_PASSWORD,
        header,
    })
}

/// Reads, authenticates (when encrypted), and returns the header and raw tar
/// payload bytes of a `.cvbak` V2 container.
pub fn read_cvbak_payload(
    path: &Path,
    password: Option<&str>,
) -> CoreResult<(CvbakHeader, Vec<u8>)> {
    let (file, file_len, header_json, header) = open_and_read_header(path)?;
    let prefix_len = (CVBAK_MAGIC.len() + HEADER_LEN_FIELD_BYTES + header_json.len()) as u64;
    let payload_len = file_len.checked_sub(prefix_len).ok_or_else(|| {
        CoreError::InvalidInput("CVBAK2 header length exceeds file size".to_string())
    })?;

    if header.encryption == ENCRYPTION_PASSWORD && payload_len < TAG_LEN as u64 {
        return Err(CoreError::Crypto(
            "encrypted CVBAK2 payload is truncated".to_string(),
        ));
    }

    let mut payload = Vec::with_capacity(payload_len.min(64 * 1024 * 1024) as usize);
    file.take(payload_len).read_to_end(&mut payload)?;
    if payload.len() as u64 != payload_len {
        return Err(CoreError::InvalidInput(
            "CVBAK2 payload was truncated during read".to_string(),
        ));
    }

    if header.encryption == ENCRYPTION_NONE {
        return Ok((header, payload));
    }

    let pw = match password {
        Some(p) if !p.is_empty() => p,
        _ => {
            return Err(CoreError::Crypto(
                "password is required to decrypt this backup".to_string(),
            ));
        }
    };

    let salt = hex::decode(&header.salt)
        .map_err(|_| CoreError::InvalidInput("invalid hex salt in CVBAK header".into()))?;
    let nonce = hex::decode(&header.nonce)
        .map_err(|_| CoreError::InvalidInput("invalid hex nonce in CVBAK header".into()))?;

    let tag_start = payload.len() - TAG_LEN;
    let tag = *Tag::from_slice(&payload[tag_start..]);
    payload.truncate(tag_start);

    let mut key = derive_key(pw, &salt, header.pbkdf2_rounds);
    let cipher_res = Aes256Gcm::new_from_slice(&key)
        .map_err(|e| CoreError::Crypto(format!("invalid AES-256-GCM key: {e}")));
    key.fill(0);
    std::hint::black_box(&key);
    let cipher = cipher_res?;
    let aad = build_aad(&header_json);
    cipher
        .decrypt_in_place_detached(Nonce::from_slice(&nonce), &aad, &mut payload, &tag)
        .map_err(|_| {
            CoreError::Crypto("wrong password or backup file is corrupted/tampered".to_string())
        })?;

    Ok((header, payload))
}
