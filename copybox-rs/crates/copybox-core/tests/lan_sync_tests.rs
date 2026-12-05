mod common;

use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

use copybox_core::database::DatabaseService;
use copybox_core::lan_crypto;
use copybox_core::lan_sync::{LanEvent, LanSyncOptions, LanSyncServer};
use copybox_core::models::{ClipboardItem, ItemType};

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
        request.push_str(&format!("X-CopyBox-Token: {token}\r\n"));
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
    let dir = common::temp_dir("auth");
    let db = Arc::new(DatabaseService::open(&dir).expect("db"));
    let mut server = start_server(db, true, None, 16, Duration::from_secs(3));

    let request = "POST /api/text HTTP/1.1\r\nHost: localhost\r\nContent-Length: 15000000\r\n\r\n";
    let started = Instant::now();
    let response = send_raw(server.active_port, request.as_bytes());
    let text = body_text(&response);
    assert!(text.contains("403 Forbidden"), "got: {text}");
    assert!(started.elapsed() < Duration::from_secs(2));
    server.stop();
    common::cleanup(&dir);
}

#[test]
fn authorized_text_is_stored_with_original_whitespace() {
    let dir = common::temp_dir("text");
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
    common::cleanup(&dir);
}

#[test]
fn truncated_body_returns_400() {
    let dir = common::temp_dir("truncated");
    let db = Arc::new(DatabaseService::open(&dir).expect("db"));
    let server = start_server(db, true, None, 16, Duration::from_secs(3));

    let mut stream = TcpStream::connect(("127.0.0.1", server.active_port)).expect("connect");
    let head = format!(
        "POST /api/text HTTP/1.1\r\nHost: localhost\r\nX-CopyBox-Token: {}\r\nContent-Length: 100\r\n\r\nshort",
        server.session_token
    );
    stream.write_all(head.as_bytes()).expect("write");
    stream.shutdown(Shutdown::Write).expect("shutdown write");
    let mut response = String::new();
    stream.read_to_string(&mut response).expect("read");
    assert!(response.contains("400 Bad Request"), "got: {response}");
    common::cleanup(&dir);
}

#[test]
fn image_magic_is_enforced_and_served_by_id() {
    let dir = common::temp_dir("image");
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
    common::cleanup(&dir);
}

#[test]
fn auto_mask_masks_text_and_ocr_text() {
    let dir = common::temp_dir("mask");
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
    common::cleanup(&dir);
}

#[test]
fn web_page_uses_text_content_only() {
    let dir = common::temp_dir("html");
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
    server.stop();
    common::cleanup(&dir);
}

#[test]
fn chunked_and_oversized_bodies_are_rejected() {
    let dir = common::temp_dir("limits");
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
        "POST /api/text HTTP/1.1\r\nHost: localhost\r\nX-CopyBox-Token: {}\r\nContent-Length: 20000000\r\n\r\n",
        server.session_token
    );
    let response = send_raw(server.active_port, oversized.as_bytes());
    assert!(body_text(&response).contains("413 Payload Too Large"));
    server.stop();
    common::cleanup(&dir);
}

#[test]
fn connection_limit_returns_503() {
    let dir = common::temp_dir("connlimit");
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
    common::cleanup(&dir);
}

#[test]
fn weak_or_missing_peer_pin_disables_udp() {
    let dir = common::temp_dir("pin");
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
    common::cleanup(&dir);
}

#[test]
fn udp_peer_packet_is_ingested() {
    let dir = common::temp_dir("udp");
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
    common::cleanup(&dir);
}
