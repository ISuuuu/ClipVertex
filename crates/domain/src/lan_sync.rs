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
//! * `/api/img` only serves image items present in the latest 20 items.
//! * Only private/loopback/link-local LAN peers are accepted on HTTP and UDP.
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
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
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
use crate::APP_VERSION;

pub const DEFAULT_HTTP_PORT: u16 = 28560;
pub const DEFAULT_UDP_PORT: u16 = 28569;

const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_MAX_CONNECTIONS: usize = 16;
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const AUTH_FAIL_WINDOW: Duration = Duration::from_secs(60);
const AUTH_FAIL_LIMIT: u32 = 20;
const UDP_RATE_WINDOW: Duration = Duration::from_secs(10);
const UDP_RATE_LIMIT: u32 = 20;
const UDP_GLOBAL_RATE_LIMIT: u32 = 40;
const RECENT_LAN_ITEMS_LIMIT: usize = 20;
const LIMITER_MAX_ENTRIES: usize = 4096;
const UDP_READ_TIMEOUT: Duration = Duration::from_millis(250);
const DRAIN_BUDGET_WORKER: Duration = Duration::from_millis(50);
const DRAIN_BUDGET_ACCEPT_503: Duration = Duration::from_millis(15);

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

/// Returns `true` only for loopback, RFC1918/ULA private, or link-local LAN peers.
pub fn is_allowed_lan_peer(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return mapped.is_loopback() || mapped.is_private() || mapped.is_link_local();
            }
            v6.is_loopback()
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

#[derive(Debug, Clone)]
pub struct LanSyncOptions {
    pub bind_ip: String,
    pub fallback_bind_ip: Option<String>,
    pub advertise_ip: String,
    pub preferred_port: u16,
    pub auto_mask: bool,
    pub lan_peer_pin: Option<String>,
    pub max_connections: usize,
    pub request_timeout: Duration,
    pub udp_bind_ip: String,
    pub udp_port: u16,
    pub lang: String,
}

impl Default for LanSyncOptions {
    fn default() -> Self {
        Self {
            bind_ip: "0.0.0.0".to_string(),
            fallback_bind_ip: None,
            advertise_ip: String::new(),
            preferred_port: DEFAULT_HTTP_PORT,
            auto_mask: true,
            lan_peer_pin: None,
            max_connections: DEFAULT_MAX_CONNECTIONS,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            udp_bind_ip: "0.0.0.0".to_string(),
            udp_port: DEFAULT_UDP_PORT,
            lang: "zh-CN".to_string(),
        }
    }
}

struct Shared {
    db: Arc<DatabaseService>,
    token: String,
    lang: String,
    auto_mask: Arc<AtomicBool>,
    request_timeout: Duration,
    running: Arc<AtomicBool>,
    limiter: AuthLimiter,
    on_event: Arc<dyn Fn(LanEvent) + Send + Sync>,
}

struct FailWindow {
    count: u32,
    started: Instant,
}

struct LimiterState {
    entries: HashMap<String, FailWindow>,
    ops: u64,
}

struct AuthLimiter {
    inner: Mutex<LimiterState>,
    limit: u32,
    window: Duration,
}

impl AuthLimiter {
    fn new(limit: u32, window: Duration) -> Self {
        Self {
            inner: Mutex::new(LimiterState {
                entries: HashMap::new(),
                ops: 0,
            }),
            limit,
            window,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, LimiterState> {
        match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn prune_locked(&self, state: &mut LimiterState, peer: &str) {
        state.ops = state.ops.wrapping_add(1);
        if state.ops.is_multiple_of(64) || state.entries.len() >= LIMITER_MAX_ENTRIES {
            let window = self.window;
            state
                .entries
                .retain(|_, entry| entry.started.elapsed() < window);
        }
        if state.entries.len() >= LIMITER_MAX_ENTRIES && !state.entries.contains_key(peer) {
            if let Some(oldest_key) = state
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.started)
                .map(|(k, _)| k.clone())
            {
                state.entries.remove(&oldest_key);
            }
        }
    }

    fn reset_if_expired<'a>(
        entries: &'a mut HashMap<String, FailWindow>,
        peer: &str,
        window: Duration,
    ) -> &'a mut FailWindow {
        let entry = entries.entry(peer.to_string()).or_insert(FailWindow {
            count: 0,
            started: Instant::now(),
        });
        if entry.started.elapsed() >= window {
            entry.count = 0;
            entry.started = Instant::now();
        }
        entry
    }

    fn is_blocked(&self, peer: &str) -> bool {
        let state = self.lock();
        state.entries.get(peer).is_some_and(|window| {
            window.count >= self.limit && window.started.elapsed() < self.window
        })
    }

    fn check_and_note(&self, peer: &str) -> bool {
        let mut state = self.lock();
        self.prune_locked(&mut state, peer);
        let entry = Self::reset_if_expired(&mut state.entries, peer, self.window);
        if entry.count >= self.limit {
            return false;
        }
        entry.count = entry.count.saturating_add(1);
        true
    }

    fn record_failure(&self, peer: &str) {
        let mut state = self.lock();
        self.prune_locked(&mut state, peer);
        let entry = Self::reset_if_expired(&mut state.entries, peer, self.window);
        entry.count = entry.count.saturating_add(1);
    }

    fn record_success(&self, peer: &str) {
        self.lock().entries.remove(peer);
    }
}

pub struct LanSyncServer {
    running: Arc<AtomicBool>,
    auto_mask: Arc<AtomicBool>,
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

        let listener = match bind_listener(&options.bind_ip, options.preferred_port) {
            Ok(listener) => listener,
            Err(primary_err) => {
                if let Some(fallback) = options
                    .fallback_bind_ip
                    .as_deref()
                    .map(str::trim)
                    .filter(|ip| !ip.is_empty() && *ip != options.bind_ip)
                {
                    bind_listener(fallback, options.preferred_port).map_err(|_| primary_err)?
                } else {
                    return Err(primary_err);
                }
            }
        };
        let _ = listener.set_nonblocking(true);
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
        let auto_mask = Arc::new(AtomicBool::new(options.auto_mask));
        let active_connections = Arc::new(AtomicUsize::new(0));

        let shared = Arc::new(Shared {
            db: db.clone(),
            token: session_token.clone(),
            lang: options.lang.clone(),
            auto_mask: auto_mask.clone(),
            request_timeout: options.request_timeout,
            running: running.clone(),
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
            auto_mask,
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

    pub fn set_auto_mask(&self, enabled: bool) {
        self.auto_mask.store(enabled, Ordering::SeqCst);
    }

    pub fn auto_mask(&self) -> bool {
        self.auto_mask.load(Ordering::SeqCst)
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
        // Best-effort wake; the listener is also nonblocking so join never hangs.
        let _ = TcpStream::connect_timeout(&self.wake_addr, Duration::from_millis(50));
        if let Some(handle) = self.http_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.udp_thread.take() {
            let _ = handle.join();
        }
        let drain_deadline = Instant::now() + Duration::from_millis(500);
        while self.active_connections.load(Ordering::SeqCst) > 0 && Instant::now() < drain_deadline
        {
            thread::sleep(Duration::from_millis(10));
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
        Err(err) => {
            on_event(LanEvent::Status(format!(
                "⚠ 局域网 UDP 监听端口 {} 启动失败: {err}",
                options.udp_port
            )));
            return (false, None, None);
        }
    };
    let _ = socket.set_broadcast(true);
    let _ = socket.set_read_timeout(Some(UDP_READ_TIMEOUT));
    let local_addr = socket.local_addr().ok();

    let pin = pin.to_string();
    let lang = options.lang.clone();
    let handle = thread::spawn(move || {
        let mut replay = ReplayGuard::default();
        let udp_limiter = AuthLimiter::new(UDP_RATE_LIMIT, UDP_RATE_WINDOW);
        let global_limiter = AuthLimiter::new(UDP_GLOBAL_RATE_LIMIT, UDP_RATE_WINDOW);
        let mut warned_legacy_proto = false;
        let mut buf = vec![0u8; 65536];
        while running.load(Ordering::Relaxed) {
            match socket.recv_from(&mut buf) {
                Ok((n, peer)) => {
                    if !is_allowed_lan_peer(peer.ip()) {
                        continue;
                    }
                    if lan_crypto::peek_packet_sender_id(&buf[..n]) == Some(node_id.as_str()) {
                        continue;
                    }
                    if !global_limiter.check_and_note("__global__") {
                        continue;
                    }
                    let peer_ip = peer.ip().to_string();
                    if !udp_limiter.check_and_note(&peer_ip) {
                        continue;
                    }
                    let now = lan_crypto::unix_now_secs();
                    match lan_crypto::decrypt_peer_packet_at(&buf[..n], &pin, &mut replay, now) {
                        Ok(packet) => {
                            if packet.sender_id != node_id && !packet.text.trim().is_empty() {
                                ingest_text(&db, &packet.text, "💻 局域网电脑加密同步", &on_event);
                            }
                        }
                        Err(CoreError::Crypto(msg))
                            if !warned_legacy_proto
                                && msg.starts_with("incompatible protocol version") =>
                        {
                            warned_legacy_proto = true;
                            on_event(LanEvent::Status(format!(
                                "⚠ {}",
                                crate::i18n::tr(&lang, "LanLegacyProtoNotice")
                            )));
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
                        DRAIN_BUDGET_ACCEPT_503,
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
            Err(ref err) if err.kind() == ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(20));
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
    if !is_allowed_lan_peer(peer.ip()) {
        reject_connection(
            stream,
            "403 Forbidden",
            b"403 Private LAN peers only",
            DRAIN_BUDGET_WORKER,
        );
        return;
    }

    let _ = stream.set_nonblocking(false);
    let _ = stream.set_write_timeout(Some(shared.request_timeout));
    let deadline = Instant::now() + shared.request_timeout;
    let peer_key = peer.ip().to_string();

    if shared.limiter.is_blocked(&peer_key) {
        reject_connection(
            stream,
            "429 Too Many Requests",
            b"429 Rate Limited",
            DRAIN_BUDGET_WORKER,
        );
        return;
    }

    let head = match read_request_head(&mut stream, deadline, &shared.running) {
        Ok(Some(head)) => head,
        Ok(None) => {
            send_response_and_drain(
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
        send_response_and_drain(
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
            send_response_and_drain(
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
                send_response_and_drain(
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
        send_response_and_drain(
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
        &shared.running,
    ) {
        Ok(Some(body)) => body,
        Ok(None) => {
            send_response_and_drain(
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
    send_response_and_drain(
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
            body: build_mobile_web_app_html(&shared.token, &shared.lang).into_bytes(),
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
            if !ingest_text(&shared.db, &text, "📱 手机扫码快传", &shared.on_event) {
                return Response::json("500 Internal Server Error", br#"{"ok":false}"#.to_vec());
            }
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
    let allowed = shared
        .db
        .get_recent_items("", "all", RECENT_LAN_ITEMS_LIMIT)
        .map(|items| {
            items
                .iter()
                .any(|it| it.id == id && it.item_type.is_image())
        })
        .unwrap_or(false);
    if !allowed {
        return Response::text("404 Not Found", "Not Found");
    }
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
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Response::text("404 Not Found", "Not Found");
        }
        Err(_) => {
            return Response::text("500 Internal Server Error", "Internal Error");
        }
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
    let items = match shared
        .db
        .get_recent_items("", "all", RECENT_LAN_ITEMS_LIMIT)
    {
        Ok(items) => items,
        Err(_) => return b"[]".to_vec(),
    };
    let auto_mask = shared.auto_mask.load(Ordering::SeqCst);
    let dtos: Vec<MobileItemDto> = items
        .into_iter()
        .map(|item| {
            let is_image = item.item_type.is_image();
            let time = item.parsed_created_at().format("%H:%M:%S").to_string();
            let (text, summary, ocr) = if is_image {
                let summary = item.summary.clone();
                (summary.clone(), summary, item.ocr_text.clone())
            } else if auto_mask {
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
            let ocr = if auto_mask {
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
    running: &AtomicBool,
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
        if !running.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(None);
        }
        stream.set_read_timeout(Some(remaining.min(Duration::from_millis(250))))?;
        match stream.read(&mut chunk) {
            Ok(0) => return Ok(None),
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
            Err(ref err)
                if err.kind() == ErrorKind::WouldBlock || err.kind() == ErrorKind::TimedOut =>
            {
                continue;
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
            let key = name.trim().to_ascii_lowercase();
            let val = value.trim().to_string();
            if key == "content-length" && headers.contains_key("content-length") {
                return None;
            }
            headers.entry(key).or_insert(val);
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
    running: &AtomicBool,
) -> std::io::Result<Option<Vec<u8>>> {
    let mut body = Vec::with_capacity(content_length.min(MAX_BODY_BYTES));
    if raw.len() > body_offset {
        let available = (raw.len() - body_offset).min(content_length);
        body.extend_from_slice(&raw[body_offset..body_offset + available]);
    }
    let mut chunk = [0u8; 4096];
    while body.len() < content_length {
        if !running.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(None);
        }
        stream.set_read_timeout(Some(remaining.min(Duration::from_millis(250))))?;
        let want = (content_length - body.len()).min(chunk.len());
        match stream.read(&mut chunk[..want]) {
            Ok(0) => return Ok(None),
            Ok(n) => body.extend_from_slice(&chunk[..n]),
            Err(ref err)
                if err.kind() == ErrorKind::WouldBlock || err.kind() == ErrorKind::TimedOut =>
            {
                continue;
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
         X-Frame-Options: DENY\r\n\
         Referrer-Policy: no-referrer\r\n\
         Content-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src blob: data:; connect-src 'self'\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    if !body.is_empty() {
        stream.write_all(body)?;
    }
    stream.flush()
}

/// Writes a response and briefly drains unread request bytes before closing.
/// Closing a socket that still has unread data makes Windows send an RST,
/// which can discard the HTTP status before the peer reads it.
fn send_response_and_drain(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) {
    let _ = write_http(stream, status, content_type, body);
    drain_and_shutdown(stream, DRAIN_BUDGET_WORKER);
}

fn drain_and_shutdown(stream: &mut TcpStream, budget: Duration) {
    let _ = stream.shutdown(Shutdown::Write);
    let _ = stream.set_read_timeout(Some(budget));
    let deadline = Instant::now() + budget;
    let mut sink = [0u8; 4096];
    let mut drained = 0usize;
    const MAX_DRAIN_BYTES: usize = 256 * 1024;
    while Instant::now() < deadline && drained < MAX_DRAIN_BYTES {
        match stream.read(&mut sink) {
            Ok(0) => break,
            Ok(n) => drained += n,
            Err(_) => break,
        }
    }
}

fn reject_connection(mut stream: TcpStream, status: &str, body: &[u8], drain_budget: Duration) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_write_timeout(Some(Duration::from_millis(20)));
    let _ = write_http(&mut stream, status, "text/plain; charset=utf-8", body);
    drain_and_shutdown(&mut stream, drain_budget);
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
    if bytes.len() >= 26 && &bytes[0..2] == b"BM" && bytes[6..10] == [0, 0, 0, 0] {
        let dib_size = u32::from_le_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]);
        if matches!(dib_size, 12 | 40 | 52 | 56 | 108 | 124) {
            return Some(("bmp", "image/bmp"));
        }
    }
    None
}

fn ingest_text(
    db: &DatabaseService,
    text: &str,
    source_label: &str,
    on_event: &Arc<dyn Fn(LanEvent) + Send + Sync>,
) -> bool {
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
    inserted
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
    if !full_path.exists() {
        static IMAGE_TMP_SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = IMAGE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_path = images_dir.join(format!("{file_name}.tmp.{}.{seq}", std::process::id()));
        let write_res = (|| -> std::io::Result<()> {
            let mut file = std::fs::File::create(&tmp_path)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            Ok(())
        })();
        if write_res.is_err() || std::fs::rename(&tmp_path, &full_path).is_err() {
            let _ = std::fs::remove_file(&tmp_path);
            if !full_path.exists() {
                return false;
            }
        }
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

fn build_mobile_web_app_html(token: &str, lang: &str) -> String {
    let version = APP_VERSION;
    let html_lang = if lang == "en-US" { "en" } else { "zh-CN" };
    let risk_notice = crate::i18n::tr(lang, "LanSyncHttpRiskNotice");
    format!(
        r#"<!DOCTYPE html>
<html lang="{html_lang}">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1,maximum-scale=1,user-scalable=no">
<title>ClipVertex v{version} 局域网双向快传</title>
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
.risk-note{{font-size:11.5px;color:#fbbf24;background:rgba(245,158,11,.10);border:1px solid rgba(245,158,11,.24);border-radius:8px;padding:8px 10px;margin-top:4px;text-align:center;line-height:1.45;}}
#toast{{position:fixed;bottom:20px;left:50%;transform:translateX(-50%);background:#10b981;color:#fff;padding:8px 18px;border-radius:20px;font-size:13px;font-weight:600;display:none;}}
</style>
</head>
<body>
<div class="hdr">
  <div class="brand">ClipVertex 局域网快传 <span class="badge">v{version} 离线直连</span></div>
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
<div class="risk-note">{risk_notice}</div>
<div id="toast"></div>
<script>
const TOKEN = "{token}";
if(window.history&&window.history.replaceState){{try{{window.history.replaceState(null,'','/');}}catch(e){{}}}}
let activeBlobUrls=[];
let loadGen=0;
function revokeBlobUrls(){{while(activeBlobUrls.length){{try{{URL.revokeObjectURL(activeBlobUrls.pop());}}catch(e){{}}}}}}
function makeEl(tag, cls){{const el=document.createElement(tag);if(cls)el.className=cls;return el;}}
function toast(msg){{const t=document.getElementById('toast');t.textContent=msg;t.style.display='block';setTimeout(function(){{t.style.display='none';}},2200);}}
async function sendText(){{
  const el=document.getElementById('txtInput');const val=el.value;if(!val||!val.trim())return;
  try{{
    const r=await fetch('/api/text',{{method:'POST',headers:{{'X-ClipVertex-Token':TOKEN}},body:val}});
    if(r.ok){{el.value='';toast('已秒传至电脑剪贴板');loadItems();}}
    else{{toast('发送失败 ('+r.status+')');}}
  }}catch(e){{toast('发送失败');}}
}}
async function sendImage(input){{
  const file=input.files[0];if(!file)return;
  toast('正在直传图片...');
  try{{
    const buf=await file.arrayBuffer();
    const r=await fetch('/api/image',{{method:'POST',headers:{{'X-ClipVertex-Token':TOKEN}},body:buf}});
    if(r.ok){{input.value='';toast('图片已直传至电脑');loadItems();}}
    else{{input.value='';toast('图片发送失败 ('+r.status+')');}}
  }}catch(e){{input.value='';toast('图片发送失败');}}
}}
function fallbackCopy(t){{
  const ta=document.createElement('textarea');ta.value=t;ta.style.position='fixed';ta.style.opacity='0';
  document.body.appendChild(ta);ta.focus();ta.select();
  const ok=document.execCommand('copy');document.body.removeChild(ta);
  toast(ok?'已复制':'复制失败');
}}
function copyTxt(t){{
  if(navigator.clipboard&&navigator.clipboard.writeText){{navigator.clipboard.writeText(t).then(function(){{toast('已复制到手机剪贴板');}}).catch(function(){{fallbackCopy(t);}});}}
  else{{fallbackCopy(t);}}
}}
async function saveImage(id){{
  try{{
    const r=await fetch('/api/img?id='+encodeURIComponent(id),{{headers:{{'X-ClipVertex-Token':TOKEN}}}});
    if(!r.ok){{toast('下载失败 ('+r.status+')');return;}}
    const blob=await r.blob();
    const u=URL.createObjectURL(blob);
    const a=document.createElement('a');
    a.href=u;
    a.download='clipvertex-'+id;
    document.body.appendChild(a);
    a.click();
    document.body.removeChild(a);
    setTimeout(function(){{URL.revokeObjectURL(u);}},1000);
  }}catch(e){{toast('下载失败');}}
}}
async function loadItems(){{
  const gen=++loadGen;
  try{{
    const r=await fetch('/api/items',{{headers:{{'X-ClipVertex-Token':TOKEN}}}});
    if(!r.ok)return;
    const arr=await r.json();
    if(gen!==loadGen)return;
    document.getElementById('cnt').textContent=arr.length+' 条';
    const box=document.getElementById('list');
    revokeBlobUrls();
    while(box.firstChild){{box.removeChild(box.firstChild);}}
    arr.forEach(function(it){{
      const card=makeEl('div','item');
      const top=makeEl('div','item-top');
      const meta=makeEl('span');meta.textContent=it.type+' · '+it.time;
      const btn=makeEl('button','copy-btn');
      btn.textContent=it.isImage?'保存原图':'复制';
      btn.onclick=function(){{if(it.isImage){{saveImage(it.id);}}else{{copyTxt(it.text);}}}};
      top.appendChild(meta);top.appendChild(btn);card.appendChild(top);
      if(it.isImage){{
        const img=makeEl('img','item-img');
        card.appendChild(img);
        fetch('/api/img?id='+encodeURIComponent(it.id),{{headers:{{'X-ClipVertex-Token':TOKEN}}}})
          .then(function(resp){{return resp.ok?resp.blob():null;}})
          .then(function(blob){{
            if(!blob)return;
            const u=URL.createObjectURL(blob);
            if(gen!==loadGen){{URL.revokeObjectURL(u);return;}}
            activeBlobUrls.push(u);
            img.src=u;
          }}).catch(function(){{}});
      }}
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
