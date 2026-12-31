<div align="center">

# ClipVertex 📦

**纯 Rust 原生实现的 Windows 10 / 11 双形态隐私剪贴板管理器（核心功能 100% 本地离线）。**  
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
- **全类型秒级捕获与富文本支持**：支持纯文本、`CF_HTML` / `RTF` 富文本（落库按需加载与完整格式写回，可按应用规则自动降级纯文本）、PNG 直读截图（剪贴板锁内极速拷贝）与文件列表（`DROPFILES`），基于 `SHA-256` 去重；支持历史条数、保留天数与总存储空间上限自动清理（保护置顶、收藏与标签条目并回收孤立图片），以及单条文本/图片采集体积阈值配置。
- **高性能全文检索与排序**：内置 SQLite `FTS5` `trigram` 全文索引与增量同步触发器，结合 Windows 原生离线 OCR（`Windows.Media.Ocr`）实现以文搜图；搜索框支持 `@应用`、`@今天` / `@7d` / `date:7天`、`#标签` 与 `/正则/` 快捷语法，并支持按「最近更新」「创建时间」「使用频率」三种方式排序。
- **富卡片预览、拖拽与右键动作**：代码片段语法高亮、Hex（3/4/6/8 位）/ `rgb()` / `hsl()` 色值色块预览、URL / 邮箱 / 本地路径智能识别与文件名中间截断；支持卡片原生 OLE 拖拽输出，右键菜单支持复制为一行、纯文本粘贴、打开链接、安全校验的「在资源管理器中定位」与「发送邮件（`mailto:`）」、JSON 一键格式化、图片即时 OCR、图片另存为 PNG 及截图钉在屏幕置顶便签；自动提取并缓存来源应用 `.exe` 图标（`app-icons/`）与文件扩展名原生图标（`file-icons/`）；支持置顶、心形收藏、自定义标签、`Ctrl+M` 单条备注编辑、删除后 5 秒 `Ctrl+Z` 撤销与顺序连续粘贴队列。
- **键盘效率与灵活交互**：支持 `Space` 预览与方向键联动切换、`Ctrl+K` 快捷键速查浮层；提供卡片密度 3 档（紧凑 / 标准 / 舒适）、卡片点击行为 5 档（禁用 / 单击粘贴 / 双击粘贴 / 单击复制 / 双击复制）、复制后自动隐藏及打开面板重置筛选/回顶选项；支持软件内 `Ctrl` / `Shift` 多选、跨应用 `Ctrl+Alt+C` 连选与高 DPI 悬停预览浮窗。

### 📝 随手记、宏模板与音效
- **随手记便签**：主工具栏一键展开/折叠轻量便签区，支持即时记录、一键复制与清空，内容自动持久化保存。
- **动态宏与交互式填空模板**：粘贴含宏占位符的文本时自动展开 `{{date}}` / `{{time}}` / `{{datetime}}` / `{{year}}` / `{{weekday}}` / `{{guid}}` / `{{uuid}}` / `{{clipboard}}`，遇到 `{{input:字段名}}` 或 `{{input:字段名=默认值}}` 时弹出原生高 DPI 填空对话框。
- **多音色音效反馈**：内置 `Tap` / `Drop` / `Chime` 三套合成音色、复制/粘贴独立开关与 80ms 并发防抖，并支持校验导入自定义 `.wav` 音效（上限 2 MiB，缓存至 `sounds/`）。

### 🛡️ 隐私保护与全量加密备份
- **敏感信息三档策略**：覆盖 API Key / Token / JWT、引号密码、私钥块、身份证、银行卡与手机号的自动识别与快速预筛，提供「脱敏遮罩（Mask）」「跳过入库（Skip）」「明文显示（Show）」三档策略及单条临时明文查看。
- **按应用规则矩阵与本地安全**：支持按进程名精细配置禁止采集、禁止唤醒、纯文本采集、纯文本粘贴与跳过敏感检测 5 项独立规则（自动规范化应用显示名）；结合系统剪贴板隐私标记与 `GetClipboardOwner()` 双重校验，启用 SQLite `secure_delete` 与退出时 `VACUUM` 擦除残留明文，局域网 PIN 经 Windows DPAPI 加密落盘。
- **`.cvbak`（`CVBAK2`）全量加密备份**：基于安全 tar 归档打包数据库、设置与 `images/`、`app-icons/`、`file-icons/`、`sounds/` 全部资源；支持可选口令加密（`PBKDF2-HMAC-SHA256` 210,000 轮 + `AES-256-GCM` + 头部 AAD 认证防篡改），导入前支持免解密预览摘要，提供「合并导入」与「暂存覆盖恢复」（重启时在单实例锁内原子切换并保留异常隔离回滚）。
- **脱敏诊断报告**：设置页支持一键复制脱敏诊断报告，自动剔除密钥、剪贴板正文及包含用户名的绝对路径，便于安全反馈问题。

### 🪟 双形态窗口、热键与更新
- **侧边栏 / 居中浮窗与独立设置窗**：侧边栏支持左/右贴边或跟随光标自动定位、高度百分比（45%–100%）与垂直对齐调节；居中浮窗支持屏幕自适应尺寸、鼠标拖拽调整大小、位置记忆与 1–4 列自适应网格；顶栏提供一键切换深浅主题与一键钉住置顶，底栏实时展示记录数、内存占用（点击可立即整理内存）与当前全局热键；设置拆分至独立左右双栏窗口，支持隐藏系统托盘与任务栏图标及便携版开机自启路径自动修复。
- **热键、外观与双语**：提供预设全局热键（`Alt+V` / `Ctrl+Shift+V` / `Alt+Q`）与免注册表双轨接管系统 `Win + V`；内置 6 套主题（Dark / Light / Aurora / Sunset / Ocean / 自定义壁纸），支持默认 / Mica / Acrylic 背景材质、窗口透明度调节、中英文双语切换、12px 抗锯齿圆角、Per-Monitor V2 高 DPI 与全屏应用自动免打扰。
- **原生在线更新**：基于 Windows 原生 WinHTTP 实现（自动继承系统代理），支持 `Range` 断点续传、断线重连、`SHA256SUMS.txt` 强制校验及安装版/便携版自更新；默认每日检查 GitHub 更新（可在设置中关闭）。

### 📱 局域网快传与端到端同步
- **扫码双向快传**：纯算法生成二维码，手机免安装网页扫码互传文本与图片，网页端纯 DOM 渲染防 XSS；支持在物理局域网网卡与 Tailscale / ZeroTier 虚拟组网间一键切换，支持 `ETag` 增量同步与图片懒加载。
- **端到端加密同步（CBV5）**：跨电脑局域网同步采用带盐 `PBKDF2-HMAC-SHA256` + `AES-256-GCM` 加密与时间窗/Nonce 防重放校验；核心剪贴板功能 100% 本地离线、零遥测。

---

## 🏗️ 架构设计

采用 4-Crate Rust 工作区架构，单文件原生编译，各层职责清晰解耦：

| Crate | 职责 |
| :--- | :--- |
| [`domain`](crates/domain) | 纯业务逻辑与数据模型：`database`（SQLite WAL + FTS5）/ `settings` / `app_policy` / `sensitive` / `cvbak` / `profile_backup` / `diagnostics` / `lan_crypto` / `lan_sync` / `qrcode` / `macros` / `card_meta` / `theme` / `i18n` |
| [`win`](crates/win) | 系统互操作封装：`clipboard` / `ole_dnd` / `ocr` / `sys_ctrl` / `window_fx` / `hotkey` / `tray` / `paste` / `sound` / `memory` / `app_icon` / `dialogs` / `dpapi` / `updater` / RAII `com` 守卫 |
| [`ui`](crates/ui) | Direct2D 1.1 / DirectWrite 原生界面：渲染契约 `contracts`、共享图形资源 `gfx`、视图渲染 `views` 与窗口宿主调度 `host`（主面板 / 独立设置窗 / 悬浮预览 / 置顶便签 / 模板输入弹窗） |
| [`app`](crates/app) | 进程入口：Per-Monitor V2 DPI 感知、单实例唤醒、启动前锁内应用暂存全量备份恢复、COM/OLE 守卫、崩溃日志轮转与图标清单资源嵌入 |

---

## 🛠️ 技术栈

- **语言与构建**：[Rust](https://www.rust-lang.org/)（Edition 2021，4-Crate Cargo Workspace，Release 启用 `opt-level = "z"`、`lto = "thin"`、`strip = true`）
- **图形与界面**：Win32 API + Direct2D 1.1 + DirectWrite + WIC（零外部 GUI 框架与运行时依赖）
- **系统集成**（`windows` 0.58）：`AddClipboardFormatListener` / `RegisterHotKey` / `IDataObject` + `DoDragDrop` / `DwmSetWindowAttribute` / `Windows.Media.Ocr` / `WinHTTP` / `DPAPI` / `PlaySoundW`
- **数据与安全**：`rusqlite (bundled)`（SQLite WAL + `FTS5` + `secure_delete`）、`aes-gcm` + `pbkdf2` + `hmac` + `subtle`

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

ClipVertex 默认采用便携式 `data/` 子目录存储（位于 `ClipVertex.exe` 同级目录下；当主程序目录不可写时自动回退至 `%LOCALAPPDATA%\ClipVertex\Data`，也可在设置中自定义迁移）：

```text
ClipVertex/
├── ClipVertex.exe       # 主程序
└── data/
    ├── settings.json    # 用户设置与偏好配置
    ├── clipboard.db     # SQLite 历史索引、FTS5 全文索引与元数据
    ├── clipboard.db-wal # SQLite 预写日志
    ├── clipboard.db-shm # SQLite 共享内存索引
    ├── crash.log        # 异常崩溃日志（自动轮转）
    ├── images/          # 剪贴板截图与图片存储
    ├── app-icons/       # 缓存的来源应用图标
    ├── file-icons/      # 缓存的文件扩展名原生图标
    └── sounds/          # 用户导入的自定义 WAV 音效
```

---

## 🙏 致谢

- 感谢原项目 [**CopyBox**](https://github.com/1Than499/CopyBox) 提供的界面设计灵感与产品功能原型。

---

## 📄 开源协议

本项目基于 [MIT License](LICENSE) 开源。
