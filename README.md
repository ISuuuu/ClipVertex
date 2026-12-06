<div align="center">

# ClipVertex 📦

**纯 Rust 原生实现的 Windows 10 / 11 极简贴边效率抽屉 & 核心剪贴板 100% 本地离线的隐私剪贴板管理器。**  
*基于 Win32 / Direct2D 1.1 / DirectWrite 的原生实现，零 WebView2、零 .NET、零重型 UI 框架。*

[![Rust](https://img.shields.io/badge/Rust-Native%20Win32%20%2F%20Direct2D-DEA584?logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![Platform](https://img.shields.io/badge/Platform-Windows%2010%20%7C%2011-0078D4?logo=windows&logoColor=white)](https://microsoft.com/windows)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Local First](https://img.shields.io/badge/Privacy-Local%20First%20%7C%20Zero%20Telemetry-success.svg)](#)

简体中文 | [English](README.en.md)

[ **✨ 核心特性** ](#-核心特性) | [ **🏗️ 架构设计** ](#-架构设计) | [ **🛠️ 技术栈** ](#-技术栈) | [ **🚀 编译运行** ](#-编译运行) | [ **📁 数据目录** ](#-数据目录) | [ **🙏 致谢** ](#-致谢)

</div>

---

## ✨ 核心特性

### 🗂️ 剪贴板中心
- **全类型秒级捕获**：支持文本、富文本、截图与文件列表（`DROPFILES`）快速入库，基于 `SHA-256` 去重，可配置历史保留上限。
- **来源应用图标识别**：自动提取来源进程 `.exe` 图标并独立缓存至 `app-icons/`，卡片左上角直观展示来源应用。
- **离线 OCR 与以文搜图**：内置 Windows 原生离线 OCR（`Windows.Media.Ocr`），自动后台回填截图识别文本并支持关键词检索。
- **敏感信息自动脱敏**：支持 API Key / Token / JWT、引号密码、私钥块、身份证、银行卡与手机号的自动识别遮罩，支持单条临时明文查看。
- **卡片富信息预览与操作**：代码片段语法高亮、色值色块预览、URL 直达、纯文本粘贴、置顶、自定义标签、右键菜单与顺序连续粘贴队列。
- **多选与悬浮预览**：支持软件内 `Ctrl`/`Shift` 多选与外部 `Ctrl+Alt+C` 跨应用连选，鼠标悬停卡片弹出原生高 DPI 预览浮窗，支持钉在屏幕作为置顶便签。

### ⚡ 快捷看板
- **媒体与系统控制**：集成 Windows SMTC 正在播放媒体信息与播控、WLAN / 蓝牙 / 系统设置 / 截图磁贴、Windows 主题与麦克风静音快捷切换。
- **硬件双向调节**：原生 WASAPI 系统音量/静音与屏幕亮度双向滑块。
- **自定义快捷动作与模板**：可自由增删并滚动管理自定义动作（支持全局热键与窗口唤醒）；支持随手记便签与 `{{input:字段名}}` 交互式填空模板。

### 🪟 双形态窗口与外观
- **侧边栏 / 居中浮窗双形态**：侧边栏支持左/右贴边或跟随光标自动定位；居中浮窗支持屏幕自适应尺寸、鼠标拖拽调整大小、位置记忆及 1–4 列自适应网格布局。
- **主题与材质**：内置 6 套主题（Dark / Light / Aurora / Sunset / Ocean / 自定义壁纸），支持 Mica / Acrylic / Solid 背景材质与窗口透明度调节。
- **原生体验细节**：12px 抗锯齿圆角、Per-Monitor V2 高 DPI 适配、可自定义全局热键（底栏实时同步显示）、系统托盘与全屏应用自动免打扰。

### 📱 局域网快传与隐私
- **扫码双向快传**：纯算法生成二维码，手机免安装网页扫码互传文本与图片，网页端纯 DOM 渲染防 XSS。
- **端到端加密同步**：跨电脑局域网同步采用带盐 `PBKDF2-HMAC-SHA256` + `AES-256-GCM` 加密与时间窗/Nonce 防重放校验；尊重系统剪贴板隐私标记，核心剪贴板功能 100% 本地离线、零遥测，默认每日检查 GitHub 更新（可在设置中关闭）。

---

## 🏗️ 架构设计

采用 4-Crate Rust 工作区架构，单文件原生编译，各层职责清晰解耦：

| Crate | 职责 |
| :--- | :--- |
| [`domain`](crates/domain) | 纯业务逻辑与数据模型：`database`（SQLite WAL）/ `settings` / `sensitive` / `lan_crypto` / `lan_sync` / `qrcode` / `macros` / `profile_backup` / `card_meta` / `theme` / `i18n` |
| [`win`](crates/win) | 系统互操作封装：`clipboard` / `ole_dnd` / `ocr` / `media` / `sys_ctrl` / `window_fx` / `hotkey` / `tray` / `paste` / `sound` / `memory` / `app_icon` / `dialogs` / RAII `com` 守卫 |
| [`ui`](crates/ui) | Direct2D 1.1 / DirectWrite 原生界面：渲染契约 `contracts`、共享图形资源 `gfx`、视图渲染 `views` 与窗口宿主调度 `host` |
| [`app`](crates/app) | 进程入口：Per-Monitor V2 DPI 感知、单实例唤醒、COM/OLE 守卫、崩溃日志与图标清单资源嵌入 |

---

## 🛠️ 技术栈

- **语言与构建**：[Rust](https://www.rust-lang.org/)（Edition 2021，4-Crate Cargo Workspace，Release 启用 `opt-level = "z"`、`lto = "thin"`、`strip = true`）
- **图形与界面**：Win32 API + Direct2D 1.1 + DirectWrite + WIC（零外部 GUI 框架与运行时依赖）
- **系统集成**（`windows` 0.58）：`AddClipboardFormatListener` / `RegisterHotKey` / `IDataObject` + `DoDragDrop` / `DwmSetWindowAttribute` / `Windows.Media.Ocr` / `Windows.Media.Control` / WASAPI
- **数据与安全**：`rusqlite (bundled)`（SQLite WAL）、`aes-gcm` + `pbkdf2` + `hmac` + `subtle`

---

## 🚀 编译运行

确保已安装 [Rust 工具链](https://rustup.rs/)（支持 `x86_64-pc-windows-msvc` 或 `x86_64-pc-windows-gnu`）：

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build -p app --release
```

编译产物为单文件可执行程序：`target/release/ClipVertex.exe`。

---

## 📁 数据目录

ClipVertex 默认采用便携式 `data/` 子目录存储（位于 `ClipVertex.exe` 同级目录下，也可在设置中自定义迁移）：

```text
ClipVertex/
├── ClipVertex.exe       # 主程序
└── data/
    ├── settings.json    # 用户设置与快捷动作配置
    ├── clipboard.db     # SQLite 历史索引与元数据
    ├── clipboard.db-wal # SQLite 预写日志
    ├── clipboard.db-shm # SQLite 共享内存索引
    ├── crash.log        # 异常崩溃日志
    ├── images/          # 剪贴板截图与图片存储
    └── app-icons/       # 缓存的来源应用图标
```

---

## 🙏 致谢

- 感谢原项目 [**CopyBox**](https://github.com/1Than499/CopyBox) 提供的界面设计灵感与产品功能原型。

---

## 📄 开源协议

本项目基于 [MIT License](LICENSE) 开源。
