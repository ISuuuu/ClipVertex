//! Wave 2-B acceptance tests: bounded worker pool, clipboard flow and LAN bridge.
//!
//! Everything runs without a real message pump: the notify target is
//! `HWND::default()` (a null handle posts nothing) and responses are polled
//! directly from `WorkerPool::drain_responses`. Network servers bind
//! `127.0.0.1:0` so no fixed port is ever claimed, and every temporary
//! directory lives under `std::env::temp_dir()` and is removed on drop.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use domain::database::DatabaseService;
use domain::lan_sync::LanEvent;
use domain::models::{ClipboardItem, ItemType, OcrStatus};
use ui::host::clipboard_flow::ClipboardFlow;
use ui::host::lan_flow::{map_event, LanFlow, LAN_EVENT_QUEUE_CAPACITY};
use ui::host::types::{
    ClipboardCapturePayload, LanFlowConfig, LanInboundEvent, WorkerRequest, WorkerResponse,
};
use ui::host::workers::{summarize_payload, WorkerPool};
use win::clipboard::{encode_bgra_to_png, set_clipboard_text};
use windows::Win32::Foundation::HWND;

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

fn unique_dir(tag: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "clipvertex_host_workers_{tag}_{}_{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

struct Harness {
    dir: PathBuf,
    db: Option<Arc<DatabaseService>>,
    pool: Option<WorkerPool>,
}

impl Harness {
    fn new(tag: &str) -> Self {
        let dir = unique_dir(tag);
        let db = Arc::new(DatabaseService::open(&dir).expect("open test database"));
        let pool = WorkerPool::with_database(HWND::default(), db.clone());
        Self {
            dir,
            db: Some(db),
            pool: Some(pool),
        }
    }

    fn db(&self) -> &Arc<DatabaseService> {
        self.db.as_ref().expect("database present")
    }

    fn pool(&self) -> &WorkerPool {
        self.pool.as_ref().expect("pool present")
    }

    fn pool_mut(&mut self) -> &mut WorkerPool {
        self.pool.as_mut().expect("pool present")
    }

    fn images_dir(&self) -> PathBuf {
        let dir = self.dir.join("images");
        fs::create_dir_all(&dir).expect("create images dir");
        dir
    }

    /// Writes a real PNG file and returns its absolute path.
    fn write_png(&self, name: &str, width: u32, height: u32) -> PathBuf {
        let pixels = vec![200u8; (width * height * 4) as usize];
        let png = encode_bgra_to_png(width, height, &pixels).expect("encode png");
        let path = self.images_dir().join(name);
        fs::write(&path, png).expect("write png");
        path
    }

    fn insert_image(&self, name: &str) -> i64 {
        let mut item = ClipboardItem {
            item_type: ItemType::Image,
            content: format!("images/{name}"),
            summary: format!("[截图/图片] {name}"),
            sha256: name.to_string(),
            ..Default::default()
        };
        self.db().insert_item(&mut item).expect("insert image row")
    }

    /// Polls the pool until `done` is satisfied or the deadline expires.
    fn drain_until(
        &self,
        timeout: Duration,
        mut done: impl FnMut(&[WorkerResponse]) -> bool,
    ) -> Vec<WorkerResponse> {
        let deadline = Instant::now() + timeout;
        let mut collected: Vec<WorkerResponse> = Vec::new();
        loop {
            collected.extend(self.pool().drain_responses());
            if done(&collected) {
                return collected;
            }
            if Instant::now() >= deadline {
                return collected;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        if let Some(mut pool) = self.pool.take() {
            pool.shutdown();
            drop(pool);
        }
        self.db.take();
        for _ in 0..5 {
            if fs::remove_dir_all(&self.dir).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn text_payload(request_id: u64, text: &str, sha256: &str) -> ClipboardCapturePayload {
    ClipboardCapturePayload {
        request_id,
        item_type: ItemType::Text,
        content: text.to_string(),
        image_path: None,
        source_app: "Wave2BTest".to_string(),
        source_process: "wave2b-test.exe".to_string(),
        source_exe_path: String::new(),
        sha256: sha256.to_string(),
        char_count: text.chars().count() as i64,
        captured_at: domain::models::now_iso_string(),
        from_private_source: false,
        rich_format: String::new(),
        rich_content: String::new(),
        skip_sensitive: false,
    }
}

fn stored(responses: &[WorkerResponse]) -> Vec<(u64, i64, bool)> {
    responses
        .iter()
        .filter_map(|response| match response {
            WorkerResponse::ClipboardStored {
                request_id,
                item_id,
                deduplicated,
            } => Some((*request_id, *item_id, *deduplicated)),
            _ => None,
        })
        .collect()
}

fn ocr_finished(responses: &[WorkerResponse]) -> Vec<(i64, OcrStatus, String)> {
    ocr_finished_with_manual(responses)
        .into_iter()
        .map(|(item_id, status, text, _)| (item_id, status, text))
        .collect()
}

fn ocr_finished_with_manual(responses: &[WorkerResponse]) -> Vec<(i64, OcrStatus, String, bool)> {
    responses
        .iter()
        .filter_map(|response| match response {
            WorkerResponse::OcrFinished {
                item_id,
                status,
                text,
                manual,
            } => Some((*item_id, *status, text.clone(), *manual)),
            _ => None,
        })
        .collect()
}

fn count_rows_with_sha(db: &DatabaseService, sha: &str) -> usize {
    db.get_recent_items("", "all", 500)
        .expect("query rows")
        .into_iter()
        .filter(|item| item.sha256 == sha)
        .count()
}

// ---------------------------------------------------------------------------
// Bounded queues
// ---------------------------------------------------------------------------

#[test]
fn bounded_queue_rejects_instead_of_blocking() {
    let mut pool = WorkerPool::new(HWND::default());
    assert!(
        pool.request_gc(),
        "the first request must always be accepted"
    );

    let mut rejected = 0usize;
    for _ in 0..2_000 {
        if !pool.request_gc() {
            rejected += 1;
        }
    }
    assert!(
        rejected > 0,
        "a strictly bounded queue must reject once the worker is busy"
    );
    pool.shutdown();
}

#[test]
fn shutdown_joins_every_worker_and_is_idempotent() {
    let mut pool = WorkerPool::new(HWND::default());
    for _ in 0..8 {
        pool.request_hardware_poll();
        pool.request_gc();
    }
    let started = Instant::now();
    pool.shutdown();
    pool.shutdown();
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "shutdown must join all workers instead of hanging"
    );
}

// ---------------------------------------------------------------------------
// Clipboard persist worker
// ---------------------------------------------------------------------------

#[test]
fn clipboard_persist_inserts_then_deduplicates() {
    let harness = Harness::new("persist");
    let sha = "sha-persist-0001";

    assert!(harness.pool().submit(WorkerRequest::PersistClipboard {
        payload: Box::new(text_payload(1, "persist me", sha)),
    }));
    let responses = harness.drain_until(Duration::from_secs(15), |collected| {
        !stored(collected).is_empty()
    });
    let first = stored(&responses);
    assert_eq!(first.len(), 1, "expected exactly one persisted response");
    let (request_id, item_id, deduplicated) = first[0];
    assert_eq!(request_id, 1);
    assert!(item_id > 0);
    assert!(!deduplicated, "the first insert cannot be a duplicate");

    assert!(harness.pool().submit(WorkerRequest::PersistClipboard {
        payload: Box::new(text_payload(2, "persist me", sha)),
    }));
    let responses = harness.drain_until(Duration::from_secs(15), |collected| {
        stored(collected).iter().any(|(id, _, _)| *id == 2)
    });
    let second: Vec<_> = stored(&responses)
        .into_iter()
        .filter(|(id, _, _)| *id == 2)
        .collect();
    assert_eq!(second.len(), 1);
    let (_, duplicate_id, deduplicated) = second[0];
    assert!(deduplicated, "an identical SHA-256 must be deduplicated");
    assert_eq!(duplicate_id, item_id, "the existing row is promoted");
    assert_eq!(count_rows_with_sha(harness.db(), sha), 1);
}

#[test]
fn clipboard_persist_rejects_unsafe_image_paths() {
    let harness = Harness::new("persist_path");
    let payload = ClipboardCapturePayload {
        request_id: 9,
        item_type: ItemType::Image,
        content: "C:\\Windows\\System32\\evil.png".to_string(),
        image_path: Some(PathBuf::from("C:\\Windows\\System32\\evil.png")),
        source_app: "Wave2BTest".to_string(),
        source_process: "wave2b-test.exe".to_string(),
        source_exe_path: String::new(),
        sha256: "sha-evil-path".to_string(),
        char_count: 5,
        captured_at: domain::models::now_iso_string(),
        from_private_source: false,
        rich_format: String::new(),
        rich_content: String::new(),
        skip_sensitive: false,
    };
    harness.pool().submit(WorkerRequest::PersistClipboard {
        payload: Box::new(payload),
    });
    let responses = harness.drain_until(Duration::from_secs(15), |collected| {
        collected
            .iter()
            .any(|response| matches!(response, WorkerResponse::Failed { .. }))
    });
    assert!(
        responses
            .iter()
            .any(|response| matches!(response, WorkerResponse::Failed { .. })),
        "an absolute image path must never reach the database"
    );
    assert!(stored(&responses).is_empty());
}

// ---------------------------------------------------------------------------
// OCR worker
// ---------------------------------------------------------------------------

#[test]
fn ocr_reaches_a_terminal_status_and_never_retries() {
    let harness = Harness::new("ocr");
    // A tiny blank image: OCR can only return "" here, which must become
    // `Empty` (never `Pending`, never an endless retry).
    let path = harness.write_png("blank.png", 4, 4);
    let item_id = harness.insert_image("blank.png");
    assert_eq!(harness.db().count_images_missing_ocr(), 1);

    assert!(harness.pool().request_ocr(item_id, &path, true));
    let responses = harness.drain_until(Duration::from_secs(30), |collected| {
        !ocr_finished(collected).is_empty()
    });
    let finished = ocr_finished_with_manual(&responses);
    assert_eq!(finished.len(), 1, "exactly one OCR result for one request");
    let (reported_id, status, _, manual) = finished[0];
    assert_eq!(reported_id, item_id);
    assert!(manual, "manual OCR flag must be preserved");
    assert_ne!(status, OcrStatus::Pending);
    assert!(
        matches!(status, OcrStatus::Empty | OcrStatus::Done),
        "unexpected status {status:?}"
    );
    assert_eq!(
        harness.db().count_images_missing_ocr(),
        0,
        "a finished image must leave the Pending set"
    );

    // Nothing may re-enqueue the same row on its own.
    std::thread::sleep(Duration::from_millis(250));
    let extra = harness.pool().drain_responses();
    assert!(
        ocr_finished(&extra).iter().all(|(id, _, _)| *id != item_id),
        "an image with a terminal OCR status must not be retried"
    );
    assert_eq!(harness.db().count_images_missing_ocr(), 0);
}

#[test]
fn ocr_marks_a_missing_file_failed() {
    let harness = Harness::new("ocr_missing");
    let item_id = harness.insert_image("gone.png");
    let path = harness.images_dir().join("gone.png");

    assert!(harness.pool().request_ocr(item_id, &path, false));
    let responses = harness.drain_until(Duration::from_secs(30), |collected| {
        !ocr_finished(collected).is_empty()
    });
    let finished = ocr_finished_with_manual(&responses);
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0].1, OcrStatus::Failed);
    assert!(!finished[0].3, "non-manual flag must be preserved");
    assert_eq!(harness.db().count_images_missing_ocr(), 0);
}

#[test]
fn ocr_marks_corrupt_image_file_failed_and_preserves_manual_flag() {
    let harness = Harness::new("ocr_corrupt");
    let manual_path = harness.images_dir().join("corrupt_manual.png");
    let auto_path = harness.images_dir().join("corrupt_auto.png");
    fs::write(&manual_path, b"not a valid png").expect("write corrupt manual image");
    fs::write(&auto_path, b"still not a valid png").expect("write corrupt auto image");

    let manual_id = harness.insert_image("corrupt_manual.png");
    let auto_id = harness.insert_image("corrupt_auto.png");

    assert!(harness.pool().request_ocr(manual_id, &manual_path, true));
    assert!(harness.pool().request_ocr(auto_id, &auto_path, false));

    let responses = harness.drain_until(Duration::from_secs(30), |collected| {
        ocr_finished(collected).len() >= 2
    });
    let finished = ocr_finished_with_manual(&responses);
    assert_eq!(finished.len(), 2);

    let manual_res = finished
        .iter()
        .find(|(id, _, _, _)| *id == manual_id)
        .expect("manual ocr response");
    assert_eq!(manual_res.1, OcrStatus::Failed);
    assert!(manual_res.2.is_empty());
    assert!(manual_res.3, "manual flag true must be preserved");

    let auto_res = finished
        .iter()
        .find(|(id, _, _, _)| *id == auto_id)
        .expect("auto ocr response");
    assert_eq!(auto_res.1, OcrStatus::Failed);
    assert!(auto_res.2.is_empty());
    assert!(!auto_res.3, "manual flag false must be preserved");

    assert_eq!(harness.db().count_images_missing_ocr(), 0);
}

#[test]
fn backfill_processes_every_pending_image_once() {
    let harness = Harness::new("backfill");
    for index in 0..3 {
        let name = format!("pending_{index}.png");
        harness.write_png(&name, 4, 4);
        harness.insert_image(&name);
    }
    assert_eq!(harness.db().count_images_missing_ocr(), 3);
    assert!(harness.pool().request_backfill(10));

    let responses = harness.drain_until(Duration::from_secs(60), |collected| {
        collected
            .iter()
            .any(|response| matches!(response, WorkerResponse::BackfillFinished { .. }))
    });
    let processed = responses
        .iter()
        .find_map(|response| match response {
            WorkerResponse::BackfillFinished { processed } => Some(*processed),
            _ => None,
        })
        .expect("backfill must report completion");
    assert_eq!(processed, 3);
    assert_eq!(ocr_finished(&responses).len(), 3);
    assert_eq!(harness.db().count_images_missing_ocr(), 0);
    assert!(!harness.pool().is_backfilling());
}

// ---------------------------------------------------------------------------
// Thumbnail and GC workers
// ---------------------------------------------------------------------------

#[test]
fn thumbnail_roundtrips_inside_the_requested_edge() {
    let harness = Harness::new("thumb");
    let path = harness.write_png("thumb.png", 64, 32);

    assert!(harness.pool().request_thumbnail(7, &path, 16));
    let responses = harness.drain_until(Duration::from_secs(30), |collected| {
        collected
            .iter()
            .any(|response| matches!(response, WorkerResponse::ThumbnailReady { .. }))
    });
    let (item_id, width, height, rgba) = responses
        .iter()
        .find_map(|response| match response {
            WorkerResponse::ThumbnailReady {
                item_id,
                width,
                height,
                rgba,
            } => Some((*item_id, *width, *height, rgba.clone())),
            _ => None,
        })
        .expect("thumbnail response");
    assert_eq!(item_id, 7);
    assert_eq!((width, height), (16, 8), "aspect ratio must be preserved");
    assert_eq!(rgba.len(), (width * height * 4) as usize);
    assert!(
        rgba.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 200),
        "alpha must survive the downscale"
    );
}

#[test]
fn gc_removes_only_orphan_images() {
    let mut harness = Harness::new("gc");
    let images = harness.images_dir();
    let keep = harness.write_png("keep.png", 4, 4);
    let orphan_name = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.png";
    let orphan = harness.write_png(orphan_name, 4, 4);
    let user_photo = harness.write_png("user_photo.png", 4, 4);
    harness.insert_image("keep.png");

    // `collect_orphan_image_paths` skips files younger than the grace window.
    let old = SystemTime::now() - Duration::from_secs(3_600);
    for path in [&orphan, &user_photo] {
        let file = fs::File::options()
            .write(true)
            .open(path)
            .expect("open aged image");
        file.set_times(fs::FileTimes::new().set_modified(old))
            .expect("age the image file");
        drop(file);
    }

    harness
        .pool_mut()
        .set_gc_debounce(Duration::from_millis(30));
    assert!(harness.pool().request_gc());
    let responses = harness.drain_until(Duration::from_secs(30), |collected| {
        collected
            .iter()
            .any(|response| matches!(response, WorkerResponse::GcFinished { .. }))
    });
    let removed = responses
        .iter()
        .find_map(|response| match response {
            WorkerResponse::GcFinished { removed } => Some(*removed),
            _ => None,
        })
        .expect("gc must report completion");
    assert_eq!(removed, 1);
    assert!(!orphan.exists(), "the orphan must be deleted");
    assert!(keep.exists(), "a referenced image must be kept");
    assert!(
        user_photo.exists(),
        "a non-managed user image filename must never be deleted by GC"
    );
    assert!(images.is_dir());
}

// ---------------------------------------------------------------------------
// Clipboard flow (privacy + self-write suppression)
// ---------------------------------------------------------------------------

fn clipboard_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[test]
fn clipboard_flow_suppresses_its_own_write_then_captures_external_text() {
    let _clip_guard = clipboard_test_lock();
    let harness = Harness::new("clipboard");
    let mut flow = ClipboardFlow::new();
    flow.set_image_root(harness.images_dir());
    flow.set_settings(domain::models::AppSettings::default());

    let own_text = "clipvertex self write loop";
    if !flow.copy_text(own_text) {
        // No clipboard available in this session (e.g. a locked workstation).
        return;
    }
    assert!(
        flow.poll_and_capture().is_none(),
        "a self-write must be suppressed by sequence + SHA-256"
    );

    // Simulate an external producer: drop our expectation, write raw text.
    flow.guard().clear();
    assert!(set_clipboard_text("external clipboard content"));
    let payload = flow
        .poll_and_capture()
        .expect("external clipboard content must be captured");
    assert_eq!(payload.content, "external clipboard content");
    assert!(!payload.sha256.trim().is_empty());
    assert_eq!(
        payload.sha256,
        domain::models::sha256_hex(b"external clipboard content")
    );
    assert_eq!(payload.item_type, ItemType::Text);
}

#[test]
fn clipboard_flow_paused_never_captures() {
    let _clip_guard = clipboard_test_lock();
    let mut flow = ClipboardFlow::new();
    if !set_clipboard_text("paused clipboard content") {
        return;
    }
    flow.set_paused(true);
    assert!(flow.is_paused());
    assert!(
        flow.poll_and_capture().is_none(),
        "a paused monitor must not read the clipboard"
    );
}

// ---------------------------------------------------------------------------
// LAN bridge
// ---------------------------------------------------------------------------

#[test]
fn lan_bridge_starts_on_ephemeral_loopback_and_respects_pause() {
    let harness = Harness::new("lan");
    let mut flow = LanFlow::new();
    let config = LanFlowConfig {
        bind_ip: "127.0.0.1".to_string(),
        advertise_ip: String::new(),
        preferred_port: 0,
        auto_mask: true,
        peer_pin: None,
        request_timeout_ms: 1_000,
        ..Default::default()
    };

    flow.start(harness.db().clone(), HWND::default(), config)
        .expect("LAN server must start on an ephemeral loopback port");
    assert!(flow.is_running());

    let url = flow.pairing_url().expect("pairing url");
    assert!(
        url.starts_with("http://127.0.0.1:"),
        "unexpected pairing url {url}"
    );
    assert!(url.contains("?t="), "pairing url must carry a token");
    assert!(flow.qr_matrix().is_some(), "QR matrix must be generated");
    let view = flow.view_state();
    assert!(view.running);
    assert_eq!(view.url, url);

    assert!(flow.push_inbound_event(LanInboundEvent::Text {
        text: "from a peer".to_string(),
        peer: "peer-a".to_string(),
    }));
    let events = flow.drain_events();
    assert_eq!(events.len(), 1);
    match &events[0] {
        LanInboundEvent::Text { text, peer } => {
            assert_eq!(text, "from a peer");
            assert_eq!(peer, "peer-a");
        }
        other => panic!("unexpected event {other:?}"),
    }

    // Paused: nothing is accepted, nothing queued, nothing replayed.
    flow.set_paused(true);
    assert!(!flow.push_inbound_event(LanInboundEvent::Text {
        text: "must be dropped".to_string(),
        peer: "peer-b".to_string(),
    }));
    assert!(flow.drain_events().is_empty());
    flow.set_paused(false);

    // The bridge queue itself is bounded.
    for index in 0..(LAN_EVENT_QUEUE_CAPACITY + 20) {
        assert!(flow.push_inbound_event(LanInboundEvent::StatusText {
            running: true,
            message: format!("status-{index}"),
        }));
    }
    assert_eq!(flow.drain_events().len(), LAN_EVENT_QUEUE_CAPACITY);

    flow.stop();
    assert!(!flow.is_running());
    assert!(flow.pairing_url().is_none());
    assert!(flow.drain_events().is_empty());
}

#[test]
fn lan_bridge_stop_is_safe_when_never_started() {
    let mut flow = LanFlow::new();
    assert!(!flow.is_running());
    flow.stop();
    flow.stop();
    assert!(flow.pairing_url().is_none());
    assert!(flow.qr_matrix().is_none());
    assert!(!flow.view_state().running);
}

#[test]
fn summarize_payload_reports_image_byte_size_from_char_count() {
    let image_payload = ClipboardCapturePayload {
        request_id: 1,
        item_type: ItemType::Image,
        content: "images/0123456789abcdef0123456789abcdef.png".to_string(),
        image_path: None,
        source_app: "Snip".to_string(),
        source_process: "snip.exe".to_string(),
        source_exe_path: String::new(),
        sha256: "sha-img-size".to_string(),
        char_count: 15_360,
        captured_at: domain::models::now_iso_string(),
        from_private_source: false,
        rich_format: String::new(),
        rich_content: String::new(),
        skip_sensitive: false,
    };
    assert_eq!(summarize_payload(&image_payload), "[截图/图片] 15.0 KB");

    let fractional = ClipboardCapturePayload {
        char_count: 1_536,
        ..image_payload
    };
    assert_eq!(summarize_payload(&fractional), "[截图/图片] 1.5 KB");
}

#[test]
fn persist_clipboard_skips_private_source_without_storing_or_failing() {
    let harness = Harness::new("private_source");

    let mut private_payload = text_payload(101, "elevated secret token", "sha-private-001");
    private_payload.from_private_source = true;

    let sentinel = text_payload(102, "normal public entry", "sha-public-002");

    assert!(harness.pool().submit(WorkerRequest::PersistClipboard {
        payload: Box::new(private_payload),
    }));
    assert!(harness.pool().submit(WorkerRequest::PersistClipboard {
        payload: Box::new(sentinel),
    }));

    let responses = harness.drain_until(Duration::from_secs(15), |collected| {
        stored(collected).iter().any(|(id, _, _)| *id == 102)
    });
    assert_eq!(count_rows_with_sha(harness.db(), "sha-private-001"), 0);
    assert_eq!(count_rows_with_sha(harness.db(), "sha-public-002"), 1);
    assert!(
        stored(&responses).iter().all(|(id, _, _)| *id != 101),
        "private payload must not emit ClipboardStored"
    );
    assert!(
        !responses
            .iter()
            .any(|response| matches!(response, WorkerResponse::Failed { .. })),
        "private payload skip must not emit an error response"
    );

    // Even if an identical SHA-256 exists from a non-private source, a private
    // capture must not promote or mutate it.
    let mut private_dup = text_payload(103, "normal public entry", "sha-public-002");
    private_dup.source_app = "ElevatedApp".to_string();
    private_dup.from_private_source = true;
    let sentinel2 = text_payload(104, "second public entry", "sha-public-003");

    assert!(harness.pool().submit(WorkerRequest::PersistClipboard {
        payload: Box::new(private_dup),
    }));
    assert!(harness.pool().submit(WorkerRequest::PersistClipboard {
        payload: Box::new(sentinel2),
    }));

    let responses2 = harness.drain_until(Duration::from_secs(15), |collected| {
        stored(collected).iter().any(|(id, _, _)| *id == 104)
    });
    assert!(stored(&responses2).iter().all(|(id, _, _)| *id != 103));
    let rows = harness
        .db()
        .get_recent_items("", "all", 50)
        .expect("query rows");
    let existing = rows
        .iter()
        .find(|item| item.sha256 == "sha-public-002")
        .expect("existing public row");
    assert_eq!(existing.source_app, "Wave2BTest");
}

#[test]
fn persist_clipboard_prunes_old_unprotected_items_and_triggers_gc() {
    let mut harness = Harness::new("prune_and_gc");
    harness.db().clear_all().expect("clear seed rows");
    harness
        .pool_mut()
        .set_gc_debounce(Duration::from_millis(20));
    harness.pool_mut().set_max_history_count(2);

    let stale_name = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.png";
    let stale_path = harness.write_png(stale_name, 4, 4);
    let old = SystemTime::now() - Duration::from_secs(3_600);
    let file = fs::File::options()
        .write(true)
        .open(&stale_path)
        .expect("open stale image");
    file.set_times(fs::FileTimes::new().set_modified(old))
        .expect("age stale image");
    drop(file);

    let mut stale_item = ClipboardItem {
        item_type: ItemType::Image,
        content: format!("images/{stale_name}"),
        summary: "[截图/图片] 0.1 KB".to_string(),
        created_at: "2020-01-01T00:00:00Z".to_string(),
        sha256: "sha-stale-img".to_string(),
        ..Default::default()
    };
    harness
        .db()
        .insert_item(&mut stale_item)
        .expect("insert stale image");

    let mut pinned_item = ClipboardItem {
        item_type: ItemType::Text,
        content: "pinned keep".to_string(),
        summary: "pinned keep".to_string(),
        created_at: "2020-01-01T00:00:01Z".to_string(),
        is_pinned: true,
        sha256: "sha-pinned-keep".to_string(),
        ..Default::default()
    };
    harness
        .db()
        .insert_item(&mut pinned_item)
        .expect("insert pinned item");

    let mut tagged_item = ClipboardItem {
        item_type: ItemType::Text,
        content: "tagged keep".to_string(),
        summary: "tagged keep".to_string(),
        created_at: "2020-01-01T00:00:02Z".to_string(),
        custom_tag: "work".to_string(),
        sha256: "sha-tagged-keep".to_string(),
        ..Default::default()
    };
    harness
        .db()
        .insert_item(&mut tagged_item)
        .expect("insert tagged item");

    let mut first_new = text_payload(201, "newer one", "sha-new-1");
    first_new.captured_at = "2026-01-01T00:00:01Z".to_string();
    assert!(harness.pool().submit(WorkerRequest::PersistClipboard {
        payload: Box::new(first_new),
    }));
    let _ = harness.drain_until(Duration::from_secs(15), |collected| {
        stored(collected).iter().any(|(id, _, _)| *id == 201)
    });

    let mut second_new = text_payload(202, "newer two", "sha-new-2");
    second_new.captured_at = "2026-01-01T00:00:02Z".to_string();
    assert!(harness.pool().submit(WorkerRequest::PersistClipboard {
        payload: Box::new(second_new),
    }));
    let responses = harness.drain_until(Duration::from_secs(15), |collected| {
        let has_stored = stored(collected).iter().any(|(id, _, _)| *id == 202);
        let has_gc = collected
            .iter()
            .any(|response| matches!(response, WorkerResponse::GcFinished { .. }));
        has_stored && has_gc
    });

    assert!(
        responses.iter().any(
            |response| matches!(response, WorkerResponse::GcFinished { removed } if *removed >= 1)
        ),
        "pruning an image row must trigger orphan image GC"
    );
    assert!(!stale_path.exists(), "pruned stale image must be collected");
    assert_eq!(count_rows_with_sha(harness.db(), "sha-stale-img"), 0);
    assert_eq!(count_rows_with_sha(harness.db(), "sha-new-1"), 1);
    assert_eq!(count_rows_with_sha(harness.db(), "sha-new-2"), 1);
    assert_eq!(count_rows_with_sha(harness.db(), "sha-pinned-keep"), 1);
    assert_eq!(count_rows_with_sha(harness.db(), "sha-tagged-keep"), 1);
}

#[test]
fn prune_expired_worker_deletes_old_unprotected_items_and_gcs_images() {
    let mut harness = Harness::new("prune_expired_gc");
    harness.db().clear_all().expect("clear seed rows");
    harness
        .pool_mut()
        .set_gc_debounce(Duration::from_millis(20));
    let stale_name = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc.png";
    let stale_path = harness.write_png(stale_name, 4, 4);
    let old = SystemTime::now() - Duration::from_secs(3_600);
    let file = fs::File::options()
        .write(true)
        .open(&stale_path)
        .expect("open stale image");
    file.set_times(fs::FileTimes::new().set_modified(old))
        .expect("age stale image");
    drop(file);

    let old_ts = (chrono::Local::now() - chrono::Duration::days(60))
        .to_rfc3339_opts(chrono::SecondsFormat::AutoSi, false);

    let mut old_img = ClipboardItem {
        item_type: ItemType::Image,
        content: format!("images/{stale_name}"),
        summary: "[截图/图片] 0.1 KB".to_string(),
        created_at: old_ts.clone(),
        sha256: "sha-expired-img".to_string(),
        ..Default::default()
    };
    harness
        .db()
        .insert_item(&mut old_img)
        .expect("insert old img");

    let mut old_fav = ClipboardItem {
        item_type: ItemType::Text,
        content: "old fav".to_string(),
        summary: "old fav".to_string(),
        created_at: old_ts,
        is_favorite: true,
        sha256: "sha-old-fav".to_string(),
        ..Default::default()
    };
    harness
        .db()
        .insert_item(&mut old_fav)
        .expect("insert old fav");

    assert!(harness
        .pool()
        .submit(WorkerRequest::PruneExpired { retention_days: 30 }));
    let responses = harness.drain_until(Duration::from_secs(15), |collected| {
        let has_pruned = collected
            .iter()
            .any(|r| matches!(r, WorkerResponse::ExpiredPruned { removed: 1.. }));
        let has_gc = collected
            .iter()
            .any(|r| matches!(r, WorkerResponse::GcFinished { .. }));
        has_pruned && has_gc
    });

    assert!(responses
        .iter()
        .any(|r| matches!(r, WorkerResponse::ExpiredPruned { removed: 1 })));
    assert!(!stale_path.exists());
    assert_eq!(count_rows_with_sha(harness.db(), "sha-expired-img"), 0);
    assert_eq!(count_rows_with_sha(harness.db(), "sha-old-fav"), 1);
}

#[test]
fn set_hardware_coalesces_and_handles_requests_without_blocking() {
    let mut pool = WorkerPool::new(HWND::default());
    let started = Instant::now();
    for index in 0..64 {
        let _ = pool.submit(WorkerRequest::SetHardware {
            brightness: None,
            volume: None,
        });
        if index % 4 == 0 {
            let _ = pool.request_hardware_poll();
        }
    }
    assert!(
        started.elapsed() < Duration::from_millis(200),
        "rapid SetHardware submissions must never block the caller"
    );

    let deadline = Instant::now() + Duration::from_secs(15);
    let mut synced_count = 0usize;
    while Instant::now() < deadline {
        for response in pool.drain_responses() {
            if let WorkerResponse::HardwareSynced { media, .. } = response {
                let _ = (
                    media.has_media,
                    media.is_playing,
                    &media.title,
                    &media.artist,
                    &media.source_app_id,
                );
                synced_count += 1;
            }
        }
        if synced_count > 0 && pool.hardware_placeholder().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(synced_count > 0, "expected at least one HardwareSynced");
    assert!(pool.hardware_placeholder().is_some());
    pool.shutdown();
}

#[test]
fn clipboard_flow_sync_sequence_and_null_paste_target() {
    let _clip_guard = clipboard_test_lock();
    let mut flow = ClipboardFlow::new();
    flow.sync_clipboard_sequence();
    flow.set_paste_target(HWND::default());
    assert!(!flow.paste_plain("no valid target window"));
}

#[test]
fn lan_status_event_maps_to_status_text_and_preserves_pairing_url() {
    let mapped =
        map_event(LanEvent::Status("peer connected".to_string())).expect("status event must map");
    match mapped {
        LanInboundEvent::StatusText { running, message } => {
            assert!(running);
            assert_eq!(message, "peer connected");
        }
        other => panic!("unexpected mapped event: {other:?}"),
    }

    assert!(map_event(LanEvent::TextReceived {
        item: ClipboardItem::default(),
        text: "   ".to_string(),
    })
    .is_none());

    let harness = Harness::new("lan_status");
    let mut flow = LanFlow::new();
    let config = LanFlowConfig {
        bind_ip: "   ".to_string(),
        advertise_ip: "127.0.0.1".to_string(),
        preferred_port: 0,
        auto_mask: true,
        peer_pin: None,
        request_timeout_ms: 1_000,
        ..Default::default()
    };

    flow.start(harness.db().clone(), HWND::default(), config)
        .expect("blank bind_ip must fall back to 0.0.0.0 and use advertise_ip");
    let url = flow.pairing_url().expect("pairing url");
    assert!(
        url.starts_with("http://127.0.0.1:"),
        "expected advertise_ip in pairing url, got {url}"
    );

    let status_event = map_event(LanEvent::Status("sync status notice".to_string())).unwrap();
    assert!(flow.push_inbound_event(status_event));
    let drained = flow.drain_events();
    assert_eq!(drained.len(), 1);
    assert!(matches!(
        &drained[0],
        LanInboundEvent::StatusText { running: true, message } if message == "sync status notice"
    ));

    flow.set_status("sync status notice");
    assert_eq!(flow.pairing_url().as_deref(), Some(url.as_str()));
    assert_eq!(flow.view_state().url, url);
    assert_eq!(flow.view_state().status, "sync status notice");
    flow.stop();
}

#[test]
fn persist_clipboard_extracts_and_deduplicates_source_app_icon() {
    let exe_path = [
        r"C:\Windows\System32\notepad.exe",
        r"C:\Windows\System32\cmd.exe",
    ]
    .into_iter()
    .find(|p| std::path::Path::new(p).is_file())
    .expect("expected Windows system exe")
    .to_string();

    let harness = Harness::new("source_icon_worker");
    let mut p1 = text_payload(201, "first from notepad", "sha-src-icon-1");
    p1.source_exe_path = exe_path.clone();
    let mut p2 = text_payload(202, "second from notepad", "sha-src-icon-2");
    p2.source_exe_path = exe_path;

    assert!(harness.pool().submit(WorkerRequest::PersistClipboard {
        payload: Box::new(p1),
    }));
    assert!(harness.pool().submit(WorkerRequest::PersistClipboard {
        payload: Box::new(p2),
    }));

    let responses = harness.drain_until(Duration::from_secs(10), |collected| {
        stored(collected).len() >= 2
    });
    let ids = stored(&responses);
    assert_eq!(ids.len(), 2);

    let item1 = harness
        .db()
        .get_item_by_id(ids[0].1)
        .expect("query 1")
        .expect("item 1");
    let item2 = harness
        .db()
        .get_item_by_id(ids[1].1)
        .expect("query 2")
        .expect("item 2");

    assert!(item1.source_icon.starts_with("app-icons/"));
    assert_eq!(item1.source_icon, item2.source_icon);
    assert!(std::path::Path::new(&item1.full_source_icon_path).is_file());
}
