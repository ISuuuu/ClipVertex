//! Per-application policy normalization and lock-safe in-memory cache.
//!
//! Hot paths (clipboard capture, hotkey wake, paste) query [`AppPolicyCache`]
//! directly without touching SQLite.

use std::collections::HashMap;
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use crate::models::{AppPolicyFlags, AppPolicyRule};

/// Normalizes a process name or executable path for policy matching:
/// trims whitespace, strips directory prefixes (`\` or `/`), lowercases, and
/// removes a trailing `.exe` suffix.
pub fn normalize_process_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let file_name = trimmed.rsplit(['\\', '/']).next().unwrap_or(trimmed);
    let lower = file_name.trim().to_lowercase();
    lower.strip_suffix(".exe").unwrap_or(&lower).to_string()
}

/// Resolves a clean human-readable application name from a process name and a
/// potentially noisy window title (`ClipboardItems.SourceApp`).
///
/// Historical records store `GetWindowTextW` (e.g.
/// `"100.64.2.1和另外8个页面 - 个人 - Microsoft Edge"`). This helper maps well-known
/// processes directly, otherwise extracts the trailing app segment from a
/// title or falls back to the normalized process name.
pub fn friendly_app_name(process_name: &str, raw_source_app: &str) -> String {
    let key = normalize_process_name(process_name);
    let trimmed = raw_source_app.trim();
    let has_title_sep =
        trimmed.contains(" - ") || trimmed.contains(" — ") || trimmed.contains(" – ");
    if !trimmed.is_empty() && !has_title_sep && !is_noisy_window_title(trimmed) {
        let lower = trimmed.to_ascii_lowercase();
        let is_raw_proc = !key.is_empty() && (lower == key || lower == format!("{key}.exe"));
        if !is_raw_proc {
            return trimmed.to_string();
        }
    }
    if let Some(known) = known_app_display_name(&key) {
        return known.to_string();
    }
    if trimmed.is_empty() {
        return key;
    }
    // Windows window titles commonly follow `<document/tab> - <app>`.
    let candidate = [" - ", " — ", " – "]
        .iter()
        .filter_map(|sep| trimmed.rfind(sep).map(|idx| idx + sep.len()))
        .max()
        .map(|start| trimmed[start..].trim())
        .filter(|seg| !seg.is_empty())
        .unwrap_or(trimmed);
    if is_noisy_window_title(candidate) {
        if !key.is_empty() {
            key
        } else {
            trimmed.to_string()
        }
    } else {
        candidate.to_string()
    }
}

fn is_noisy_window_title(s: &str) -> bool {
    if s.is_empty() || s.chars().count() > 36 {
        return true;
    }
    let lower = s.to_ascii_lowercase();
    if lower.contains("://")
        || s.contains("和另外")
        || (lower.contains("more page") && lower.contains(" and "))
    {
        return true;
    }
    // Reject bare IP/port strings such as `100.64.2.1` or `127.0.0.1:8080`.
    s.bytes()
        .all(|b| b.is_ascii_digit() || b == b'.' || b == b':')
}

fn known_app_display_name(normalized_proc: &str) -> Option<&'static str> {
    match normalized_proc {
        "msedge" => Some("Microsoft Edge"),
        "chrome" => Some("Google Chrome"),
        "firefox" => Some("Firefox"),
        "brave" => Some("Brave"),
        "opera" => Some("Opera"),
        "vivaldi" => Some("Vivaldi"),
        "arc" => Some("Arc"),
        "code" => Some("Visual Studio Code"),
        "cursor" => Some("Cursor"),
        "devenv" => Some("Visual Studio"),
        "zed" => Some("Zed"),
        "sublime_text" => Some("Sublime Text"),
        "idea64" => Some("IntelliJ IDEA"),
        "pycharm64" => Some("PyCharm"),
        "webstorm64" => Some("WebStorm"),
        "goland64" => Some("GoLand"),
        "rustrover64" => Some("RustRover"),
        "rider64" => Some("Rider"),
        "clion64" => Some("CLion"),
        "notepad" => Some("Notepad"),
        "notepad++" => Some("Notepad++"),
        "explorer" => Some("File Explorer"),
        "windowsterminal" => Some("Windows Terminal"),
        "powershell" | "pwsh" => Some("PowerShell"),
        "cmd" => Some("Command Prompt"),
        "mintty" | "git-bash" => Some("Git Bash"),
        "winword" => Some("Microsoft Word"),
        "excel" => Some("Microsoft Excel"),
        "powerpnt" => Some("Microsoft PowerPoint"),
        "onenote" => Some("OneNote"),
        "outlook" => Some("Outlook"),
        "wps" => Some("WPS Office"),
        "et" => Some("WPS Spreadsheets"),
        "wpp" => Some("WPS Presentation"),
        "wechat" | "weixin" | "wechatappex" => Some("WeChat"),
        "qq" => Some("QQ"),
        "tim" => Some("TIM"),
        "dingtalk" => Some("DingTalk"),
        "feishu" | "lark" => Some("Feishu"),
        "telegram" => Some("Telegram"),
        "discord" => Some("Discord"),
        "slack" => Some("Slack"),
        "thunderbird" => Some("Thunderbird"),
        "keepass" => Some("KeePass"),
        "keepassxc" => Some("KeePassXC"),
        "1password" => Some("1Password"),
        "bitwarden" => Some("Bitwarden"),
        "mstsc" => Some("Remote Desktop"),
        "obsidian" => Some("Obsidian"),
        "notion" => Some("Notion"),
        "typora" => Some("Typora"),
        "postman" => Some("Postman"),
        "apifox" => Some("Apifox"),
        "navicat" => Some("Navicat"),
        "dbeaver" => Some("DBeaver"),
        "mobaxterm" => Some("MobaXterm"),
        "xshell" => Some("Xshell"),
        "finalshell" => Some("FinalShell"),
        "putty" => Some("PuTTY"),
        "snippingtool" | "screenclippinghost" => Some("Snipping Tool"),
        "snipaste" => Some("Snipaste"),
        "pixpin" => Some("PixPin"),
        "acrobat" | "acrord32" => Some("Adobe Acrobat"),
        "sumatrapdf" => Some("SumatraPDF"),
        "calc" | "calculatorapp" => Some("Calculator"),
        "spotify" => Some("Spotify"),
        "cloudmusic" => Some("NetEase Cloud Music"),
        "qqmusic" => Some("QQ Music"),
        "vlc" => Some("VLC"),
        _ => None,
    }
}

/// Thread-safe, poison-tolerant in-memory cache of per-application policies.
#[derive(Debug, Default)]
pub struct AppPolicyCache {
    rules: RwLock<HashMap<String, AppPolicyFlags>>,
}

impl AppPolicyCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_rules(rules: &[AppPolicyRule]) -> Self {
        Self {
            rules: RwLock::new(build_rule_map(rules)),
        }
    }

    fn read_lock(&self) -> RwLockReadGuard<'_, HashMap<String, AppPolicyFlags>> {
        match self.rules.read() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn write_lock(&self) -> RwLockWriteGuard<'_, HashMap<String, AppPolicyFlags>> {
        match self.rules.write() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    pub fn replace_all(&self, rules: &[AppPolicyRule]) {
        let next = build_rule_map(rules);
        let mut guard = self.write_lock();
        *guard = next;
    }

    pub fn flags_for(&self, process_name: &str) -> AppPolicyFlags {
        let key = normalize_process_name(process_name);
        if key.is_empty() {
            return AppPolicyFlags::NONE;
        }
        self.read_lock()
            .get(&key)
            .copied()
            .unwrap_or(AppPolicyFlags::NONE)
    }

    pub fn blocks_capture(&self, process_name: &str) -> bool {
        self.flags_for(process_name)
            .effective_flags()
            .contains(AppPolicyFlags::BLOCK_CAPTURE)
    }

    pub fn blocks_wake(&self, process_name: &str) -> bool {
        self.flags_for(process_name)
            .effective_flags()
            .contains(AppPolicyFlags::BLOCK_WAKE)
    }

    pub fn copy_plain(&self, process_name: &str) -> bool {
        self.flags_for(process_name)
            .effective_flags()
            .contains(AppPolicyFlags::COPY_PLAIN)
    }

    pub fn paste_plain(&self, process_name: &str) -> bool {
        self.flags_for(process_name)
            .effective_flags()
            .contains(AppPolicyFlags::PASTE_PLAIN)
    }

    pub fn skip_sensitive(&self, process_name: &str) -> bool {
        self.flags_for(process_name)
            .effective_flags()
            .contains(AppPolicyFlags::SKIP_SENSITIVE)
    }
}

fn build_rule_map(rules: &[AppPolicyRule]) -> HashMap<String, AppPolicyFlags> {
    let mut map = HashMap::with_capacity(rules.len());
    for rule in rules {
        let key = normalize_process_name(&rule.process_name);
        if key.is_empty() {
            continue;
        }
        let flags = AppPolicyFlags::from_bits_truncate(rule.flags.bits());
        if flags.is_empty() {
            map.remove(&key);
        } else {
            map.insert(key, flags);
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::thread;

    use crate::models::AppPolicyOrigin;

    use super::*;

    fn rule(process_name: &str, flags: AppPolicyFlags) -> AppPolicyRule {
        AppPolicyRule {
            process_name: process_name.to_string(),
            display_name: process_name.to_string(),
            flags,
            origin: AppPolicyOrigin::User,
            updated_at: String::new(),
        }
    }

    #[test]
    fn normalize_process_name_strips_paths_case_and_exe_suffix() {
        assert_eq!(normalize_process_name(""), "");
        assert_eq!(normalize_process_name("   "), "");
        assert_eq!(normalize_process_name(".exe"), "");
        assert_eq!(normalize_process_name("C:\\dir\\"), "");
        assert_eq!(normalize_process_name("  Code.EXE  "), "code");
        assert_eq!(
            normalize_process_name(r"C:\Program Files\Microsoft VS Code\Code.exe"),
            "code"
        );
        assert_eq!(
            normalize_process_name("/usr/bin/KeePassXC.Exe"),
            "keepassxc"
        );
        assert_eq!(normalize_process_name("1password"), "1password");
        assert_eq!(normalize_process_name("foo.bar.exe"), "foo.bar");
    }

    #[test]
    fn flags_bit_operations_and_effective_masking() {
        let flags = AppPolicyFlags::from_bits_truncate(0xFF);
        assert_eq!(
            flags.bits(),
            (AppPolicyFlags::BLOCK_CAPTURE
                | AppPolicyFlags::BLOCK_WAKE
                | AppPolicyFlags::COPY_PLAIN
                | AppPolicyFlags::PASTE_PLAIN
                | AppPolicyFlags::SKIP_SENSITIVE)
                .bits()
        );

        let mut f = AppPolicyFlags::NONE;
        assert!(f.is_empty());
        f.insert(AppPolicyFlags::COPY_PLAIN);
        f.set(AppPolicyFlags::SKIP_SENSITIVE, true);
        f.set(AppPolicyFlags::PASTE_PLAIN, false);
        assert!(f.contains(AppPolicyFlags::COPY_PLAIN | AppPolicyFlags::SKIP_SENSITIVE));
        assert!(!f.contains(AppPolicyFlags::PASTE_PLAIN));
        assert_eq!(f.disabled_rules(), AppPolicyFlags::NONE);
        assert_eq!(f.effective_flags(), f);

        f.toggle(AppPolicyFlags::BLOCK_CAPTURE);
        f.insert(AppPolicyFlags::BLOCK_WAKE | AppPolicyFlags::PASTE_PLAIN);
        assert_eq!(
            f.disabled_rules(),
            AppPolicyFlags::COPY_PLAIN | AppPolicyFlags::SKIP_SENSITIVE
        );
        assert_eq!(
            f.effective_flags(),
            AppPolicyFlags::BLOCK_CAPTURE
                | AppPolicyFlags::BLOCK_WAKE
                | AppPolicyFlags::PASTE_PLAIN
        );

        f.remove(AppPolicyFlags::BLOCK_CAPTURE);
        assert_eq!(f.disabled_rules(), AppPolicyFlags::NONE);
        assert!(f
            .effective_flags()
            .contains(AppPolicyFlags::COPY_PLAIN | AppPolicyFlags::SKIP_SENSITIVE));
        assert!(flags.contains(AppPolicyFlags::BLOCK_CAPTURE));
    }

    #[test]
    fn cache_queries_apply_effective_flags_and_origin_helpers() {
        assert_eq!(AppPolicyOrigin::System.as_str(), "system");
        assert_eq!(AppPolicyOrigin::User.as_str(), "user");
        assert_eq!(
            AppPolicyOrigin::from_str_lossy(" SYSTEM "),
            AppPolicyOrigin::System
        );
        assert_eq!(
            AppPolicyOrigin::from_str_lossy("unknown"),
            AppPolicyOrigin::User
        );

        let cache = AppPolicyCache::from_rules(&[
            rule(
                r"C:\Apps\KeePass.exe",
                AppPolicyFlags::BLOCK_CAPTURE
                    | AppPolicyFlags::BLOCK_WAKE
                    | AppPolicyFlags::COPY_PLAIN
                    | AppPolicyFlags::PASTE_PLAIN
                    | AppPolicyFlags::SKIP_SENSITIVE,
            ),
            rule(
                "Code.EXE",
                AppPolicyFlags::COPY_PLAIN | AppPolicyFlags::SKIP_SENSITIVE,
            ),
            rule("   ", AppPolicyFlags::BLOCK_CAPTURE),
        ]);

        assert!(cache.blocks_capture("keepass"));
        assert!(cache.blocks_wake("KEEPASS.exe"));
        assert!(cache.paste_plain("keepass.exe"));
        assert!(
            !cache.copy_plain("keepass"),
            "BLOCK_CAPTURE must mask COPY_PLAIN"
        );
        assert!(
            !cache.skip_sensitive("keepass"),
            "BLOCK_CAPTURE must mask SKIP_SENSITIVE"
        );
        assert!(cache
            .flags_for("keepass")
            .contains(AppPolicyFlags::COPY_PLAIN));

        assert!(!cache.blocks_capture("code"));
        assert!(cache.copy_plain("code.exe"));
        assert!(cache.skip_sensitive(r"C:\VS Code\Code.exe"));
        assert!(!cache.paste_plain("code"));
        assert_eq!(cache.flags_for(""), AppPolicyFlags::NONE);
        assert_eq!(cache.flags_for("notepad"), AppPolicyFlags::NONE);
    }

    #[test]
    fn cache_replace_all_is_thread_safe() {
        let cache = Arc::new(AppPolicyCache::new());
        let writer_cache = Arc::clone(&cache);
        let writer = thread::spawn(move || {
            for i in 0..100 {
                let rules = if i % 2 == 0 {
                    vec![rule("app.exe", AppPolicyFlags::BLOCK_CAPTURE)]
                } else {
                    vec![rule("app.exe", AppPolicyFlags::PASTE_PLAIN)]
                };
                writer_cache.replace_all(&rules);
            }
        });

        let reader_cache = Arc::clone(&cache);
        let reader = thread::spawn(move || {
            for _ in 0..200 {
                let flags = reader_cache.flags_for("APP.EXE");
                assert!(
                    flags == AppPolicyFlags::NONE
                        || flags == AppPolicyFlags::BLOCK_CAPTURE
                        || flags == AppPolicyFlags::PASTE_PLAIN
                );
            }
        });

        writer.join().expect("writer join");
        reader.join().expect("reader join");

        cache.replace_all(&[rule("app.exe", AppPolicyFlags::NONE)]);
        assert_eq!(cache.flags_for("app"), AppPolicyFlags::NONE);
    }

    #[test]
    fn cache_recovers_from_poisoned_rwlock() {
        let cache = AppPolicyCache::from_rules(&[rule("vault.exe", AppPolicyFlags::BLOCK_CAPTURE)]);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = cache.write_lock();
            panic!("intentional poison");
        }));

        assert!(cache.blocks_capture("vault"));
        cache.replace_all(&[rule("vault.exe", AppPolicyFlags::BLOCK_WAKE)]);
        assert!(!cache.blocks_capture("vault"));
        assert!(cache.blocks_wake("vault"));
    }

    #[test]
    fn friendly_app_name_cleans_window_titles_and_maps_known_apps() {
        assert_eq!(
            friendly_app_name("msedge.exe", "100.64.2.1和另外8个页面-个人-microsoft edge"),
            "Microsoft Edge"
        );
        assert_eq!(
            friendly_app_name(r"C:\Program Files\VS Code\Code.exe", "main.rs - ClipVertex"),
            "Visual Studio Code"
        );
        assert_eq!(friendly_app_name("wechat.exe", "微信"), "微信");
        assert_eq!(friendly_app_name("notepad.exe", "记事本"), "记事本");
        assert_eq!(friendly_app_name("notepad.exe", "notepad.exe"), "Notepad");
        assert_eq!(friendly_app_name("notepad.exe", ""), "Notepad");
        assert_eq!(
            friendly_app_name("myeditor.exe", "notes.md - MyEditor"),
            "MyEditor"
        );
        assert_eq!(friendly_app_name("mytool.exe", "My Tool"), "My Tool");
        assert_eq!(friendly_app_name("weirdapp.exe", "100.64.2.1"), "weirdapp");
        assert_eq!(
            friendly_app_name("browserx.exe", "https://example.com/login"),
            "browserx"
        );
    }
}
