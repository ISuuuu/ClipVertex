mod common;

use std::io::{Read, Write};
use std::net::{IpAddr, Shutdown, TcpStream, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::TempDir;
use domain::database::DatabaseService;
use domain::lan_crypto;
use domain::lan_sync::{
    is_allowed_lan_peer, is_allowed_lan_peer_with_policy, is_cgnat_ip, sniff_image, LanEvent,
    LanSyncOptions, LanSyncServer,
};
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
        fallback_bind_ip: None,
        advertise_ip: "127.0.0.1".to_string(),
        preferred_port: 0,
        auto_mask,
        lan_peer_pin: pin.map(|p| p.to_string()),
        max_connections,
        request_timeout: timeout,
        udp_bind_ip: "127.0.0.1".to_string(),
        udp_port: 0,
        ..Default::default()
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
    assert!(!html.contains("&t="));
    assert!(!html.contains("window.open"));
    assert!(html.contains("history.replaceState"));
    assert!(html.contains("URL.revokeObjectURL"));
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

    for weak in ["abc", "123456", "1234567890", "abcdefghij"] {
        let options = LanSyncOptions {
            bind_ip: "127.0.0.1".to_string(),
            preferred_port: 0,
            lan_peer_pin: Some(weak.to_string()),
            ..Default::default()
        };
        let callback: Arc<dyn Fn(LanEvent) + Send + Sync> = Arc::new(|_| {});
        let result = LanSyncServer::start_with_options(options, db.clone(), callback);
        assert!(result.is_err(), "weak PIN `{weak}` must refuse to start");
    }
}

#[test]
fn udp_peer_packet_is_ingested() {
    let dir = TempDir::new("udp");
    let db = Arc::new(DatabaseService::open(&dir).expect("db"));
    let pin = "ClipVertex-Peer-99";
    let mut server = start_server(db.clone(), true, Some(pin), 16, Duration::from_secs(2));
    assert!(server.udp_enabled());
    let addr = server.udp_local_addr().expect("udp addr");

    let packet =
        lan_crypto::encrypt_peer_packet("udp peer payload", pin, "other-peer").expect("encrypt");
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
fn token_header_duplicate_content_length_and_missing_image_404() {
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

    // X-ClipVertex-Token header must authenticate.
    let token_ok = http_request(
        server.active_port,
        "GET",
        "/api/items",
        None,
        &[("X-ClipVertex-Token", server.session_token.clone())],
        &[],
    );
    assert!(body_text(&token_ok).contains("200 OK"));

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
    let pin = "ClipVertex-Peer-99";
    let options = LanSyncOptions {
        bind_ip: "127.0.0.1".to_string(),
        preferred_port: 0,
        lan_peer_pin: Some(pin.to_string()),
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
    let mut server = start_server(db.clone(), true, Some(pin), 16, Duration::from_secs(2));
    let addr = server.udp_local_addr().expect("udp addr");
    let sender = UdpSocket::bind("127.0.0.1:0").expect("sender");
    for _ in 0..25 {
        let _ = sender.send_to(b"CBV5_garbage_packet", addr);
    }
    std::thread::sleep(Duration::from_millis(80));
    let valid_packet =
        lan_crypto::encrypt_peer_packet("blocked after flood", pin, "flooder").expect("enc");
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

#[test]
fn serve_image_rejects_items_outside_recent_20_window() {
    let dir = TempDir::new("img_window");
    let db = Arc::new(DatabaseService::open(&dir).expect("db"));
    let mut server = start_server(db.clone(), true, None, 16, Duration::from_secs(3));

    let png: Vec<u8> = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3, 4];
    let upload = http_request(
        server.active_port,
        "POST",
        "/api/image",
        Some(&server.session_token),
        &[],
        &png,
    );
    assert!(body_text(&upload).contains("200 OK"));

    let image_id = db
        .get_recent_items("", "all", 10)
        .expect("query")
        .into_iter()
        .find(|it| it.item_type.is_image())
        .expect("image item")
        .id;

    let ok_resp = http_request(
        server.active_port,
        "GET",
        &format!("/api/img?id={image_id}"),
        Some(&server.session_token),
        &[],
        &[],
    );
    assert!(body_text(&ok_resp).contains("200 OK"));

    // Push 25 newer text items so the image drops out of the latest 20 window.
    for i in 0..25 {
        let mut item = ClipboardItem {
            item_type: ItemType::Text,
            content: format!("filler-item-{i}"),
            summary: format!("filler-item-{i}"),
            ..Default::default()
        };
        db.insert_item(&mut item).expect("insert filler");
    }

    let blocked = http_request(
        server.active_port,
        "GET",
        &format!("/api/img?id={image_id}"),
        Some(&server.session_token),
        &[],
        &[],
    );
    assert!(
        body_text(&blocked).contains("404 Not Found"),
        "image outside recent 20 window must return 404, got: {}",
        body_text(&blocked)
    );
    server.stop();
}

#[test]
fn is_allowed_lan_peer_accepts_private_and_rejects_public() {
    for allowed in [
        "127.0.0.1",
        "10.0.0.2",
        "172.16.0.1",
        "192.168.1.5",
        "169.254.1.2",
        "::1",
        "::ffff:192.168.1.5",
        "fc00::1",
        "fe80::1",
    ] {
        let ip: IpAddr = allowed.parse().expect("parse allowed ip");
        assert!(is_allowed_lan_peer(ip), "{allowed} should be allowed");
    }

    for rejected in [
        "8.8.8.8",
        "1.1.1.1",
        "::ffff:8.8.8.8",
        "2001:4860:4860::8888",
    ] {
        let ip: IpAddr = rejected.parse().expect("parse rejected ip");
        assert!(!is_allowed_lan_peer(ip), "{rejected} should be rejected");
    }
}

#[test]
fn cgnat_peer_policy_allows_only_when_explicitly_enabled() {
    for cgnat in ["100.64.0.1", "100.127.255.254", "::ffff:100.64.1.2"] {
        let ip: IpAddr = cgnat.parse().expect("parse cgnat ip");
        assert!(is_cgnat_ip(ip), "{cgnat} should be recognized as CGNAT");
        assert!(
            !is_allowed_lan_peer(ip),
            "{cgnat} should stay rejected by default"
        );
        assert!(
            !is_allowed_lan_peer_with_policy(ip, false),
            "{cgnat} should be rejected when allow_cgnat=false"
        );
        assert!(
            is_allowed_lan_peer_with_policy(ip, true),
            "{cgnat} should be allowed when allow_cgnat=true"
        );
    }

    for non_cgnat in ["100.63.255.255", "100.128.0.0", "8.8.8.8"] {
        let ip: IpAddr = non_cgnat.parse().expect("parse non-cgnat ip");
        assert!(
            !is_cgnat_ip(ip),
            "{non_cgnat} should not be recognized as CGNAT"
        );
        assert!(
            !is_allowed_lan_peer_with_policy(ip, true),
            "{non_cgnat} should stay rejected even when allow_cgnat=true"
        );
    }
}

#[test]
fn http_responses_include_security_headers() {
    let dir = TempDir::new("sec_headers");
    let db = Arc::new(DatabaseService::open(&dir).expect("db"));
    let mut server = start_server(db, true, None, 16, Duration::from_secs(3));

    for (path, token) in [
        ("/", Some(server.session_token.as_str())),
        ("/api/items", Some(server.session_token.as_str())),
        ("/api/items", None),
    ] {
        let raw = http_request(server.active_port, "GET", path, token, &[], &[]);
        let text = body_text(&raw);
        let head = text.split("\r\n\r\n").next().unwrap_or("");
        assert!(
            head.contains("X-Frame-Options: DENY"),
            "missing X-Frame-Options on {path}: {head}"
        );
        assert!(
            head.contains("Referrer-Policy: no-referrer"),
            "missing Referrer-Policy on {path}: {head}"
        );
        assert!(
            head.contains("X-Content-Type-Options: nosniff"),
            "missing X-Content-Type-Options on {path}: {head}"
        );
        assert!(
            head.contains("Content-Security-Policy:"),
            "missing CSP on {path}: {head}"
        );
    }
    server.stop();
}

#[test]
fn auto_mask_toggles_dynamically_while_server_running() {
    let dir = TempDir::new("dyn_mask");
    let db = Arc::new(DatabaseService::open(&dir).expect("db"));

    let mut text = ClipboardItem {
        item_type: ItemType::Text,
        content: "password=SuperSecret123".to_string(),
        summary: "password=SuperSecret123".to_string(),
        ocr_text: "联系电话 13812345678".to_string(),
        ..Default::default()
    };
    db.insert_item(&mut text).expect("insert");

    let mut server = start_server(db, true, None, 16, Duration::from_secs(3));
    assert!(server.auto_mask());

    let masked = body_text(&http_request(
        server.active_port,
        "GET",
        "/api/items",
        Some(&server.session_token),
        &[],
        &[],
    ));
    assert!(!masked.contains("SuperSecret123"));
    assert!(!masked.contains("13812345678"));

    server.set_auto_mask(false);
    assert!(!server.auto_mask());
    let unmasked = body_text(&http_request(
        server.active_port,
        "GET",
        "/api/items",
        Some(&server.session_token),
        &[],
        &[],
    ));
    assert!(unmasked.contains("SuperSecret123"));
    assert!(unmasked.contains("13812345678"));

    server.set_auto_mask(true);
    let masked_again = body_text(&http_request(
        server.active_port,
        "GET",
        "/api/items",
        Some(&server.session_token),
        &[],
        &[],
    ));
    assert!(!masked_again.contains("SuperSecret123"));
    assert!(!masked_again.contains("13812345678"));
    server.stop();
}

#[test]
fn fallback_bind_ip_recovers_when_primary_bind_ip_unavailable() {
    let dir = TempDir::new("fallback_bind");
    let db = Arc::new(DatabaseService::open(&dir).expect("db"));
    let options = LanSyncOptions {
        bind_ip: "203.0.113.1".to_string(),
        fallback_bind_ip: Some("127.0.0.1".to_string()),
        advertise_ip: "127.0.0.1".to_string(),
        preferred_port: 0,
        udp_port: 0,
        ..Default::default()
    };
    let callback: Arc<dyn Fn(LanEvent) + Send + Sync> = Arc::new(|_| {});
    let mut server =
        LanSyncServer::start_with_options(options, db, callback).expect("fallback bind");
    assert_ne!(server.active_port, 0);
    server.stop();
}

#[test]
fn udp_self_packets_are_skipped_and_global_rate_limit_blocks_multi_ip_flood() {
    let dir = TempDir::new("udp_global");
    let db = Arc::new(DatabaseService::open(&dir).expect("db"));
    let pin = "ClipVertex-Peer-99";
    let mut server = start_server(db.clone(), true, Some(pin), 16, Duration::from_secs(2));
    let addr = server.udp_local_addr().expect("udp addr");
    let sender = UdpSocket::bind("127.0.0.1:0").expect("sender");

    // 50 packets tagged with the server's own node_id must be skipped without consuming
    // the global or per-IP rate limiter, and without ingesting anything.
    let self_pkt = lan_crypto::encrypt_peer_packet("self-loopback-ignore", pin, &server.node_id)
        .expect("encrypt self");
    for _ in 0..50 {
        sender.send_to(&self_pkt, addr).expect("send self");
    }
    std::thread::sleep(Duration::from_millis(80));

    let peer_pkt = lan_crypto::encrypt_peer_packet("accepted-after-self", pin, "remote-peer")
        .expect("encrypt peer");
    sender.send_to(&peer_pkt, addr).expect("send peer");

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut peer_ok = false;
    while Instant::now() < deadline {
        let items = db.get_recent_items("", "all", 50).expect("query");
        assert!(
            !items.iter().any(|i| i.content == "self-loopback-ignore"),
            "self packet must never be ingested"
        );
        if items.iter().any(|i| i.content == "accepted-after-self") {
            peer_ok = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    assert!(peer_ok, "self packets must not exhaust rate limiters");

    // Global rate limit (40 packets / 10s) must block a multi-IP flood even when each
    // individual IP sends fewer than the per-IP limit (20).
    for oct in [2u8, 3, 4] {
        let ip_sender = UdpSocket::bind(format!("127.0.0.{oct}:0")).expect("bind loopback alias");
        for _ in 0..15 {
            let _ = ip_sender.send_to(b"CBV5_spoofed_garbage", addr);
        }
    }
    std::thread::sleep(Duration::from_millis(100));

    let fresh_ip_sender = UdpSocket::bind("127.0.0.5:0").expect("bind 127.0.0.5");
    let blocked_pkt = lan_crypto::encrypt_peer_packet("blocked-by-global-limit", pin, "fresh-peer")
        .expect("encrypt");
    fresh_ip_sender
        .send_to(&blocked_pkt, addr)
        .expect("send fresh");
    std::thread::sleep(Duration::from_millis(120));

    let items = db.get_recent_items("", "all", 50).expect("query");
    assert!(
        !items.iter().any(|i| i.content == "blocked-by-global-limit"),
        "global UDP rate limiter must drop packets from fresh IP once global quota is exhausted"
    );
    server.stop();
}

#[test]
fn mobile_html_contains_http_risk_notice_and_legacy_cbv4_emits_single_status_warning() {
    let dir = TempDir::new("http_notice_and_cbv4");
    let db = Arc::new(DatabaseService::open(&dir).expect("db"));
    let pin = "ClipVertex-Peer-99";
    let statuses = Arc::new(Mutex::new(Vec::<String>::new()));
    let statuses_clone = statuses.clone();
    let callback: Arc<dyn Fn(LanEvent) + Send + Sync> = Arc::new(move |ev| {
        if let LanEvent::Status(msg) = ev {
            statuses_clone.lock().expect("lock").push(msg);
        }
    });
    let options = LanSyncOptions {
        bind_ip: "127.0.0.1".to_string(),
        preferred_port: 0,
        lan_peer_pin: Some(pin.to_string()),
        udp_bind_ip: "127.0.0.1".to_string(),
        udp_port: 0,
        lang: "en-US".to_string(),
        ..Default::default()
    };
    let mut server =
        LanSyncServer::start_with_options(options, db, callback).expect("start server");

    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], server.active_port));
    let mut req = TcpStream::connect(addr).expect("connect");
    let get_req = format!(
        "GET /?t={} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        server.session_token
    );
    req.write_all(get_req.as_bytes()).expect("write");
    let mut resp = String::new();
    let _ = req.read_to_string(&mut resp);
    assert!(
        resp.contains(domain::i18n::tr("en-US", "LanSyncHttpRiskNotice")),
        "mobile web UI must follow configured language for HTTP plaintext warning"
    );

    let udp_addr = server.udp_local_addr().expect("udp addr");
    let mut legacy_pkt =
        lan_crypto::encrypt_peer_packet("legacy", pin, "legacy-peer").expect("encrypt");
    legacy_pkt[..4].copy_from_slice(b"CBV4");
    let sender = UdpSocket::bind("127.0.0.1:0").expect("bind");
    sender.send_to(&legacy_pkt, udp_addr).expect("send 1");
    sender.send_to(&legacy_pkt, udp_addr).expect("send 2");

    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if !statuses.lock().expect("lock").is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    std::thread::sleep(Duration::from_millis(80));
    let recorded = statuses.lock().expect("lock");
    let legacy_warnings: Vec<_> = recorded
        .iter()
        .filter(|m| m.contains(domain::i18n::tr("en-US", "LanLegacyProtoNotice")))
        .collect();
    assert_eq!(
        legacy_warnings.len(),
        1,
        "legacy CBV4 warning should emit once per session: {recorded:?}"
    );
    drop(recorded);
    server.stop();
}

fn split_head_and_body(response: &[u8]) -> (&str, &[u8]) {
    if let Some(pos) = response.windows(4).position(|w| w == b"\r\n\r\n") {
        let head = std::str::from_utf8(&response[..pos]).unwrap_or("");
        (head, &response[pos + 4..])
    } else {
        (std::str::from_utf8(response).unwrap_or(""), &[])
    }
}

fn extract_header_value<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    for line in head.split("\r\n").skip(1) {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case(name) {
                return Some(v.trim());
            }
        }
    }
    None
}

#[test]
fn manual_refresh_uses_httponly_cookie_and_cookie_cannot_access_api() {
    let dir = TempDir::new("cookie_auth");
    let db = Arc::new(DatabaseService::open(&dir).expect("db"));
    let mut server = start_server(db, true, None, 16, Duration::from_secs(3));

    let entry = http_request(
        server.active_port,
        "GET",
        &format!("/?t={}", server.session_token),
        None,
        &[],
        &[],
    );
    let (entry_head, _) = split_head_and_body(&entry);
    assert!(entry_head.contains("200 OK"), "got: {entry_head}");
    let set_cookie = extract_header_value(entry_head, "Set-Cookie").expect("Set-Cookie header");
    let expected_cookie_pair = format!("cv_sid={}", server.session_token);
    assert!(set_cookie.contains(&expected_cookie_pair));
    assert!(set_cookie.contains("HttpOnly"));
    assert!(set_cookie.contains("SameSite=Strict"));
    assert!(set_cookie.contains("Path=/"));

    // Manual refresh (no ?t= and no X-ClipVertex-Token header) succeeds via Cookie on HTML entry points.
    for path in ["/", "/index.html"] {
        let refresh = http_request(
            server.active_port,
            "GET",
            path,
            None,
            &[("Cookie", expected_cookie_pair.clone())],
            &[],
        );
        let (head, body) = split_head_and_body(&refresh);
        assert!(head.contains("200 OK"), "refresh {path} failed: {head}");
        assert!(String::from_utf8_lossy(body).contains(&server.session_token));
    }

    // Cookie alone must NEVER authorize `/api/*` endpoints (CSRF protection).
    for (method, path, body) in [
        ("GET", "/api/items", &[][..]),
        ("GET", "/api/img?id=1", &[][..]),
        ("POST", "/api/text", b"csrf-text"),
        (
            "POST",
            "/api/image",
            &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A][..],
        ),
    ] {
        let resp = http_request(
            server.active_port,
            method,
            path,
            None,
            &[("Cookie", expected_cookie_pair.clone())],
            body,
        );
        let (head, _) = split_head_and_body(&resp);
        assert!(
            head.contains("403 Forbidden"),
            "cookie must not authorize {method} {path}, got: {head}"
        );
    }

    // Stale/wrong cookie on `/` returns 403 and instructs browser to clear it.
    let stale = http_request(
        server.active_port,
        "GET",
        "/",
        None,
        &[("Cookie", "cv_sid=stale-token".to_string())],
        &[],
    );
    let (stale_head, _) = split_head_and_body(&stale);
    assert!(stale_head.contains("403 Forbidden"));
    let cleared = extract_header_value(stale_head, "Set-Cookie").expect("clear Set-Cookie");
    assert!(cleared.contains("Max-Age=0"));
    server.stop();
}

#[test]
fn favicon_returns_204_without_triggering_rate_limit() {
    let dir = TempDir::new("favicon_204");
    let db = Arc::new(DatabaseService::open(&dir).expect("db"));
    let mut server = start_server(db, true, None, 16, Duration::from_secs(3));

    for _ in 0..25 {
        let resp = http_request(server.active_port, "GET", "/favicon.ico", None, &[], &[]);
        let (head, body) = split_head_and_body(&resp);
        assert!(head.contains("204 No Content"), "got: {head}");
        assert!(body.is_empty(), "204 must have empty body");
    }

    // Subsequent authenticated request must not be 429 rate limited.
    let ok = http_request(
        server.active_port,
        "GET",
        "/api/items",
        Some(&server.session_token),
        &[],
        &[],
    );
    assert!(body_text(&ok).contains("200 OK"));
    server.stop();
}

#[test]
fn items_and_image_endpoints_support_etag_and_304() {
    let dir = TempDir::new("etag_304");
    let db = Arc::new(DatabaseService::open(&dir).expect("db"));

    let mut text = ClipboardItem {
        item_type: ItemType::Text,
        content: "password=SuperSecret123".to_string(),
        summary: "password=SuperSecret123".to_string(),
        ..Default::default()
    };
    db.insert_item(&mut text).expect("insert text");

    let mut server = start_server(db.clone(), true, None, 16, Duration::from_secs(3));

    let first = http_request(
        server.active_port,
        "GET",
        "/api/items",
        Some(&server.session_token),
        &[],
        &[],
    );
    let (first_head, first_body) = split_head_and_body(&first);
    assert!(first_head.contains("200 OK"));
    assert!(!first_body.is_empty());
    let etag1 = extract_header_value(first_head, "ETag")
        .expect("items ETag")
        .to_string();

    // Matching If-None-Match returns 304 with empty body.
    let not_mod = http_request(
        server.active_port,
        "GET",
        "/api/items",
        Some(&server.session_token),
        &[("If-None-Match", etag1.clone())],
        &[],
    );
    let (nm_head, nm_body) = split_head_and_body(&not_mod);
    assert!(nm_head.contains("304 Not Modified"), "got: {nm_head}");
    assert!(nm_body.is_empty());

    // Toggling auto_mask invalidates ETag.
    server.set_auto_mask(false);
    let after_mask_toggle = http_request(
        server.active_port,
        "GET",
        "/api/items",
        Some(&server.session_token),
        &[("If-None-Match", etag1.clone())],
        &[],
    );
    let (toggle_head, _) = split_head_and_body(&after_mask_toggle);
    assert!(toggle_head.contains("200 OK"), "got: {toggle_head}");
    let etag2 = extract_header_value(toggle_head, "ETag")
        .expect("new items ETag")
        .to_string();
    assert_ne!(etag1, etag2);

    // Inserting a new item also invalidates ETag.
    let mut second = ClipboardItem {
        item_type: ItemType::Text,
        content: "another item".to_string(),
        summary: "another item".to_string(),
        ..Default::default()
    };
    db.insert_item(&mut second).expect("insert second");
    let after_insert = http_request(
        server.active_port,
        "GET",
        "/api/items",
        Some(&server.session_token),
        &[("If-None-Match", etag2.clone())],
        &[],
    );
    let (ins_head, _) = split_head_and_body(&after_insert);
    assert!(ins_head.contains("200 OK"));
    let etag3 = extract_header_value(ins_head, "ETag")
        .expect("third ETag")
        .to_string();
    assert_ne!(etag2, etag3);

    // Image endpoint ETag & 304.
    let png: Vec<u8> = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 9, 8, 7, 6];
    let upload = http_request(
        server.active_port,
        "POST",
        "/api/image",
        Some(&server.session_token),
        &[],
        &png,
    );
    assert!(body_text(&upload).contains("200 OK"));
    let img_id = db
        .get_recent_items("", "all", 10)
        .expect("query")
        .into_iter()
        .find(|it| it.item_type.is_image())
        .expect("image item")
        .id;

    let img_resp = http_request(
        server.active_port,
        "GET",
        &format!("/api/img?id={img_id}"),
        Some(&server.session_token),
        &[],
        &[],
    );
    let (img_head, img_body) = split_head_and_body(&img_resp);
    assert!(img_head.contains("200 OK"));
    assert_eq!(img_body, png.as_slice());
    let img_etag = extract_header_value(img_head, "ETag")
        .expect("image ETag")
        .to_string();

    let img_304 = http_request(
        server.active_port,
        "GET",
        &format!("/api/img?id={img_id}"),
        Some(&server.session_token),
        &[("If-None-Match", img_etag)],
        &[],
    );
    let (img_304_head, img_304_body) = split_head_and_body(&img_304);
    assert!(
        img_304_head.contains("304 Not Modified"),
        "got: {img_304_head}"
    );
    assert!(img_304_body.is_empty());

    server.stop();
}

#[test]
fn refactored_web_page_supports_incremental_sync_lazy_images_and_bilingual_ui() {
    for (lang, expected_title, expected_btn) in [
        ("zh-CN", "局域网快传", "发送文字"),
        ("en-US", "LAN Drop", "Send Text"),
    ] {
        let dir = TempDir::new(&format!("web_ui_{lang}"));
        let db = Arc::new(DatabaseService::open(&dir).expect("db"));
        let options = LanSyncOptions {
            bind_ip: "127.0.0.1".to_string(),
            advertise_ip: "127.0.0.1".to_string(),
            preferred_port: 0,
            udp_port: 0,
            lang: lang.to_string(),
            ..Default::default()
        };
        let callback: Arc<dyn Fn(LanEvent) + Send + Sync> = Arc::new(|_| {});
        let mut server =
            LanSyncServer::start_with_options(options, db, callback).expect("start server");

        let resp = http_request(
            server.active_port,
            "GET",
            &format!("/?t={}", server.session_token),
            None,
            &[],
            &[],
        );
        let (_, body_bytes) = split_head_and_body(&resp);
        let html = String::from_utf8_lossy(body_bytes);

        assert!(
            html.contains(expected_title),
            "missing {expected_title} in {lang}"
        );
        assert!(
            html.contains(expected_btn),
            "missing {expected_btn} in {lang}"
        );
        assert!(html.contains("If-None-Match"));
        assert!(html.contains("IntersectionObserver"));
        assert!(html.contains("visibilitychange"));
        assert!(!html.contains("setInterval("));
        assert!(!html.contains("innerHTML"));
        assert!(!html.contains("window.open"));
        assert!(!html.contains("__"));

        server.stop();
    }
}
