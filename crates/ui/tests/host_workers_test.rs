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
use domain::models::{ClipboardItem, ItemType, OcrStatus};
use ui::host::clipboard_flow::ClipboardFlow;
use ui::host::lan_flow::{LanFlow, LAN_EVENT_QUEUE_CAPACITY};
use ui::host::types::{
    ClipboardCapturePayload, LanFlowConfig, LanInboundEvent, WorkerRequest, WorkerResponse,
};
use ui::host::workers::WorkerPool;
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
        sha256: sha256.to_string(),
        char_count: text.chars().count() as i64,
        captured_at: domain::models::now_iso_string(),
        from_private_source: false,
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
    responses
        .iter()
        .filter_map(|response| match response {
            WorkerResponse::OcrFinished {
                item_id,
                status,
                text,
                manual: _,
            } => Some((*item_id, *status, text.clone())),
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
        payload: text_payload(1, "persist me", sha),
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
        payload: text_payload(2, "persist me", sha),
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
        sha256: "sha-evil-path".to_string(),
        char_count: 5,
        captured_at: domain::models::now_iso_string(),
        from_private_source: false,
    };
    harness
        .pool()
        .submit(WorkerRequest::PersistClipboard { payload });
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
    let finished = ocr_finished(&responses);
    assert_eq!(finished.len(), 1, "exactly one OCR result for one request");
    let (reported_id, status, _) = finished[0];
    assert_eq!(reported_id, item_id);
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
    let finished = ocr_finished(&responses);
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0].1, OcrStatus::Failed);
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
    let orphan = harness.write_png("orphan.png", 4, 4);
    harness.insert_image("keep.png");

    // `collect_orphan_image_paths` skips files younger than the grace window.
    let old = SystemTime::now() - Duration::from_secs(3_600);
    let file = fs::File::options()
        .write(true)
        .open(&orphan)
        .expect("open orphan");
    file.set_times(fs::FileTimes::new().set_modified(old))
        .expect("age the orphan file");
    drop(file);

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
    assert!(images.is_dir());
}

// ---------------------------------------------------------------------------
// Clipboard flow (privacy + self-write suppression)
// ---------------------------------------------------------------------------

#[test]
fn clipboard_flow_suppresses_its_own_write_then_captures_external_text() {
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
