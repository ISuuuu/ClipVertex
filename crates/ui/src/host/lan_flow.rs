//! LAN sync bridge (Wave 2-B).
//!
//! Bridges `domain::lan_sync` to the host:
//! - the server thread pushes events into a **bounded** queue and wakes the UI
//!   thread with `PostMessageW(WM_APP_LAN_EVENT)`;
//! - while the user paused clipboard monitoring (`is_paused`), inbound events are
//!   dropped on arrival, so a LAN message can never overwrite the local
//!   clipboard behind the user's back (audit **R-07**);
//! - `stop()` joins the HTTP/UDP threads, so no listener survives shutdown.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use domain::database::DatabaseService;
use domain::lan_sync::{LanEvent, LanSyncOptions, LanSyncServer, DEFAULT_UDP_PORT};
use domain::models::QrMatrix;
use domain::qrcode::encode_to_matrix;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::host::types::{LanFlowConfig, LanInboundEvent, LanViewState, WM_APP_LAN_EVENT};

/// Maximum events buffered between the server thread and the UI thread.
pub const LAN_EVENT_QUEUE_CAPACITY: usize = 256;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn enqueue_event(
    inbox: &Mutex<VecDeque<LanInboundEvent>>,
    paused: &AtomicBool,
    event: LanInboundEvent,
) -> bool {
    if paused.load(Ordering::SeqCst) {
        return false;
    }
    let mut queue = lock(inbox);
    while queue.len() >= LAN_EVENT_QUEUE_CAPACITY {
        queue.pop_front();
    }
    queue.push_back(event);
    true
}

fn wake_lan_hwnd(notify_raw: isize) {
    if notify_raw == 0 {
        return;
    }
    unsafe {
        let _ = PostMessageW(
            HWND(notify_raw as *mut c_void),
            WM_APP_LAN_EVENT,
            WPARAM(0),
            LPARAM(0),
        );
    }
}

/// Owns the LAN server and the event bridge.
pub struct LanFlow {
    server: Option<LanSyncServer>,
    inbox: Arc<Mutex<VecDeque<LanInboundEvent>>>,
    paused: Arc<AtomicBool>,
    notify_raw: isize,
    qr: Option<QrMatrix>,
    status: String,
}

impl std::fmt::Debug for LanFlow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LanFlow")
            .field("running", &self.is_running())
            .field("paused", &self.is_paused())
            .finish_non_exhaustive()
    }
}

impl Default for LanFlow {
    fn default() -> Self {
        Self::new()
    }
}

impl LanFlow {
    pub fn new() -> Self {
        Self {
            server: None,
            inbox: Arc::new(Mutex::new(VecDeque::new())),
            paused: Arc::new(AtomicBool::new(false)),
            notify_raw: 0,
            qr: None,
            status: String::new(),
        }
    }

    pub fn start(
        &mut self,
        db: Arc<DatabaseService>,
        notify_hwnd: HWND,
        config: LanFlowConfig,
    ) -> Result<(), String> {
        if self.server.is_some() {
            return Ok(());
        }

        let notify_raw = notify_hwnd.0 as isize;
        let inbox = self.inbox.clone();
        let paused = self.paused.clone();
        let on_event: Arc<dyn Fn(LanEvent) + Send + Sync> = Arc::new(move |event| {
            let Some(mapped) = map_event(event) else {
                return;
            };
            // A paused monitor must not consume *anything*: no queue entry, no
            // wake-up, therefore no clipboard write on the UI thread.
            if enqueue_event(&inbox, &paused, mapped) {
                wake_lan_hwnd(notify_raw);
            }
        });

        let peer_pin = config.peer_pin.clone();
        let bind_ip = if config.bind_ip.trim().is_empty() {
            "0.0.0.0".to_string()
        } else {
            config.bind_ip.clone()
        };
        let options = LanSyncOptions {
            bind_ip,
            advertise_ip: config.advertise_ip.clone(),
            preferred_port: config.preferred_port,
            auto_mask: config.auto_mask,
            // UDP peer sync stays disabled when no PIN is configured; the port
            // is only claimed in that case and always comes from core.
            udp_port: if peer_pin.is_some() {
                DEFAULT_UDP_PORT
            } else {
                0
            },
            lan_peer_pin: peer_pin,
            request_timeout: Duration::from_millis(config.request_timeout_ms.max(500)),
            ..Default::default()
        };

        let server = LanSyncServer::start_with_options(options, db, on_event)
            .map_err(|error| format!("LAN start failed: {error}"))?;

        self.notify_raw = notify_raw;
        let url = server.pairing_url();
        self.qr = encode_to_matrix(&url).ok();
        self.status = format!("✓ 局域网同步已启动：{url}");
        self.server = Some(server);
        if notify_raw != 0 && self.push_inbound_event(LanInboundEvent::PairingReady { url }) {
            wake_lan_hwnd(notify_raw);
        }
        Ok(())
    }

    /// Stops and joins the listener threads. Safe to call when not running.
    pub fn stop(&mut self) {
        if let Some(mut server) = self.server.take() {
            server.stop();
        }
        lock(&self.inbox).clear();
        self.qr = None;
        self.status = String::new();
    }

    pub fn is_running(&self) -> bool {
        self.server.is_some()
    }

    /// Pausing drops everything already queued so nothing is replayed later.
    pub fn set_paused(&mut self, paused: bool) {
        self.paused.store(paused, Ordering::SeqCst);
        if paused {
            lock(&self.inbox).clear();
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    pub fn pairing_url(&self) -> Option<String> {
        self.server.as_ref().map(LanSyncServer::pairing_url)
    }

    pub fn qr_matrix(&self) -> Option<QrMatrix> {
        self.qr.clone()
    }

    /// Called on `WM_APP_LAN_EVENT` to drain events raised by the server thread.
    pub fn drain_events(&mut self) -> Vec<LanInboundEvent> {
        if self.is_paused() {
            lock(&self.inbox).clear();
            return Vec::new();
        }
        lock(&self.inbox).drain(..).collect()
    }

    pub fn view_state(&self) -> LanViewState {
        LanViewState {
            running: self.is_running(),
            url: self.pairing_url().unwrap_or_default(),
            qr: self.qr.clone(),
            status: self.status.clone(),
        }
    }

    /// Pushes one event through the same bounded path the server callback uses.
    /// Returns `false` while paused (the event is discarded).
    pub fn push_inbound_event(&self, event: LanInboundEvent) -> bool {
        enqueue_event(&self.inbox, &self.paused, event)
    }

    /// Sends local text to LAN peers when the server and a peer PIN exist.
    pub fn broadcast_text(&self, text: &str) -> bool {
        match self.server.as_ref() {
            Some(server) => server.broadcast_text(text).is_ok(),
            None => false,
        }
    }

    pub fn set_status(&mut self, status: impl Into<String>) {
        self.status = status.into();
    }
}

/// Maps a core [`LanEvent`] into the UI-bound [`LanInboundEvent`].
pub fn map_event(event: LanEvent) -> Option<LanInboundEvent> {
    match event {
        LanEvent::TextReceived { item, text } => {
            if text.trim().is_empty() {
                return None;
            }
            Some(LanInboundEvent::Text {
                text,
                peer: item.source_app,
            })
        }
        LanEvent::ImageReceived { item, .. } => Some(LanInboundEvent::Image {
            item_id: item.id,
            peer: item.source_app,
        }),
        LanEvent::Status(status) => Some(LanInboundEvent::StatusText {
            running: true,
            message: status,
        }),
    }
}
