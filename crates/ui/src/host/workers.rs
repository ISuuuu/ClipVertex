//! Bounded background worker pool (Wave 2-B).
//!
//! Audit items addressed here:
//! - **R-11** PNG persisting, database writes, thumbnail decoding and orphan GC
//!   never run on the UI thread; they are handed to dedicated workers through
//!   strictly bounded channels (`mpsc::sync_channel`, `try_send`), so a burst of
//!   clipboard events can never grow an unbounded queue or block the caller.
//! - **R-09** one single sequential OCR worker serves both manual OCR and the
//!   `ocr_status == Pending` backfill; results are written back as
//!   `Done`/`Empty`/`Failed` so an image without text is never retried forever.
//! - **R-02** the hardware poll worker owns a `ComGuard` for its whole lifetime,
//!   so WASAPI/GSMTC queries never fail because the thread has no apartment.
//! - Every response is delivered with `PostMessageW(WM_APP_WORKER_EVENT)` and
//!   pulled on the UI thread by [`WorkerPool::drain_responses`].
//! - [`WorkerPool::shutdown`] signals every worker and joins it; nothing leaks.

use std::collections::HashMap;
use std::ffi::c_void;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use domain::database::{resolve_app_icon_path, resolve_image_path, DatabaseService};
use domain::models::{now_iso_string, sha256_hex, ClipboardItem, ItemType, OcrStatus};
use win::app_icon::extract_exe_icon_png;
use win::clipboard::{decode_image_file_bgra, DibImage};
use win::com::ComGuard;
use win::media::query_current_media;
use win::ocr::try_recognize_image_file;
use win::sys_ctrl::{
    get_master_volume, get_screen_brightness, set_master_volume, set_screen_brightness,
};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::host::types::{
    ClipboardCapturePayload, MediaSnapshot, WorkerRequest, WorkerResponse, WM_APP_WORKER_EVENT,
};

/// Clipboard persist queue depth. Deep enough to absorb a multi-select burst,
/// shallow enough that the UI thread can never enqueue unbounded work.
pub const CLIPBOARD_QUEUE_CAPACITY: usize = 16;
/// OCR queue depth (single consumer, so a small queue is correct).
pub const OCR_QUEUE_CAPACITY: usize = 8;
/// Thumbnail queue depth.
pub const THUMBNAIL_QUEUE_CAPACITY: usize = 8;
/// Hardware queue depth: bounded so rapid slider drags coalesce instead of blocking.
pub const HARDWARE_QUEUE_CAPACITY: usize = 16;
/// Orphan GC queue depth: a debounced GC only needs one pending request.
pub const GC_QUEUE_CAPACITY: usize = 1;
/// Default debounce window before an orphan sweep actually touches the disk.
pub const DEFAULT_GC_DEBOUNCE: Duration = Duration::from_millis(800);
/// Hard cap on responses buffered for a host that is not pumping messages.
const MAX_PENDING_RESPONSES: usize = 1024;
/// Upper bound for a backfill batch so one request cannot stall the worker.
const MAX_BACKFILL_BATCH: usize = 500;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        // A panicking worker must not turn the whole host into a poisoned lock.
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// State shared by every worker of one [`WorkerPool`].
struct Shared {
    notify_raw: isize,
    responses: Mutex<Vec<WorkerResponse>>,
    database: Mutex<Option<Arc<DatabaseService>>>,
    latest_hardware: Mutex<Option<(i32, i32, bool, MediaSnapshot)>>,
    latest_ocr: Mutex<Option<(i64, OcrStatus, String)>>,
    deduplicate: AtomicBool,
    max_history_count: AtomicI32,
    max_storage_mb: AtomicU32,
    backfill_active: AtomicBool,
    backfill_cancel: AtomicBool,
    gc_debounce_ms: AtomicU64,
}

impl Shared {
    fn new(notify_raw: isize, database: Option<Arc<DatabaseService>>) -> Self {
        Self {
            notify_raw,
            responses: Mutex::new(Vec::new()),
            database: Mutex::new(database),
            latest_hardware: Mutex::new(None),
            latest_ocr: Mutex::new(None),
            deduplicate: AtomicBool::new(true),
            max_history_count: AtomicI32::new(1000),
            max_storage_mb: AtomicU32::new(0),
            backfill_active: AtomicBool::new(false),
            backfill_cancel: AtomicBool::new(false),
            gc_debounce_ms: AtomicU64::new(DEFAULT_GC_DEBOUNCE.as_millis() as u64),
        }
    }

    fn database(&self) -> Option<Arc<DatabaseService>> {
        lock(&self.database).clone()
    }

    fn deduplicate(&self) -> bool {
        self.deduplicate.load(Ordering::SeqCst)
    }

    fn max_history_count(&self) -> i32 {
        self.max_history_count.load(Ordering::SeqCst)
    }

    fn max_storage_mb(&self) -> u32 {
        self.max_storage_mb.load(Ordering::SeqCst)
    }

    fn gc_debounce(&self) -> Duration {
        Duration::from_millis(self.gc_debounce_ms.load(Ordering::SeqCst))
    }

    /// Queues a response and wakes the UI thread. Skipped for a null target
    /// handle so headless tests never flood a thread message queue.
    fn publish(&self, response: WorkerResponse) {
        {
            let mut queue = lock(&self.responses);
            if queue.len() >= MAX_PENDING_RESPONSES {
                queue.remove(0);
            }
            queue.push(response);
        }
        self.wake();
    }

    fn wake(&self) {
        if self.notify_raw == 0 {
            return;
        }
        let hwnd = HWND(self.notify_raw as *mut c_void);
        unsafe {
            let _ = PostMessageW(hwnd, WM_APP_WORKER_EVENT, WPARAM(0), LPARAM(0));
        }
    }
}

/// One worker thread plus the sending half of its bounded queue.
struct Worker {
    sender: Option<SyncSender<WorkerRequest>>,
    handle: Option<JoinHandle<()>>,
}

impl Worker {
    fn spawn<F>(name: &str, capacity: usize, body: F) -> Self
    where
        F: FnOnce(Receiver<WorkerRequest>) + Send + 'static,
    {
        let (sender, receiver) = sync_channel::<WorkerRequest>(capacity.max(1));
        let handle = thread::Builder::new()
            .name(name.to_string())
            .spawn(move || body(receiver))
            .ok();
        Self {
            sender: Some(sender),
            handle,
        }
    }

    fn send(&self, request: WorkerRequest) -> bool {
        match self.sender.as_ref() {
            Some(sender) => sender.try_send(request).is_ok(),
            None => false,
        }
    }

    fn cloned_sender(&self) -> Option<SyncSender<WorkerRequest>> {
        self.sender.clone()
    }

    /// Requests a shutdown and joins. A full queue is fine: dropping the sender
    /// closes the channel, so the worker stops after finishing queued jobs.
    fn stop(&mut self) {
        if let Some(sender) = self.sender.take() {
            let _ = sender.try_send(WorkerRequest::Shutdown);
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Owner of every background worker.
///
/// Construct with [`WorkerPool::with_database`] to enable persistence, OCR and
/// GC; [`WorkerPool::new`] yields a pool that only performs pure work (used by
/// tests that do not need a database).
pub struct WorkerPool {
    shared: Arc<Shared>,
    clipboard: Worker,
    ocr: Worker,
    thumbnail: Worker,
    gc: Worker,
    hardware: Worker,
}

impl std::fmt::Debug for WorkerPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerPool")
            .field("notify_hwnd", &self.notify_hwnd())
            .finish_non_exhaustive()
    }
}

impl Drop for WorkerPool {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl WorkerPool {
    /// Pool without a database: persistence/OCR/GC requests fail cleanly.
    pub fn new(notify_hwnd: HWND) -> Self {
        Self::build(notify_hwnd, None)
    }

    /// Fully wired pool used by the host.
    pub fn with_database(notify_hwnd: HWND, database: Arc<DatabaseService>) -> Self {
        Self::build(notify_hwnd, Some(database))
    }

    fn build(notify_hwnd: HWND, database: Option<Arc<DatabaseService>>) -> Self {
        let shared = Arc::new(Shared::new(notify_hwnd.0 as isize, database));

        let ocr_shared = shared.clone();
        let ocr = Worker::spawn("clipvertex-ocr", OCR_QUEUE_CAPACITY, move |receiver| {
            ocr_loop(receiver, ocr_shared);
        });
        let ocr_sender = ocr.cloned_sender();

        let gc_shared = shared.clone();
        let gc = Worker::spawn("clipvertex-image-gc", GC_QUEUE_CAPACITY, move |receiver| {
            gc_loop(receiver, gc_shared);
        });
        let gc_sender = gc.cloned_sender();

        let clipboard_shared = shared.clone();
        let clipboard = Worker::spawn(
            "clipvertex-clipboard-persist",
            CLIPBOARD_QUEUE_CAPACITY,
            move |receiver| clipboard_loop(receiver, clipboard_shared, ocr_sender, gc_sender),
        );

        let thumb_shared = shared.clone();
        let thumbnail = Worker::spawn(
            "clipvertex-thumbnail",
            THUMBNAIL_QUEUE_CAPACITY,
            move |receiver| thumbnail_loop(receiver, thumb_shared),
        );

        let hw_shared = shared.clone();
        let hardware = Worker::spawn(
            "clipvertex-hardware",
            HARDWARE_QUEUE_CAPACITY,
            move |receiver| {
                hardware_loop(receiver, hw_shared);
            },
        );

        Self {
            shared,
            clipboard,
            ocr,
            thumbnail,
            gc,
            hardware,
        }
    }

    pub fn notify_hwnd(&self) -> HWND {
        HWND(self.shared.notify_raw as *mut c_void)
    }

    /// Enables persistence and OCR for an already constructed pool.
    pub fn attach_database(&mut self, database: Arc<DatabaseService>) {
        *lock(&self.shared.database) = Some(database);
    }

    /// Mirrors `AppSettings::deduplicate_on_copy` (default on).
    pub fn set_deduplicate_on_copy(&mut self, enabled: bool) {
        self.shared.deduplicate.store(enabled, Ordering::SeqCst);
    }

    /// Mirrors `AppSettings::max_history_count` (default 1000).
    pub fn set_max_history_count(&mut self, max: i32) {
        self.shared.max_history_count.store(max, Ordering::SeqCst);
    }

    /// Mirrors `AppSettings::max_storage_mb` (default 0 = unlimited).
    pub fn set_max_storage_mb(&mut self, mb: u32) {
        self.shared.max_storage_mb.store(mb, Ordering::SeqCst);
    }

    /// Debounce window applied before an orphan sweep (default 800 ms).
    pub fn set_gc_debounce(&mut self, debounce: Duration) {
        let millis = debounce.as_millis().min(u64::MAX as u128) as u64;
        self.shared.gc_debounce_ms.store(millis, Ordering::SeqCst);
    }

    /// Non-blocking enqueue. `false` means the dedicated queue was full and the
    /// request was dropped (the caller keeps running, never blocks).
    pub fn submit(&self, request: WorkerRequest) -> bool {
        match request {
            WorkerRequest::PersistClipboard { payload } => self
                .clipboard
                .send(WorkerRequest::PersistClipboard { payload }),
            WorkerRequest::Ocr {
                item_id,
                image_path,
                manual,
            } => self.ocr.send(WorkerRequest::Ocr {
                item_id,
                image_path,
                manual,
            }),
            WorkerRequest::BackfillOcr { limit } => {
                if self.shared.backfill_active.load(Ordering::SeqCst) {
                    return false;
                }
                self.shared.backfill_cancel.store(false, Ordering::SeqCst);
                self.ocr.send(WorkerRequest::BackfillOcr { limit })
            }
            WorkerRequest::Thumbnail {
                item_id,
                image_path,
                max_edge_px,
            } => self.thumbnail.send(WorkerRequest::Thumbnail {
                item_id,
                image_path,
                max_edge_px,
            }),
            WorkerRequest::GcOrphans => self.gc.send(WorkerRequest::GcOrphans),
            WorkerRequest::PruneExpired { retention_days } => self
                .clipboard
                .send(WorkerRequest::PruneExpired { retention_days }),
            WorkerRequest::ProbeFiles { items } => {
                self.gc.send(WorkerRequest::ProbeFiles { items })
            }
            WorkerRequest::HardwarePoll => self.hardware.send(WorkerRequest::HardwarePoll),
            WorkerRequest::SetHardware { brightness, volume } => self
                .hardware
                .send(WorkerRequest::SetHardware { brightness, volume }),
            WorkerRequest::Shutdown => {
                self.clipboard.send(WorkerRequest::Shutdown);
                self.ocr.send(WorkerRequest::Shutdown);
                self.thumbnail.send(WorkerRequest::Shutdown);
                self.gc.send(WorkerRequest::Shutdown);
                self.hardware.send(WorkerRequest::Shutdown);
                true
            }
        }
    }

    /// Drains responses queued by `WM_APP_WORKER_EVENT`.
    pub fn drain_responses(&self) -> Vec<WorkerResponse> {
        let mut queue = lock(&self.shared.responses);
        std::mem::take(&mut *queue)
    }

    pub fn request_ocr(&self, item_id: i64, image_path: &Path, manual: bool) -> bool {
        self.submit(WorkerRequest::Ocr {
            item_id,
            image_path: image_path.to_path_buf(),
            manual,
        })
    }

    pub fn request_backfill(&self, limit: usize) -> bool {
        self.submit(WorkerRequest::BackfillOcr { limit })
    }

    /// Asks a running backfill to stop after the current image.
    pub fn cancel_backfill(&self) {
        self.shared.backfill_cancel.store(true, Ordering::SeqCst);
    }

    pub fn is_backfilling(&self) -> bool {
        self.shared.backfill_active.load(Ordering::SeqCst)
    }

    pub fn request_thumbnail(&self, item_id: i64, image_path: &Path, max_edge_px: u32) -> bool {
        self.submit(WorkerRequest::Thumbnail {
            item_id,
            image_path: image_path.to_path_buf(),
            max_edge_px,
        })
    }

    pub fn request_gc(&self) -> bool {
        self.submit(WorkerRequest::GcOrphans)
    }

    pub fn request_hardware_poll(&self) -> bool {
        self.submit(WorkerRequest::HardwarePoll)
    }

    /// Signals every worker and joins it. Safe to call twice.
    pub fn shutdown(&mut self) {
        self.clipboard.stop();
        self.ocr.stop();
        self.thumbnail.stop();
        self.gc.stop();
        self.hardware.stop();
    }

    /// `None` until the first hardware poll completes; never fabricated.
    pub fn hardware_placeholder(&self) -> Option<(i32, i32, bool, MediaSnapshot)> {
        lock(&self.shared.latest_hardware).clone()
    }

    /// Last OCR result, or `None` when no OCR job has finished yet.
    pub fn ocr_placeholder(&self) -> Option<(i64, OcrStatus, String)> {
        lock(&self.shared.latest_ocr).clone()
    }
}

// ---------------------------------------------------------------------------
// Clipboard persist worker
// ---------------------------------------------------------------------------

fn clipboard_loop(
    receiver: Receiver<WorkerRequest>,
    shared: Arc<Shared>,
    ocr_sender: Option<SyncSender<WorkerRequest>>,
    gc_sender: Option<SyncSender<WorkerRequest>>,
) {
    let _com = ComGuard::sta();
    let mut icon_cache: HashMap<String, Option<String>> = HashMap::new();
    while let Ok(request) = receiver.recv() {
        match request {
            WorkerRequest::PersistClipboard { payload } => {
                persist_clipboard(
                    &shared,
                    ocr_sender.as_ref(),
                    gc_sender.as_ref(),
                    &mut icon_cache,
                    *payload,
                );
            }
            WorkerRequest::PruneExpired { retention_days } => {
                prune_expired_in_worker(&shared, gc_sender.as_ref(), retention_days);
            }
            WorkerRequest::Shutdown => break,
            _ => {}
        }
    }
}

fn resolve_or_extract_source_icon(
    cache: &mut HashMap<String, Option<String>>,
    storage_dir: &Path,
    exe_path: &str,
) -> String {
    let trimmed = exe_path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let key = trimmed.to_ascii_lowercase();
    if let Some(cached) = cache.get(&key) {
        match cached {
            Some(rel) => {
                if resolve_app_icon_path(storage_dir, rel).is_some_and(|p| p.is_file()) {
                    return rel.clone();
                }
            }
            None => return String::new(),
        }
    }

    let Some(png_bytes) = extract_exe_icon_png(trimmed) else {
        cache.insert(key, None);
        return String::new();
    };
    let hash = sha256_hex(&png_bytes);
    let rel = format!("app-icons/{hash}.png");
    let Some(dest) = resolve_app_icon_path(storage_dir, &rel) else {
        return String::new();
    };
    if !dest.is_file() {
        if let Some(parent) = dest.parent() {
            if std::fs::create_dir_all(parent).is_err() {
                return String::new();
            }
        }
        if std::fs::write(&dest, &png_bytes).is_err() {
            return String::new();
        }
    }
    cache.insert(key, Some(rel.clone()));
    rel
}

fn persist_clipboard(
    shared: &Shared,
    ocr_sender: Option<&SyncSender<WorkerRequest>>,
    gc_sender: Option<&SyncSender<WorkerRequest>>,
    icon_cache: &mut HashMap<String, Option<String>>,
    payload: ClipboardCapturePayload,
) {
    // S-05: never persist payloads captured from an unknown/elevated or
    // privacy-masked source into the plaintext database.
    if payload.from_private_source {
        return;
    }

    let Some(database) = shared.database() else {
        shared.publish(WorkerResponse::Failed {
            request_id: Some(payload.request_id),
            message: "worker pool has no database attached".to_string(),
        });
        return;
    };

    let source_icon = resolve_or_extract_source_icon(
        icon_cache,
        &database.storage_dir(),
        &payload.source_exe_path,
    );

    if payload.item_type.is_file() {
        let storage = database.storage_dir();
        for raw_path in payload
            .content
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if !is_unc_path_str(raw_path) {
                let is_dir = std::fs::metadata(raw_path)
                    .map(|m| m.is_dir())
                    .unwrap_or(false);
                let _ = ensure_file_ext_icon_cached(&storage, raw_path, is_dir);
            }
        }
    }

    let deduplicate = shared.deduplicate();
    let is_duplicate_of_latest =
        !deduplicate && database.get_latest_item_hash().as_deref() == Some(payload.sha256.as_str());
    if deduplicate || is_duplicate_of_latest {
        match database.promote_duplicate_with_rich(
            &payload.sha256,
            &payload.source_app,
            &payload.source_process,
            &source_icon,
            &payload.rich_format,
            &payload.rich_content,
        ) {
            Ok(Some(existing)) => {
                shared.publish(WorkerResponse::ClipboardStored {
                    request_id: payload.request_id,
                    item_id: existing.id,
                    deduplicated: true,
                });
                return;
            }
            Ok(None) => {}
            Err(error) => {
                shared.publish(WorkerResponse::Failed {
                    request_id: Some(payload.request_id),
                    message: format!("deduplicate lookup failed: {error}"),
                });
                return;
            }
        }
    }

    // Images must already be on disk under `images/<safe_name>`; a path outside
    // that layout is rejected here so no absolute path can reach the database.
    let image_path = if payload.item_type.is_image() {
        match resolve_image_path(&database.storage_dir(), &payload.content) {
            Some(path) if path.is_file() => Some(path),
            Some(_) => {
                shared.publish(WorkerResponse::Failed {
                    request_id: Some(payload.request_id),
                    message: format!("image file missing for {}", payload.content),
                });
                return;
            }
            None => {
                shared.publish(WorkerResponse::Failed {
                    request_id: Some(payload.request_id),
                    message: format!("rejected image path {}", payload.content),
                });
                return;
            }
        }
    } else {
        None
    };

    let mut item = ClipboardItem {
        id: 0,
        item_type: payload.item_type,
        content: payload.content.clone(),
        summary: summarize_payload(&payload),
        source_app: payload.source_app.clone(),
        source_process: payload.source_process.clone(),
        source_icon,
        created_at: if payload.captured_at.trim().is_empty() {
            now_iso_string()
        } else {
            payload.captured_at.clone()
        },
        is_pinned: false,
        is_favorite: false,
        char_count: payload.char_count,
        sha256: payload.sha256.clone(),
        custom_tag: String::new(),
        ocr_text: String::new(),
        ocr_status: OcrStatus::Pending,
        full_image_path: String::new(),
        full_source_icon_path: String::new(),
        is_ocr_keyword_matched: false,
        rich_format: payload.rich_format.clone(),
        rich_content: payload.rich_content.clone(),
        ..Default::default()
    };

    match database.insert_item(&mut item) {
        Ok(item_id) => {
            run_post_prune_limits(shared, &database, gc_sender, false);
            shared.publish(WorkerResponse::ClipboardStored {
                request_id: payload.request_id,
                item_id,
                deduplicated: false,
            });
            // New screenshots start as `Pending`; let the single OCR queue pick
            // them up so the host never OCRs on the UI thread.
            if let (Some(path), Some(sender)) = (image_path, ocr_sender) {
                let _ = sender.try_send(WorkerRequest::Ocr {
                    item_id,
                    image_path: path,
                    manual: false,
                });
            }
        }
        Err(error) => shared.publish(WorkerResponse::Failed {
            request_id: Some(payload.request_id),
            message: format!("insert failed: {error}"),
        }),
    }
}

fn prune_expired_in_worker(
    shared: &Shared,
    gc_sender: Option<&SyncSender<WorkerRequest>>,
    retention_days: i32,
) {
    let Some(database) = shared.database() else {
        return;
    };
    match database.prune_expired_items(retention_days) {
        Ok(removed) => {
            let extra = run_post_prune_limits(shared, &database, gc_sender, removed > 0);
            shared.publish(WorkerResponse::ExpiredPruned {
                removed: removed.saturating_add(extra),
            });
        }
        Err(error) => shared.publish(WorkerResponse::Failed {
            request_id: None,
            message: format!("expire prune failed: {error}"),
        }),
    }
}

fn run_post_prune_limits(
    shared: &Shared,
    database: &DatabaseService,
    gc_sender: Option<&SyncSender<WorkerRequest>>,
    already_pruned: bool,
) -> usize {
    let mut extra_pruned = 0usize;
    let max_count = shared.max_history_count();
    if max_count > 0 {
        if let Ok(pruned) = database.prune_old_items(max_count) {
            extra_pruned = extra_pruned.saturating_add(pruned);
        }
    }
    let max_storage_mb = shared.max_storage_mb();
    if max_storage_mb > 0 {
        let max_bytes = u64::from(max_storage_mb).saturating_mul(1024 * 1024);
        if let Ok(pruned) = database.prune_by_storage_limit(max_bytes) {
            extra_pruned = extra_pruned.saturating_add(pruned);
        }
    }
    if already_pruned || extra_pruned > 0 {
        if let Some(sender) = gc_sender {
            let _ = sender.try_send(WorkerRequest::GcOrphans);
        }
    }
    extra_pruned
}

fn is_unc_path_str(raw: &str) -> bool {
    raw.starts_with(r"\\") || raw.starts_with("//")
}

fn ensure_file_ext_icon_cached(storage_dir: &Path, path_str: &str, is_dir: bool) -> String {
    let key = win::app_icon::file_icon_cache_key(path_str, is_dir);
    if key.is_empty() {
        return String::new();
    }
    let icons_dir = storage_dir.join("file-icons");
    let dest = icons_dir.join(format!("{key}.png"));
    if dest.is_file() {
        return dest.to_string_lossy().into_owned();
    }
    let Some(bytes) = win::app_icon::extract_file_ext_icon_png(path_str, is_dir) else {
        return String::new();
    };
    if std::fs::create_dir_all(&icons_dir).is_err() {
        return String::new();
    }
    let tmp = icons_dir.join(format!(".{key}.{}.tmp", std::process::id()));
    if std::fs::write(&tmp, &bytes).is_ok() && std::fs::rename(&tmp, &dest).is_ok() {
        return dest.to_string_lossy().into_owned();
    }
    let _ = std::fs::remove_file(&tmp);
    String::new()
}

fn probe_files_in_worker(shared: &Shared, items: Vec<(i64, Vec<String>)>) {
    let storage_dir = shared.database().map(|db| db.storage_dir());
    let mut results = Vec::with_capacity(items.len());
    for (id, paths) in items {
        let mut missing = Vec::with_capacity(paths.len());
        let mut icon_paths = Vec::with_capacity(paths.len());
        for raw in &paths {
            if is_unc_path_str(raw) {
                missing.push(false);
                let icon = storage_dir
                    .as_deref()
                    .map(|dir| ensure_file_ext_icon_cached(dir, raw, false))
                    .unwrap_or_default();
                icon_paths.push(icon);
            } else {
                let meta = std::fs::metadata(raw);
                let is_missing = meta.is_err();
                let is_dir = meta.map(|m| m.is_dir()).unwrap_or(false);
                missing.push(is_missing);
                let icon = storage_dir
                    .as_deref()
                    .map(|dir| ensure_file_ext_icon_cached(dir, raw, is_dir))
                    .unwrap_or_default();
                icon_paths.push(icon);
            }
        }
        results.push((id, missing, icon_paths));
    }
    shared.publish(WorkerResponse::FilesProbed { results });
}

/// Builds the card summary shown in the list. Mirrors the legacy wording so the
/// frozen view layer keeps rendering identical text.
pub fn summarize_payload(payload: &ClipboardCapturePayload) -> String {
    summarize_item(payload.item_type, &payload.content, payload.char_count)
}

fn summarize_item(item_type: ItemType, content: &str, char_count: i64) -> String {
    match item_type {
        ItemType::Image => {
            let kb = char_count.max(0) as f64 / 1024.0;
            format!("[截图/图片] {kb:.1} KB")
        }
        ItemType::File => {
            let mut lines = content
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty());
            let first = lines.next().unwrap_or_default();
            let first_name = Path::new(first)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| first.to_string());
            let count = content
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .count();
            if count <= 1 {
                format!("[文件] {first_name}")
            } else {
                format!("[文件列表] {first_name} 等 {count} 个文件")
            }
        }
        _ => {
            let collapsed = content.split_whitespace().collect::<Vec<_>>().join(" ");
            let mut summary: String = collapsed.chars().take(80).collect();
            if collapsed.chars().count() > 80 {
                summary.push_str("...");
            }
            if item_type.is_code() {
                format!("[代码] {summary}")
            } else {
                summary
            }
        }
    }
}

// ---------------------------------------------------------------------------
// OCR worker (single sequential queue: manual OCR + Pending backfill)
// ---------------------------------------------------------------------------

fn ocr_loop(receiver: Receiver<WorkerRequest>, shared: Arc<Shared>) {
    // WinRT OCR needs an apartment; hold it for the whole worker lifetime.
    let _com = ComGuard::mta();
    while let Ok(request) = receiver.recv() {
        match request {
            WorkerRequest::Ocr {
                item_id,
                image_path,
                manual,
            } => run_single_ocr(&shared, item_id, &image_path, manual),
            WorkerRequest::BackfillOcr { limit } => run_backfill(&receiver, &shared, limit),
            WorkerRequest::Shutdown => break,
            _ => {}
        }
    }
}

/// Recognises one image and writes the terminal status back.
///
/// The status is always one of `Done` / `Empty` / `Failed`, never `Pending`, so
/// `get_images_missing_ocr` can never return the same row twice (audit R-09).
fn run_single_ocr(shared: &Shared, item_id: i64, image_path: &Path, manual: bool) {
    let (mut status, mut text) = if image_path.is_file() {
        match try_recognize_image_file(image_path) {
            Ok(recognized) if recognized.trim().is_empty() => (OcrStatus::Empty, String::new()),
            Ok(recognized) => (OcrStatus::Done, recognized),
            Err(_) => (OcrStatus::Failed, String::new()),
        }
    } else {
        (OcrStatus::Failed, String::new())
    };

    let Some(database) = shared.database() else {
        shared.publish(WorkerResponse::Failed {
            request_id: None,
            message: format!("OCR skipped for item {item_id}: no database"),
        });
        return;
    };

    // Never wipe a previous successful result with a later empty run.
    if text.trim().is_empty() {
        if let Ok(Some(existing)) = database.get_item_by_id(item_id) {
            if existing.ocr_status == OcrStatus::Done && !existing.ocr_text.trim().is_empty() {
                status = OcrStatus::Done;
                text = existing.ocr_text;
            }
        }
    }

    if let Err(error) = database.update_ocr_result(item_id, text.trim(), status) {
        shared.publish(WorkerResponse::Failed {
            request_id: None,
            message: format!("OCR result for item {item_id} not saved: {error} (manual={manual})"),
        });
        return;
    }

    *lock(&shared.latest_ocr) = Some((item_id, status, text.clone()));
    shared.publish(WorkerResponse::OcrFinished {
        item_id,
        status,
        text,
        manual,
    });
}

fn run_backfill(receiver: &Receiver<WorkerRequest>, shared: &Shared, limit: usize) {
    // A second backfill request while one is running is ignored instead of
    // stacking another sweep over the same rows.
    if shared.backfill_active.swap(true, Ordering::SeqCst) {
        return;
    }

    let Some(database) = shared.database() else {
        shared.backfill_active.store(false, Ordering::SeqCst);
        shared.publish(WorkerResponse::Failed {
            request_id: None,
            message: "backfill skipped: no database".to_string(),
        });
        return;
    };

    let batch = limit.clamp(1, MAX_BACKFILL_BATCH);
    let items = match database.get_images_missing_ocr(batch) {
        Ok(items) => items,
        Err(error) => {
            shared.backfill_active.store(false, Ordering::SeqCst);
            shared.publish(WorkerResponse::Failed {
                request_id: None,
                message: format!("backfill query failed: {error}"),
            });
            return;
        }
    };

    let total = items.len();
    let mut processed = 0usize;
    for item in items {
        if shared.backfill_cancel.load(Ordering::SeqCst) || !pump_control(receiver, shared) {
            break;
        }
        let path = Path::new(&item.full_image_path);
        if item.full_image_path.trim().is_empty() {
            // Missing image path: mark it failed so it leaves the Pending set.
            let _ = database.update_ocr_result(item.id, "", OcrStatus::Failed);
            processed += 1;
        } else {
            run_single_ocr(shared, item.id, path, false);
            processed += 1;
        }
        shared.publish(WorkerResponse::BackfillProgress { processed, total });
    }

    shared.backfill_active.store(false, Ordering::SeqCst);
    shared.publish(WorkerResponse::BackfillFinished { processed });
}

/// Drains queued control messages while a long backfill runs. Returns `false`
/// when a shutdown was requested.
fn pump_control(receiver: &Receiver<WorkerRequest>, shared: &Shared) -> bool {
    loop {
        match receiver.try_recv() {
            Ok(WorkerRequest::Shutdown) => return false,
            Ok(WorkerRequest::Ocr {
                item_id,
                image_path,
                manual,
            }) => run_single_ocr(shared, item_id, &image_path, manual),
            Ok(_) => {}
            Err(_) => return true,
        }
    }
}

// ---------------------------------------------------------------------------
// Thumbnail worker
// ---------------------------------------------------------------------------

fn thumbnail_loop(receiver: Receiver<WorkerRequest>, shared: Arc<Shared>) {
    let _com = ComGuard::mta();
    while let Ok(request) = receiver.recv() {
        match request {
            WorkerRequest::Thumbnail {
                item_id,
                image_path,
                max_edge_px,
            } => match decode_image_file_bgra(&image_path) {
                Some(image) => {
                    let (width, height, rgba) = downscale_to_rgba(&image, max_edge_px);
                    if rgba.is_empty() {
                        shared.publish(WorkerResponse::Failed {
                            request_id: None,
                            message: format!("thumbnail decode produced no pixels: {item_id}"),
                        });
                    } else {
                        shared.publish(WorkerResponse::ThumbnailReady {
                            item_id,
                            width,
                            height,
                            rgba,
                        });
                    }
                }
                None => shared.publish(WorkerResponse::Failed {
                    request_id: None,
                    message: format!("thumbnail source unreadable: {}", image_path.display()),
                }),
            },
            WorkerRequest::Shutdown => break,
            _ => {}
        }
    }
}

/// Box-filtered downscale to RGBA, preserving aspect ratio inside `max_edge_px`.
pub fn downscale_to_rgba(image: &DibImage, max_edge_px: u32) -> (u32, u32, Vec<u8>) {
    let src_w = image.width.max(1) as u32;
    let src_h = image.height.max(1) as u32;
    let expected = (src_w as usize)
        .checked_mul(src_h as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .unwrap_or(0);
    if expected == 0 || image.bgra.len() < expected {
        return (0, 0, Vec::new());
    }

    let max_edge = max_edge_px.max(1);
    let longest = src_w.max(src_h);
    let (dst_w, dst_h) = if longest <= max_edge {
        (src_w, src_h)
    } else {
        let scale = max_edge as f32 / longest as f32;
        (
            ((src_w as f32 * scale).round() as u32).max(1),
            ((src_h as f32 * scale).round() as u32).max(1),
        )
    };

    let src_stride = src_w as usize * 4;
    let mut out = vec![0u8; dst_w as usize * dst_h as usize * 4];
    for y in 0..dst_h {
        let y0 = (y as u64 * src_h as u64 / dst_h as u64) as usize;
        let y1 = box_end(y, dst_h, src_h).min(src_h as usize);
        for x in 0..dst_w {
            let x0 = (x as u64 * src_w as u64 / dst_w as u64) as usize;
            let x1 = box_end(x, dst_w, src_w).min(src_w as usize);
            let mut sums = [0u32; 4];
            let mut count = 0u32;
            for sy in y0..y1 {
                let row = sy * src_stride;
                for sx in x0..x1 {
                    let offset = row + sx * 4;
                    sums[0] += image.bgra[offset] as u32;
                    sums[1] += image.bgra[offset + 1] as u32;
                    sums[2] += image.bgra[offset + 2] as u32;
                    sums[3] += image.bgra[offset + 3] as u32;
                    count += 1;
                }
            }
            let count = count.max(1);
            let target = (y as usize * dst_w as usize + x as usize) * 4;
            // BGRA -> RGBA
            out[target] = (sums[2] / count) as u8;
            out[target + 1] = (sums[1] / count) as u8;
            out[target + 2] = (sums[0] / count) as u8;
            out[target + 3] = (sums[3] / count) as u8;
        }
    }
    (dst_w, dst_h, out)
}

/// Exclusive end of a destination pixel's source box, never below `start + 1`.
fn box_end(index: u32, dst: u32, src: u32) -> usize {
    let end = ((index as u64 + 1) * src as u64).div_ceil(dst as u64);
    (end as usize).max((index as u64 * src as u64 / dst as u64) as usize + 1)
}

// ---------------------------------------------------------------------------
// Hardware poll worker (volume / brightness / media)
// ---------------------------------------------------------------------------

#[derive(Debug, Default, PartialEq, Eq)]
struct CoalescedHardware {
    poll: bool,
    brightness: Option<i32>,
    volume: Option<i32>,
    shutdown: bool,
}

fn collect_hardware_batch(
    first: WorkerRequest,
    receiver: &Receiver<WorkerRequest>,
) -> CoalescedHardware {
    let mut batch = CoalescedHardware::default();
    let mut apply = |request: WorkerRequest| match request {
        WorkerRequest::Shutdown => {
            batch.shutdown = true;
            false
        }
        WorkerRequest::HardwarePoll => {
            batch.poll = true;
            true
        }
        WorkerRequest::SetHardware { brightness, volume } => {
            batch.poll = true;
            if let Some(value) = brightness {
                batch.brightness = Some(value);
            }
            if let Some(value) = volume {
                batch.volume = Some(value);
            }
            true
        }
        _ => true,
    };

    if !apply(first) {
        return batch;
    }
    while let Ok(queued) = receiver.try_recv() {
        if !apply(queued) {
            break;
        }
    }
    batch
}

fn publish_hardware_snapshot(shared: &Shared) {
    let brightness = get_screen_brightness().unwrap_or(-1);
    let (volume, muted) = get_master_volume().unwrap_or((-1, false));
    let media = query_current_media();
    let media = MediaSnapshot {
        has_media: media.has_media,
        is_playing: media.is_playing,
        title: media.title,
        artist: media.artist,
        source_app_id: media.source_app_id,
    };
    *lock(&shared.latest_hardware) = Some((brightness, volume, muted, media.clone()));
    shared.publish(WorkerResponse::HardwareSynced {
        brightness,
        volume,
        muted,
        media,
    });
}

fn hardware_loop(receiver: Receiver<WorkerRequest>, shared: Arc<Shared>) {
    // R-02: without an owned apartment every WASAPI query fails and the old
    // code silently reported a fake 50% volume.
    let _com = ComGuard::mta();
    while let Ok(request) = receiver.recv() {
        let batch = collect_hardware_batch(request, &receiver);
        if batch.shutdown {
            break;
        }
        if let Some(value) = batch.brightness {
            let _ = set_screen_brightness(value);
        }
        if let Some(value) = batch.volume {
            let _ = set_master_volume(value);
        }
        if batch.poll {
            publish_hardware_snapshot(&shared);
        }
    }
}

// ---------------------------------------------------------------------------
// Debounced orphan image GC worker
// ---------------------------------------------------------------------------

fn gc_loop(receiver: Receiver<WorkerRequest>, shared: Arc<Shared>) {
    'worker: loop {
        match receiver.recv() {
            Ok(WorkerRequest::Shutdown) | Err(_) => break,
            Ok(WorkerRequest::ProbeFiles { items }) => {
                probe_files_in_worker(&shared, items);
                continue;
            }
            Ok(_) => {}
        }

        // Debounce: absorb further requests that arrive inside the window so a
        // burst of deletions triggers exactly one disk sweep.
        let mut pending_probes: Vec<Vec<(i64, Vec<String>)>> = Vec::new();
        let deadline = Instant::now() + shared.gc_debounce();
        loop {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            match receiver.recv_timeout(deadline - now) {
                Ok(WorkerRequest::Shutdown) => break 'worker,
                Ok(WorkerRequest::ProbeFiles { items }) => pending_probes.push(items),
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => break 'worker,
            }
        }
        for items in pending_probes {
            probe_files_in_worker(&shared, items);
        }

        let removed = match shared.database() {
            Some(database) => match database.collect_orphan_image_paths() {
                Ok(paths) => paths
                    .iter()
                    .filter(|path| std::fs::remove_file(path).is_ok())
                    .count(),
                Err(error) => {
                    shared.publish(WorkerResponse::Failed {
                        request_id: None,
                        message: format!("orphan scan failed: {error}"),
                    });
                    0
                }
            },
            None => 0,
        };
        shared.publish(WorkerResponse::GcFinished { removed });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(width: i32, height: i32) -> DibImage {
        let mut bgra = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                bgra.extend_from_slice(&[(x * 8) as u8, (y * 8) as u8, 128, 255]);
            }
        }
        DibImage {
            width,
            height,
            bgra,
        }
    }

    #[test]
    fn downscale_keeps_aspect_ratio_and_converts_to_rgba() {
        let source = image(200, 100);
        let (width, height, rgba) = downscale_to_rgba(&source, 50);
        assert_eq!((width, height), (50, 25));
        assert_eq!(rgba.len(), 50 * 25 * 4);
        // The source is BGRA with a constant red (128) and a gradient blue;
        // the thumbnail must be RGBA, so red and blue must not be swapped.
        let first = &rgba[..4];
        assert_eq!(first[0], 128, "red comes from the source third byte");
        assert!(first[2] < 32, "blue comes from the source first byte");
        assert_eq!(first[3], 255);
    }

    #[test]
    fn downscale_leaves_small_images_untouched() {
        let source = image(8, 4);
        let (width, height, rgba) = downscale_to_rgba(&source, 512);
        assert_eq!((width, height), (8, 4));
        assert_eq!(rgba.len(), 8 * 4 * 4);
    }

    #[test]
    fn downscale_rejects_truncated_buffers() {
        let broken = DibImage {
            width: 4,
            height: 4,
            bgra: vec![0u8; 8],
        };
        assert_eq!(downscale_to_rgba(&broken, 16), (0, 0, Vec::new()));
    }

    #[test]
    fn summaries_match_the_legacy_wording() {
        assert_eq!(
            summarize_item(ItemType::Text, "hello   world", 13),
            "hello world"
        );
        assert_eq!(
            summarize_item(ItemType::Code, "let a = 1;", 10),
            "[代码] let a = 1;"
        );
        assert_eq!(
            summarize_item(ItemType::File, "C:\\a\\one.txt", 12),
            "[文件] one.txt"
        );
        assert_eq!(
            summarize_item(ItemType::File, "C:\\a\\one.txt\r\nC:\\a\\two.txt", 26),
            "[文件列表] one.txt 等 2 个文件"
        );
        assert_eq!(
            summarize_item(
                ItemType::Image,
                "images/0123456789abcdef0123456789abcdef.png",
                4096
            ),
            "[截图/图片] 4.0 KB"
        );
        let long = "x".repeat(120);
        let summary = summarize_item(ItemType::Text, &long, 120);
        assert!(summary.ends_with("..."));
        assert_eq!(summary.chars().count(), 83);
    }

    #[test]
    fn hardware_batch_coalesces_to_latest_and_respects_shutdown() {
        let (tx, rx) = sync_channel(8);
        tx.send(WorkerRequest::SetHardware {
            brightness: Some(25),
            volume: None,
        })
        .unwrap();
        tx.send(WorkerRequest::SetHardware {
            brightness: Some(80),
            volume: Some(35),
        })
        .unwrap();
        tx.send(WorkerRequest::SetHardware {
            brightness: None,
            volume: Some(60),
        })
        .unwrap();
        tx.send(WorkerRequest::HardwarePoll).unwrap();

        let first = rx.recv().unwrap();
        let batch = collect_hardware_batch(first, &rx);
        assert_eq!(
            batch,
            CoalescedHardware {
                poll: true,
                brightness: Some(80),
                volume: Some(60),
                shutdown: false,
            }
        );

        let (tx, rx) = sync_channel(8);
        tx.send(WorkerRequest::SetHardware {
            brightness: Some(15),
            volume: None,
        })
        .unwrap();
        tx.send(WorkerRequest::Shutdown).unwrap();
        tx.send(WorkerRequest::SetHardware {
            brightness: Some(95),
            volume: None,
        })
        .unwrap();

        let first = rx.recv().unwrap();
        let batch = collect_hardware_batch(first, &rx);
        assert!(batch.shutdown);
    }
}
