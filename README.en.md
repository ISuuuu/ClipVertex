<div align="center">

# ClipVertex 📦

**A pure-Rust native Windows 10 / 11 dual-mode privacy clipboard manager (100% local offline core).**  
*Built directly on Win32 / Direct2D 1.1 / DirectWrite — zero WebView2, zero .NET, zero heavy UI frameworks.*

[![Rust](https://img.shields.io/badge/Rust-Native%20Win32%20%2F%20Direct2D-DEA584?logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![Platform](https://img.shields.io/badge/Platform-Windows%2010%20%7C%2011-0078D4?logo=windows&logoColor=white)](https://microsoft.com/windows)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Local First](https://img.shields.io/badge/Privacy-Local%20First%20%7C%20Zero%20Telemetry-success.svg)](#)

[简体中文](README.md) | English

[ **✨ Features** ](#-features) | [ **🏗️ Architecture** ](#-architecture) | [ **🛠️ Tech Stack** ](#-tech-stack) | [ **🚀 Build & Run** ](#-build--run) | [ **📁 Portable Data** ](#-portable-data) | [ **🙏 Acknowledgements** ](#-acknowledgements)

</div>

---

## ✨ Features

### 🗂️ Clipboard Hub
- **Multi-Format Capture & Rich Text**: Instant capture for plain text, `CF_HTML` / `RTF` rich text (lazy-loaded from SQLite with full-format paste-back and optional plain-text downgrade per app policy), direct PNG screenshot reads (fast lock-scoped copy), and file lists (`DROPFILES`) with `SHA-256` deduplication; configurable limits by item count, retention days, total storage cap (protecting pinned, favorite, and tagged items with orphan image GC), and per-item text/image size thresholds.
- **Full-Text Search & Flexible Sorting**: SQLite `FTS5` `trigram` index with incremental triggers, paired with built-in Windows offline OCR (`Windows.Media.Ocr`) for searching text inside screenshots; quick search syntax for `@app`, `@today` / `@7d` / `date:7d`, `#tag`, and `/regex/`, plus sorting by last updated, created time, or usage frequency.
- **Smart Cards, Drag & Context Actions**: Syntax-highlighted code previews, Hex (3/4/6/8-digit) / `rgb()` / `hsl()` color swatches, URL / email / local path detection, and middle-truncated filenames; native OLE drag-and-drop output, plus context menu actions for copy as single line, plain-text paste, opening URLs, validated Explorer reveal and `mailto:` email compose, one-click JSON formatting, on-demand image OCR, save image as PNG, and sticky screen pin windows for screenshots; cached native source app `.exe` icons (`app-icons/`) and file extension icons (`file-icons/`); pinning, heart favorites, custom tags, `Ctrl+M` item notes, 5-second `Ctrl+Z` delete undo, and sequential paste queues.
- **Keyboard Flow & Interaction Options**: `Space` preview linked with arrow-key navigation and a `Ctrl+K` shortcut cheat sheet; 3 card densities (Compact / Standard / Comfortable), 5 card click behaviors (Disabled / Single- or Double-click Paste / Single- or Double-click Copy), copy-then-hide, and optional filter reset / scroll-to-top on open; in-app `Ctrl`/`Shift` selection, cross-app `Ctrl+Alt+C` batch collection, and high-DPI hover preview popups.

### 📝 Scratchpad, Macro Templates & Sound Cues
- **Built-in Scratchpad**: One-click collapsible note area in the main toolbar with instant copy, clear, and automatic persistence.
- **Dynamic Macros & Interactive Prompts**: Automatically expands `{{date}}`, `{{time}}`, `{{datetime}}`, `{{year}}`, `{{weekday}}`, `{{guid}}`, `{{uuid}}`, and `{{clipboard}}` on paste; prompts with a native high-DPI dialog for `{{input:field}}` and `{{input:field=default}}` templates.
- **Custom Sound Cues**: Built-in `Tap` / `Drop` / `Chime` synthesized presets, separate copy/paste toggles, 80ms debounce, and validated custom `.wav` import (up to 2 MiB, stored under `sounds/`).

### 🛡️ Privacy & Encrypted Full Backup
- **Three-Mode Sensitive Data Handling**: Fast pre-screened detection for API keys, tokens, JWTs, quoted passwords, private key blocks, ID numbers, bank cards, and phone numbers with three modes — Mask, Skip (never stored), or Show — plus per-card temporary reveal.
- **Per-App Policy Matrix & Local Security**: Fine-grained rules per process name for blocking capture, blocking hotkey wake, copy-as-plain-text, paste-as-plain-text, and skipping sensitive detection (with normalized app display names); honors Windows clipboard privacy formats with `GetClipboardOwner()` verification; enables SQLite `secure_delete` with exit-time `VACUUM` scrubbing and protects the LAN sync PIN via Windows DPAPI.
- **`.cvbak` (`CVBAK2`) Encrypted Full Backups**: Safely archives the database, settings, and `images/`, `app-icons/`, `file-icons/`, and `sounds/` directories into a tar-backed container; supports optional passphrase encryption (`PBKDF2-HMAC-SHA256` 210,000 rounds + `AES-256-GCM` + header AAD tamper protection), header-only preview without decryption, merge import, and staged full overwrite applied atomically under the single-instance lock on restart with failure quarantine.
- **Redacted Diagnostic Report**: One-click export of a safe diagnostic snapshot in Settings that strips secrets, clipboard text, and absolute paths containing usernames.

### 🪟 Dual Window Modes, Hotkeys & Updates
- **Sidebar, Centered Grid & Standalone Settings**: Edge-docked sidebar (left, right, or follow-cursor) with configurable height percentage (45%–100%) and vertical alignment; resizable centered window with saved geometry and adaptive 1–4 column layout; header buttons for quick light/dark theme switching and one-click topmost pinning; footer showing record count, clickable memory trim, and active global hotkey; standalone two-pane Settings window, option to hide tray and taskbar icons, and automatic portable autostart path repair.
- **Hotkeys, Visuals & Localization**: Preset global hotkeys (`Alt+V` / `Ctrl+Shift+V` / `Alt+Q`) and registry-free dual-track `Win + V` takeover; 6 built-in themes (Dark / Light / Aurora / Sunset / Ocean / Custom wallpaper), Default / Mica / Acrylic backdrops, adjustable opacity, Chinese/English UI switching, 12px anti-aliased rounded corners, Per-Monitor V2 DPI scaling, and fullscreen DND mode.
- **Native In-App Updater**: Built on Windows WinHTTP (inherits system proxy settings) with `Range` resume, automatic reconnects, mandatory `SHA256SUMS.txt` verification, and installer/portable self-update; daily GitHub update checks are enabled by default and can be disabled in Settings.

### 📱 Encrypted LAN Transfer & Sync
- **QR-Code Web Transfer**: Pure-Rust QR code generation for zero-install mobile web text/image sharing with DOM-safe rendering; switch easily between physical LAN adapters and Tailscale / ZeroTier virtual networks, backed by `ETag` incremental sync and lazy image loading.
- **End-to-End Encrypted Sync (CBV5)**: Cross-PC LAN sync secured by salted `PBKDF2-HMAC-SHA256` + `AES-256-GCM` with timestamp window and nonce replay protection; core clipboard features run 100% locally offline with zero telemetry.

---

## 🏗️ Architecture

4-Crate Rust workspace compiled into a single standalone Windows binary:

| Crate | Responsibilities |
| :--- | :--- |
| [`domain`](crates/domain) | Core business logic & models: `database` (SQLite WAL + FTS5), `settings`, `app_policy`, `sensitive`, `cvbak`, `profile_backup`, `diagnostics`, `lan_crypto`, `lan_sync`, `qrcode`, `macros`, `card_meta`, `theme`, `i18n` |
| [`win`](crates/win) | System interop layer: `clipboard`, `ole_dnd`, `ocr`, `sys_ctrl`, `window_fx`, `hotkey`, `tray`, `paste`, `sound`, `memory`, `app_icon`, `dialogs`, `dpapi`, `updater`, and RAII `com` guards |
| [`ui`](crates/ui) | Native Direct2D 1.1 / DirectWrite UI: `contracts`, shared `gfx` resources, `views`, and window `host` orchestration (main panel, standalone settings window, hover preview, sticky pin, template input dialog) |
| [`app`](crates/app) | Application entry point: Per-Monitor V2 DPI awareness, single-instance wake-up, pre-launch staged backup restore under the single-instance lock, COM/OLE guards, rotating crash logs, and embedded icon/manifest resources |

---

## 🛠️ Tech Stack

- **Language & Build**: [Rust](https://www.rust-lang.org/) (Edition 2021, 4-crate Cargo Workspace; release profile with `opt-level = "z"`, `lto = "thin"`, `strip = true`)
- **Graphics & UI**: Win32 API + Direct2D 1.1 + DirectWrite + WIC (no external GUI runtime dependencies)
- **Windows Integration** (`windows` 0.58): `AddClipboardFormatListener`, `RegisterHotKey`, `IDataObject` + `DoDragDrop`, `DwmSetWindowAttribute`, `Windows.Media.Ocr`, `WinHTTP`, `DPAPI`, `PlaySoundW`
- **Storage & Crypto**: `rusqlite (bundled)` (SQLite WAL + `FTS5` + `secure_delete`), `aes-gcm`, `pbkdf2`, `hmac`, `subtle`

---

## 🚀 Build & Run

Requires a Windows [Rust toolchain](https://rustup.rs/) (`x86_64-pc-windows-msvc` or `x86_64-pc-windows-gnu`):

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build -p app --release
```

The standalone executable is generated at `target/release/ClipVertex.exe`.

---

## 📁 Portable Data

ClipVertex stores its data portably inside a `data/` subdirectory alongside `ClipVertex.exe` by default (automatically falling back to `%LOCALAPPDATA%\ClipVertex\Data` when the executable directory is read-only, and supporting custom migration from Settings):

```text
ClipVertex/
├── ClipVertex.exe       # Standalone executable
└── data/
    ├── settings.json    # User settings and preferences
    ├── clipboard.db     # SQLite history, FTS5 index & metadata
    ├── clipboard.db-wal # SQLite write-ahead log
    ├── clipboard.db-shm # SQLite shared-memory index
    ├── crash.log        # Rotating crash log
    ├── images/          # Captured clipboard images
    ├── app-icons/       # Cached source application icons
    ├── file-icons/      # Cached native file extension icons
    └── sounds/          # Imported custom WAV sound cues
```

---

## 🙏 Acknowledgements

- Inspired by and grateful to the original project [**CopyBox**](https://github.com/1Than499/CopyBox) for its UI design inspiration and feature concepts.

---

## 📄 License

Licensed under the [MIT License](LICENSE).
