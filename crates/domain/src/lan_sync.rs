//! Loopback-safe LAN synchronization server.
//!
//! Security model:
//! * HTTP requests authenticate **before** any request body is buffered, so an
//!   unauthenticated client sending a huge `Content-Length` is rejected with
//!   `403` immediately (no allocation, no Slowloris surface).
//! * 128-bit session tokens compared with a constant-time primitive; wrong
//!   tokens are rate limited per peer.
//! * Bounded worker concurrency + per-request deadline + read/write timeouts.
//! * Body must arrive in full (`Content-Length`), otherwise `400`; `chunked`
//!   transfer is rejected with `501`; oversized bodies `413`.
//! * Images are accepted only when their magic bytes match PNG/JPEG/WEBP/GIF/BMP
//!   and are served with `X-Content-Type-Options: nosniff`.
//! * `/api/img` looks items up by id (no "first N rows" scan).
//! * When `auto_mask` is on, both text and OCR output are masked before leaving
//!   the process.
//! * The mobile web page renders exclusively through `textContent`, so stored
//!   clipboard content cannot inject markup.
//!
//! UDP peer sync uses a **separate** `lan_peer_pin`: if it is missing or weak
//! the UDP listener never starts and there is no `"0000"` fallback.

use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::Serialize;
use uuid::Uuid;

use crate::database::DatabaseService;
use crate::error::{CoreError, CoreResult};
use crate::lan_crypto::{self, ReplayGuard};
use crate::models::{now_iso_string, ClipboardItem, ItemType};
use crate::sensitive::inspect_and_mask;

pub const DEFAULT_HTTP_PORT: u16 = 28560;
pub const DEFAULT_UDP_PORT: u16 = 28569;

const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_MAX_CONNECTIONS: usize = 16;
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const AUTH_FAIL_WINDOW: Duration = Duration::from_secs(60);
const AUTH_FAIL_LIMIT: u32 = 20;
const UDP_READ_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Debug, Clone)]
pub enum LanEvent {
    TextReceived {
        item: ClipboardItem,
        text: String,
    },
    ImageReceived {
        item: ClipboardItem,
        full_path: String,
        bytes: Vec<u8>,
    },
    Status(String),
}

#[derive(Debug, Clone)]
pub struct LanSyncOptions {
    pub bind_ip: String,
    pub advertise_ip: String,
    pub preferred_port: u16,
    pub auto_mask: bool,
    pub lan_peer_pin: Option<String>,
    pub max_connections: usize,
    pub request_timeout: Duration,
    pub udp_bind_ip: String,
    pub udp_port: u16,
}

impl Default for LanSyncOptions {
    fn default() -> Self {
        Self {
            bind_ip: "0.0.0.0".to_string(),
            advertise_ip: String::new(),
            preferred_port: DEFAULT_HTTP_PORT,
            auto_mask: true,
            lan_peer_pin: None,
            max_connections: DEFAULT_MAX_CONNECTIONS,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            udp_bind_ip: "0.0.0.0".to_string(),
            udp_port: DEFAULT_UDP_PORT,
        }
    }
}

struct Shared {
    db: Arc<DatabaseService>,
    token: String,
    auto_mask: bool,
    request_timeout: Duration,
    limiter: AuthLimiter,
    on_event: Arc<dyn Fn(LanEvent) + Send + Sync>,
}

struct FailWindow {
    count: u32,
    started: Instant,
}

struct AuthLimiter {
    inner: Mutex<HashMap<String, FailWindow>>,
    limit: u32,
    window: Duration,
}

impl AuthLimiter {
    fn new(limit: u32, window: Duration) -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
            limit,
            window,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, FailWindow>> {
        match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn is_blocked(&self, peer: &str) -> bool {
        let map = self.lock();
        map.get(peer).is_some_and(|window| {
            window.count >= self.limit && window.started.elapsed() < self.window
        })
    }

    fn record_failure(&self, peer: &str) {
        let mut map = self.lock();
        let entry = map.entry(peer.to_string()).or_insert(FailWindow {
            count: 0,
            started: Instant::now(),
        });
        if entry.started.elapsed() >= self.window {
            entry.count = 0;
            entry.started = Instant::now();
        }
        entry.count = entry.count.saturating_add(1);
    }

    fn record_success(&self, peer: &str) {
        self.lock().remove(peer);
    }
}

pub struct LanSyncServer {
    running: Arc<AtomicBool>,
    active_connections: Arc<AtomicUsize>,
    pub active_port: u16,
    pub active_ip: String,
    pub session_token: String,
    pub node_id: String,
    peer_pin: Option<String>,
    udp_enabled: bool,
    udp_local_addr: Option<SocketAddr>,
    udp_target_port: u16,
    wake_addr: SocketAddr,
    http_thread: Option<JoinHandle<()>>,
    udp_thread: Option<JoinHandle<()>>,
}

impl LanSyncServer {
    /// Compatibility entry point: binds on all interfaces and advertises
    /// `lan_ip`. UDP sync stays disabled unless configured via options.
    pub fn start(
        db: Arc<DatabaseService>,
        lan_ip: String,
        preferred_port: u16,
        auto_mask: bool,
        on_event: Arc<dyn Fn(LanEvent) + Send + Sync>,
    ) -> CoreResult<Self> {
        let options = LanSyncOptions {
            advertise_ip: lan_ip,
            preferred_port,
            auto_mask,
            ..Default::default()
        };
        Self::start_with_options(options, db, on_event)
    }

    pub fn start_with_options(
        options: LanSyncOptions,
        db: Arc<DatabaseService>,
        on_event: Arc<dyn Fn(LanEvent) + Send + Sync>,
    ) -> CoreResult<Self> {
        let session_token = lan_crypto::generate_session_token();
        let node_id = Uuid::new_v4().simple().to_string()[..12].to_string();

        let peer_pin = match options.lan_peer_pin.as_deref() {
            Some(pin) => Some(lan_crypto::validate_peer_pin(pin)?.to_string()),
            None => None,
        };

        let listener = bind_listener(&options.bind_ip, options.preferred_port)?;
        let local_addr = listener.local_addr()?;
        let active_port = local_addr.port();

        let wake_addr = match local_addr.ip() {
            IpAddr::V4(ip) if ip.is_unspecified() => {
                SocketAddr::from(([127, 0, 0, 1], active_port))
            }
            IpAddr::V6(ip) if ip.is_unspecified() => {
                let loopback = std::net::Ipv6Addr::LOCALHOST;
                SocketAddr::from((loopback, active_port))
            }
            _ => local_addr,
        };

        let running = Arc::new(AtomicBool::new(true));
        let active_connections = Arc::new(AtomicUsize::new(0));

        let shared = Arc::new(Shared {
            db: db.clone(),
            token: session_token.clone(),
            auto_mask: options.auto_mask,
            request_timeout: options.request_timeout,
            limiter: AuthLimiter::new(AUTH_FAIL_LIMIT, AUTH_FAIL_WINDOW),
            on_event: on_event.clone(),
        });

        let r_http = running.clone();
        let conn_http = active_connections.clone();
        let max_conns = options.max_connections.max(1);
        let http_thread = thread::spawn(move || {
            run_accept_loop(listener, r_http, conn_http, max_conns, shared);
        });

        let (udp_enabled, udp_local_addr, udp_thread) = start_udp(
            &options,
            peer_pin.as_deref(),
            node_id.clone(),
            db,
            on_event,
            running.clone(),
        );

        Ok(Self {
            running,
            active_connections,
            active_port,
            active_ip: if options.advertise_ip.is_empty() {
                wake_addr.ip().to_string()
            } else {
                options.advertise_ip
            },
            session_token,
            node_id,
            peer_pin,
            udp_enabled,
            udp_local_addr,
            udp_target_port: options.udp_port,
            wake_addr,
            http_thread: Some(http_thread),
            udp_thread,
        })
    }

    pub fn pairing_url(&self) -> String {
        format!(
            "http://{}:{}/?t={}",
            self.active_ip, self.active_port, self.session_token
        )
    }

    pub fn udp_enabled(&self) -> bool {
        self.udp_enabled
    }

    pub fn udp_local_addr(&self) -> Option<SocketAddr> {
        self.udp_local_addr
    }

    pub fn active_connection_count(&self) -> usize {
        self.active_connections.load(Ordering::Relaxed)
    }

    /// Broadcasts encrypted text to the LAN UDP port (requires a peer PIN).
    pub fn broadcast_text(&self, text: &str) -> CoreResult<()> {
        if !self.running.load(Ordering::Relaxed) || text.trim().is_empty() {
            return Ok(());
        }
        let Some(pin) = self.peer_pin.as_deref() else {
            return Ok(());
        };
        if !self.udp_enabled {
            return Ok(());
        }
        let packet = lan_crypto::encrypt_peer_packet(text, pin, &self.node_id)?;
        let socket = UdpSocket::bind(("0.0.0.0", 0))?;
        socket.set_broadcast(true)?;
        let target = SocketAddr::from(([255, 255, 255, 255], self.udp_target_port));
        socket.send_to(&packet, target)?;
        Ok(())
    }

    /// Sends an encrypted packet to an explicit address (used by tests and by
    /// hosts that want direct peer-to-peer delivery instead of broadcast).
    pub fn send_encrypted_to(&self, text: &str, target: SocketAddr) -> CoreResult<()> {
        let Some(pin) = self.peer_pin.as_deref() else {
            return Err(CoreError::InvalidInput(
                "no LAN peer PIN configured".to_string(),
            ));
        };
        let packet = lan_crypto::encrypt_peer_packet(text, pin, &self.node_id)?;
        let socket = UdpSocket::bind(("0.0.0.0", 0))?;
        socket.send_to(&packet, target)?;
        Ok(())
    }

    pub fn stop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        // Wake the blocking `accept()` so the HTTP thread can observe the flag.
        let _ = TcpStream::connect_timeout(&self.wake_addr, Duration::from_millis(200));
        if let Some(handle) = self.http_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.udp_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for LanSyncServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn bind_listener(bind_ip: &str, preferred_port: u16) -> CoreResult<TcpListener> {
    if preferred_port == 0 {
        return Ok(TcpListener::bind((bind_ip, 0))?);
    }
    let last = preferred_port.saturating_add(15);
    for port in preferred_port..=last {
        if let Ok(listener) = TcpListener::bind((bind_ip, port)) {
            return Ok(listener);
        }
    }
    Err(CoreError::Io(std::io::Error::new(
        ErrorKind::AddrInUse,
        format!("no free TCP port in {preferred_port}..={last}"),
    )))
}

fn start_udp(
    options: &LanSyncOptions,
    peer_pin: Option<&str>,
    node_id: String,
    db: Arc<DatabaseService>,
    on_event: Arc<dyn Fn(LanEvent) + Send + Sync>,
    running: Arc<AtomicBool>,
) -> (bool, Option<SocketAddr>, Option<JoinHandle<()>>) {
    let Some(pin) = peer_pin else {
        return (false, None, None);
    };
    let socket = match UdpSocket::bind((options.udp_bind_ip.as_str(), options.udp_port)) {
        Ok(socket) => socket,
        Err(_) => return (false, None, None),
    };
    let _ = socket.set_broadcast(true);
    let _ = socket.set_read_timeout(Some(UDP_READ_TIMEOUT));
    let local_addr = socket.local_addr().ok();

    let pin = pin.to_string();
    let handle = thread::spawn(move || {
        let mut replay = ReplayGuard::default();
        let mut buf = vec![0u8; 65536];
        while running.load(Ordering::Relaxed) {
            match socket.recv_from(&mut buf) {
                Ok((n, _peer)) => {
                    let now = lan_crypto::unix_now_secs();
                    match lan_crypto::decrypt_peer_packet_at(&buf[..n], &pin, &mut replay, now) {
                        Ok(packet) => {
                            if packet.sender_id != node_id && !packet.text.trim().is_empty() {
                                ingest_text(&db, &packet.text, "💻 局域网电脑加密同步", &on_event);
                            }
                        }
                        Err(_) => { /* silently drop bad/expired/replayed packets */ }
                    }
                }
                Err(ref err)
                    if err.kind() == ErrorKind::WouldBlock || err.kind() == ErrorKind::TimedOut => {
                }
                Err(_) => break,
            }
        }
    });

    (true, local_addr, Some(handle))
}

fn run_accept_loop(
    listener: TcpListener,
    running: Arc<AtomicBool>,
    active: Arc<AtomicUsize>,
    max_connections: usize,
    shared: Arc<Shared>,
) {
    while running.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, peer)) => {
                if !running.load(Ordering::Relaxed) {
                    break;
                }
                let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                if current > max_connections {
                    active.fetch_sub(1, Ordering::SeqCst);
                    reject_connection(
                        stream,
                        "503 Service Unavailable",
                        b"503 Too Many Connections",
                    );
                    continue;
                }
                let shared = shared.clone();
                let active = active.clone();
                thread::spawn(move || {
                    handle_client(stream, peer, &shared);
                    active.fetch_sub(1, Ordering::SeqCst);
                });
            }
            Err(_) => {
                if !running.load(Ordering::Relaxed) {
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

struct RequestHead {
    method: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    raw: Vec<u8>,
    body_offset: usize,
}

fn handle_client(mut stream: TcpStream, peer: SocketAddr, shared: &Shared) {
    let _ = stream.set_nonblocking(false);
    let deadline = Instant::now() + shared.request_timeout;
    let peer_key = peer.ip().to_string();

    if shared.limiter.is_blocked(&peer_key) {
        reject_connection(stream, "429 Too Many Requests", b"429 Rate Limited");
        return;
    }

    let head = match read_request_head(&mut stream, deadline) {
        Ok(Some(head)) => head,
        Ok(None) => {
            let _ = write_http(
                &mut stream,
                "400 Bad Request",
                "text/plain; charset=utf-8",
                b"400 Bad Request",
            );
            return;
        }
        Err(_) => return,
    };

    // Authentication is strictly first: no body allocation before this check.
    let provided = head
        .headers
        .get("x-clipvertex-token")
        .map(String::as_str)
        .or_else(|| head.query.get("t").map(String::as_str))
        .unwrap_or("");
    if !lan_crypto::constant_time_eq(provided.as_bytes(), shared.token.as_bytes()) {
        shared.limiter.record_failure(&peer_key);
        let _ = write_http(
            &mut stream,
            "403 Forbidden",
            "text/plain; charset=utf-8",
            b"403 Unauthorized Session Token. Please re-scan the QR code on ClipVertex.",
        );
        return;
    }
    shared.limiter.record_success(&peer_key);

    if let Some(encoding) = head.headers.get("transfer-encoding") {
        if encoding.to_ascii_lowercase().contains("chunked") {
            let _ = write_http(
                &mut stream,
                "501 Not Implemented",
                "text/plain; charset=utf-8",
                b"501 Transfer-Encoding: chunked is not supported",
            );
            return;
        }
    }

    let content_length = match head.headers.get("content-length") {
        Some(raw) => match raw.trim().parse::<usize>() {
            Ok(len) => len,
            Err(_) => {
                let _ = write_http(
                    &mut stream,
                    "400 Bad Request",
                    "text/plain; charset=utf-8",
                    b"400 Invalid Content-Length",
                );
                return;
            }
        },
        None => 0,
    };
    if content_length > MAX_BODY_BYTES {
        let _ = write_http(
            &mut stream,
            "413 Payload Too Large",
            "text/plain; charset=utf-8",
            b"413 Payload Too Large",
        );
        return;
    }

    let body = match read_body(
        &mut stream,
        &head.raw,
        head.body_offset,
        content_length,
        deadline,
    ) {
        Ok(Some(body)) => body,
        Ok(None) => {
            let _ = write_http(
                &mut stream,
                "400 Bad Request",
                "text/plain; charset=utf-8",
                b"400 Truncated Body",
            );
            return;
        }
        Err(_) => return,
    };

    let response = route(&head, &body, shared);
    let _ = write_http(
        &mut stream,
        response.status,
        response.content_type,
        &response.body,
    );
}

struct Response {
    status: &'static str,
    content_type: &'static str,
    body: Vec<u8>,
}

impl Response {
    fn text(status: &'static str, body: &str) -> Self {
        Self {
            status,
            content_type: "text/plain; charset=utf-8",
            body: body.as_bytes().to_vec(),
        }
    }

    fn json(status: &'static str, body: Vec<u8>) -> Self {
        Self {
            status,
            content_type: "application/json; charset=utf-8",
            body,
        }
    }
}

fn route(head: &RequestHead, body: &[u8], shared: &Shared) -> Response {
    match (head.method.as_str(), head.path.as_str()) {
        ("GET", "/") | ("GET", "/index.html") => Response {
            status: "200 OK",
            content_type: "text/html; charset=utf-8",
            body: build_mobile_web_app_html(&shared.token).into_bytes(),
        },
        ("GET", "/api/items") => Response::json("200 OK", items_json(shared)),
        ("GET", "/api/img") => serve_image(head, shared),
        ("POST", "/api/text") => {
            let Ok(text) = String::from_utf8(body.to_vec()) else {
                return Response::json("400 Bad Request", br#"{"ok":false}"#.to_vec());
            };
            if text.trim().is_empty() {
                return Response::json("400 Bad Request", br#"{"ok":false}"#.to_vec());
            }
            ingest_text(&shared.db, &text, "📱 手机扫码快传", &shared.on_event);
            Response::json("200 OK", br#"{"ok":true}"#.to_vec())
        }
        ("POST", "/api/image") => {
            let Some((ext, _mime)) = sniff_image(body) else {
                return Response::json("400 Bad Request", br#"{"ok":false}"#.to_vec());
            };
            if !ingest_image(&shared.db, body, ext, "📱 手机相册快传", &shared.on_event) {
                return Response::json("500 Internal Server Error", br#"{"ok":false}"#.to_vec());
            }
            Response::json("200 OK", br#"{"ok":true}"#.to_vec())
        }
        _ => Response::text("404 Not Found", "Not Found"),
    }
}

fn serve_image(head: &RequestHead, shared: &Shared) -> Response {
    let Some(id_str) = head.query.get("id") else {
        return Response::text("404 Not Found", "Not Found");
    };
    let Ok(id) = id_str.parse::<i64>() else {
        return Response::text("404 Not Found", "Not Found");
    };
    let item = match shared.db.get_item_by_id(id) {
        Ok(Some(item)) => item,
        Ok(None) => return Response::text("404 Not Found", "Not Found"),
        Err(_) => return Response::text("500 Internal Server Error", "Internal Error"),
    };
    if !item.item_type.is_image() || item.full_image_path.is_empty() {
        return Response::text("404 Not Found", "Not Found");
    }
    let images_dir = shared.db.storage_dir().join("images");
    let path = std::path::PathBuf::from(&item.full_image_path);
    if !path.starts_with(&images_dir) {
        return Response::text("404 Not Found", "Not Found");
    }
    let Ok(bytes) = std::fs::read(&path) else {
        return Response::text("500 Internal Server Error", "Internal Error");
    };
    let Some((_ext, mime)) = sniff_image(&bytes) else {
        return Response::text("415 Unsupported Media Type", "Unsupported Media Type");
    };
    Response {
        status: "200 OK",
        content_type: mime,
        body: bytes,
    }
}

fn items_json(shared: &Shared) -> Vec<u8> {
    let items = match shared.db.get_recent_items("", "all", 20) {
        Ok(items) => items,
        Err(_) => return b"[]".to_vec(),
    };
    let dtos: Vec<MobileItemDto> = items
        .into_iter()
        .map(|item| {
            let is_image = item.item_type.is_image();
            let time = item.parsed_created_at().format("%H:%M:%S").to_string();
            let (text, summary, ocr) = if is_image {
                let summary = item.summary.clone();
                (summary.clone(), summary, item.ocr_text.clone())
            } else if shared.auto_mask {
                (
                    inspect_and_mask(&item.content).masked_text,
                    inspect_and_mask(&item.summary).masked_text,
                    item.ocr_text.clone(),
                )
            } else {
                (
                    item.content.clone(),
                    item.summary.clone(),
                    item.ocr_text.clone(),
                )
            };
            let ocr = if shared.auto_mask {
                inspect_and_mask(&ocr).masked_text
            } else {
                ocr
            };
            let display_text = if is_image { summary.clone() } else { text };
            MobileItemDto {
                id: item.id,
                item_type: item.item_type.as_str().to_string(),
                text: display_text,
                summary,
                time,
                is_image,
                ocr,
            }
        })
        .collect();
    serde_json::to_vec(&dtos).unwrap_or_else(|_| b"[]".to_vec())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MobileItemDto {
    id: i64,
    #[serde(rename = "type")]
    item_type: String,
    text: String,
    summary: String,
    time: String,
    is_image: bool,
    ocr: String,
}

fn read_request_head(
    stream: &mut TcpStream,
    deadline: Instant,
) -> std::io::Result<Option<RequestHead>> {
    let mut raw = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(header_end) = find_header_end(&raw) {
            return Ok(parse_head(raw, header_end));
        }
        if raw.len() > MAX_HEADER_BYTES {
            return Ok(None);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(None);
        }
        stream.set_read_timeout(Some(remaining))?;
        match stream.read(&mut chunk) {
            Ok(0) => return Ok(None),
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
            Err(ref err)
                if err.kind() == ErrorKind::WouldBlock || err.kind() == ErrorKind::TimedOut =>
            {
                return Ok(None)
            }
            Err(err) => return Err(err),
        }
    }
}

fn parse_head(raw: Vec<u8>, header_end: usize) -> Option<RequestHead> {
    let header_text = String::from_utf8_lossy(&raw[..header_end]);
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_ascii_uppercase();
    let target = parts.next()?;

    let (path, query) = match target.find('?') {
        Some(idx) => (&target[..idx], &target[idx + 1..]),
        None => (target, ""),
    };

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers
                .entry(name.trim().to_ascii_lowercase())
                .or_insert_with(|| value.trim().to_string());
        }
    }

    Some(RequestHead {
        method,
        path: path.to_string(),
        query: parse_query(query),
        headers,
        body_offset: header_end + 4,
        raw,
    })
}

fn read_body(
    stream: &mut TcpStream,
    raw: &[u8],
    body_offset: usize,
    content_length: usize,
    deadline: Instant,
) -> std::io::Result<Option<Vec<u8>>> {
    let mut body = Vec::with_capacity(content_length.min(MAX_BODY_BYTES));
    if raw.len() > body_offset {
        let available = (raw.len() - body_offset).min(content_length);
        body.extend_from_slice(&raw[body_offset..body_offset + available]);
    }
    let mut chunk = [0u8; 4096];
    while body.len() < content_length {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(None);
        }
        stream.set_read_timeout(Some(remaining))?;
        let want = (content_length - body.len()).min(chunk.len());
        match stream.read(&mut chunk[..want]) {
            Ok(0) => return Ok(None),
            Ok(n) => body.extend_from_slice(&chunk[..n]),
            Err(ref err)
                if err.kind() == ErrorKind::WouldBlock || err.kind() == ErrorKind::TimedOut =>
            {
                return Ok(None)
            }
            Err(err) => return Err(err),
        }
    }
    Ok(Some(body))
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|window| window == b"\r\n\r\n")
}

fn parse_query(query: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in query.split('&') {
        if let Some((key, value)) = pair.split_once('=') {
            if !key.is_empty() {
                map.insert(key.to_ascii_lowercase(), percent_decode(value));
            }
        }
    }
    map
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(hi), Some(lo)) = (hi, lo) {
                out.push((hi * 16 + lo) as u8);
                i += 3;
                continue;
            }
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn write_http(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store, no-cache\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    if !body.is_empty() {
        stream.write_all(body)?;
    }
    stream.flush()
}

/// Writes an early rejection without leaving unread request bytes in the
/// socket buffer. Closing a socket that still has unread data makes Windows
/// send an RST, which can discard the response before the peer reads it.
fn reject_connection(mut stream: TcpStream, status: &str, body: &[u8]) {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
    let _ = write_http(&mut stream, status, "text/plain; charset=utf-8", body);
    let _ = stream.shutdown(Shutdown::Write);
    let deadline = Instant::now() + Duration::from_millis(200);
    let mut sink = [0u8; 512];
    while Instant::now() < deadline {
        match stream.read(&mut sink) {
            Ok(0) => break,
            Ok(_) => continue,
            Err(_) => break,
        }
    }
}

/// Identifies supported image formats by magic bytes only.
pub fn sniff_image(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some(("png", "image/png"));
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some(("jpg", "image/jpeg"));
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some(("gif", "image/gif"));
    }
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        return Some(("webp", "image/webp"));
    }
    if bytes.starts_with(b"BM") {
        return Some(("bmp", "image/bmp"));
    }
    None
}

fn ingest_text(
    db: &DatabaseService,
    text: &str,
    source_label: &str,
    on_event: &Arc<dyn Fn(LanEvent) + Send + Sync>,
) {
    let hash = crate::models::sha256_hex(text.as_bytes());
    let mut summary = text.trim().replace(['\r', '\n'], " ");
    if summary.chars().count() > 80 {
        summary = summary.chars().take(80).collect::<String>() + "...";
    }
    let mut item = ClipboardItem {
        item_type: ItemType::Text,
        content: text.to_string(),
        summary,
        source_app: source_label.to_string(),
        source_process: "ClipVertex.LanSync".to_string(),
        created_at: now_iso_string(),
        is_pinned: false,
        char_count: text.chars().count() as i64,
        sha256: hash,
        ..Default::default()
    };
    let inserted = db.insert_item(&mut item).is_ok();
    if inserted {
        on_event(LanEvent::TextReceived {
            item,
            text: text.to_string(),
        });
        on_event(LanEvent::Status(format!(
            "✓ 已收到来自【{source_label}】的文本 ({} 字)",
            text.chars().count()
        )));
    } else {
        on_event(LanEvent::Status(format!(
            "✗ 无法保存来自【{source_label}】的文本"
        )));
    }
}

fn ingest_image(
    db: &DatabaseService,
    bytes: &[u8],
    ext: &str,
    source_label: &str,
    on_event: &Arc<dyn Fn(LanEvent) + Send + Sync>,
) -> bool {
    let images_dir = db.storage_dir().join("images");
    if std::fs::create_dir_all(&images_dir).is_err() {
        return false;
    }
    let hash = crate::models::sha256_hex(bytes);
    let file_name = format!("{hash}.{ext}");
    let rel_path = format!("images/{file_name}");
    let full_path = images_dir.join(&file_name);
    if !full_path.exists() && std::fs::write(&full_path, bytes).is_err() {
        return false;
    }

    let mut item = ClipboardItem {
        item_type: ItemType::Image,
        content: rel_path,
        summary: format!("[手机快传图片] {:.1} KB", bytes.len() as f64 / 1024.0),
        source_app: source_label.to_string(),
        source_process: "ClipVertex.LanSync".to_string(),
        created_at: now_iso_string(),
        is_pinned: false,
        char_count: bytes.len() as i64,
        sha256: hash,
        ..Default::default()
    };
    if db.insert_item(&mut item).is_err() {
        return false;
    }
    on_event(LanEvent::ImageReceived {
        item,
        full_path: full_path.to_string_lossy().into_owned(),
        bytes: bytes.to_vec(),
    });
    on_event(LanEvent::Status(format!(
        "✓ 已收到来自【{source_label}】的图片"
    )));
    true
}

fn build_mobile_web_app_html(token: &str) -> String {
    format!(
        r#"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1,maximum-scale=1,user-scalable=no">
<title>ClipVertex v0.1 局域网双向快传</title>
<style>
*{{box-sizing:border-box;margin:0;padding:0;-webkit-tap-highlight-color:transparent;}}
body{{background:#111114;color:#f4f4f5;font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,sans-serif;padding:16px;max-width:560px;margin:0 auto;}}
.hdr{{display:flex;align-items:center;justify-content:space-between;margin-bottom:14px;padding-bottom:10px;border-bottom:1px solid #27272e;}}
.brand{{display:flex;align-items:center;gap:8px;font-weight:700;font-size:16px;}}
.badge{{background:rgba(59,130,246,.16);color:#60a5fa;font-size:11px;padding:2px 8px;border-radius:6px;}}
.card{{background:#18181c;border:1px solid #27272e;border-radius:12px;padding:14px;margin-bottom:14px;}}
.title{{font-size:13px;font-weight:600;color:#8e8e96;margin-bottom:10px;display:flex;justify-content:space-between;align-items:center;}}
textarea{{width:100%;height:96px;background:#111114;color:#f4f4f5;border:1px solid #27272e;border-radius:8px;padding:10px;font-size:14px;resize:none;outline:none;}}
textarea:focus{{border-color:#3b82f6;}}
.btn-row{{display:flex;gap:8px;margin-top:10px;}}
.btn{{flex:1;padding:10px 12px;border-radius:8px;border:none;font-weight:600;font-size:13.5px;cursor:pointer;text-align:center;}}
.btn-pri{{background:#3b82f6;color:#fff;}}
.btn-sec{{background:#232329;color:#e4e4e7;border:1px solid #2e2e36;}}
.item{{background:#111114;border:1px solid #27272e;border-radius:9px;padding:10px 12px;margin-bottom:8px;}}
.item-top{{display:flex;justify-content:space-between;align-items:center;font-size:11px;color:#8e8e96;margin-bottom:6px;}}
.item-txt{{font-size:13px;color:#e4e4e7;word-break:break-all;white-space:pre-wrap;max-height:110px;overflow:hidden;}}
.item-img{{max-width:100%;max-height:180px;border-radius:6px;display:block;margin:4px 0;}}
.copy-btn{{background:rgba(59,130,246,.16);color:#93c5fd;border:none;padding:4px 10px;border-radius:5px;font-size:11.5px;font-weight:600;cursor:pointer;}}
#toast{{position:fixed;bottom:20px;left:50%;transform:translateX(-50%);background:#10b981;color:#fff;padding:8px 18px;border-radius:20px;font-size:13px;font-weight:600;display:none;}}
</style>
</head>
<body>
<div class="hdr">
  <div class="brand">ClipVertex 局域网快传 <span class="badge">v0.1 离线直连</span></div>
  <button class="copy-btn" id="refreshBtn">刷新</button>
</div>
<div class="card">
  <div class="title"><span>发送到电脑剪贴板</span></div>
  <textarea id="txtInput" placeholder="在此输入或粘贴文字，点击下方按钮秒传至电脑剪贴板..."></textarea>
  <div class="btn-row">
    <button class="btn btn-pri" id="sendTextBtn">发送文字</button>
    <label class="btn btn-sec">发送图片<input type="file" accept="image/*" id="imgInput" style="display:none"></label>
  </div>
</div>
<div class="card">
  <div class="title"><span>电脑最近剪贴板</span><span id="cnt" style="font-size:11px">加载中...</span></div>
  <div id="list"></div>
</div>
<div id="toast"></div>
<script>
const TOKEN = "{token}";
function makeEl(tag, cls){{const el=document.createElement(tag);if(cls)el.className=cls;return el;}}
function toast(msg){{const t=document.getElementById('toast');t.textContent=msg;t.style.display='block';setTimeout(function(){{t.style.display='none';}},2200);}}
async function sendText(){{
  const el=document.getElementById('txtInput');const val=el.value.trim();if(!val)return;
  const r=await fetch('/api/text?t='+encodeURIComponent(TOKEN),{{method:'POST',body:val}});
  if(r.ok){{el.value='';toast('已秒传至电脑剪贴板');loadItems();}}
}}
async function sendImage(input){{
  const file=input.files[0];if(!file)return;
  toast('正在直传图片...');
  const buf=await file.arrayBuffer();
  const r=await fetch('/api/image?t='+encodeURIComponent(TOKEN),{{method:'POST',body:buf}});
  if(r.ok){{input.value='';toast('图片已直传至电脑');loadItems();}}
}}
function copyTxt(t){{
  if(navigator.clipboard){{navigator.clipboard.writeText(t).then(function(){{toast('已复制到手机剪贴板');}});}}
  else{{const ta=document.createElement('textarea');ta.value=t;document.body.appendChild(ta);ta.select();document.execCommand('copy');document.body.removeChild(ta);toast('已复制');}}
}}
async function loadItems(){{
  try{{
    const r=await fetch('/api/items?t='+encodeURIComponent(TOKEN));
    const arr=await r.json();
    document.getElementById('cnt').textContent=arr.length+' 条';
    const box=document.getElementById('list');
    while(box.firstChild){{box.removeChild(box.firstChild);}}
    arr.forEach(function(it){{
      const card=makeEl('div','item');
      const top=makeEl('div','item-top');
      const meta=makeEl('span');meta.textContent=it.type+' · '+it.time;
      const btn=makeEl('button','copy-btn');
      btn.textContent=it.isImage?'保存原图':'复制';
      btn.onclick=function(){{if(it.isImage){{window.open('/api/img?id='+encodeURIComponent(it.id)+'&t='+encodeURIComponent(TOKEN),'_blank');}}else{{copyTxt(it.text);}}}};
      top.appendChild(meta);top.appendChild(btn);card.appendChild(top);
      if(it.isImage){{const img=makeEl('img','item-img');img.src='/api/img?id='+encodeURIComponent(it.id)+'&t='+encodeURIComponent(TOKEN);card.appendChild(img);}}
      else{{const p=makeEl('div','item-txt');p.textContent=it.text;card.appendChild(p);}}
      box.appendChild(card);
    }});
  }}catch(e){{}}
}}
document.getElementById('refreshBtn').addEventListener('click',loadItems);
document.getElementById('sendTextBtn').addEventListener('click',sendText);
document.getElementById('imgInput').addEventListener('change',function(){{sendImage(this);}});
loadItems();setInterval(loadItems,4000);
</script>
</body>
</html>"#
    )
}
