mod common;

use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::TempDir;
use domain::database::DatabaseService;
use domain::lan_crypto;
use domain::lan_sync::{sniff_image, LanEvent, LanSyncOptions, LanSyncServer};
use domain::models::{ClipboardItem, ItemType};
use domain::APP_VERSION;

fn start_server(
    db: Arc<DatabaseService>,
    auto_mask: bool,
    pin: Option<&str>,
    max_connections: usize,
    timeout: Duration,
) -> LanSyncServer {
    let options = LanSyncOptions {
        bind_ip: "127.0.0.1".to_string(),
        advertise_ip: "127.0.0.1".to_string(),
        preferred_port: 0,
        auto_mask,
        lan_peer_pin: pin.map(|p| p.to_string()),
        max_connections,
        request_timeout: timeout,
        udp_bind_ip: "127.0.0.1".to_string(),
        udp_port: 0,
    };
    let callback: Arc<dyn Fn(LanEvent) + Send + Sync> = Arc::new(|_| {});
    LanSyncServer::start_with_options(options, db, callback).expect("start server")
}

fn send_raw(port: u16, request: &[u8]) -> Vec<u8> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("timeout");
    stream.write_all(request).expect("write");
    let mut response = Vec::new();
    let _ = stream.read_to_end(&mut response);
    response
}

fn http_request(
    port: u16,
    method: &str,
    path: &str,
    token: Option<&str>,
    extra_headers: &[(&str, String)],
    body: &[u8],
) -> Vec<u8> {
    let mut request = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\n");
    if let Some(token) = token {
        request.push_str(&format!("X-ClipVertex-Token: {token}\r\n"));
    }
    for (key, value) in extra_headers {
        request.push_str(&format!("{key}: {value}\r\n"));
    }
    request.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
    let mut bytes = request.into_bytes();
    bytes.extend_from_slice(body);
    send_raw(port, &bytes)
}

fn body_text(response: &[u8]) -> String {
    String::from_utf8_lossy(response).into_owned()
}

#[test]
fn unauthenticated_huge_body_is_rejected_immediately() {
    let dir = TempDir::new("auth");
    let db = Arc::new(DatabaseService::open(&dir).expect("db"));
    let mut server = start_server(db, true, None, 16, Duration::from_secs(3));

    let request = "POST /api/text HTTP/1.1\r\nHost: localhost\r\nContent-Length: 15000000\r\n\r\n";
    let started = Instant::now();
    let response = send_raw(server.active_port, request.as_bytes());
    let text = body_text(&response);
    assert!(text.contains("403 Forbidden"), "got: {text}");
    assert!(started.elapsed() < Duration::from_secs(2));
    server.stop();
}

#[test]
fn authorized_text_is_stored_with_original_whitespace() {
    let dir = TempDir::new("text");
    let db = Arc::new(DatabaseService::open(&dir).expect("db"));
    let mut server = start_server(db.clone(), true, None, 16, Duration::from_secs(3));

    let payload = "  indented first line\n\tsecond line  ";
    let response = http_request(
        server.active_port,
        "POST",
        "/api/text",
        Some(&server.session_token),
        &[],
        payload.as_bytes(),
    );
    assert!(body_text(&response).contains("200 OK"));

    let items = db.get_recent_items("", "all", 50).expect("query");
    let stored = items
        .iter()
        .find(|item| item.content == payload)
        .expect("payload stored verbatim");
    assert_eq!(stored.item_type, ItemType::Text);
    server.stop();
}

#[test]
fn truncated_body_returns_400() {
    let dir = TempDir::new("truncated");
    let db = Arc::new(DatabaseService::open(&dir).expect("db"));
    let server = start_server(db, true, None, 16, Duration::from_secs(3));

    let mut stream = TcpStream::connect(("127.0.0.1", server.active_port)).expect("connect");
    let head = format!(
        "POST /api/text HTTP/1.1\r\nHost: localhost\r\nX-ClipVertex-Token: {}\r\nContent-Length: 100\r\n\r\nshort",
        server.session_token
    );
    stream.write_all(head.as_bytes()).expect("write");
    stream.shutdown(Shutdown::Write).expect("shutdown write");
    let mut response = String::new();
    stream.read_to_string(&mut response).expect("read");
    assert!(response.contains("400 Bad Request"), "got: {response}");
}

#[test]
fn image_magic_is_enforced_and_served_by_id() {
    let dir = TempDir::new("image");
    let db = Arc::new(DatabaseService::open(&dir).expect("db"));
    let mut server = start_server(db.clone(), true, None, 16, Duration::from_secs(3));

    let bad = http_request(
        server.active_port,
        "POST",
        "/api/image",
        Some(&server.session_token),
        &[],
        b"this is not an image",
    );
    assert!(body_text(&bad).contains("400 Bad Request"));

    let png: Vec<u8> = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3, 4];
    let good = http_request(
        server.active_port,
        "POST",
        "/api/image",
        Some(&server.session_token),
        &[],
        &png,
    );
    assert!(body_text(&good).contains("200 OK"));

    let items = db.get_recent_items("", "all", 50).expect("query");
    let image = items
        .iter()
        .find(|item| item.item_type.is_image())
        .expect("image stored");
    assert!(image.content.starts_with("images/"));
    assert!(image.content.ends_with(".png"));
    assert!(!image.full_image_path.is_empty());

    let path = format!("/api/img?id={}&t={}", image.id, server.session_token);
    let response = http_request(server.active_port, "GET", &path, None, &[], &[]);
    let header = String::from_utf8_lossy(&response[..response.len().min(300)]).into_owned();
    assert!(header.contains("200 OK"), "got: {header}");
    assert!(header.contains("image/png"));
    assert!(header.contains("X-Content-Type-Options: nosniff"));
    server.stop();
}

#[test]
fn auto_mask_masks_text_and_ocr_text() {
    let dir = TempDir::new("mask");
    let db = Arc::new(DatabaseService::open(&dir).expect("db"));

    let mut text = ClipboardItem {
        item_type: ItemType::Text,
        content: "password=SuperSecret123".to_string(),
        summary: "password=SuperSecret123".to_string(),
        ..Default::default()
    };
    db.insert_item(&mut text).expect("insert text");

    let mut image = ClipboardItem {
        item_type: ItemType::Image,
        content: "images/ocr.png".to_string(),
        summary: "shot".to_string(),
        ocr_text: "联系电话 13812345678".to_string(),
        ..Default::default()
    };
    db.insert_item(&mut image).expect("insert image");

    let mut server = start_server(db, true, None, 16, Duration::from_secs(3));
    let response = http_request(
        server.active_port,
        "GET",
        "/api/items",
        Some(&server.session_token),
        &[],
        &[],
    );
    let text = body_text(&response);
    assert!(!text.contains("SuperSecret123"), "content must be masked");
    assert!(!text.contains("13812345678"), "ocr text must be masked");
    assert!(text.contains("138••••5678"), "masked ocr visible");
    server.stop();
}

#[test]
fn web_page_uses_text_content_only_and_modern_auth_headers() {
    let dir = TempDir::new("html");
    let db = Arc::new(DatabaseService::open(&dir).expect("db"));
    let mut server = start_server(db, true, None, 16, Duration::from_secs(3));
    let response = http_request(
        server.active_port,
        "GET",
        "/",
        Some(&server.session_token),
        &[],
        &[],
    );
    let html = body_text(&response);
    assert!(html.contains("200 OK"));
    assert!(html.contains("textContent"));
    assert!(!html.contains("innerHTML"));
    assert!(html.contains(&format!("v{APP_VERSION}")));
    assert!(html.contains("'X-ClipVertex-Token':TOKEN"));
    assert!(!html.contains("/api/items?t="));
    assert!(!html.contains("/api/text?t="));
    assert!(!html.contains("/api/image?t="));
    assert!(html.contains("el.value;if(!val||!val.trim())return;"));
    assert!(html.contains("if(!r.ok)return;"));
    assert!(html.contains("execCommand('copy')"));
    server.stop();
}

#[test]
fn chunked_and_oversized_bodies_are_rejected() {
    let dir = TempDir::new("limits");
    let db = Arc::new(DatabaseService::open(&dir).expect("db"));
    let mut server = start_server(db, true, None, 16, Duration::from_secs(3));

    let chunked = http_request(
        server.active_port,
        "POST",
        "/api/text",
        Some(&server.session_token),
        &[("Transfer-Encoding", "chunked".to_string())],
        b"",
    );
    assert!(body_text(&chunked).contains("501 Not Implemented"));

    let oversized = format!(
        "POST /api/text HTTP/1.1\r\nHost: localhost\r\nX-ClipVertex-Token: {}\r\nContent-Length: 20000000\r\n\r\n",
        server.session_token
    );
    let response = send_raw(server.active_port, oversized.as_bytes());
    assert!(body_text(&response).contains("413 Payload Too Large"));
    server.stop();
}

#[test]
fn connection_limit_returns_503() {
    let dir = TempDir::new("connlimit");
    let db = Arc::new(DatabaseService::open(&dir).expect("db"));
    let mut server = start_server(db, true, None, 1, Duration::from_secs(3));

    // Occupy the single worker with a half-sent header.
    let mut slow = TcpStream::connect(("127.0.0.1", server.active_port)).expect("slow connect");
    slow.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n")
        .expect("partial write");
    let wait_started = Instant::now();
    while server.active_connection_count() == 0 {
        assert!(
            wait_started.elapsed() < Duration::from_secs(2),
            "slow connection was never accepted"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    let response = http_request(
        server.active_port,
        "GET",
        "/",
        Some(&server.session_token),
        &[],
        &[],
    );
    assert!(body_text(&response).contains("503 Service Unavailable"));

    drop(slow);
    server.stop();
}

#[test]
fn weak_or_missing_peer_pin_disables_udp() {
    let dir = TempDir::new("pin");
    let db = Arc::new(DatabaseService::open(&dir).expect("db"));

    let without_pin = start_server(db.clone(), true, None, 16, Duration::from_secs(2));
    assert!(!without_pin.udp_enabled());

    let options = LanSyncOptions {
        bind_ip: "127.0.0.1".to_string(),
        preferred_port: 0,
        lan_peer_pin: Some("abc".to_string()),
        ..Default::default()
    };
    let callback: Arc<dyn Fn(LanEvent) + Send + Sync> = Arc::new(|_| {});
    let result = LanSyncServer::start_with_options(options, db, callback);
    assert!(result.is_err(), "weak PIN must refuse to start");
}

#[test]
fn udp_peer_packet_is_ingested() {
    let dir = TempDir::new("udp");
    let db = Arc::new(DatabaseService::open(&dir).expect("db"));
    let mut server = start_server(db.clone(), true, Some("123456"), 16, Duration::from_secs(2));
    assert!(server.udp_enabled());
    let addr = server.udp_local_addr().expect("udp addr");

    let packet = lan_crypto::encrypt_peer_packet("udp peer payload", "123456", "other-peer")
        .expect("encrypt");
    let sender = UdpSocket::bind("127.0.0.1:0").expect("bind udp sender");
    sender.send_to(&packet, addr).expect("send udp");

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut found = false;
    while Instant::now() < deadline {
        if let Ok(items) = db.get_recent_items("", "all", 50) {
            if items.iter().any(|item| item.content == "udp peer payload") {
                found = true;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(found, "UDP packet should be ingested");
    server.stop();
}

#[test]
fn copybox_token_header_duplicate_content_length_and_missing_image_404() {
    let dir = TempDir::new("http_edge");
    let db = Arc::new(DatabaseService::open(&dir).expect("db"));

    let mut missing_img = ClipboardItem {
        item_type: ItemType::Image,
        content: "images/does_not_exist.png".to_string(),
        summary: "missing".to_string(),
        ..Default::default()
    };
    db.insert_item(&mut missing_img)
        .expect("insert missing img");

    let mut server = start_server(db, true, None, 16, Duration::from_secs(3));

    // Legacy X-CopyBox-Token header must authenticate.
    let copybox_ok = http_request(
        server.active_port,
        "GET",
        "/api/items",
        None,
        &[("X-CopyBox-Token", server.session_token.clone())],
        &[],
    );
    assert!(body_text(&copybox_ok).contains("200 OK"));

    // Duplicate Content-Length header must be rejected with 400 Bad Request.
    let dup_cl = http_request(
        server.active_port,
        "POST",
        "/api/text",
        Some(&server.session_token),
        &[("Content-Length", "5".to_string())],
        b"hello",
    );
    assert!(body_text(&dup_cl).contains("400 Bad Request"));

    // Missing image file on disk must return 404 Not Found.
    let img_404 = http_request(
        server.active_port,
        "GET",
        &format!("/api/img?id={}&t={}", missing_img.id, server.session_token),
        None,
        &[],
        &[],
    );
    assert!(body_text(&img_404).contains("404 Not Found"));
    server.stop();
}

#[test]
fn sniff_image_validates_bmp_strictly() {
    assert!(sniff_image(b"BM25 fake text header that is long enough").is_none());
    assert!(sniff_image(b"BMshort").is_none());

    // Valid minimal 26-byte BMP with reserved bytes = 0 and DIB size = 40.
    let mut valid_bmp = vec![0u8; 26];
    valid_bmp[0] = b'B';
    valid_bmp[1] = b'M';
    valid_bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
    assert_eq!(sniff_image(&valid_bmp), Some(("bmp", "image/bmp")));

    // Non-zero reserved bytes or bogus DIB size must fail.
    let mut bad_reserved = valid_bmp.clone();
    bad_reserved[6] = 1;
    assert!(sniff_image(&bad_reserved).is_none());

    let mut bad_dib = valid_bmp;
    bad_dib[14..18].copy_from_slice(&999u32.to_le_bytes());
    assert!(sniff_image(&bad_dib).is_none());
}

#[test]
fn udp_bind_failure_emits_status_and_rate_limiter_blocks_flood() {
    let dir = TempDir::new("udp_guard");
    let db = Arc::new(DatabaseService::open(&dir).expect("db"));

    // Occupy a UDP port so start_udp fails to bind and emits LanEvent::Status.
    let occupier = UdpSocket::bind("127.0.0.1:0").expect("bind occupier");
    let occupied_port = occupier.local_addr().expect("addr").port();
    let statuses: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let statuses_clone = statuses.clone();
    let callback: Arc<dyn Fn(LanEvent) + Send + Sync> = Arc::new(move |ev| {
        if let LanEvent::Status(msg) = ev {
            statuses_clone.lock().expect("lock").push(msg);
        }
    });
    let options = LanSyncOptions {
        bind_ip: "127.0.0.1".to_string(),
        preferred_port: 0,
        lan_peer_pin: Some("123456".to_string()),
        udp_bind_ip: "127.0.0.1".to_string(),
        udp_port: occupied_port,
        ..Default::default()
    };
    let mut failed_udp_srv =
        LanSyncServer::start_with_options(options, db.clone(), callback).expect("http starts");
    assert!(!failed_udp_srv.udp_enabled());
    assert!(!statuses.lock().expect("lock").is_empty());
    failed_udp_srv.stop();
    drop(occupier);

    // Rate limiting: flooding bad packets from localhost drops later packets before PBKDF2.
    let mut server = start_server(db.clone(), true, Some("123456"), 16, Duration::from_secs(2));
    let addr = server.udp_local_addr().expect("udp addr");
    let sender = UdpSocket::bind("127.0.0.1:0").expect("sender");
    for _ in 0..25 {
        let _ = sender.send_to(b"CBV4_garbage_packet", addr);
    }
    std::thread::sleep(Duration::from_millis(80));
    let valid_packet =
        lan_crypto::encrypt_peer_packet("blocked after flood", "123456", "flooder").expect("enc");
    sender.send_to(&valid_packet, addr).expect("send valid");
    std::thread::sleep(Duration::from_millis(120));
    let items = db.get_recent_items("", "all", 50).expect("query");
    assert!(
        !items.iter().any(|i| i.content == "blocked after flood"),
        "flooded IP should be rate-limited within the window"
    );
    server.stop();
}

#[test]
fn stop_returns_promptly_even_with_open_idle_connection() {
    let dir = TempDir::new("stop_fast");
    let db = Arc::new(DatabaseService::open(&dir).expect("db"));
    let mut server = start_server(db, true, None, 4, Duration::from_secs(10));

    let _idle = TcpStream::connect(("127.0.0.1", server.active_port)).expect("idle connect");
    let started = Instant::now();
    server.stop();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "stop() must not hang waiting on idle client"
    );
}
