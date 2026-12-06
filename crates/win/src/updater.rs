//! In-app updater powered by native WinHTTP (F-06).
//!
//! Provides:
//! - Install morphology detection (`Installer` vs `Portable`);
//! - SemVer 2.0 parsing and comparison (supporting optional `v` prefix and
//!   pre-release tags);
//! - `SHA256SUMS.txt` parsing and streaming SHA-256 verification;
//! - WinHTTP release discovery against GitHub Releases API;
//! - Resumable downloader (`Range` / `206` / `200` / `416`) with exponential
//!   backoff reconnection, cancellation flag, throttled progress events, and
//!   post-download SHA-256 verification;
//! - Installer and portable self-update executors.

use std::cmp::Ordering;
use std::error::Error;
use std::ffi::c_void;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::mem::size_of;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::time::{Duration, Instant};

use serde::Deserialize;
use sha2::{Digest, Sha256};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, WIN32_ERROR};
use windows::Win32::Networking::WinHttp::{
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpCrackUrl, WinHttpOpen,
    WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts, URL_COMPONENTS,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_ADDREQ_FLAG_REPLACE,
    WINHTTP_FLAG_SECURE, WINHTTP_INTERNET_SCHEME_HTTP, WINHTTP_INTERNET_SCHEME_HTTPS,
    WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_OPTION_REDIRECT_POLICY,
    WINHTTP_OPTION_REDIRECT_POLICY_DEFAULT, WINHTTP_QUERY_CONTENT_LENGTH,
    WINHTTP_QUERY_CONTENT_RANGE, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};
use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_REPLACE_EXISTING};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

/// Target GitHub repository (`owner/name`) for release checks.
pub const GITHUB_REPO: &str = "ISuuuu/ClipVertex";

/// Default exponential backoff retry schedule (5 attempts).
pub const DEFAULT_RETRY_DELAYS: [Duration; 5] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
    Duration::from_secs(10),
];

const READ_BUFFER_BYTES: usize = 64 * 1024;
const PROGRESS_THROTTLE: Duration = Duration::from_millis(85);
const DEFAULT_CONNECT_TIMEOUT_MS: u32 = 8_000;
const DEFAULT_SEND_TIMEOUT_MS: u32 = 15_000;
const DEFAULT_RECEIVE_TIMEOUT_MS: u32 = 15_000;

/// Distribution format of the running application.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallKind {
    Installer,
    Portable,
}

/// Metadata for an available update release matching the current [`InstallKind`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateReleaseInfo {
    pub version: String,
    pub tag_name: String,
    pub html_url: String,
    pub notes: String,
    pub asset_name: String,
    pub download_url: String,
    pub asset_size: Option<u64>,
    pub expected_sha256: Option<String>,
    pub install_kind: InstallKind,
}

/// Real-time download progress snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadProgress {
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub speed_bps: u64,
}

/// Events emitted during [`download_update_resumable`] execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadEvent {
    Progress(DownloadProgress),
    Reconnecting {
        attempt: u32,
        max_attempts: u32,
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
    },
    Verifying,
}

/// Structured error returned by update check and download operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateError {
    pub message: String,
    pub can_resume: bool,
    pub is_cancelled: bool,
    pub is_rate_limited: bool,
}

impl UpdateError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            can_resume: false,
            is_cancelled: false,
            is_rate_limited: false,
        }
    }

    pub fn resumable(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            can_resume: true,
            is_cancelled: false,
            is_rate_limited: false,
        }
    }

    pub fn cancelled(can_resume: bool) -> Self {
        Self {
            message: "下载已取消".to_string(),
            can_resume,
            is_cancelled: true,
            is_rate_limited: false,
        }
    }

    pub fn rate_limited(message: impl Into<String>, can_resume: bool) -> Self {
        Self {
            message: message.into(),
            can_resume,
            is_cancelled: false,
            is_rate_limited: true,
        }
    }
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl Error for UpdateError {}

/// Tunable retry and timeout configuration for [`download_update_resumable_with_options`].
#[derive(Debug, Clone)]
pub struct DownloadOptions<'a> {
    pub retry_delays: &'a [Duration],
    pub connect_timeout_ms: u32,
    pub send_timeout_ms: u32,
    pub receive_timeout_ms: u32,
}

impl<'a> Default for DownloadOptions<'a> {
    fn default() -> Self {
        Self {
            retry_delays: &DEFAULT_RETRY_DELAYS,
            connect_timeout_ms: DEFAULT_CONNECT_TIMEOUT_MS,
            send_timeout_ms: DEFAULT_SEND_TIMEOUT_MS,
            receive_timeout_ms: DEFAULT_RECEIVE_TIMEOUT_MS,
        }
    }
}

// ---------------------------------------------------------------------------
// Pure helpers: install detection, SemVer, SHA-256
// ---------------------------------------------------------------------------

/// Detects whether the app was installed via NSIS (`uninstall.exe` present) or
/// is running as a portable folder.
pub fn detect_install_kind(exe_dir: &Path) -> InstallKind {
    if exe_dir.join("uninstall.exe").is_file() {
        InstallKind::Installer
    } else {
        InstallKind::Portable
    }
}

/// Pre-release identifier per SemVer 2.0.0 section 9 & 11.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreReleaseId {
    Numeric(u64),
    Alpha(String),
}

impl Ord for PreReleaseId {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (PreReleaseId::Numeric(a), PreReleaseId::Numeric(b)) => a.cmp(b),
            (PreReleaseId::Numeric(_), PreReleaseId::Alpha(_)) => Ordering::Less,
            (PreReleaseId::Alpha(_), PreReleaseId::Numeric(_)) => Ordering::Greater,
            (PreReleaseId::Alpha(a), PreReleaseId::Alpha(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreReleaseId {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Parsed semantic version (`major.minor.patch[-prerelease]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<PreReleaseId>,
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch)) {
            Ordering::Equal => {}
            non_eq => return non_eq,
        }
        match (self.pre.is_empty(), other.pre.is_empty()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => self.pre.cmp(&other.pre),
        }
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Parses a SemVer string with optional `v`/`V` prefix and pre-release / build metadata.
pub fn parse_semver(version: &str) -> Option<SemVer> {
    let trimmed = version.trim();
    let without_v = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);

    // Strip `+build` metadata, which does not affect precedence.
    let no_build = match without_v.split_once('+') {
        Some((before, build)) => {
            if build.is_empty() {
                return None;
            }
            before
        }
        None => without_v,
    };

    let (core, pre_str) = match no_build.split_once('-') {
        Some((core, pre)) => {
            if pre.is_empty() {
                return None;
            }
            (core, Some(pre))
        }
        None => (no_build, None),
    };

    let mut core_parts = core.split('.');
    let major = parse_ascii_u64(core_parts.next()?)?;
    let minor = parse_ascii_u64(core_parts.next()?)?;
    let patch = parse_ascii_u64(core_parts.next()?)?;
    if core_parts.next().is_some() {
        return None;
    }

    let mut pre = Vec::new();
    if let Some(pre_raw) = pre_str {
        for part in pre_raw.split('.') {
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                return None;
            }
            if let Some(num) = parse_ascii_u64(part) {
                pre.push(PreReleaseId::Numeric(num));
            } else {
                pre.push(PreReleaseId::Alpha(part.to_string()));
            }
        }
    }

    Some(SemVer {
        major,
        minor,
        patch,
        pre,
    })
}

fn parse_ascii_u64(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u64>().ok()
}

/// Returns `true` when both versions are valid SemVer and `latest > current`.
pub fn is_newer_version(current: &str, latest: &str) -> bool {
    match (parse_semver(current), parse_semver(latest)) {
        (Some(cur), Some(lat)) => lat > cur,
        _ => false,
    }
}

/// Parses a `SHA256SUMS.txt` file and returns the lowercase 64-char hex digest
/// for `file_name` (case-insensitive filename match).
pub fn parse_sha256sums(content: &str, file_name: &str) -> Option<String> {
    let target = file_name.trim();
    if target.is_empty() {
        return None;
    }

    for raw_line in content.lines() {
        let line = raw_line.trim().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(2, char::is_whitespace);
        let hash = parts.next()?.trim();
        let rest = parts.next()?.trim();
        let candidate_name = rest.strip_prefix('*').unwrap_or(rest).trim();

        if is_valid_sha256_hex(hash) && candidate_name.eq_ignore_ascii_case(target) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Computes the SHA-256 of `path` using a 64 KB streaming buffer and checks
/// whether it matches `expected_hex` (case-insensitive).
pub fn verify_file_sha256(path: &Path, expected_hex: &str) -> Result<bool, String> {
    let expected = expected_hex.trim();
    if !is_valid_sha256_hex(expected) {
        return Err(format!("无效的 SHA-256 摘要格式: {expected}"));
    }

    let mut file = File::open(path).map_err(|e| format!("打开校验文件失败: {e}"))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; READ_BUFFER_BYTES];

    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("读取校验文件失败: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }

    let digest = hasher.finalize();
    let actual_hex = hex::encode(digest);
    Ok(actual_hex.eq_ignore_ascii_case(expected))
}

// ---------------------------------------------------------------------------
// WinHTTP RAII wrappers & low-level request helpers
// ---------------------------------------------------------------------------

struct HInternetGuard(*mut c_void);

impl HInternetGuard {
    fn from_raw(handle: *mut c_void) -> Option<Self> {
        if handle.is_null() {
            None
        } else {
            Some(Self(handle))
        }
    }

    fn as_raw(&self) -> *mut c_void {
        self.0
    }
}

impl Drop for HInternetGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

struct ParsedUrl {
    host: String,
    port: u16,
    object_name: String,
    is_https: bool,
}

fn crack_url(url: &str) -> Result<ParsedUrl, UpdateError> {
    let wide: Vec<u16> = url.encode_utf16().collect();
    if wide.is_empty() {
        return Err(UpdateError::new("URL 不能为空"));
    }

    let mut host_buf = vec![0u16; wide.len() + 1];
    let mut path_buf = vec![0u16; wide.len() + 1];
    let mut extra_buf = vec![0u16; wide.len() + 1];

    let mut components = URL_COMPONENTS {
        dwStructSize: size_of::<URL_COMPONENTS>() as u32,
        lpszHostName: PWSTR(host_buf.as_mut_ptr()),
        dwHostNameLength: host_buf.len() as u32,
        lpszUrlPath: PWSTR(path_buf.as_mut_ptr()),
        dwUrlPathLength: path_buf.len() as u32,
        lpszExtraInfo: PWSTR(extra_buf.as_mut_ptr()),
        dwExtraInfoLength: extra_buf.len() as u32,
        ..Default::default()
    };

    unsafe { WinHttpCrackUrl(&wide, 0, &mut components) }
        .map_err(|e| UpdateError::new(format!("解析 URL 失败 ({url}): {e}")))?;

    let is_https = match components.nScheme {
        WINHTTP_INTERNET_SCHEME_HTTPS => true,
        WINHTTP_INTERNET_SCHEME_HTTP => false,
        other => {
            return Err(UpdateError::new(format!(
                "不支持的 URL 协议 ({}): {url}",
                other.0
            )));
        }
    };

    let host = String::from_utf16_lossy(&host_buf[..components.dwHostNameLength as usize]);
    if host.is_empty() {
        return Err(UpdateError::new(format!("URL 缺少主机名: {url}")));
    }

    let path = String::from_utf16_lossy(&path_buf[..components.dwUrlPathLength as usize]);
    let extra = String::from_utf16_lossy(&extra_buf[..components.dwExtraInfoLength as usize]);
    let object_name = if path.is_empty() && extra.is_empty() {
        "/".to_string()
    } else {
        format!("{path}{extra}")
    };

    Ok(ParsedUrl {
        host,
        port: components.nPort,
        object_name,
        is_https,
    })
}

struct OpenedRequest {
    _session: HInternetGuard,
    _connect: HInternetGuard,
    request: HInternetGuard,
}

fn open_http_get_request(
    url: &str,
    user_agent: &str,
    headers: &[&str],
    connect_timeout_ms: u32,
    send_timeout_ms: u32,
    receive_timeout_ms: u32,
) -> Result<OpenedRequest, UpdateError> {
    let parsed = crack_url(url)?;
    let agent_w = to_wide_null(user_agent);

    let session_raw = unsafe {
        WinHttpOpen(
            PCWSTR(agent_w.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    };
    let session = HInternetGuard::from_raw(session_raw)
        .ok_or_else(|| UpdateError::resumable("WinHttpOpen 初始化失败"))?;

    let connect_to = i32::try_from(connect_timeout_ms).unwrap_or(i32::MAX);
    let send_to = i32::try_from(send_timeout_ms).unwrap_or(i32::MAX);
    let recv_to = i32::try_from(receive_timeout_ms).unwrap_or(i32::MAX);
    unsafe {
        WinHttpSetTimeouts(session.as_raw(), connect_to, connect_to, send_to, recv_to)
            .map_err(|e| UpdateError::resumable(format!("设置 WinHTTP 超时失败: {e}")))?;
    }

    let host_w = to_wide_null(&parsed.host);
    let connect_raw =
        unsafe { WinHttpConnect(session.as_raw(), PCWSTR(host_w.as_ptr()), parsed.port, 0) };
    let connect = HInternetGuard::from_raw(connect_raw).ok_or_else(|| {
        UpdateError::resumable(format!("WinHttpConnect 连接失败: {}", parsed.host))
    })?;

    let verb_w = to_wide_null("GET");
    let object_w = to_wide_null(&parsed.object_name);
    let flags = if parsed.is_https {
        WINHTTP_FLAG_SECURE
    } else {
        WINHTTP_OPEN_REQUEST_FLAGS(0)
    };
    let request_raw = unsafe {
        WinHttpOpenRequest(
            connect.as_raw(),
            PCWSTR(verb_w.as_ptr()),
            PCWSTR(object_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        )
    };
    let request = HInternetGuard::from_raw(request_raw)
        .ok_or_else(|| UpdateError::resumable("WinHttpOpenRequest 创建请求失败"))?;

    // Follow redirects (allows HTTP->HTTP and HTTPS->HTTPS, blocks HTTPS->HTTP downgrade).
    let redirect_policy = WINHTTP_OPTION_REDIRECT_POLICY_DEFAULT.to_ne_bytes();
    unsafe {
        let _ = WinHttpSetOption(
            Some(request.as_raw().cast()),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&redirect_policy),
        );
    }

    for header in headers {
        let line = if header.ends_with("\r\n") {
            header.to_string()
        } else {
            format!("{header}\r\n")
        };
        let wide = to_wide(&line);
        unsafe {
            WinHttpAddRequestHeaders(
                request.as_raw(),
                &wide,
                WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
            )
            .map_err(|e| UpdateError::resumable(format!("添加请求头失败: {e}")))?;
        }
    }

    unsafe {
        WinHttpSendRequest(request.as_raw(), None, None, 0, 0, 0)
            .map_err(|e| UpdateError::resumable(format!("发送 HTTP 请求失败: {e}")))?;
        WinHttpReceiveResponse(request.as_raw(), std::ptr::null_mut())
            .map_err(|e| UpdateError::resumable(format!("接收 HTTP 响应失败: {e}")))?;
    }

    Ok(OpenedRequest {
        _session: session,
        _connect: connect,
        request,
    })
}

fn query_status_code(request: &HInternetGuard) -> Result<u32, UpdateError> {
    let mut status_code: u32 = 0;
    let mut len = size_of::<u32>() as u32;
    let mut index = 0u32;
    unsafe {
        WinHttpQueryHeaders(
            request.as_raw(),
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status_code as *mut u32).cast()),
            &mut len,
            &mut index,
        )
        .map_err(|e| UpdateError::resumable(format!("读取 HTTP 状态码失败: {e}")))?;
    }
    Ok(status_code)
}

fn query_header_string(request: &HInternetGuard, info_level: u32) -> Option<String> {
    let mut buf = vec![0u16; 256];
    let mut byte_len = (buf.len() * size_of::<u16>()) as u32;
    let mut index = 0u32;

    let res = unsafe {
        WinHttpQueryHeaders(
            request.as_raw(),
            info_level,
            PCWSTR::null(),
            Some(buf.as_mut_ptr().cast()),
            &mut byte_len,
            &mut index,
        )
    };

    if let Err(err) = res {
        if WIN32_ERROR::from_error(&err) == Some(ERROR_INSUFFICIENT_BUFFER) && byte_len > 0 {
            let needed_u16 = (byte_len as usize).div_ceil(size_of::<u16>());
            buf.resize(needed_u16, 0);
            index = 0;
            if unsafe {
                WinHttpQueryHeaders(
                    request.as_raw(),
                    info_level,
                    PCWSTR::null(),
                    Some(buf.as_mut_ptr().cast()),
                    &mut byte_len,
                    &mut index,
                )
            }
            .is_err()
            {
                return None;
            }
        } else {
            return None;
        }
    }

    let u16_count = (byte_len as usize) / size_of::<u16>();
    let text = String::from_utf16_lossy(&buf[..u16_count.min(buf.len())]);
    let trimmed = text.trim_end_matches('\0').trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

fn query_content_length(request: &HInternetGuard) -> Option<u64> {
    query_header_string(request, WINHTTP_QUERY_CONTENT_LENGTH)?
        .parse::<u64>()
        .ok()
}

fn parse_content_range_total(header_val: &str) -> Option<u64> {
    let (_, total_part) = header_val.split_once('/')?;
    let total_str = total_part.trim();
    if total_str == "*" {
        return None;
    }
    total_str.parse::<u64>().ok()
}

fn query_total_from_content_range(request: &HInternetGuard) -> Option<u64> {
    let val = query_header_string(request, WINHTTP_QUERY_CONTENT_RANGE)?;
    parse_content_range_total(&val)
}

fn http_get_text(url: &str, user_agent: &str, accept: Option<&str>) -> Result<String, UpdateError> {
    let accept_header = accept.map(|a| format!("Accept: {a}"));
    let headers: Vec<&str> = accept_header.iter().map(String::as_str).collect();

    let opened = open_http_get_request(
        url,
        user_agent,
        &headers,
        DEFAULT_CONNECT_TIMEOUT_MS,
        DEFAULT_SEND_TIMEOUT_MS,
        DEFAULT_RECEIVE_TIMEOUT_MS,
    )?;

    let status = query_status_code(&opened.request)?;
    if status == 403 || status == 429 {
        return Err(UpdateError::rate_limited(
            format!("GitHub API 请求受限 (HTTP {status})，请稍后再试或使用浏览器查看发布页"),
            false,
        ));
    }
    if !(200..300).contains(&status) {
        return Err(UpdateError::new(format!("HTTP 请求失败，状态码: {status}")));
    }

    let mut body = Vec::new();
    let mut buf = [0u8; READ_BUFFER_BYTES];
    loop {
        let mut bytes_read = 0u32;
        unsafe {
            WinHttpReadData(
                opened.request.as_raw(),
                buf.as_mut_ptr().cast(),
                buf.len() as u32,
                &mut bytes_read,
            )
            .map_err(|e| UpdateError::new(format!("读取响应正文失败: {e}")))?;
        }
        if bytes_read == 0 {
            break;
        }
        body.extend_from_slice(&buf[..bytes_read as usize]);
    }

    String::from_utf8(body).map_err(|e| UpdateError::new(format!("响应内容不是有效 UTF-8: {e}")))
}

// ---------------------------------------------------------------------------
// Release discovery
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Debug, Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: Option<u64>,
}

/// Checks GitHub Releases (`ISuuuu/ClipVertex`) for a version newer than
/// `current_version`.
pub fn check_latest_release(
    current_version: &str,
    install_kind: InstallKind,
) -> Result<Option<UpdateReleaseInfo>, UpdateError> {
    let api_url = format!("https://api.github.com/repos/{GITHUB_REPO}/releases/latest");
    check_latest_release_from_url(&api_url, current_version, install_kind)
}

/// Checks a specified GitHub-compatible Release API endpoint for a newer version.
pub fn check_latest_release_from_url(
    api_url: &str,
    current_version: &str,
    install_kind: InstallKind,
) -> Result<Option<UpdateReleaseInfo>, UpdateError> {
    let user_agent = format!("ClipVertex/{current_version}");
    let json_text = http_get_text(api_url, &user_agent, Some("application/vnd.github+json"))?;
    let release: GitHubRelease = serde_json::from_str(&json_text)
        .map_err(|e| UpdateError::new(format!("解析更新元数据 JSON 失败: {e}")))?;

    if !is_newer_version(current_version, &release.tag_name) {
        return Ok(None);
    }

    let suffix = match install_kind {
        InstallKind::Installer => "-setup-x86_64.exe",
        InstallKind::Portable => "-portable-x86_64.zip",
    };

    let matched_asset = release
        .assets
        .iter()
        .find(|asset| asset.name.to_ascii_lowercase().ends_with(suffix))
        .ok_or_else(|| {
            UpdateError::new(format!(
                "发布 {} 中未找到适配当前安装方式的资源 (*{suffix})",
                release.tag_name
            ))
        })?;

    let sha_asset = release
        .assets
        .iter()
        .find(|asset| asset.name.eq_ignore_ascii_case("SHA256SUMS.txt"));

    let expected_sha256 = match sha_asset {
        Some(asset) => {
            let sums_text = http_get_text(&asset.browser_download_url, &user_agent, None)?;
            parse_sha256sums(&sums_text, &matched_asset.name)
        }
        None => None,
    };

    let normalized_version = release
        .tag_name
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_string();

    Ok(Some(UpdateReleaseInfo {
        version: normalized_version,
        tag_name: release.tag_name,
        html_url: release.html_url,
        notes: release.body.unwrap_or_default(),
        asset_name: matched_asset.name.clone(),
        download_url: matched_asset.browser_download_url.clone(),
        asset_size: matched_asset.size,
        expected_sha256,
        install_kind,
    }))
}

// ---------------------------------------------------------------------------
// Resumable downloader with automatic reconnect & SHA-256 verification
// ---------------------------------------------------------------------------

enum AttemptOutcome {
    Completed {
        downloaded: u64,
        total_bytes: Option<u64>,
    },
    Retry416Reset,
    TransientFailure {
        message: String,
        downloaded: u64,
        total_bytes: Option<u64>,
    },
    Fatal(UpdateError),
}

/// Downloads an update package to `dest_dir.join(file_name)` using `.part`
/// range resumption, automatic exponential backoff reconnection (up to 5 times),
/// cancellation polling, and SHA-256 verification.
pub fn download_update_resumable(
    url: &str,
    dest_dir: &Path,
    file_name: &str,
    expected_sha256: Option<&str>,
    cancel: &AtomicBool,
    on_event: impl FnMut(DownloadEvent),
) -> Result<PathBuf, UpdateError> {
    download_update_resumable_with_options(
        url,
        dest_dir,
        file_name,
        expected_sha256,
        cancel,
        &DownloadOptions::default(),
        on_event,
    )
}

/// Same as [`download_update_resumable`], with configurable retry delays and timeouts.
pub fn download_update_resumable_with_options(
    url: &str,
    dest_dir: &Path,
    file_name: &str,
    expected_sha256: Option<&str>,
    cancel: &AtomicBool,
    options: &DownloadOptions<'_>,
    mut on_event: impl FnMut(DownloadEvent),
) -> Result<PathBuf, UpdateError> {
    fs::create_dir_all(dest_dir).map_err(|e| UpdateError::new(format!("创建下载目录失败: {e}")))?;

    let final_path = dest_dir.join(file_name);
    let part_path = dest_dir.join(format!("{file_name}.part"));

    // Fast path: complete file already exists and matches expected digest (if any).
    if final_path.is_file() {
        match expected_sha256 {
            Some(expected) => match verify_file_sha256(&final_path, expected) {
                Ok(true) => return Ok(final_path),
                Ok(false) | Err(_) => {
                    let _ = fs::remove_file(&final_path);
                }
            },
            None => return Ok(final_path),
        }
    }

    if cancel.load(AtomicOrdering::Relaxed) {
        return Err(UpdateError::cancelled(part_path.is_file()));
    }

    let max_attempts = options.retry_delays.len() as u32;
    let mut attempt: u32 = 0;
    let mut retried_416 = false;

    loop {
        if cancel.load(AtomicOrdering::Relaxed) {
            return Err(UpdateError::cancelled(part_path.is_file()));
        }

        let offset = fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
        let outcome = run_download_attempt(
            url,
            &part_path,
            offset,
            expected_sha256,
            cancel,
            options,
            &mut on_event,
        );

        match outcome {
            AttemptOutcome::Completed {
                downloaded,
                total_bytes,
            } => {
                let _ = (downloaded, total_bytes);
                break;
            }
            AttemptOutcome::Retry416Reset => {
                if retried_416 {
                    return Err(UpdateError::new("服务器持续返回 416 Range Not Satisfiable"));
                }
                retried_416 = true;
                let _ = fs::remove_file(&part_path);
                continue;
            }
            AttemptOutcome::Fatal(err) => return Err(err),
            AttemptOutcome::TransientFailure {
                message,
                downloaded,
                total_bytes,
            } => {
                if attempt >= max_attempts {
                    return Err(UpdateError::resumable(format!(
                        "{message}（已重试 {max_attempts} 次）"
                    )));
                }
                attempt += 1;
                on_event(DownloadEvent::Reconnecting {
                    attempt,
                    max_attempts,
                    downloaded_bytes: downloaded,
                    total_bytes,
                });

                let delay = options.retry_delays[(attempt - 1) as usize];
                if !sleep_with_cancel(delay, cancel) {
                    return Err(UpdateError::cancelled(part_path.is_file()));
                }
            }
        }
    }

    on_event(DownloadEvent::Verifying);

    if let Some(expected) = expected_sha256 {
        match verify_file_sha256(&part_path, expected) {
            Ok(true) => {}
            Ok(false) => {
                let _ = fs::remove_file(&part_path);
                return Err(UpdateError::new(
                    "下载文件 SHA-256 校验不匹配，已删除损坏的分片文件，请重新下载",
                ));
            }
            Err(e) => {
                return Err(UpdateError::resumable(format!("SHA-256 校验失败: {e}")));
            }
        }
    }

    replace_file_atomic(&part_path, &final_path)
        .map_err(|e| UpdateError::resumable(format!("保存更新文件失败: {e}")))?;

    Ok(final_path)
}

fn run_download_attempt(
    url: &str,
    part_path: &Path,
    offset: u64,
    expected_sha256: Option<&str>,
    cancel: &AtomicBool,
    options: &DownloadOptions<'_>,
    on_event: &mut impl FnMut(DownloadEvent),
) -> AttemptOutcome {
    let range_header = (offset > 0).then(|| format!("Range: bytes={offset}-"));
    let mut headers = Vec::new();
    if let Some(ref rh) = range_header {
        headers.push(rh.as_str());
    }

    let opened = match open_http_get_request(
        url,
        "ClipVertex-Updater",
        &headers,
        options.connect_timeout_ms,
        options.send_timeout_ms,
        options.receive_timeout_ms,
    ) {
        Ok(req) => req,
        Err(err) => {
            return AttemptOutcome::TransientFailure {
                message: err.message,
                downloaded: offset,
                total_bytes: None,
            };
        }
    };

    let status = match query_status_code(&opened.request) {
        Ok(code) => code,
        Err(err) => {
            return AttemptOutcome::TransientFailure {
                message: err.message,
                downloaded: offset,
                total_bytes: None,
            };
        }
    };

    if status == 403 || status == 429 {
        return AttemptOutcome::Fatal(UpdateError::rate_limited(
            format!("下载请求被限流或拒绝 (HTTP {status})"),
            part_path.is_file(),
        ));
    }

    if status == 416 {
        if let Some(expected) = expected_sha256 {
            if part_path.is_file() && verify_file_sha256(part_path, expected).unwrap_or(false) {
                let size = fs::metadata(part_path).map(|m| m.len()).unwrap_or(offset);
                return AttemptOutcome::Completed {
                    downloaded: size,
                    total_bytes: Some(size),
                };
            }
        }
        return AttemptOutcome::Retry416Reset;
    }

    let (mut file, mut downloaded, total_bytes) = if status == 206 && offset > 0 {
        let content_len = query_content_length(&opened.request);
        let total = query_total_from_content_range(&opened.request)
            .or_else(|| content_len.and_then(|cl| offset.checked_add(cl)));
        let file = match OpenOptions::new().create(true).append(true).open(part_path) {
            Ok(f) => f,
            Err(e) => {
                return AttemptOutcome::Fatal(UpdateError::resumable(format!(
                    "无法打开分片文件追加写入: {e}"
                )));
            }
        };
        (file, offset, total)
    } else if status == 200 {
        let total = query_content_length(&opened.request);
        let file = match OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(part_path)
        {
            Ok(f) => f,
            Err(e) => {
                return AttemptOutcome::Fatal(UpdateError::new(format!("无法创建分片文件: {e}")));
            }
        };
        (file, 0, total)
    } else if status == 408 || status >= 500 {
        return AttemptOutcome::TransientFailure {
            message: format!("服务器返回临时错误 (HTTP {status})"),
            downloaded: offset,
            total_bytes: None,
        };
    } else {
        return AttemptOutcome::Fatal(UpdateError::new(format!("下载失败，HTTP 状态码: {status}")));
    };

    let attempt_start = Instant::now();
    let mut attempt_bytes: u64 = 0;
    let mut last_emit = Instant::now() - PROGRESS_THROTTLE;
    let mut buf = [0u8; READ_BUFFER_BYTES];

    loop {
        if cancel.load(AtomicOrdering::Relaxed) {
            let _ = file.flush();
            return AttemptOutcome::Fatal(UpdateError::cancelled(true));
        }

        let mut bytes_read: u32 = 0;
        let read_res = unsafe {
            WinHttpReadData(
                opened.request.as_raw(),
                buf.as_mut_ptr().cast(),
                buf.len() as u32,
                &mut bytes_read,
            )
        };

        if cancel.load(AtomicOrdering::Relaxed) {
            let _ = file.flush();
            return AttemptOutcome::Fatal(UpdateError::cancelled(true));
        }

        if let Err(err) = read_res {
            let _ = file.flush();
            return AttemptOutcome::TransientFailure {
                message: format!("读取下载数据流中断: {err}"),
                downloaded,
                total_bytes,
            };
        }

        if bytes_read == 0 {
            if let Err(e) = file.flush() {
                return AttemptOutcome::Fatal(UpdateError::resumable(format!(
                    "刷新下载缓存失败: {e}"
                )));
            }
            if let Some(total) = total_bytes {
                if downloaded < total {
                    return AttemptOutcome::TransientFailure {
                        message: format!("连接提前断开（已下载 {downloaded} / {total} 字节）"),
                        downloaded,
                        total_bytes,
                    };
                }
            }
            let elapsed_secs = attempt_start.elapsed().as_secs_f64();
            let speed_bps = compute_speed_bps(attempt_bytes, elapsed_secs);
            on_event(DownloadEvent::Progress(DownloadProgress {
                downloaded_bytes: downloaded,
                total_bytes: total_bytes.or(Some(downloaded)),
                speed_bps,
            }));
            return AttemptOutcome::Completed {
                downloaded,
                total_bytes,
            };
        }

        let n = bytes_read as usize;
        if let Err(e) = file.write_all(&buf[..n]) {
            let _ = file.flush();
            return AttemptOutcome::Fatal(UpdateError::resumable(format!(
                "写入本地分片文件失败: {e}"
            )));
        }

        downloaded += n as u64;
        attempt_bytes += n as u64;

        let is_complete = total_bytes.is_some_and(|total| downloaded >= total);
        if is_complete || last_emit.elapsed() >= PROGRESS_THROTTLE {
            let elapsed_secs = attempt_start.elapsed().as_secs_f64();
            let speed_bps = compute_speed_bps(attempt_bytes, elapsed_secs);
            on_event(DownloadEvent::Progress(DownloadProgress {
                downloaded_bytes: downloaded,
                total_bytes,
                speed_bps,
            }));
            last_emit = Instant::now();
        }
    }
}

fn compute_speed_bps(bytes: u64, elapsed_secs: f64) -> u64 {
    if elapsed_secs <= 0.001 {
        bytes
    } else {
        (bytes as f64 / elapsed_secs) as u64
    }
}

/// Sleeps for `duration` while polling `cancel` every 100ms. Returns `false` if cancelled.
fn sleep_with_cancel(duration: Duration, cancel: &AtomicBool) -> bool {
    let deadline = Instant::now() + duration;
    let poll_step = Duration::from_millis(100);
    loop {
        if cancel.load(AtomicOrdering::Relaxed) {
            return false;
        }
        let now = Instant::now();
        if now >= deadline {
            return true;
        }
        let remaining = deadline - now;
        std::thread::sleep(remaining.min(poll_step));
    }
}

fn replace_file_atomic(src: &Path, dst: &Path) -> Result<(), String> {
    let src_w = to_wide_null(&src.to_string_lossy());
    let dst_w = to_wide_null(&dst.to_string_lossy());
    unsafe {
        MoveFileExW(
            PCWSTR(src_w.as_ptr()),
            PCWSTR(dst_w.as_ptr()),
            MOVEFILE_REPLACE_EXISTING,
        )
    }
    .map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// Install executors
// ---------------------------------------------------------------------------

/// Launches the downloaded NSIS installer executable.
pub fn launch_installer_update(installer_path: &Path) -> Result<(), String> {
    if !installer_path.is_file() {
        return Err(format!("安装包文件不存在: {}", installer_path.display()));
    }
    Command::new(installer_path)
        .spawn()
        .map_err(|e| format!("启动安装程序失败: {e}"))?;
    Ok(())
}

/// Extracts a portable update zip, verifies directory writability, and spawns
/// a hidden one-shot PowerShell script (`CREATE_NO_WINDOW`) that waits for
/// `current_pid` to exit, replaces `current_exe`, restarts the new binary, and
/// cleans up temporary files.
pub fn launch_portable_self_update(
    zip_path: &Path,
    current_exe: &Path,
    current_pid: u32,
) -> Result<(), String> {
    if !zip_path.is_file() {
        return Err(format!("便携版更新压缩包不存在: {}", zip_path.display()));
    }

    let target_dir = current_exe
        .parent()
        .ok_or_else(|| "无法确定当前程序所在目录".to_string())?;
    verify_dir_writable(target_dir, current_pid)?;

    let update_root = std::env::temp_dir().join("ClipVertex-update");
    let extract_dir = update_root.join(format!("extract-{current_pid}"));
    if extract_dir.exists() {
        let _ = fs::remove_dir_all(&extract_dir);
    }
    fs::create_dir_all(&extract_dir).map_err(|e| format!("创建临时解压目录失败: {e}"))?;

    extract_zip_with_fallback(zip_path, &extract_dir)?;

    let new_exe = find_exe_in_dir(&extract_dir, "ClipVertex.exe")
        .ok_or_else(|| "更新包中未找到 ClipVertex.exe".to_string())?;
    let exe_meta =
        fs::metadata(&new_exe).map_err(|e| format!("读取新版可执行文件属性失败: {e}"))?;
    if exe_meta.len() == 0 {
        return Err("更新包中的 ClipVertex.exe 大小为 0".to_string());
    }

    let script_path = update_root.join(format!("apply-update-{current_pid}.ps1"));
    write_self_update_script(&script_path)?;

    Command::new("powershell.exe")
        .arg("-NoProfile")
        .arg("-ExecutionPolicy")
        .arg("Bypass")
        .arg("-WindowStyle")
        .arg("Hidden")
        .arg("-File")
        .arg(&script_path)
        .arg("-TargetPid")
        .arg(current_pid.to_string())
        .arg("-NewExe")
        .arg(&new_exe)
        .arg("-CurrentExe")
        .arg(current_exe)
        .arg("-ExtractDir")
        .arg(&extract_dir)
        .arg("-ZipPath")
        .arg(zip_path)
        .arg("-SelfScript")
        .arg(&script_path)
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn()
        .map_err(|e| format!("启动自更新脚本失败: {e}"))?;

    Ok(())
}

fn verify_dir_writable(dir: &Path, pid: u32) -> Result<(), String> {
    let probe = dir.join(format!(".clipvertex_write_probe_{pid}.tmp"));
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .map_err(|e| {
            format!(
                "目标目录不可写 ({})，请以管理员身份运行或改用安装包更新: {e}",
                dir.display()
            )
        })?;
    drop(file);
    let _ = fs::remove_file(&probe);
    Ok(())
}

fn extract_zip_with_fallback(zip_path: &Path, extract_dir: &Path) -> Result<(), String> {
    let tar_ok = Command::new("tar.exe")
        .arg("-xf")
        .arg(zip_path)
        .arg("-C")
        .arg(extract_dir)
        .creation_flags(CREATE_NO_WINDOW.0)
        .output()
        .is_ok_and(|out| out.status.success());

    if tar_ok && find_exe_in_dir(extract_dir, "ClipVertex.exe").is_some() {
        return Ok(());
    }

    let ps_out = Command::new("powershell.exe")
        .arg("-NoProfile")
        .arg("-Command")
        .arg("Expand-Archive -LiteralPath $env:CLIPVERTEX_ZIP -DestinationPath $env:CLIPVERTEX_DEST -Force")
        .env("CLIPVERTEX_ZIP", zip_path)
        .env("CLIPVERTEX_DEST", extract_dir)
        .creation_flags(CREATE_NO_WINDOW.0)
        .output()
        .map_err(|e| format!("调用 PowerShell 解压更新包失败: {e}"))?;

    if !ps_out.status.success() {
        let stderr = String::from_utf8_lossy(&ps_out.stderr);
        return Err(format!("解压便携版更新包失败: {stderr}"));
    }

    Ok(())
}

fn find_exe_in_dir(dir: &Path, target_name: &str) -> Option<PathBuf> {
    let direct = dir.join(target_name);
    if direct.is_file() {
        return Some(direct);
    }
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if name.eq_ignore_ascii_case(target_name) {
                    return Some(path);
                }
            }
        } else if path.is_dir() {
            if let Some(found) = find_exe_in_dir(&path, target_name) {
                return Some(found);
            }
        }
    }
    None
}

fn write_self_update_script(script_path: &Path) -> Result<(), String> {
    let script = r#"param(
    [int]$TargetPid,
    [string]$NewExe,
    [string]$CurrentExe,
    [string]$ExtractDir,
    [string]$ZipPath,
    [string]$SelfScript
)
$ErrorActionPreference = 'Stop'

for ($i = 0; $i -lt 60; $i++) {
    $proc = Get-Process -Id $TargetPid -ErrorAction SilentlyContinue
    if (-not $proc) { break }
    Start-Sleep -Milliseconds 250
}

$backupExe = "$CurrentExe.old"
$replaced = $false
for ($i = 0; $i -lt 20; $i++) {
    try {
        if (Test-Path -LiteralPath $backupExe) {
            Remove-Item -LiteralPath $backupExe -Force -ErrorAction SilentlyContinue
        }
        if (Test-Path -LiteralPath $CurrentExe) {
            Move-Item -LiteralPath $CurrentExe -Destination $backupExe -Force
        }
        Copy-Item -LiteralPath $NewExe -Destination $CurrentExe -Force
        $replaced = $true
        break
    } catch {
        Start-Sleep -Milliseconds 250
    }
}

if (-not $replaced) {
    if ((Test-Path -LiteralPath $backupExe) -and -not (Test-Path -LiteralPath $CurrentExe)) {
        Move-Item -LiteralPath $backupExe -Destination $CurrentExe -Force -ErrorAction SilentlyContinue
    }
    exit 1
}

Remove-Item -LiteralPath $backupExe -Force -ErrorAction SilentlyContinue
Start-Process -FilePath $CurrentExe -WorkingDirectory (Split-Path -Parent $CurrentExe)
Remove-Item -LiteralPath $ExtractDir -Recurse -Force -ErrorAction SilentlyContinue
Remove-Item -LiteralPath $ZipPath -Force -ErrorAction SilentlyContinue
Remove-Item -LiteralPath $SelfScript -Force -ErrorAction SilentlyContinue
"#;

    let mut file = File::create(script_path).map_err(|e| format!("写入自更新脚本失败: {e}"))?;
    file.write_all(script.as_bytes())
        .map_err(|e| format!("写入自更新脚本内容失败: {e}"))?;
    Ok(())
}
