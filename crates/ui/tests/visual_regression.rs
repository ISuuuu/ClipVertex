//! Zero-pixel-diff golden gate for the frozen view layer.
//!
//! Renders the exact Wave 0 export scenarios offscreen and compares every
//! channel against `tests/golden/*.png`. The baselines are never written or
//! regenerated here: a mismatch fails the test with a pixel count.
//!
//! `cards.json` is parsed with a tiny built-in JSON reader because `ui`
//! intentionally has no `serde` dependency (the Cargo manifest is frozen).
//!
//! Brand strings embedded here are pinned to the golden PNGs.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use domain::models::{AppSettings, CustomTagItem, DbStats, ItemType, QrMatrix, ThemeKind};
use ui::contracts::{
    ActiveOverlay, CardViewItem, FrameLayoutOutput, LanView, MediaView, SensitiveView, SidebarView,
    TextBufferView, UiRenderModel, UpdateView,
};
use ui::gfx::{Canvas, GfxContext};
use ui::views::preview_paint::{compute_preview_dip_size, render_preview_card};
use ui::views::widgets::ThemeRuntime;
use ui::views::{centered_view::render_centered, sidebar_view::render_sidebar};
use windows::core::PCWSTR;
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Imaging::{
    GUID_WICPixelFormat32bppRGBA, IWICBitmapSource, WICBitmapDitherTypeNone,
    WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnLoad,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};

const MANIFEST: &str = "tests/fixtures/golden_manifest.json";
const CARDS: &str = "tests/fixtures/cards.json";
const THEME_ALPHAS: &str = "tests/fixtures/theme_corner_alphas.json";
const WALLPAPER: &str = "tests/fixtures/default_wallpaper.jpg";

fn asset(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(path)
}

// ---------------------------------------------------------------------------
// Minimal JSON reader
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    fn as_str(&self) -> &str {
        match self {
            Json::Str(s) => s,
            _ => panic!("expected JSON string"),
        }
    }

    fn as_bool(&self) -> bool {
        match self {
            Json::Bool(b) => *b,
            _ => panic!("expected JSON bool"),
        }
    }

    fn as_i64(&self) -> i64 {
        match self {
            Json::Num(n) => *n as i64,
            _ => panic!("expected JSON number"),
        }
    }

    fn as_array(&self) -> &[Json] {
        match self {
            Json::Arr(v) => v,
            _ => panic!("expected JSON array"),
        }
    }

    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(v) => v.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn parse(text: &'a str) -> Json {
        let mut p = Self {
            bytes: text.as_bytes(),
            pos: 0,
        };
        p.skip_ws();
        let value = p.value();
        p.skip_ws();
        assert_eq!(p.pos, p.bytes.len(), "trailing JSON data");
        value
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&self) -> u8 {
        *self.bytes.get(self.pos).expect("unexpected end of JSON")
    }

    fn value(&mut self) -> Json {
        match self.peek() {
            b'n' => {
                self.expect_lit("null");
                Json::Null
            }
            b't' => {
                self.expect_lit("true");
                Json::Bool(true)
            }
            b'f' => {
                self.expect_lit("false");
                Json::Bool(false)
            }
            b'"' => Json::Str(self.string()),
            b'[' => self.array(),
            b'{' => self.object(),
            _ => self.number(),
        }
    }

    fn expect_lit(&mut self, lit: &str) {
        assert!(
            self.bytes[self.pos..].starts_with(lit.as_bytes()),
            "bad JSON literal"
        );
        self.pos += lit.len();
    }

    fn string(&mut self) -> String {
        assert_eq!(self.peek(), b'"');
        self.pos += 1;
        let mut out: Vec<u8> = Vec::new();
        loop {
            let b = self.bytes[self.pos];
            self.pos += 1;
            match b {
                b'"' => break,
                b'\\' => {
                    let esc = self.bytes[self.pos];
                    self.pos += 1;
                    match esc {
                        b'"' => out.push(b'"'),
                        b'\\' => out.push(b'\\'),
                        b'/' => out.push(b'/'),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0C),
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'u' => {
                            let code = self.hex4();
                            let ch = char::from_u32(code)
                                .unwrap_or_else(|| panic!("bad code point {code:#x}"));
                            let mut buf = [0u8; 4];
                            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                        }
                        other => panic!("bad escape \\{}", other as char),
                    }
                }
                _ => out.push(b),
            }
        }
        String::from_utf8(out).expect("valid UTF-8 in JSON string")
    }

    fn hex4(&mut self) -> u32 {
        let mut v = 0u32;
        for _ in 0..4 {
            let b = self.bytes[self.pos];
            self.pos += 1;
            v = v * 16
                + match b {
                    b'0'..=b'9' => (b - b'0') as u32,
                    b'a'..=b'f' => (b - b'a' + 10) as u32,
                    b'A'..=b'F' => (b - b'A' + 10) as u32,
                    _ => panic!("bad unicode escape"),
                };
        }
        v
    }

    fn array(&mut self) -> Json {
        assert_eq!(self.peek(), b'[');
        self.pos += 1;
        let mut out = Vec::new();
        self.skip_ws();
        if self.peek() == b']' {
            self.pos += 1;
            return Json::Arr(out);
        }
        loop {
            self.skip_ws();
            out.push(self.value());
            self.skip_ws();
            match self.peek() {
                b',' => {
                    self.pos += 1;
                }
                b']' => {
                    self.pos += 1;
                    break;
                }
                other => panic!("bad array delimiter {}", other as char),
            }
        }
        Json::Arr(out)
    }

    fn object(&mut self) -> Json {
        assert_eq!(self.peek(), b'{');
        self.pos += 1;
        let mut out = Vec::new();
        self.skip_ws();
        if self.peek() == b'}' {
            self.pos += 1;
            return Json::Obj(out);
        }
        loop {
            self.skip_ws();
            let key = self.string();
            self.skip_ws();
            assert_eq!(self.peek(), b':');
            self.pos += 1;
            self.skip_ws();
            out.push((key, self.value()));
            self.skip_ws();
            match self.peek() {
                b',' => {
                    self.pos += 1;
                }
                b'}' => {
                    self.pos += 1;
                    break;
                }
                other => panic!("bad object delimiter {}", other as char),
            }
        }
        Json::Obj(out)
    }

    fn number(&mut self) -> Json {
        let start = self.pos;
        while self.pos < self.bytes.len()
            && matches!(
                self.bytes[self.pos],
                b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E'
            )
        {
            self.pos += 1;
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos]).unwrap();
        Json::Num(s.parse().expect("bad JSON number"))
    }
}

fn read_json(path: &str) -> Json {
    let text = std::fs::read_to_string(asset(path)).unwrap_or_else(|e| panic!("{path}: {e}"));
    JsonParser::parse(&text)
}

// ---------------------------------------------------------------------------
// Fixture state reconstruction (matches the Wave 0 export scenario)
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct CardSpec {
    item_type: ItemType,
    content: String,
    source_app: String,
    is_pinned: bool,
    custom_tag: String,
    sha256: String,
}

fn fixture_cards() -> Vec<CardViewItem> {
    let doc = read_json(CARDS);
    let mut specs = Vec::new();
    for entry in doc.as_array() {
        specs.push(CardSpec {
            item_type: match entry.get("ItemType").unwrap().as_str() {
                "Code" => ItemType::Code,
                "Image" => ItemType::Image,
                "File" => ItemType::File,
                _ => ItemType::Text,
            },
            content: entry.get("Content").unwrap().as_str().to_string(),
            source_app: entry.get("SourceApp").unwrap().as_str().to_string(),
            is_pinned: entry.get("IsPinned").map(Json::as_bool).unwrap_or(false),
            custom_tag: entry
                .get("CustomTag")
                .map(|v| v.as_str().to_string())
                .unwrap_or_default(),
            sha256: entry.get("Sha256").unwrap().as_str().to_string(),
        });
    }
    let by_hash: HashMap<&str, &CardSpec> = specs.iter().map(|s| (s.sha256.as_str(), s)).collect();
    let code = by_hash["code1"];
    let color = by_hash["color1"];
    let secret = by_hash["secret1"];
    let url = by_hash["url1"];
    let text = by_hash["text1"];

    // Display order in the frozen goldens (pinned first, then the export's
    // explicit CreatedAt ordering, plus the two extra demo cards).
    let mut cards = Vec::new();
    let mut push = |id: i64, spec: &CardSpec, tag: &str, pinned: bool| {
        let created_at = domain::models::now_iso_string();
        cards.push(CardViewItem {
            id,
            item_type: spec.item_type,
            content: spec.content.clone(),
            summary: String::new(),
            source_app: spec.source_app.clone(),
            created_at,
            is_pinned: pinned,
            is_favorite: false,
            char_count: spec.content.chars().count() as i64,
            custom_tag: tag.to_string(),
            ocr_text: String::new(),
            full_image_path: String::new(),
            full_source_icon_path: String::new(),
            is_ocr_keyword_matched: false,
            sensitive: None,
            sha256: String::new(),
            ocr_status: domain::models::OcrStatus::Pending,
        });
    };

    push(1, code, &code.custom_tag, code.is_pinned);
    push(2, text, &text.custom_tag, false);
    push(3, url, "", false);
    push(4, secret, "", false);
    push(5, color, "", false);

    // Card 6: welcome text (Wave 0 export fixture, not in cards.json).
    cards.push(CardViewItem {
        id: 6,
        item_type: ItemType::Text,
        content:
            "欢迎使用 ClipVertex v0.1.0 纯 Rust 原生版：极速启动、零运行时依赖、100% 本地离线。"
                .to_string(),
        summary: String::new(),
        source_app: "ClipVertex".to_string(),
        created_at: domain::models::now_iso_string(),
        is_pinned: false,
        is_favorite: false,
        char_count: 51,
        custom_tag: String::new(),
        ocr_text: String::new(),
        full_image_path: String::new(),
        full_source_icon_path: String::new(),
        is_ocr_keyword_matched: false,
        sensitive: None,
        sha256: String::new(),
        ocr_status: domain::models::OcrStatus::Pending,
    });
    // Card 7: second VS Code code card (only its header/first line is visible).
    cards.push(CardViewItem {
        id: 7,
        item_type: ItemType::Code,
        content: code.content.clone(),
        summary: String::new(),
        source_app: code.source_app.clone(),
        created_at: domain::models::now_iso_string(),
        is_pinned: false,
        is_favorite: false,
        char_count: code.content.chars().count() as i64,
        custom_tag: String::new(),
        ocr_text: String::new(),
        full_image_path: String::new(),
        full_source_icon_path: String::new(),
        is_ocr_keyword_matched: false,
        sensitive: None,
        sha256: String::new(),
        ocr_status: domain::models::OcrStatus::Pending,
    });

    // Pre-computed masked presentation for the API-key card (view layer must
    // never call `domain::sensitive`).
    if let Some(card) = cards.iter_mut().find(|c| c.id == 4) {
        card.sensitive = Some(SensitiveView {
            badge_key: "MaskTagApiKey".to_string(),
            masked_text: "OPENAI_API_KEY=sk-pr••••••••cdef".to_string(),
        });
    }

    cards
}

fn fixture_tags() -> Vec<CustomTagItem> {
    vec![
        CustomTagItem {
            id: 1,
            tag_name: "常用短语".to_string(),
            tag_icon: "📌".to_string(),
            sort_order: 0,
            ..Default::default()
        },
        CustomTagItem {
            id: 2,
            tag_name: "开发".to_string(),
            tag_icon: "💻".to_string(),
            sort_order: 1,
            ..Default::default()
        },
        CustomTagItem {
            id: 3,
            tag_name: "链接".to_string(),
            tag_icon: "🔗".to_string(),
            sort_order: 2,
            ..Default::default()
        },
    ]
}

struct Fixture {
    cards: Vec<CardViewItem>,
    tags: Vec<CustomTagItem>,
    stats: DbStats,
    media_title: String,
    media_artist: String,
    memory_text: String,
}

impl Fixture {
    fn new() -> Self {
        Self {
            cards: fixture_cards(),
            tags: fixture_tags(),
            stats: DbStats {
                total_count: 7,
                pinned_count: 1,
                image_count: 0,
                ..Default::default()
            },
            media_title: "Lofi Coding Beats".to_string(),
            media_artist: "ClipVertex Radio".to_string(),
            memory_text: "4.8 MB".to_string(),
        }
    }
}

struct QrFixture {
    matrix: QrMatrix,
}

struct Variant {
    settings: AppSettings,
    sidebar_view: SidebarView,
    overlay: ActiveOverlay,
    focused: ui::contracts::FocusedField,
    multi: bool,
    selected_ids: Vec<i64>,
    external_batch_active: bool,
    external_batch: Vec<CardViewItem>,
    scratchpad_expanded: bool,
    scratch_text: String,
    add_tag_name: String,
    add_tag_icon: String,
    add_tag_template: String,
    add_action_name: String,
    add_action_cmd: String,
    add_action_hotkey: String,
    add_action_activate: bool,
    lan: Option<(u16, String, String, Option<QrFixture>)>,
    scroll_y: f32,
}

impl Variant {
    fn new(theme: ThemeKind) -> Self {
        let settings = AppSettings {
            window_opacity: 1.0,
            theme_mode: theme,
            ..AppSettings::default()
        };
        Self {
            settings,
            sidebar_view: SidebarView::Clipboard,
            overlay: ActiveOverlay::None,
            focused: ui::contracts::FocusedField::None,
            multi: false,
            selected_ids: Vec::new(),
            external_batch_active: false,
            external_batch: Vec::new(),
            scratchpad_expanded: false,
            scratch_text: String::new(),
            add_tag_name: String::new(),
            add_tag_icon: "#".to_string(),
            add_tag_template: String::new(),
            add_action_name: String::new(),
            add_action_cmd: String::new(),
            add_action_hotkey: String::new(),
            add_action_activate: true,
            lan: None,
            scroll_y: 0.0,
        }
    }

    fn model<'a>(&'a self, fixture: &'a Fixture, lang: &'a str) -> UiRenderModel<'a> {
        let buf = |text: &'a str| TextBufferView {
            text,
            cursor: text.chars().count(),
        };
        let media = MediaView {
            has_media: true,
            title: &fixture.media_title,
            artist: &fixture.media_artist,
            is_playing: true,
            source_app_id: "Spotify",
        };
        let lan = self.lan.as_ref().map(|(port, token, status, qr)| LanView {
            port: *port,
            session_token: token,
            qr: qr.as_ref().map(|q| &q.matrix),
            status,
        });
        UiRenderModel {
            settings: &self.settings,
            lang,
            cards: &fixture.cards,
            custom_tags: &fixture.tags,
            stats: &fixture.stats,
            paste_queue: &[],
            external_batch_items: &self.external_batch,
            revealed_masks: &[],
            active_category: "all",
            selected_index: 0,
            hovered_card_idx: None,
            hovered_card_rect: None,
            multi_select_mode: self.multi,
            selected_card_ids: &self.selected_ids,
            external_batch_active: self.external_batch_active,
            sidebar_view: self.sidebar_view,
            overlay: self.overlay,
            focused: self.focused,
            is_pinned: false,
            search_input: buf(""),
            scratchpad_input: buf(&self.scratch_text),
            scratchpad_expanded: self.scratchpad_expanded,
            blacklist_input: buf(""),
            add_tag_name: buf(&self.add_tag_name),
            add_tag_icon: buf(&self.add_tag_icon),
            add_tag_template: buf(&self.add_tag_template),
            add_action_name: buf(&self.add_action_name),
            add_action_cmd: buf(&self.add_action_cmd),
            add_action_hotkey: buf(&self.add_action_hotkey),
            add_action_activate: self.add_action_activate,
            list_scroll_y: self.scroll_y,
            list_max_scroll: 0.0,
            settings_scroll_y: 0.0,
            settings_max_scroll: 0.0,
            actions_scroll_y: 0.0,
            actions_max_scroll: 0.0,
            pills_scroll_x: 0.0,
            pills_max_scroll_x: 0.0,
            dragging_slider: None,
            slider_track_rect: Default::default(),
            brightness: 100,
            volume: 50,
            vol_muted: false,
            media,
            memory_text: &fixture.memory_text,
            toast: None,
            lan,
            ocr_backfill_progress: None,
            update: UpdateView::default(),
            caret_anchor_dip: (24.0, 110.0),
        }
    }
}

// QR matrix extracted from the frozen `overlay_lan_sync` baseline (29x29).
const QR_ROWS: [&str; 29] = [
    "11111110100101100111101111111",
    "10000010110101110000001000001",
    "10111010100001110000101011101",
    "10111010111011011001101011101",
    "10111010111101000010001011101",
    "10000010001100111110101000001",
    "11111110101010101010101111111",
    "00000000101001101000000000000",
    "01010110101101101111111011111",
    "11101001100010000010101110111",
    "01110110001010000111111010100",
    "10001001010101000100110011010",
    "01010011101110011001011101000",
    "00010000101010101000100010101",
    "10001011010001010110011101100",
    "01110100101110111011001100101",
    "01101010111111011100111001010",
    "00010100100011101110100011001",
    "00010011101111001000000110000",
    "10011001010111000100011000100",
    "00010010100010001010111111110",
    "00000000100110111101100011010",
    "11111110010101100111101010100",
    "10000010101010010000100011010",
    "10111010011101000101111110110",
    "10111010100010000110011010101",
    "10111010000011101110111010001",
    "10000010100100010001110100110",
    "11111110010001000100110001000",
];

fn qr_matrix() -> QrMatrix {
    let size = QR_ROWS.len();
    let mut modules = Vec::with_capacity(size * size);
    for row in QR_ROWS {
        assert_eq!(row.len(), size);
        for ch in row.bytes() {
            modules.push(ch == b'1');
        }
    }
    QrMatrix::new(size, modules)
}

// ---------------------------------------------------------------------------
// Rendering / comparison
// ---------------------------------------------------------------------------

fn decode_png_rgba(gfx: &GfxContext, path: &Path) -> (u32, u32, Vec<u8>) {
    unsafe {
        let wide: Vec<u16> = path
            .to_string_lossy()
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let decoder = gfx
            .wic
            .CreateDecoderFromFilename(
                PCWSTR(wide.as_ptr()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnLoad,
            )
            .unwrap_or_else(|e| panic!("decode {path:?}: {e}"));
        let frame = decoder.GetFrame(0).unwrap();
        let mut w = 0u32;
        let mut h = 0u32;
        frame.GetSize(&mut w, &mut h).unwrap();
        let conv = gfx.wic.CreateFormatConverter().unwrap();
        conv.Initialize(
            &frame,
            &GUID_WICPixelFormat32bppRGBA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )
        .unwrap();
        let stride = w * 4;
        let mut buf = vec![0u8; (stride * h) as usize];
        let base: &IWICBitmapSource = &conv;
        base.CopyPixels(std::ptr::null(), stride, &mut buf).unwrap();
        (w, h, buf)
    }
}

fn diff(actual: &[u8], expected: &[u8]) -> Option<usize> {
    if actual.len() != expected.len() {
        return None;
    }
    Some(
        actual
            .as_chunks::<4>()
            .0
            .iter()
            .zip(expected.as_chunks::<4>().0.iter())
            .filter(|(a, b)| a != b)
            .count(),
    )
}

fn assert_matches(name: &str, actual: (u32, u32, Vec<u8>), expected: (u32, u32, Vec<u8>)) -> usize {
    assert_eq!(
        (actual.0, actual.1),
        (expected.0, expected.1),
        "{name}: size mismatch"
    );
    let pixels = diff(&actual.2, &expected.2).unwrap_or_else(|| panic!("{name}: byte length"));
    if pixels != 0 {
        let (w, _) = (actual.0, actual.1);
        let mut min_x = u32::MAX;
        let mut min_y = u32::MAX;
        let mut max_x = 0;
        let mut max_y = 0;
        let mut samples = Vec::new();
        for (i, (a, b)) in actual
            .2
            .as_chunks::<4>()
            .0
            .iter()
            .zip(expected.2.as_chunks::<4>().0.iter())
            .enumerate()
        {
            if a != b {
                let x = (i as u32) % w;
                let y = (i as u32) / w;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
                if samples.len() < 8 {
                    samples.push(format!("({x},{y}) {a:?} vs {b:?}"));
                }
            }
        }
        panic!(
            "{name}: pixel_diff={pixels} bbox=({min_x},{min_y})..({max_x},{max_y}) samples={samples:?}"
        );
    }
    pixels
}

fn sidebar_pixels(
    gfx: &GfxContext,
    model: &UiRenderModel<'_>,
    hover: Option<(f32, f32)>,
) -> (u32, u32, Vec<u8>) {
    let mut out = FrameLayoutOutput::default();
    gfx.render_offscreen_rgba(360, 720, 1.5, |c: &mut Canvas<'_>| {
        render_sidebar(c, model, &mut out, 360.0, 720.0, hover);
    })
    .expect("render sidebar")
}

fn centered_pixels(
    gfx: &GfxContext,
    model: &UiRenderModel<'_>,
    hover: Option<(f32, f32)>,
) -> (u32, u32, Vec<u8>) {
    let mut out = FrameLayoutOutput::default();
    gfx.render_offscreen_rgba(860, 580, 1.5, |c: &mut Canvas<'_>| {
        render_centered(c, model, &mut out, 860.0, 580.0, hover);
    })
    .expect("render centered")
}

fn preview_pixels(
    gfx: &GfxContext,
    model: &UiRenderModel<'_>,
    item: &CardViewItem,
) -> (u32, u32, Vec<u8>) {
    let th = ThemeRuntime::from_model(model);
    let is_masked = model.is_masked(item);
    let (dip_w, dip_h) = compute_preview_dip_size(gfx, item, is_masked);
    gfx.render_offscreen_rgba(dip_w as u32, dip_h as u32, 1.5, |c: &mut Canvas<'_>| {
        render_preview_card(c, &th, model.lang(), item, is_masked, dip_w, dip_h);
    })
    .expect("render preview")
}

fn scroll_variant(mut v: Variant) -> Variant {
    v.scroll_y = 0.0;
    v
}

fn render_case(gfx: &GfxContext, fixture: &Fixture, name: &str) -> (u32, u32, Vec<u8>) {
    let lang = "zh-CN";
    match name {
        "sidebar_dark" => {
            let v = Variant::new(ThemeKind::Dark);
            let m = v.model(fixture, lang);
            sidebar_pixels(gfx, &m, Some((180.0, 165.0)))
        }
        "sidebar_light" => {
            let v = Variant::new(ThemeKind::Light);
            let m = v.model(fixture, lang);
            sidebar_pixels(gfx, &m, None)
        }
        "sidebar_actions" => {
            let mut v = Variant::new(ThemeKind::Dark);
            v.sidebar_view = SidebarView::Actions;
            let m = v.model(fixture, lang);
            sidebar_pixels(gfx, &m, None)
        }
        "sidebar_settings" => {
            let mut v = Variant::new(ThemeKind::Dark);
            v.sidebar_view = SidebarView::Settings;
            v.settings.dock_edge = "Right".to_string();
            v.settings.sidebar_height_percent = 100;
            let v = scroll_variant(v);
            let m = v.model(fixture, lang);
            sidebar_pixels(gfx, &m, None)
        }
        "sidebar_settings_v41" => {
            let mut v = Variant::new(ThemeKind::Dark);
            v.sidebar_view = SidebarView::Settings;
            v.settings.dock_edge = "Auto".to_string();
            v.settings.sidebar_height_percent = 75;
            v.settings.enable_hover_preview = true;
            let v = scroll_variant(v);
            let m = v.model(fixture, lang);
            sidebar_pixels(gfx, &m, None)
        }
        "sidebar_multiselect" => {
            let mut v = Variant::new(ThemeKind::Dark);
            v.multi = true;
            v.selected_ids = vec![fixture.cards[0].id, fixture.cards[2].id];
            v.external_batch_active = true;
            v.external_batch = vec![fixture.cards[0].clone(), fixture.cards[1].clone()];
            let m = v.model(fixture, lang);
            sidebar_pixels(gfx, &m, None)
        }
        "sidebar_scratchpad" => {
            let mut v = Variant::new(ThemeKind::Dark);
            v.scratchpad_expanded = true;
            v.scratch_text =
                "临时便签：完成 ClipVertex 绿地重建 Wave 0 基线导出，并核对 6 套主题圆角 alpha。"
                    .to_string();
            let m = v.model(fixture, lang);
            sidebar_pixels(gfx, &m, None)
        }
        "centered_dark" => {
            let v = Variant::new(ThemeKind::Dark);
            let m = v.model(fixture, lang);
            centered_pixels(gfx, &m, Some((220.0, 165.0)))
        }
        "centered_light" => {
            let v = Variant::new(ThemeKind::Light);
            let m = v.model(fixture, lang);
            centered_pixels(gfx, &m, None)
        }
        "centered_multiselect" => {
            let mut v = Variant::new(ThemeKind::Dark);
            v.multi = true;
            v.selected_ids = vec![fixture.cards[0].id, fixture.cards[2].id];
            v.external_batch_active = true;
            v.external_batch = vec![fixture.cards[0].clone(), fixture.cards[1].clone()];
            let m = v.model(fixture, lang);
            centered_pixels(gfx, &m, None)
        }
        "overlay_lan_sync" => {
            let mut v = Variant::new(ThemeKind::Dark);
            v.overlay = ActiveOverlay::LanSync;
            v.lan = Some((
                0,
                "fixture0123456789abcdef0123456789abcdef".to_string(),
                "http://192.168.1.10:28560/?t=fixture0123456789abcdef0123456789abcdef".to_string(),
                Some(QrFixture {
                    matrix: qr_matrix(),
                }),
            ));
            let m = v.model(fixture, lang);
            sidebar_pixels(gfx, &m, None)
        }
        "overlay_tag_manager" => {
            let mut v = Variant::new(ThemeKind::Dark);
            v.overlay = ActiveOverlay::AddTag;
            v.add_tag_name = "开发".to_string();
            v.add_tag_icon = "💻".to_string();
            v.add_tag_template = "将 {{clipboard}} 重写为 {{input:语言=Rust}} 实现".to_string();
            let m = v.model(fixture, lang);
            sidebar_pixels(gfx, &m, None)
        }
        "overlay_custom_action" => {
            let mut v = Variant::new(ThemeKind::Dark);
            v.overlay = ActiveOverlay::AddAction;
            v.add_action_name = "计算器".to_string();
            v.add_action_cmd = "calc".to_string();
            v.add_action_hotkey = "Ctrl+Alt+C".to_string();
            v.add_action_activate = true;
            let m = v.model(fixture, lang);
            sidebar_pixels(gfx, &m, None)
        }
        "preview_code" => {
            let v = Variant::new(ThemeKind::Dark);
            let m = v.model(fixture, lang);
            preview_pixels(gfx, &m, &fixture.cards[0])
        }
        "preview_text" => {
            let v = Variant::new(ThemeKind::Dark);
            let m = v.model(fixture, lang);
            preview_pixels(gfx, &m, &fixture.cards[1])
        }
        "preview_color" => {
            let v = Variant::new(ThemeKind::Dark);
            let m = v.model(fixture, lang);
            preview_pixels(gfx, &m, &fixture.cards[4])
        }
        other => panic!("unhandled golden case {other}"),
    }
}

/// The reference export also verifies that all six themes produce true
/// transparent outer R-corners and a visible interior.
fn check_theme_corners(gfx: &GfxContext, fixture: &Fixture) {
    let expected = read_json(THEME_ALPHAS);
    let themes = [
        ("Dark", ThemeKind::Dark),
        ("Light", ThemeKind::Light),
        ("Aurora", ThemeKind::Aurora),
        ("Sunset", ThemeKind::Sunset),
        ("Ocean", ThemeKind::Ocean),
        ("Custom", ThemeKind::Custom),
    ];
    for (name, kind) in themes {
        let entry = expected
            .get(name)
            .unwrap_or_else(|| panic!("theme_corner_alphas missing {name}"));
        let expected_corners: Vec<u8> = entry
            .get("corners")
            .unwrap()
            .as_array()
            .iter()
            .map(|v| v.as_i64() as u8)
            .collect();
        let expected_center = entry.get("center").unwrap().as_i64() as u8;

        let mut v = Variant::new(kind);
        v.settings.custom_background_image_path = asset(WALLPAPER).to_string_lossy().into_owned();
        let m = v.model(fixture, "zh-CN");
        let mut out = FrameLayoutOutput::default();
        let alphas = gfx
            .sample_offscreen_corner_alphas(860, 580, |c: &mut Canvas<'_>| {
                render_centered(c, &m, &mut out, 860.0, 580.0, None);
            })
            .expect("theme corner sample");
        assert_eq!(
            &alphas[0..4],
            expected_corners.as_slice(),
            "theme {name}: outer corners must be alpha=0"
        );
        assert_eq!(
            alphas[4], expected_center,
            "theme {name}: centre alpha mismatch"
        );
        assert!(alphas[4] >= 200, "theme {name}: interior too transparent");
    }
}

fn write_png_rgba(path: &Path, w: u32, h: u32, rgba: &[u8]) {
    let mut bgra = Vec::with_capacity(rgba.len());
    for px in rgba.as_chunks::<4>().0 {
        bgra.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
    }
    let png = win::clipboard::encode_bgra_to_png(w, h, &bgra).expect("encode golden png");
    std::fs::write(path, png).unwrap_or_else(|e| panic!("write {path:?}: {e}"));
}

#[test]
fn golden_visual_regression() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    {
        let gfx = GfxContext::new().expect("GfxContext::new");
        let fixture = Fixture::new();
        let update_golden = std::env::var_os("CLIPVERTEX_UPDATE_GOLDEN").is_some_and(|v| v == "1");

        let manifest = read_json(MANIFEST);
        let names: Vec<String> = manifest
            .as_array()
            .iter()
            .map(|v| v.as_str().to_string())
            .collect();
        assert_eq!(names.len(), 16, "golden manifest must list 16 pages");

        for file in &names {
            let stem = file.trim_end_matches(".png");
            let actual = render_case(&gfx, &fixture, stem);
            let golden_path = asset(&format!("tests/golden/{file}"));
            if update_golden {
                write_png_rgba(&golden_path, actual.0, actual.1, &actual.2);
                println!("golden {file}: updated");
            } else {
                let expected = decode_png_rgba(&gfx, &golden_path);
                let pixel_diff = assert_matches(stem, actual, expected);
                println!("golden {file}: pixel_diff={pixel_diff}");
            }
        }

        check_theme_corners(&gfx, &fixture);
    }
    unsafe {
        CoUninitialize();
    }
}
