use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use win::updater::{
    check_latest_release_from_url, detect_install_kind, download_update_resumable_with_options,
    is_newer_version, launch_installer_update, launch_portable_self_update, parse_semver,
    parse_sha256sums, validate_safe_asset_name, validate_update_url, validate_zip_archive_entries,
    validate_zip_entry_name, verify_file_sha256, write_self_update_script, DownloadEvent,
    DownloadOptions, InstallKind, UpdateUrlPolicy,
};

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "clipvertex_updater_test_{prefix}_{}_{}_{}",
            std::process::id(),
            nanos,
            seq
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

fn read_http_request(stream: &mut TcpStream) -> Option<String> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 512];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() > 32 * 1024 {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    if buf.is_empty() {
        None
    } else {
        Some(String::from_utf8_lossy(&buf).into_owned())
    }
}

fn parse_request_path(raw: &str) -> String {
    raw.lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("/")
        .to_string()
}

fn parse_range_start(raw: &str) -> Option<usize> {
    for line in raw.lines() {
        let lower = line.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("range:") {
            let val = rest.trim();
            if let Some(bytes_spec) = val.strip_prefix("bytes=") {
                let start_str = bytes_spec.split('-').next()?.trim();
                return start_str.parse::<usize>().ok();
            }
        }
    }
    None
}

fn spawn_mock_server<F>(max_requests: usize, handler: F) -> (String, thread::JoinHandle<()>)
where
    F: Fn(TcpStream, String, usize) + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock http listener");
    let addr = listener.local_addr().expect("listener local addr");
    let base_url = format!("http://{addr}");
    let handler = Arc::new(handler);

    let handle = thread::spawn(move || {
        for idx in 0..max_requests {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let Some(req) = read_http_request(&mut stream) else {
                continue;
            };
            handler(stream, req, idx);
        }
    });

    (base_url, handle)
}

fn short_retry_options() -> DownloadOptions<'static> {
    static DELAYS: [Duration; 5] = [
        Duration::from_millis(10),
        Duration::from_millis(10),
        Duration::from_millis(10),
        Duration::from_millis(10),
        Duration::from_millis(10),
    ];
    DownloadOptions {
        retry_delays: &DELAYS,
        connect_timeout_ms: 3_000,
        send_timeout_ms: 3_000,
        receive_timeout_ms: 3_000,
        url_policy: UpdateUrlPolicy::AllowLoopbackHttp,
        require_sha256: true,
    }
}

// ---------------------------------------------------------------------------
// Pure function unit tests
// ---------------------------------------------------------------------------

#[test]
fn semver_parsing_and_comparison() {
    assert!(parse_semver("0.1.0").is_some());
    assert!(parse_semver("v0.2.0").is_some());
    assert!(parse_semver("V1.10.3-beta.2+build42").is_some());

    assert!(parse_semver("").is_none());
    assert!(parse_semver("0.2").is_none());
    assert!(parse_semver("0.2.0.1").is_none());
    assert!(parse_semver("v0.2.a").is_none());
    assert!(parse_semver("0.2.0-").is_none());
    assert!(parse_semver("0.2.0+").is_none());

    // Multi-digit comparison (avoid lexicographical bug 0.10.0 < 0.2.0).
    assert!(is_newer_version("0.2.0", "0.10.0"));
    assert!(is_newer_version("v0.2.0", "V0.10.0"));
    assert!(!is_newer_version("0.10.0", "0.2.0"));
    assert!(!is_newer_version("v0.2.0", "0.2.0"));

    // Pre-release precedence per SemVer 2.0.
    assert!(is_newer_version("0.2.0-beta.1", "0.2.0"));
    assert!(!is_newer_version("0.2.0", "0.2.0-beta.1"));
    assert!(is_newer_version("0.2.0-beta.2", "0.2.0-beta.10"));
    assert!(is_newer_version("0.2.0-alpha.1", "0.2.0-beta.1"));
    assert!(is_newer_version("0.2.0-1", "0.2.0-alpha"));

    // Build metadata ignored.
    assert!(!is_newer_version("0.2.0+build1", "0.2.0+build2"));
}

#[test]
fn sha256sums_parsing_and_file_verification() {
    let digest_a = "A".repeat(64);
    let digest_b = "0123456789abcdef".repeat(4);
    let content = format!(
        "\u{feff}# comment\n{digest_a}  ClipVertex-v0.2.0-setup-x86_64.exe\r\n{digest_b} *ClipVertex-v0.2.0-portable-x86_64.zip\r\nbadhash  other.zip\r\n"
    );

    assert_eq!(
        parse_sha256sums(&content, "clipvertex-v0.2.0-setup-x86_64.exe"),
        Some("a".repeat(64))
    );
    assert_eq!(
        parse_sha256sums(&content, "ClipVertex-v0.2.0-portable-x86_64.zip"),
        Some(digest_b.clone())
    );
    assert_eq!(parse_sha256sums(&content, "other.zip"), None);
    assert_eq!(parse_sha256sums(&content, "missing.zip"), None);

    let dir = TempDirGuard::new("verify_sha256");
    let file_path = dir.path().join("sample.bin");
    let payload = b"ClipVertex updater verification payload";
    fs::write(&file_path, payload).unwrap();

    let expected = sha256_hex(payload);
    assert_eq!(verify_file_sha256(&file_path, &expected), Ok(true));
    assert_eq!(
        verify_file_sha256(&file_path, &expected.to_ascii_uppercase()),
        Ok(true)
    );
    assert_eq!(verify_file_sha256(&file_path, &"0".repeat(64)), Ok(false));
    assert!(verify_file_sha256(&file_path, "invalid").is_err());
}

#[test]
fn detect_install_kind_checks_uninstall_exe() {
    let dir = TempDirGuard::new("install_kind");
    assert_eq!(detect_install_kind(dir.path()), InstallKind::Portable);

    // A directory named uninstall.exe should not count as an uninstaller binary.
    let subdir = dir.path().join("uninstall.exe");
    fs::create_dir(&subdir).unwrap();
    assert_eq!(detect_install_kind(dir.path()), InstallKind::Portable);
    fs::remove_dir(&subdir).unwrap();

    fs::write(dir.path().join("uninstall.exe"), b"MZ").unwrap();
    assert_eq!(detect_install_kind(dir.path()), InstallKind::Installer);
}

// ---------------------------------------------------------------------------
// WinHTTP integration tests against local mock HTTP server
// ---------------------------------------------------------------------------

#[test]
fn winhttp_checks_latest_release_and_parses_sha256sums() {
    let exe_hash = "11".repeat(32);
    let zip_hash = "22".repeat(32);
    let sums_body = format!(
        "{exe_hash}  ClipVertex-v0.2.0-setup-x86_64.exe\n{zip_hash}  ClipVertex-v0.2.0-portable-x86_64.zip\n"
    );

    let base_url_slot: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let base_url_for_handler = Arc::clone(&base_url_slot);

    let (base_url, handle) = spawn_mock_server(4, move |mut stream, req, _| {
        let path = parse_request_path(&req);
        let base = base_url_for_handler.lock().unwrap().clone();
        if path == "/releases/latest" {
            let json = format!(
                r#"{{
                    "tag_name": "v0.2.0",
                    "html_url": "https://github.com/ISuuuu/ClipVertex/releases/tag/v0.2.0",
                    "body": "Release notes v0.2.0",
                    "assets": [
                        {{
                            "name": "ClipVertex-v0.2.0-setup-x86_64.exe",
                            "browser_download_url": "{base}/dl/setup.exe",
                            "size": 12345
                        }},
                        {{
                            "name": "ClipVertex-v0.2.0-portable-x86_64.zip",
                            "browser_download_url": "{base}/dl/portable.zip",
                            "size": 6789
                        }},
                        {{
                            "name": "SHA256SUMS.txt",
                            "browser_download_url": "{base}/dl/SHA256SUMS.txt",
                            "size": 200
                        }}
                    ]
                }}"#
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                json.len(),
                json
            );
            let _ = stream.write_all(resp.as_bytes());
        } else if path == "/dl/SHA256SUMS.txt" {
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sums_body.len(),
                sums_body
            );
            let _ = stream.write_all(resp.as_bytes());
        } else {
            let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
        }
    });
    *base_url_slot.lock().unwrap() = base_url.clone();

    let api_url = format!("{base_url}/releases/latest");
    let info_installer = check_latest_release_from_url(&api_url, "0.1.0", InstallKind::Installer)
        .expect("check installer release")
        .expect("expected update available");
    assert_eq!(info_installer.version, "0.2.0");
    assert_eq!(info_installer.tag_name, "v0.2.0");
    assert_eq!(info_installer.notes, "Release notes v0.2.0");
    assert_eq!(
        info_installer.asset_name,
        "ClipVertex-v0.2.0-setup-x86_64.exe"
    );
    assert_eq!(info_installer.asset_size, Some(12345));
    assert_eq!(info_installer.expected_sha256, Some(exe_hash));

    let info_portable = check_latest_release_from_url(&api_url, "0.1.0", InstallKind::Portable)
        .expect("check portable release")
        .expect("expected update available");
    assert_eq!(
        info_portable.asset_name,
        "ClipVertex-v0.2.0-portable-x86_64.zip"
    );
    assert_eq!(info_portable.expected_sha256, Some(zip_hash));

    handle.join().unwrap();
}

#[test]
fn winhttp_check_release_flags_rate_limit_403() {
    let (base_url, handle) = spawn_mock_server(1, |mut stream, _, _| {
        let _ = stream.write_all(
            b"HTTP/1.1 403 Forbidden\r\nContent-Length: 12\r\nConnection: close\r\n\r\nrate limited",
        );
    });

    let err = check_latest_release_from_url(
        &format!("{base_url}/releases/latest"),
        "0.1.0",
        InstallKind::Portable,
    )
    .expect_err("403 must return error");
    assert!(err.is_rate_limited);
    handle.join().unwrap();
}

#[test]
fn winhttp_full_download_and_sha256_verify() {
    let payload: Vec<u8> = (0..150_000).map(|i| (i % 251) as u8).collect();
    let expected = sha256_hex(&payload);
    let payload_clone = payload.clone();

    let (base_url, handle) = spawn_mock_server(1, move |mut stream, _, _| {
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            payload_clone.len()
        );
        let _ = stream.write_all(header.as_bytes());
        let _ = stream.write_all(&payload_clone);
    });

    let dir = TempDirGuard::new("full_download");
    let cancel = AtomicBool::new(false);
    let mut events = Vec::new();
    let final_path = download_update_resumable_with_options(
        &format!("{base_url}/pkg.zip"),
        dir.path(),
        "pkg.zip",
        Some(&expected),
        &cancel,
        &short_retry_options(),
        |ev| events.push(ev),
    )
    .expect("full download should succeed");

    assert_eq!(final_path, dir.path().join("pkg.zip"));
    assert!(!dir.path().join("pkg.zip.part").exists());
    assert_eq!(fs::read(&final_path).unwrap(), payload);
    assert!(events
        .iter()
        .any(|e| matches!(e, DownloadEvent::Progress(_))));
    assert!(events.iter().any(|e| matches!(e, DownloadEvent::Verifying)));

    handle.join().unwrap();
}

#[test]
fn winhttp_resumes_from_existing_part_via_range_206() {
    let payload: Vec<u8> = (0..80_000).map(|i| ((i * 7) % 256) as u8).collect();
    let expected = sha256_hex(&payload);
    let split_at = 30_000usize;

    let dir = TempDirGuard::new("resume_206");
    fs::write(dir.path().join("app.zip.part"), &payload[..split_at]).unwrap();

    let observed_range = Arc::new(Mutex::new(None));
    let observed_range_srv = Arc::clone(&observed_range);
    let payload_srv = payload.clone();

    let (base_url, handle) = spawn_mock_server(1, move |mut stream, req, _| {
        let range_start = parse_range_start(&req);
        *observed_range_srv.lock().unwrap() = range_start;
        let start = range_start.unwrap_or(0);
        let slice = &payload_srv[start..];
        let header = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            start,
            payload_srv.len() - 1,
            payload_srv.len(),
            slice.len()
        );
        let _ = stream.write_all(header.as_bytes());
        let _ = stream.write_all(slice);
    });

    let cancel = AtomicBool::new(false);
    let final_path = download_update_resumable_with_options(
        &format!("{base_url}/app.zip"),
        dir.path(),
        "app.zip",
        Some(&expected),
        &cancel,
        &short_retry_options(),
        |_| {},
    )
    .expect("resumed 206 download should succeed");

    assert_eq!(*observed_range.lock().unwrap(), Some(split_at));
    assert_eq!(fs::read(&final_path).unwrap(), payload);
    assert!(!dir.path().join("app.zip.part").exists());
    handle.join().unwrap();
}

#[test]
fn winhttp_falls_back_to_full_download_when_server_returns_200_for_range() {
    let payload = b"fresh-full-payload-replacing-stale-part".to_vec();
    let expected = sha256_hex(&payload);

    let dir = TempDirGuard::new("fallback_200");
    fs::write(dir.path().join("setup.exe.part"), b"stale-prefix-bytes").unwrap();

    let payload_srv = payload.clone();
    let (base_url, handle) = spawn_mock_server(1, move |mut stream, _, _| {
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            payload_srv.len()
        );
        let _ = stream.write_all(header.as_bytes());
        let _ = stream.write_all(&payload_srv);
    });

    let cancel = AtomicBool::new(false);
    let final_path = download_update_resumable_with_options(
        &format!("{base_url}/setup.exe"),
        dir.path(),
        "setup.exe",
        Some(&expected),
        &cancel,
        &short_retry_options(),
        |_| {},
    )
    .expect("200 fallback should overwrite part and succeed");

    assert_eq!(fs::read(&final_path).unwrap(), payload);
    handle.join().unwrap();
}

#[test]
fn winhttp_reconnects_after_mid_stream_disconnect_and_completes() {
    let payload: Vec<u8> = (0..120_000).map(|i| ((i * 13) % 256) as u8).collect();
    let expected = sha256_hex(&payload);
    let payload_srv = payload.clone();

    let (base_url, handle) = spawn_mock_server(2, move |mut stream, req, idx| {
        if idx == 0 {
            // Advertise full Content-Length, send only 40_000 bytes, then drop TCP socket.
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload_srv.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(&payload_srv[..40_000]);
            let _ = stream.flush();
            drop(stream);
        } else {
            let start = parse_range_start(&req).unwrap_or(0);
            let slice = &payload_srv[start..];
            let header = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                start,
                payload_srv.len() - 1,
                payload_srv.len(),
                slice.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(slice);
        }
    });

    let dir = TempDirGuard::new("reconnect");
    let cancel = AtomicBool::new(false);
    let mut events = Vec::new();
    let final_path = download_update_resumable_with_options(
        &format!("{base_url}/pkg.zip"),
        dir.path(),
        "pkg.zip",
        Some(&expected),
        &cancel,
        &short_retry_options(),
        |ev| events.push(ev),
    )
    .expect("download should recover after reconnect");

    assert_eq!(fs::read(&final_path).unwrap(), payload);
    assert!(events.iter().any(|ev| matches!(
        ev,
        DownloadEvent::Reconnecting {
            attempt: 1,
            max_attempts: 5,
            downloaded_bytes: 40_000,
            total_bytes: Some(120_000)
        }
    )));

    handle.join().unwrap();
}

#[test]
fn winhttp_cancel_preserves_part_file_and_marks_cancelled() {
    let total_len = 256 * 1024;
    let chunk = vec![0x5Au8; 64 * 1024];

    let (base_url, handle) = spawn_mock_server(1, move |mut stream, _, _| {
        let header =
            format!("HTTP/1.1 200 OK\r\nContent-Length: {total_len}\r\nConnection: close\r\n\r\n");
        let _ = stream.write_all(header.as_bytes());
        for _ in 0..4 {
            if stream.write_all(&chunk).is_err() {
                break;
            }
            let _ = stream.flush();
            thread::sleep(Duration::from_millis(60));
        }
    });

    let dir = TempDirGuard::new("cancel");
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_cb = Arc::clone(&cancel);

    let no_sha_opts = DownloadOptions {
        require_sha256: false,
        ..short_retry_options()
    };
    let err = download_update_resumable_with_options(
        &format!("{base_url}/large.exe"),
        dir.path(),
        "large.exe",
        None,
        &cancel,
        &no_sha_opts,
        move |ev| {
            if matches!(ev, DownloadEvent::Progress(_)) {
                cancel_cb.store(true, Ordering::Relaxed);
            }
        },
    )
    .expect_err("cancelled download must fail with UpdateError");

    assert!(err.is_cancelled);
    assert!(err.can_resume);
    assert!(dir.path().join("large.exe.part").is_file());
    assert!(!dir.path().join("large.exe").exists());

    handle.join().unwrap();
}

#[test]
fn winhttp_sha256_mismatch_deletes_corrupted_part() {
    let payload = b"corrupted-or-tampered-binary".to_vec();
    let wrong_hash = "f".repeat(64);
    let payload_srv = payload.clone();

    let (base_url, handle) = spawn_mock_server(1, move |mut stream, _, _| {
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            payload_srv.len()
        );
        let _ = stream.write_all(header.as_bytes());
        let _ = stream.write_all(&payload_srv);
    });

    let dir = TempDirGuard::new("sha_mismatch");
    let cancel = AtomicBool::new(false);
    let err = download_update_resumable_with_options(
        &format!("{base_url}/bad.exe"),
        dir.path(),
        "bad.exe",
        Some(&wrong_hash),
        &cancel,
        &short_retry_options(),
        |_| {},
    )
    .expect_err("SHA-256 mismatch must error");

    assert!(!err.is_cancelled);
    assert!(!dir.path().join("bad.exe.part").exists());
    assert!(!dir.path().join("bad.exe").exists());

    handle.join().unwrap();
}

#[test]
fn winhttp_check_release_up_to_date_returns_none() {
    let (base_url, handle) = spawn_mock_server(1, |mut stream, _, _| {
        let json = r#"{
            "tag_name": "v0.2.0",
            "html_url": "https://example.invalid/rel",
            "body": "notes",
            "assets": []
        }"#;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            json.len(),
            json
        );
        let _ = stream.write_all(resp.as_bytes());
    });

    let res = check_latest_release_from_url(
        &format!("{base_url}/releases/latest"),
        "0.2.0",
        InstallKind::Portable,
    )
    .expect("up to date check should succeed");
    assert!(res.is_none());

    handle.join().unwrap();
}

#[test]
fn winhttp_416_verifies_complete_part_or_resets_corrupted_part() {
    let payload = b"exact-416-payload-content".to_vec();
    let expected = sha256_hex(&payload);

    // Case 1: `.part` is already complete and matches SHA-256 -> 416 promotes `.part` directly.
    {
        let dir = TempDirGuard::new("416_valid");
        fs::write(dir.path().join("ok.zip.part"), &payload).unwrap();

        let (base_url, handle) = spawn_mock_server(1, |mut stream, _, _| {
            let _ = stream.write_all(
                b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        });

        let cancel = AtomicBool::new(false);
        let final_path = download_update_resumable_with_options(
            &format!("{base_url}/ok.zip"),
            dir.path(),
            "ok.zip",
            Some(&expected),
            &cancel,
            &short_retry_options(),
            |_| {},
        )
        .expect("416 with valid .part should succeed");
        assert_eq!(fs::read(&final_path).unwrap(), payload);
        assert!(!dir.path().join("ok.zip.part").exists());
        handle.join().unwrap();
    }

    // Case 2: `.part` is oversized/corrupted -> 416 deletes `.part` and downloads fresh from 0.
    {
        let dir = TempDirGuard::new("416_reset");
        fs::write(
            dir.path().join("reset.zip.part"),
            b"oversized-corrupted-part-file-content-much-longer",
        )
        .unwrap();

        let payload_srv = payload.clone();
        let (base_url, handle) = spawn_mock_server(2, move |mut stream, req, idx| {
            if idx == 0 {
                assert!(parse_range_start(&req).is_some());
                let _ = stream.write_all(
                    b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            } else {
                assert_eq!(parse_range_start(&req), None);
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload_srv.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&payload_srv);
            }
        });

        let cancel = AtomicBool::new(false);
        let final_path = download_update_resumable_with_options(
            &format!("{base_url}/reset.zip"),
            dir.path(),
            "reset.zip",
            Some(&expected),
            &cancel,
            &short_retry_options(),
            |_| {},
        )
        .expect("416 reset should redownload from 0 and succeed");
        assert_eq!(fs::read(&final_path).unwrap(), payload);
        handle.join().unwrap();
    }
}

#[test]
fn winhttp_fast_path_reuses_verified_final_file() {
    let dir = TempDirGuard::new("fast_path");
    let payload = b"already-downloaded-verified-payload".to_vec();
    let expected = sha256_hex(&payload);
    let existing = dir.path().join("cached.exe");
    fs::write(&existing, &payload).unwrap();

    let cancel = AtomicBool::new(false);
    let result = download_update_resumable_with_options(
        "http://127.0.0.1:9/unreachable",
        dir.path(),
        "cached.exe",
        Some(&expected),
        &cancel,
        &short_retry_options(),
        |_| {},
    )
    .expect("verified cached file should bypass network");
    assert_eq!(result, existing);
}

#[test]
fn winhttp_reconnect_exhaustion_preserves_part_and_marks_resumable() {
    let chunk = vec![0xABu8; 4096];
    let (base_url, handle) = spawn_mock_server(6, move |mut stream, _, _| {
        let header = "HTTP/1.1 200 OK\r\nContent-Length: 100000\r\nConnection: close\r\n\r\n";
        let _ = stream.write_all(header.as_bytes());
        let _ = stream.write_all(&chunk);
        let _ = stream.flush();
    });

    let dir = TempDirGuard::new("exhausted");
    let cancel = AtomicBool::new(false);
    let mut reconnect_attempts = Vec::new();
    let no_sha_opts = DownloadOptions {
        require_sha256: false,
        ..short_retry_options()
    };
    let err = download_update_resumable_with_options(
        &format!("{base_url}/drop.zip"),
        dir.path(),
        "drop.zip",
        None,
        &cancel,
        &no_sha_opts,
        |ev| {
            if let DownloadEvent::Reconnecting { attempt, .. } = ev {
                reconnect_attempts.push(attempt);
            }
        },
    )
    .expect_err("exhausted retries should return resumable error");

    assert!(err.can_resume);
    assert!(!err.is_cancelled);
    assert_eq!(reconnect_attempts, vec![1, 2, 3, 4, 5]);
    assert!(dir.path().join("drop.zip.part").is_file());

    handle.join().unwrap();
}

#[test]
fn launch_executors_validate_missing_files() {
    let dir = TempDirGuard::new("exec_validate");
    let missing = dir.path().join("nonexistent.exe");
    assert!(launch_installer_update(&missing).is_err());

    let missing_zip = dir.path().join("nonexistent.zip");
    let fake_exe = dir.path().join("ClipVertex.exe");
    assert!(launch_portable_self_update(&missing_zip, &fake_exe, std::process::id()).is_err());
}

fn build_synthetic_zip(entries: &[(&str, bool)]) -> Vec<u8> {
    let specs: Vec<(&str, u16, u32, u32)> = entries
        .iter()
        .map(|&(name, is_unix_symlink)| {
            if is_unix_symlink {
                (name, (3 << 8) | 20, 0o120_777 << 16, 0)
            } else {
                (name, 20, 0, 0)
            }
        })
        .collect();
    build_synthetic_zip_with_attrs(&specs)
}

fn build_synthetic_zip_with_attrs(entries: &[(&str, u16, u32, u32)]) -> Vec<u8> {
    let mut archive = Vec::new();
    let mut central_dir = Vec::new();

    for &(name, version_made_by, external_attr, uncompressed_size) in entries {
        let name_bytes = name.as_bytes();
        let local_offset = archive.len() as u32;

        // Local file header (30 bytes + name)
        archive.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        archive.extend_from_slice(&20u16.to_le_bytes()); // version needed
        archive.extend_from_slice(&0u16.to_le_bytes()); // flags
        archive.extend_from_slice(&0u16.to_le_bytes()); // compression (stored)
        archive.extend_from_slice(&0u16.to_le_bytes()); // mod time
        archive.extend_from_slice(&0u16.to_le_bytes()); // mod date
        archive.extend_from_slice(&0u32.to_le_bytes()); // crc32
        archive.extend_from_slice(&0u32.to_le_bytes()); // compressed size
        archive.extend_from_slice(&uncompressed_size.to_le_bytes()); // uncompressed size
        archive.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        archive.extend_from_slice(&0u16.to_le_bytes()); // extra len
        archive.extend_from_slice(name_bytes);

        // Central directory file header (46 bytes + name)
        central_dir.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central_dir.extend_from_slice(&version_made_by.to_le_bytes());
        central_dir.extend_from_slice(&20u16.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes());
        central_dir.extend_from_slice(&0u32.to_le_bytes());
        central_dir.extend_from_slice(&0u32.to_le_bytes());
        central_dir.extend_from_slice(&uncompressed_size.to_le_bytes());
        central_dir.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // disk number
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // internal attr
        central_dir.extend_from_slice(&external_attr.to_le_bytes());
        central_dir.extend_from_slice(&local_offset.to_le_bytes());
        central_dir.extend_from_slice(name_bytes);
    }

    let cd_offset = archive.len() as u32;
    let cd_size = central_dir.len() as u32;
    archive.extend_from_slice(&central_dir);

    // End of central directory (22 bytes)
    archive.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    archive.extend_from_slice(&0u16.to_le_bytes());
    archive.extend_from_slice(&0u16.to_le_bytes());
    archive.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    archive.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    archive.extend_from_slice(&cd_size.to_le_bytes());
    archive.extend_from_slice(&cd_offset.to_le_bytes());
    archive.extend_from_slice(&0u16.to_le_bytes());

    archive
}

#[test]
fn strict_policy_rejects_http_and_non_github_hosts() {
    assert!(validate_update_url(
        "https://api.github.com/repos/ISuuuu/ClipVertex/releases/latest",
        UpdateUrlPolicy::StrictGitHub
    )
    .is_ok());
    assert!(validate_update_url(
        "https://github.com/ISuuuu/ClipVertex/releases/download/v0.2.0/app.zip",
        UpdateUrlPolicy::StrictGitHub
    )
    .is_ok());
    assert!(validate_update_url(
        "https://objects.githubusercontent.com/github-production-release-asset-1/app.zip",
        UpdateUrlPolicy::StrictGitHub
    )
    .is_ok());
    assert!(validate_update_url(
        "https://release-assets.githubusercontent.com/app.zip",
        UpdateUrlPolicy::StrictGitHub
    )
    .is_ok());

    // Plaintext HTTP and non-GitHub hosts must be rejected under StrictGitHub.
    assert!(validate_update_url(
        "http://api.github.com/repos/ISuuuu/ClipVertex/releases/latest",
        UpdateUrlPolicy::StrictGitHub
    )
    .is_err());
    assert!(validate_update_url(
        "http://127.0.0.1:8080/releases/latest",
        UpdateUrlPolicy::StrictGitHub
    )
    .is_err());
    assert!(validate_update_url(
        "https://evil.example.com/ClipVertex-setup.exe",
        UpdateUrlPolicy::StrictGitHub
    )
    .is_err());
    assert!(validate_update_url(
        "https://github.com.attacker.tld/ClipVertex-setup.exe",
        UpdateUrlPolicy::StrictGitHub
    )
    .is_err());

    // Loopback policy allows loopback HTTP only, still rejects remote HTTP.
    assert!(validate_update_url(
        "http://127.0.0.1:8080/releases/latest",
        UpdateUrlPolicy::AllowLoopbackHttp
    )
    .is_ok());
    assert!(validate_update_url(
        "http://evil.example.com/releases/latest",
        UpdateUrlPolicy::AllowLoopbackHttp
    )
    .is_err());
}

#[test]
fn rejects_path_traversal_asset_name() {
    assert!(validate_safe_asset_name("ClipVertex-v0.2.0-setup-x86_64.exe").is_ok());
    assert!(validate_safe_asset_name("../evil.exe").is_err());
    assert!(validate_safe_asset_name("a/b.exe").is_err());
    assert!(validate_safe_asset_name("a\\b.exe").is_err());
    assert!(validate_safe_asset_name("C:evil.exe").is_err());
    assert!(validate_safe_asset_name("").is_err());
    assert!(validate_safe_asset_name(".").is_err());
    assert!(validate_safe_asset_name("..").is_err());
    assert!(validate_safe_asset_name("evil\0.exe").is_err());
}

#[test]
fn check_release_fails_when_sha256sums_missing_or_entry_missing() {
    // Case 1: SHA256SUMS.txt asset is missing from release.
    {
        let base_url_slot: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let base_url_for_handler = Arc::clone(&base_url_slot);
        let (base_url, handle) = spawn_mock_server(1, move |mut stream, _, _| {
            let base = base_url_for_handler.lock().unwrap().clone();
            let json = format!(
                r#"{{
                    "tag_name": "v0.2.0",
                    "html_url": "https://github.com/ISuuuu/ClipVertex/releases/tag/v0.2.0",
                    "assets": [
                        {{
                            "name": "ClipVertex-v0.2.0-portable-x86_64.zip",
                            "browser_download_url": "{base}/dl/portable.zip",
                            "size": 100
                        }}
                    ]
                }}"#
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                json.len(),
                json
            );
            let _ = stream.write_all(resp.as_bytes());
        });
        *base_url_slot.lock().unwrap() = base_url.clone();

        let err = check_latest_release_from_url(
            &format!("{base_url}/releases/latest"),
            "0.1.0",
            InstallKind::Portable,
        )
        .expect_err("missing SHA256SUMS.txt must fail");
        assert!(err.message.contains("SHA256SUMS.txt"));
        handle.join().unwrap();
    }

    // Case 2: SHA256SUMS.txt exists, but has no digest for the matched asset.
    {
        let base_url_slot: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let base_url_for_handler = Arc::clone(&base_url_slot);
        let (base_url, handle) = spawn_mock_server(2, move |mut stream, req, _| {
            let path = parse_request_path(&req);
            let base = base_url_for_handler.lock().unwrap().clone();
            if path == "/releases/latest" {
                let json = format!(
                    r#"{{
                        "tag_name": "v0.2.0",
                        "html_url": "https://github.com/ISuuuu/ClipVertex/releases/tag/v0.2.0",
                        "assets": [
                            {{
                                "name": "ClipVertex-v0.2.0-portable-x86_64.zip",
                                "browser_download_url": "{base}/dl/portable.zip",
                                "size": 100
                            }},
                            {{
                                "name": "SHA256SUMS.txt",
                                "browser_download_url": "{base}/dl/SHA256SUMS.txt",
                                "size": 90
                            }}
                        ]
                    }}"#
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    json.len(),
                    json
                );
                let _ = stream.write_all(resp.as_bytes());
            } else {
                let sums = format!("{}  other-file.zip\n", "aa".repeat(32));
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    sums.len(),
                    sums
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        *base_url_slot.lock().unwrap() = base_url.clone();

        let err = check_latest_release_from_url(
            &format!("{base_url}/releases/latest"),
            "0.1.0",
            InstallKind::Portable,
        )
        .expect_err("missing entry in SHA256SUMS.txt must fail");
        assert!(err.message.contains("SHA256SUMS.txt"));
        handle.join().unwrap();
    }
}

#[test]
fn download_rejects_missing_sha256_when_required_and_does_not_reuse_unverified_file() {
    let dir = TempDirGuard::new("require_sha_no_reuse");
    let unverified_file = dir.path().join("cached.exe");
    fs::write(&unverified_file, b"unverified-preexisting-binary").unwrap();

    let cancel = AtomicBool::new(false);
    let err = download_update_resumable_with_options(
        "http://127.0.0.1:9/unreachable",
        dir.path(),
        "cached.exe",
        None,
        &cancel,
        &short_retry_options(),
        |_| {},
    )
    .expect_err("missing SHA-256 must fail even if cached file exists");
    assert!(err.message.contains("SHA-256"));
}

#[test]
fn winhttp_follows_loopback_redirect_and_rejects_disallowed_redirect_target() {
    // Allowed relative redirect on loopback succeeds.
    {
        let payload = b"redirected-update-payload".to_vec();
        let expected = sha256_hex(&payload);
        let payload_srv = payload.clone();

        let (base_url, handle) = spawn_mock_server(2, move |mut stream, req, _| {
            let path = parse_request_path(&req);
            if path == "/start" {
                let _ = stream.write_all(
                    b"HTTP/1.1 302 Found\r\nLocation: /final/pkg.zip\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            } else {
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload_srv.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&payload_srv);
            }
        });

        let dir = TempDirGuard::new("redirect_ok");
        let cancel = AtomicBool::new(false);
        let final_path = download_update_resumable_with_options(
            &format!("{base_url}/start"),
            dir.path(),
            "pkg.zip",
            Some(&expected),
            &cancel,
            &short_retry_options(),
            |_| {},
        )
        .expect("loopback redirect should succeed");
        assert_eq!(fs::read(&final_path).unwrap(), payload);
        handle.join().unwrap();
    }

    // Disallowed non-loopback HTTP redirect target is rejected before connecting.
    {
        let (base_url, handle) = spawn_mock_server(1, move |mut stream, _, _| {
            let _ = stream.write_all(
                b"HTTP/1.1 302 Found\r\nLocation: http://evil.example.com/evil.exe\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        });

        let dir = TempDirGuard::new("redirect_reject");
        let cancel = AtomicBool::new(false);
        let dummy_sha = "aa".repeat(32);
        let err = download_update_resumable_with_options(
            &format!("{base_url}/start"),
            dir.path(),
            "pkg.exe",
            Some(&dummy_sha),
            &cancel,
            &short_retry_options(),
            |_| {},
        )
        .expect_err("redirect to non-loopback HTTP must be rejected");
        assert!(!err.can_resume);
        handle.join().unwrap();
    }
}

#[test]
fn validate_zip_entry_name_rejects_traversal_and_absolute_paths() {
    assert!(validate_zip_entry_name("ClipVertex.exe").is_ok());
    assert!(validate_zip_entry_name("sub/LICENSE").is_ok());

    for bad in [
        "",
        "   ",
        "../evil.exe",
        "a\\..\\..\\b",
        "/etc/passwd",
        "\\Windows\\System32\\evil.exe",
        "C:\\evil.exe",
        "\\\\srv\\share\\evil.exe",
        "bad\0name.exe",
        "bad\nname.exe",
    ] {
        assert!(
            validate_zip_entry_name(bad).is_err(),
            "expected '{bad}' to be rejected"
        );
    }
}

#[test]
fn validate_zip_archive_entries_accepts_valid_and_rejects_malicious_central_dir() {
    let dir = TempDirGuard::new("zip_cd_check");

    let valid_zip = dir.path().join("valid.zip");
    fs::write(
        &valid_zip,
        build_synthetic_zip(&[("ClipVertex.exe", false), ("LICENSE", false)]),
    )
    .unwrap();
    assert!(validate_zip_archive_entries(&valid_zip).is_ok());

    let traversal_zip = dir.path().join("traversal.zip");
    fs::write(
        &traversal_zip,
        build_synthetic_zip(&[("../../evil.exe", false)]),
    )
    .unwrap();
    assert!(validate_zip_archive_entries(&traversal_zip).is_err());

    let abs_zip = dir.path().join("abs.zip");
    fs::write(&abs_zip, build_synthetic_zip(&[("C:\\evil.exe", false)])).unwrap();
    assert!(validate_zip_archive_entries(&abs_zip).is_err());

    let dup_zip = dir.path().join("dup.zip");
    fs::write(
        &dup_zip,
        build_synthetic_zip(&[("ClipVertex.exe", false), ("clipvertex.exe", false)]),
    )
    .unwrap();
    assert!(validate_zip_archive_entries(&dup_zip).is_err());

    let symlink_zip = dir.path().join("symlink.zip");
    fs::write(
        &symlink_zip,
        build_synthetic_zip(&[("ClipVertex.exe", true)]),
    )
    .unwrap();
    assert!(validate_zip_archive_entries(&symlink_zip).is_err());

    let ntfs_reparse_zip = dir.path().join("ntfs_reparse.zip");
    fs::write(
        &ntfs_reparse_zip,
        build_synthetic_zip_with_attrs(&[("ClipVertex.exe", (10 << 8) | 20, 0x0400, 1024)]),
    )
    .unwrap();
    assert!(validate_zip_archive_entries(&ntfs_reparse_zip).is_err());

    let bomb_zip = dir.path().join("bomb.zip");
    fs::write(
        &bomb_zip,
        build_synthetic_zip_with_attrs(&[
            ("part1.bin", 20, 0, 300 * 1024 * 1024),
            ("part2.bin", 20, 0, 300 * 1024 * 1024),
        ]),
    )
    .unwrap();
    assert!(validate_zip_archive_entries(&bomb_zip).is_err());
}

#[test]
fn write_self_update_script_refuses_to_overwrite_existing_file() {
    let dir = TempDirGuard::new("script_create_new");
    let script_path = dir.path().join("apply-update.ps1");
    fs::write(&script_path, b"preexisting-sentinel").unwrap();

    assert!(write_self_update_script(&script_path).is_err());
    assert_eq!(fs::read(&script_path).unwrap(), b"preexisting-sentinel");
}
