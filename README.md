<div align="center">

# ClipVertex 📦 v0.1.0

**纯 Rust 原生实现的 Windows 10 / 11 极简贴边效率抽屉 & 100% 本地离线隐私剪贴板管理器。**  
*基于 Win32 / Direct2D 1.1 / DirectWrite 的原生实现，零 WebView2、零 .NET、零重型 UI 框架。*

[![Rust](https://img.shields.io/badge/Rust-Native%20Win32%20%2F%20Direct2D-DEA584?logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![Platform](https://img.shields.io/badge/Platform-Windows%2010%20%7C%2011-0078D4?logo=windows&logoColor=white)](https://microsoft.com/windows)
[![Version](https://img.shields.io/badge/Version-0.1.0-success)](Cargo.toml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Offline First](https://img.shields.io/badge/Privacy-100%25%20Offline-success.svg)](#)
[![Status](https://img.shields.io/badge/Status-v0.1.0-orange)](File/copybox_audit_and_fix_plan.md)

[ **📌 项目状态** ](#-项目状态) | [ **🎯 项目定位** ](#-项目定位) | [ **🏗️ 架构** ](#-架构) | [ **✨ 功能** ](#-功能) | [ **🛠️ 技术栈** ](#-技术栈) | [ **🚀 编译** ](#-编译) | [ **📅 路线图** ](#-路线图) | [ **🇺🇸 English** ](#-english)

</div>

---

## 📌 项目状态

ClipVertex 是一个全新的 Windows 剪贴板管理器项目，纯 Rust 原生实现。

- ✅ **核心功能已实现**：核心库、Win32 系统层、冻结视图与 gfx、主窗口宿主、有界工作池、子窗口与右键菜单。
- ✅ **全量门禁通过**：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`（**156 passed / 0 failed**）与 `cargo build --release` 全绿。
- ✅ **视觉一致性**：16 张 Golden PNG 保持 **0 像素差分**，6 套主题四角 alpha 校验通过。
- ✅ **实机自动化冒烟**：单实例、文本/图片/文件入库与 OCR、6 主题 + 3 背景 + 双模式、右键菜单/便签、LAN 鉴权 403/200 均通过。
- ⏳ **后续事项**：富文本/密码管理器隐私源、跨 DPI 拖动、拖到 Explorer、托盘与 `explorer.exe` 重启、双设备 LAN/PIN、模板弹窗 `Alt+F4`、备份导出导入与存储目录切换等仍待人工冒烟，详见 [设计文档 §4.7](File/copybox_audit_and_fix_plan.md)。

> **测试环境注意**：`host_workers_test` 会读写系统剪贴板。运行全量测试时须无 ClipVertex 实例或其他剪贴板监听进程，否则可能因外部写入竞争偶发失败。

---

## 🎯 项目定位

ClipVertex 从零构建，遵循三条核心原则：

1. **视觉一致性**：页面布局由 16 张 Golden PNG 0 像素差分门禁锁定，坐标/间距/字号/圆角/色值/阴影/文案保持稳定；
2. **三契约解耦**：视图层「零宿主依赖」，通过冻结的 `UiRenderModel` / `FrameLayoutOutput` / `UiCommand` 与宿主通信；
3. **内存安全**：全部 `unsafe` Win32 / WinRT / COM 系统服务隔离在 `win` crate。

---

## 🏗️ 架构

4-Crate Rust 工作区（根目录 `Cargo.toml`，二进制名 `ClipVertex`）：

| Crate | 职责 |
| :--- | :--- |
| `domain` | 纯业务逻辑与模型：`settings` / `database` / `sensitive` / `lan_crypto` / `lan_sync` / `qrcode` / `macros` / `profile_backup` / `theme` / `i18n` |
| `win` | 隔离全部 `unsafe` 系统互操作：`clipboard` / `ole_dnd` / `ocr` / `media` / `sys_ctrl` / `window_fx` / `hotkey` / `tray` / `paste` / `sound` / `memory` |
| `ui` | Direct2D 1.1 / DirectWrite 极简控件与视图：`views` / `widgets` / `gfx`，以及冻结的 `host` 契约与宿主实现 |
| `app` | 进程入口与资源：DPI 感知、单实例唤醒、COM/OLE 守卫、`crash.log`、嵌入图标与清单 |

设计与架构文档见 [`File/copybox_audit_and_fix_plan.md`](File/copybox_audit_and_fix_plan.md)。

---

## ✨ 功能

ClipVertex v0.1.0 已实现的能力包括：

### 🗂️ 剪贴板中心
- 文本 / 富文本 / 截图 / 文件列表秒级入库，`Sha256` 去重与历史保留上限；
- Windows 原生离线 OCR 与「以文搜图」，截图自动回填中文识别文本；
- 敏感信息自动遮罩（API Key / Token / JWT、密码、私钥、身份证、银行卡、手机号）与单条明文切换；
- 代码片段语法高亮、色值预览、链接直达、JSON 格式化、纯文本粘贴；
- 数字键 `1~9` 秒贴、分类筛选、置顶、右键上下文菜单、顺序连续粘贴队列；
- 多选复制（软件内 `Ctrl/Shift` 连选 + 外部 `Ctrl+Alt+C` 跨应用连选）、卡片悬停原生浮窗预览。

### ⚡ 快捷看板
- Windows SMTC 正在播放媒体控制、WLAN/蓝牙/设置/截图系统磁贴；
- 自定义快捷动作网格（原生 `.exe` 图标 + 自定义 Emoji），系统亮度/音量双向滑块；
- 随手记便签、模板变量与 `{{input:字段名}}` 交互式填空。

### 🪟 窗口与外观
- **侧边栏抽屉 / 居中浮窗**双形态 100% 同源互通，贴边方向支持 `左侧 / 右侧 / 跟随鼠标`；
- 6 套主题（Dark / Light / Aurora / Sunset / Ocean / 自定义壁纸）+ Mica / Acrylic / Solid 背景，透明度调节；
- 真实 12px 抗锯齿圆角、Per-Monitor V2 DPI、全局热键、系统托盘与全屏游戏免打扰。

### 📱 局域网与隐私
- 纯算法二维码 + 手机免安装扫码双向快传，AES-256-GCM 端到端加密与 PIN 鉴权；
- 未鉴权请求 `403`、非法文件拒绝；未设 PIN 时不发包；
- 100% 本地离线，零遥测、零外部运行时依赖。

> 功能以 Golden PNG 0 像素差分与实机冒烟为验收标准，后续人工验证项见「路线图」。

---

## 🛠️ 技术栈

- **核心语言**：[Rust](https://www.rust-lang.org/)（Cargo Workspace：`domain` / `win` / `ui` / `app`）
- **图形与排版**：原生 **Win32 + Direct2D 1.1 + DirectWrite + WIC**（零 WebView2、零 `.NET`、零重型 UI 框架）
- **系统互操作**（`windows` crate 0.58）：`AddClipboardFormatListener` / `RegisterHotKey` / `IDataObject`+`DoDragDrop` / `DwmSetWindowAttribute` / `MonitorFromPoint` + `GetDpiForMonitor` / `Windows.Media.Ocr` / `Windows.Media.Control` / WASAPI / `EmptyWorkingSet`
- **本地存储**：`rusqlite (bundled)` 静态内嵌 SQLite（WAL 模式，便携目录存储）
- **其他**：`serde` / `aes-gcm` + `pbkdf2` + `hmac`（LAN 加密）/ `subtle`（常量时间比较）/ `regex` / `chrono` / `uuid`
- **打包形态**：零外部 DLL 依赖的单文件原生可执行程序，release profile 采用 `opt-level="z"` + `lto="thin"` + `strip`

---

## 🚀 编译

确保已安装 [Rust 工具链](https://rustup.rs/)（支持 `x86_64-pc-windows-gnu` 或 `x86_64-pc-windows-msvc`）：

```bash
cd E:/gitfun/ClipVertex
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build -p app --release
```

生成的单文件可执行程序位于 `target/release/ClipVertex.exe`。

> 并行 worktree 开发时请为各 worktree 使用**独立 target 目录**：多个 worktree 共用同一 `CARGO_TARGET_DIR` 会让 Cargo 把同名 crate 产物写到同一路径，测试二进制可能链接到其他分支编译出的 rlib，出现「同一份源码先通过后失败」的翻转。

---

## 📁 本地数据目录

ClipVertex 默认采用便携式根目录存储（与 `ClipVertex.exe` 同目录）：

```text
ClipVertex/
├── ClipVertex.exe       # 主程序
├── settings.json        # 用户偏好设置
├── clipboard.db         # SQLite 索引与元数据
├── clipboard.db-wal     # SQLite 预写日志
├── clipboard.db-shm     # SQLite 共享内存索引
└── images/              # 截图与图片缓存目录
```

---

## 📅 路线图

- [ ] 完成 [设计文档 §4.7](File/copybox_audit_and_fix_plan.md) 的 9 项 Windows 11 人工冒烟清单（托盘 / 单实例 / 拖拽 / OCR / LAN / 模板弹窗 / 备份恢复等）。
- [ ] 可选 Phase 5（Post-Parity）：优化 3 处体验细节（动态快捷键徽章、Actions 面板滚轮、搜索框清除按钮安全边距），仅局部更新受影响的 Golden PNG。

---

## 🔗 相关文档

- [设计与架构文档](File/copybox_audit_and_fix_plan.md)——架构、契约、计划、验收清单与滚动进展。

---

## 🤝 License

本项目采用 [MIT License](LICENSE)。

---

<br/>

# 🇺🇸 English

## ClipVertex — A Pure-Rust Windows Clipboard Manager

ClipVertex is a clean, from-scratch Windows clipboard manager built in pure Rust + Win32 / Direct2D 1.1 / DirectWrite, with zero WebView2, zero .NET and no heavy UI framework.

**Status**: Core features implemented. `cargo test --workspace` passes 156/156, 16 Golden PNGs at 0-pixel diff, `fmt`/`clippy`/`build --release` all green, and automated smoke tests cover single-instance, clipboard/OCR, themes/backgrounds/dual-mode, context menus/pins and LAN auth. Remaining manual smoke items are tracked in [§4.7](File/copybox_audit_and_fix_plan.md).

**Architecture**: a 4-crate workspace (`domain` / `win` / `ui` / `app`) producing a single zero-dependency `ClipVertex.exe`. The view layer is host-agnostic, communicating through frozen contracts, and all `unsafe` system interop is isolated in the `win` crate.

**Build from source**:

```bash
cd E:/gitfun/ClipVertex
cargo test --workspace
cargo build -p app --release
```

Licensed under the [MIT License](LICENSE).
