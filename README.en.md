<div align="center">

# ClipVertex 📦

**A pure-Rust native Windows 10 / 11 edge-docked productivity drawer & privacy-first clipboard manager (100% local offline core).**  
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
- **Multi-Format Capture**: Instant capture for plain text, rich text, screenshots, and file lists (`DROPFILES`) with `SHA-256` deduplication and configurable history limits.
- **Source App Icons**: Automatically extracts `.exe` icons from source applications into `app-icons/` and renders them on the top-left of each card.
- **Offline OCR & Image Search**: Built-in Windows offline OCR (`Windows.Media.Ocr`) backfills recognized text in the background for keyword search across screenshots.
- **Sensitive Data Masking**: Automatically detects and masks API keys, tokens, JWTs, quoted passwords, private key blocks, ID numbers, bank cards, and phone numbers, with per-card temporary reveal.
- **Rich Card Actions**: Syntax-highlighted code previews, color swatch previews, direct URL opening, plain-text paste, pinning, custom tags, context menus, and sequential paste queues.
- **Multi-Select & Floating Previews**: In-app `Ctrl`/`Shift` selection, cross-app `Ctrl+Alt+C` batch collection, high-DPI hover preview popups, and sticky screen pin windows.

### ⚡ Quick Actions & Templates
- **Media & System Controls**: Windows SMTC now-playing controls, Wi-Fi / Bluetooth / Settings / Snip tiles, and quick toggles for Windows theme and microphone mute.
- **Bidirectional Hardware Sliders**: Native WASAPI system volume/mute and display brightness controls.
- **Custom Actions & Snippets**: Scrollable custom action list with optional global hotkeys and existing-window activation, plus scratchpad notes and interactive `{{input:field}}` template prompts.

### 🪟 Dual Window Modes & Visuals
- **Sidebar & Centered Grid Modes**: Edge-docked sidebar (left, right, or follow-cursor) and a resizable centered window with saved geometry and adaptive 1–4 column layout.
- **Themes & Backdrops**: 6 built-in themes (Dark / Light / Aurora / Sunset / Ocean / Custom wallpaper), Mica / Acrylic / Solid backdrops, and adjustable window opacity.
- **Native Polish**: 12px anti-aliased rounded corners, Per-Monitor V2 DPI scaling, customizable global hotkeys reflected in real time, system tray integration, and fullscreen DND mode.

### 📱 Encrypted LAN Transfer & Privacy
- **QR-Code Web Transfer**: Pure-Rust QR code generation for zero-install mobile web text/image sharing with DOM-safe rendering.
- **End-to-End Encrypted Sync**: Cross-PC LAN sync secured by salted `PBKDF2-HMAC-SHA256` + `AES-256-GCM` with timestamp window and nonce replay protection; honors Windows clipboard privacy formats with zero telemetry — core clipboard features run 100% locally offline, while daily GitHub update checks are enabled by default and can be disabled in Settings.

---

## 🏗️ Architecture

4-Crate Rust workspace compiled into a single standalone Windows binary:

| Crate | Responsibilities |
| :--- | :--- |
| [`domain`](crates/domain) | Core business logic & models: `database` (SQLite WAL), `settings`, `sensitive`, `lan_crypto`, `lan_sync`, `qrcode`, `macros`, `profile_backup`, `card_meta`, `theme`, `i18n` |
| [`win`](crates/win) | System interop layer: `clipboard`, `ole_dnd`, `ocr`, `media`, `sys_ctrl`, `window_fx`, `hotkey`, `tray`, `paste`, `sound`, `memory`, `app_icon`, `dialogs`, and RAII `com` guards |
| [`ui`](crates/ui) | Native Direct2D 1.1 / DirectWrite UI: `contracts`, shared `gfx` resources, `views`, and window `host` orchestration |
| [`app`](crates/app) | Application entry point: Per-Monitor V2 DPI awareness, single-instance wake-up, COM/OLE guards, crash logging, and embedded icon/manifest resources |

---

## 🛠️ Tech Stack

- **Language & Build**: [Rust](https://www.rust-lang.org/) (Edition 2021, 4-crate Cargo Workspace; release profile with `opt-level = "z"`, `lto = "thin"`, `strip = true`)
- **Graphics & UI**: Win32 API + Direct2D 1.1 + DirectWrite + WIC (no external GUI runtime dependencies)
- **Windows Integration** (`windows` 0.58): `AddClipboardFormatListener`, `RegisterHotKey`, `IDataObject` + `DoDragDrop`, `DwmSetWindowAttribute`, `Windows.Media.Ocr`, `Windows.Media.Control`, WASAPI
- **Storage & Crypto**: `rusqlite (bundled)` (SQLite WAL), `aes-gcm`, `pbkdf2`, `hmac`, `subtle`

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

ClipVertex stores its data portably inside a `data/` subdirectory alongside `ClipVertex.exe` by default (and supports migrating the storage directory from Settings):

```text
ClipVertex/
├── ClipVertex.exe       # Standalone executable
└── data/
    ├── settings.json    # Preferences and custom actions
    ├── clipboard.db     # SQLite history index & metadata
    ├── clipboard.db-wal # SQLite write-ahead log
    ├── clipboard.db-shm # SQLite shared-memory index
    ├── crash.log        # Crash log
    ├── images/          # Captured clipboard images
    └── app-icons/       # Cached source application icons
```

---

## 🙏 Acknowledgements

- Inspired by and grateful to the original project [**CopyBox**](https://github.com/1Than499/CopyBox) for its UI design inspiration and feature concepts.

---

## 📄 License

Licensed under the [MIT License](LICENSE).
