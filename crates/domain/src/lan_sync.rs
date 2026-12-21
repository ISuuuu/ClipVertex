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
use sha2::{Digest, Sha256};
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
const SESSION_COOKIE_NAME: &str = "cv_sid";
const CLEAR_SESSION_COOKIE: &str = "cv_sid=; Path=/; Max-Age=0; HttpOnly; SameSite=Strict";
const MOBILE_WEB_TEMPLATE: &str = include_str!("lan_sync_web.html");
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

/// Returns `true` for RFC6598 CGNAT IPv4 addresses (`100.64.0.0/10`, used by
/// overlay VPNs such as Tailscale), including IPv4-mapped IPv6 addresses.
pub fn is_cgnat_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let octets = v4.octets();
            octets[0] == 100 && (octets[1] & 0xC0) == 64
        }
        IpAddr::V6(v6) => v6.to_ipv4_mapped().is_some_and(|v4| {
            let octets = v4.octets();
            octets[0] == 100 && (octets[1] & 0xC0) == 64
        }),
    }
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

/// Returns `true` for [`is_allowed_lan_peer`], and additionally permits CGNAT
/// (`100.64.0.0/10`) peers when `allow_cgnat` is enabled (e.g. Tailscale mode).
pub fn is_allowed_lan_peer_with_policy(ip: IpAddr, allow_cgnat: bool) -> bool {
    is_allowed_lan_peer(ip) || (allow_cgnat && is_cgnat_ip(ip))
}

#[derive(Debug, Clone)]
pub struct LanSyncOptions {
    pub bind_ip: String,
    pub fallback_bind_ip: Option<String>,
    pub advertise_ip: String,
    pub preferred_port: u16,
    pub auto_mask: bool,
    pub allow_cgnat_peers: bool,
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
            allow_cgnat_peers: false,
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
    allow_cgnat_peers: bool,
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
            allow_cgnat_peers: options.allow_cgnat_peers,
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
    let allow_cgnat_peers = options.allow_cgnat_peers;
    let handle = thread::spawn(move || {
        let mut replay = ReplayGuard::default();
        let udp_limiter = AuthLimiter::new(UDP_RATE_LIMIT, UDP_RATE_WINDOW);
        let global_limiter = AuthLimiter::new(UDP_GLOBAL_RATE_LIMIT, UDP_RATE_WINDOW);
        let mut warned_legacy_proto = false;
        let mut buf = vec![0u8; 65536];
        while running.load(Ordering::Relaxed) {
            match socket.recv_from(&mut buf) {
                Ok((n, peer)) => {
                    if !is_allowed_lan_peer_with_policy(peer.ip(), allow_cgnat_peers) {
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
    if !is_allowed_lan_peer_with_policy(peer.ip(), shared.allow_cgnat_peers) {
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
                &[],
            );
            return;
        }
        Err(_) => return,
    };

    if head.method == "GET"
        && head.path == "/favicon.ico"
        && head
            .headers
            .get("content-length")
            .is_none_or(|raw| raw.trim() == "0")
    {
        send_response_and_drain(
            &mut stream,
            "204 No Content",
            "text/plain; charset=utf-8",
            b"",
            &[],
        );
        return;
    }

    // Authentication is strictly first: no body allocation before this check.
    // Cookie auth is restricted to HTML entry points so `/api/*` endpoints remain
    // immune to CSRF.
    let is_html_entry = head.method == "GET" && (head.path == "/" || head.path == "/index.html");
    let cookie_token = extract_cookie(
        head.headers.get("cookie").map(String::as_str),
        SESSION_COOKIE_NAME,
    );
    let provided = head
        .headers
        .get("x-clipvertex-token")
        .map(String::as_str)
        .or_else(|| head.query.get("t").map(String::as_str))
        .or(if is_html_entry { cookie_token } else { None })
        .unwrap_or("");
    if !lan_crypto::constant_time_eq(provided.as_bytes(), shared.token.as_bytes()) {
        shared.limiter.record_failure(&peer_key);
        let clear_headers = [("Set-Cookie", CLEAR_SESSION_COOKIE)];
        let extra = if cookie_token.is_some() {
            &clear_headers[..]
        } else {
            &[]
        };
        send_response_and_drain(
            &mut stream,
            "403 Forbidden",
            "text/plain; charset=utf-8",
            b"403 Unauthorized Session Token. Please re-scan the QR code on ClipVertex.",
            extra,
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
                &[],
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
                    &[],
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
            &[],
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
                &[],
            );
            return;
        }
        Err(_) => return,
    };

    let response = route(&head, &body, shared);
    let extra_refs: Vec<(&str, &str)> = response
        .extra_headers
        .iter()
        .map(|(k, v)| (*k, v.as_str()))
        .collect();
    send_response_and_drain(
        &mut stream,
        response.status,
        response.content_type,
        &response.body,
        &extra_refs,
    );
}

struct Response {
    status: &'static str,
    content_type: &'static str,
    body: Vec<u8>,
    extra_headers: Vec<(&'static str, String)>,
}

impl Response {
    fn text(status: &'static str, body: &str) -> Self {
        Self {
            status,
            content_type: "text/plain; charset=utf-8",
            body: body.as_bytes().to_vec(),
            extra_headers: Vec::new(),
        }
    }

    fn json(status: &'static str, body: Vec<u8>) -> Self {
        Self {
            status,
            content_type: "application/json; charset=utf-8",
            body,
            extra_headers: Vec::new(),
        }
    }

    fn not_modified(etag: String) -> Self {
        Self {
            status: "304 Not Modified",
            content_type: "",
            body: Vec::new(),
            extra_headers: vec![("ETag", etag)],
        }
    }
}

fn route(head: &RequestHead, body: &[u8], shared: &Shared) -> Response {
    match (head.method.as_str(), head.path.as_str()) {
        ("GET", "/") | ("GET", "/index.html") => Response {
            status: "200 OK",
            content_type: "text/html; charset=utf-8",
            body: build_mobile_web_app_html(&shared.token, &shared.lang).into_bytes(),
            extra_headers: vec![(
                "Set-Cookie",
                format!(
                    "{SESSION_COOKIE_NAME}={}; Path=/; HttpOnly; SameSite=Strict",
                    shared.token
                ),
            )],
        },
        ("GET", "/api/items") => serve_items(head, shared),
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
    let if_none_match = head.headers.get("if-none-match").map(String::as_str);
    if !item.sha256.is_empty() && etag_matches(if_none_match, &item.sha256) && path.is_file() {
        return Response::not_modified(format!("\"{}\"", item.sha256));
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
    let etag = if item.sha256.is_empty() {
        short_sha256_hex(&bytes)
    } else {
        item.sha256
    };
    if etag_matches(if_none_match, &etag) {
        return Response::not_modified(format!("\"{etag}\""));
    }
    Response {
        status: "200 OK",
        content_type: mime,
        body: bytes,
        extra_headers: vec![("ETag", format!("\"{etag}\""))],
    }
}

fn serve_items(head: &RequestHead, shared: &Shared) -> Response {
    let items = match shared
        .db
        .get_recent_items("", "all", RECENT_LAN_ITEMS_LIMIT)
    {
        Ok(items) => items,
        Err(_) => return Response::json("200 OK", b"[]".to_vec()),
    };
    let auto_mask = shared.auto_mask.load(Ordering::SeqCst);
    let etag = compute_items_etag(&items, auto_mask);
    if etag_matches(head.headers.get("if-none-match").map(String::as_str), &etag) {
        return Response::not_modified(format!("\"{etag}\""));
    }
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
    let body = serde_json::to_vec(&dtos).unwrap_or_else(|_| b"[]".to_vec());
    Response {
        status: "200 OK",
        content_type: "application/json; charset=utf-8",
        body,
        extra_headers: vec![("ETag", format!("\"{etag}\""))],
    }
}

fn short_sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    hex::encode(&digest[..16])
}

fn compute_items_etag(items: &[ClipboardItem], auto_mask: bool) -> String {
    let mut hasher = Sha256::new();
    hasher.update([u8::from(auto_mask)]);
    hasher.update((items.len() as u64).to_le_bytes());
    for item in items {
        hasher.update(item.id.to_le_bytes());
        hasher.update([u8::from(item.is_pinned)]);
        for field in [
            item.item_type.as_str(),
            item.created_at.as_str(),
            item.summary.as_str(),
            item.content.as_str(),
            item.ocr_text.as_str(),
        ] {
            hasher.update((field.len() as u64).to_le_bytes());
            hasher.update(field.as_bytes());
        }
    }
    let digest = hasher.finalize();
    hex::encode(&digest[..16])
}

fn etag_matches(if_none_match: Option<&str>, etag: &str) -> bool {
    let Some(raw) = if_none_match else {
        return false;
    };
    for candidate in raw.split(',') {
        let trimmed = candidate.trim();
        if trimmed == "*" {
            return true;
        }
        let unweakened = trimmed.strip_prefix("W/").unwrap_or(trimmed).trim();
        let unquoted = unweakened
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(unweakened);
        if unquoted == etag {
            return true;
        }
    }
    false
}

fn extract_cookie<'a>(cookie_header: Option<&'a str>, name: &str) -> Option<&'a str> {
    let header = cookie_header?;
    for part in header.split(';') {
        if let Some((k, v)) = part.trim().split_once('=') {
            if k.trim() == name {
                return Some(v.trim());
            }
        }
    }
    None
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
            if key == "cookie" {
                headers
                    .entry(key)
                    .and_modify(|existing: &mut String| {
                        existing.push_str("; ");
                        existing.push_str(&val);
                    })
                    .or_insert(val);
                continue;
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
    extra_headers: &[(&str, &str)],
) -> std::io::Result<()> {
    let bodyless = status.starts_with("204") || status.starts_with("304");
    let mut head = format!("HTTP/1.1 {status}\r\n");
    if !bodyless {
        head.push_str(&format!(
            "Content-Type: {content_type}\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    head.push_str(
        "Cache-Control: no-store, no-cache\r\n\
         X-Content-Type-Options: nosniff\r\n\
         X-Frame-Options: DENY\r\n\
         Referrer-Policy: no-referrer\r\n\
         Content-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src blob: data:; connect-src 'self'\r\n",
    );
    for (name, value) in extra_headers {
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    head.push_str("Connection: close\r\n\r\n");
    stream.write_all(head.as_bytes())?;
    if !bodyless && !body.is_empty() {
        stream.write_all(body)?;
    }
    stream.flush()
}

/// Writes a response and briefly drains unread request bytes before closing.
/// Closing a socket that still has unread data makes Windows send an RST,
/// which can discard the HTTP status before the peer reads it.
fn send_response_and_drain(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
    extra_headers: &[(&str, &str)],
) {
    let _ = write_http(stream, status, content_type, body, extra_headers);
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
    let _ = write_http(&mut stream, status, "text/plain; charset=utf-8", body, &[]);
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

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WebI18n<'a> {
    expired_notice: &'a str,
    retry_notice: &'a str,
    count_fmt: &'a str,
    copy: &'a str,
    copied: &'a str,
    copied_to_phone: &'a str,
    copy_fail: &'a str,
    save_img: &'a str,
    sent_text: &'a str,
    send_fail: &'a str,
    sending_img: &'a str,
    sent_img: &'a str,
    img_send_fail: &'a str,
    img_too_large: &'a str,
    download_fail: &'a str,
    expired_short: &'a str,
    img_pending: &'a str,
    img_loading: &'a str,
    img_failed: &'a str,
}

fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn safe_script_json<T: Serialize>(value: &T) -> String {
    serde_json::to_string(value)
        .unwrap_or_else(|_| "{}".to_string())
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
}

fn build_mobile_web_app_html(token: &str, lang: &str) -> String {
    let is_en = lang == "en-US";
    let html_lang = if is_en { "en" } else { "zh-CN" };
    let risk_notice = escape_html(crate::i18n::tr(lang, "LanSyncHttpRiskNotice"));
    let i18n = if is_en {
        WebI18n {
            expired_notice: "Session expired. Please re-scan the QR code on ClipVertex.",
            retry_notice: "Connection lost, retrying...",
            count_fmt: "{n} items",
            copy: "Copy",
            copied: "Copied",
            copied_to_phone: "Copied to clipboard",
            copy_fail: "Copy failed",
            save_img: "Save Image",
            sent_text: "Sent to PC clipboard",
            send_fail: "Send failed",
            sending_img: "Uploading image...",
            sent_img: "Image sent to PC",
            img_send_fail: "Image upload failed",
            img_too_large: "Image exceeds 16 MB limit",
            download_fail: "Download failed",
            expired_short: "Session expired, please re-scan",
            img_pending: "Scroll to load image",
            img_loading: "Loading image...",
            img_failed: "Failed to load (tap to retry)",
        }
    } else {
        WebI18n {
            expired_notice: "当前会话已失效，请在 ClipVertex 局域网快传界面重新扫码连接。",
            retry_notice: "连接已断开，正在重连...",
            count_fmt: "{n} 条",
            copy: "复制",
            copied: "已复制",
            copied_to_phone: "已复制到手机剪贴板",
            copy_fail: "复制失败",
            save_img: "保存原图",
            sent_text: "已秒传至电脑剪贴板",
            send_fail: "发送失败",
            sending_img: "正在直传图片...",
            sent_img: "图片已直传至电脑",
            img_send_fail: "图片发送失败",
            img_too_large: "图片超过 16 MB 限制",
            download_fail: "下载失败",
            expired_short: "会话已过期，请重新扫码",
            img_pending: "滚动到此处加载图片",
            img_loading: "正在加载图片...",
            img_failed: "加载失败（点击重试）",
        }
    };

    let replacements: &[(&str, &str)] = &[
        ("__HTML_LANG__", html_lang),
        (
            "__PAGE_TITLE__",
            if is_en {
                "ClipVertex v__APP_VERSION__ LAN Drop"
            } else {
                "ClipVertex v__APP_VERSION__ 局域网双向快传"
            },
        ),
        (
            "__BRAND_TITLE__",
            if is_en {
                "ClipVertex LAN Drop"
            } else {
                "ClipVertex 局域网快传"
            },
        ),
        (
            "__SEND_TITLE__",
            if is_en {
                "Send to PC Clipboard"
            } else {
                "发送到电脑剪贴板"
            },
        ),
        (
            "__TEXT_PLACEHOLDER__",
            if is_en {
                "Type or paste text here to send instantly to your PC..."
            } else {
                "在此输入或粘贴文字，点击下方按钮秒传至电脑剪贴板..."
            },
        ),
        (
            "__SEND_TEXT_BTN__",
            if is_en { "Send Text" } else { "发送文字" },
        ),
        (
            "__SEND_IMAGE_BTN__",
            if is_en { "Send Image" } else { "发送图片" },
        ),
        (
            "__LIST_TITLE__",
            if is_en {
                "Recent PC Clipboard"
            } else {
                "电脑最近剪贴板"
            },
        ),
        (
            "__COUNT_INIT__",
            if is_en { "Loading..." } else { "加载中..." },
        ),
        (
            "__EMPTY_TEXT__",
            if is_en {
                "No clipboard items yet."
            } else {
                "暂无剪贴板记录"
            },
        ),
        ("__RISK_NOTICE__", &risk_notice),
    ];

    let mut html = MOBILE_WEB_TEMPLATE.to_string();
    for (key, value) in replacements {
        html = html.replace(key, value);
    }
    html = html.replace("__APP_VERSION__", APP_VERSION);
    let token_json = safe_script_json(&token);
    let i18n_json = safe_script_json(&i18n);
    html = html.replace("__TOKEN_JSON__", &token_json);
    html.replace("__I18N_JSON__", &i18n_json)
}
