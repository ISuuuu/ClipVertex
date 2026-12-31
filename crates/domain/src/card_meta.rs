use std::sync::OnceLock;

use regex::Regex;

use crate::theme::Rgba;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardSmartMeta {
    pub color_swatch: Option<Rgba>,
    pub extracted_url: Option<String>,
    pub extracted_email: Option<String>,
    pub extracted_local_path: Option<String>,
    pub is_json: bool,
}

fn re_hex_color() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^#([0-9A-Fa-f]{3}|[0-9A-Fa-f]{4}|[0-9A-Fa-f]{6}|[0-9A-Fa-f]{8})$")
            .expect("hex regex")
    })
}

fn re_rgb_color() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^rgba?\(\s*(\d{1,3})\s*,\s*(\d{1,3})\s*,\s*(\d{1,3})(?:\s*,\s*([01]?(?:\.\d+)?))?\s*\)$")
            .expect("rgb regex")
    })
}

fn re_hsl_color() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)^hsla?\(\s*(-?\d+(?:\.\d+)?)\s*,\s*(\d+(?:\.\d+)?)%\s*,\s*(\d+(?:\.\d+)?)%(?:\s*,\s*([01]?(?:\.\d+)?))?\s*\)$",
        )
        .expect("hsl regex")
    })
}

fn re_email() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^[A-Za-z0-9_%+-]+(?:\.[A-Za-z0-9_%+-]+)*@(?:[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?\.)+[A-Za-z]{2,63}$",
        )
        .expect("email regex")
    })
}

fn re_trailing_spaces() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[ \t]+\n").expect("trailing spaces regex"))
}

fn re_multi_newlines() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\n{3,}").expect("multi newlines regex"))
}

fn hsl_to_rgb(h_deg: f64, s_pct: f64, l_pct: f64) -> (u8, u8, u8) {
    let h = ((h_deg % 360.0) + 360.0) % 360.0;
    let s = s_pct / 100.0;
    let l = l_pct / 100.0;
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = l - c / 2.0;
    let (r1, g1, b1) = if h < 60.0 {
        (c, x, 0.0)
    } else if h < 120.0 {
        (x, c, 0.0)
    } else if h < 180.0 {
        (0.0, c, x)
    } else if h < 240.0 {
        (0.0, x, c)
    } else if h < 300.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    let to_u8 = |v: f64| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    (to_u8(r1), to_u8(g1), to_u8(b1))
}

pub fn parse_color_swatch(raw: &str) -> Option<Rgba> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return None;
    }

    if let Some(caps) = re_hex_color().captures(trimmed) {
        let hex_part = &caps[1];
        return match hex_part.len() {
            3 => {
                let r = u8::from_str_radix(&hex_part[0..1], 16).ok()? * 17;
                let g = u8::from_str_radix(&hex_part[1..2], 16).ok()? * 17;
                let b = u8::from_str_radix(&hex_part[2..3], 16).ok()? * 17;
                Some(Rgba::new(r, g, b, 255))
            }
            4 => {
                // CSS Color Level 4 (#RGBA). Note: 8-digit hex below follows
                // WPF ColorConverter (#AARRGGBB) instead of CSS #RRGGBBAA.
                let r = u8::from_str_radix(&hex_part[0..1], 16).ok()? * 17;
                let g = u8::from_str_radix(&hex_part[1..2], 16).ok()? * 17;
                let b = u8::from_str_radix(&hex_part[2..3], 16).ok()? * 17;
                let a = u8::from_str_radix(&hex_part[3..4], 16).ok()? * 17;
                Some(Rgba::new(r, g, b, a))
            }
            6 => {
                let r = u8::from_str_radix(&hex_part[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex_part[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex_part[4..6], 16).ok()?;
                Some(Rgba::new(r, g, b, 255))
            }
            8 => {
                // Match WPF ColorConverter (#AARRGGBB), distinct from 4-digit CSS #RGBA.
                let a = u8::from_str_radix(&hex_part[0..2], 16).ok()?;
                let r = u8::from_str_radix(&hex_part[2..4], 16).ok()?;
                let g = u8::from_str_radix(&hex_part[4..6], 16).ok()?;
                let b = u8::from_str_radix(&hex_part[6..8], 16).ok()?;
                Some(Rgba::new(r, g, b, a))
            }
            _ => None,
        };
    }

    if let Some(caps) = re_rgb_color().captures(trimmed) {
        let r: u16 = caps[1].parse().ok()?;
        let g: u16 = caps[2].parse().ok()?;
        let b: u16 = caps[3].parse().ok()?;
        if r <= 255 && g <= 255 && b <= 255 {
            let a = if let Some(am) = caps.get(4) {
                let alpha: f64 = am.as_str().parse().ok()?;
                (alpha * 255.0).round().clamp(0.0, 255.0) as u8
            } else {
                255
            };
            return Some(Rgba::new(r as u8, g as u8, b as u8, a));
        }
    }

    if let Some(caps) = re_hsl_color().captures(trimmed) {
        let h: f64 = caps[1].parse().ok()?;
        let s: f64 = caps[2].parse().ok()?;
        let l: f64 = caps[3].parse().ok()?;
        if h.is_finite() && (0.0..=100.0).contains(&s) && (0.0..=100.0).contains(&l) {
            let a = if let Some(am) = caps.get(4) {
                let alpha: f64 = am.as_str().parse().ok()?;
                if !alpha.is_finite() || !(0.0..=1.0).contains(&alpha) {
                    return None;
                }
                (alpha * 255.0).round().clamp(0.0, 255.0) as u8
            } else {
                255
            };
            let (r, g, b) = hsl_to_rgb(h, s, l);
            return Some(Rgba::new(r, g, b, a));
        }
    }

    None
}

pub fn extract_single_line_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 1024
        || trimmed.contains('\n')
        || trimmed.contains('\r')
        || trimmed.contains(' ')
    {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if (lower.starts_with("http://") || lower.starts_with("https://"))
        && trimmed.len() > 10
        && trimmed.contains('.')
    {
        Some(trimmed.to_string())
    } else {
        None
    }
}

pub fn is_valid_json_container(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.len() > 200_000 {
        return false;
    }
    let looks_json = (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'));
    looks_json && serde_json::from_str::<serde_json::Value>(trimmed).is_ok()
}

pub fn try_format_json(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let val: serde_json::Value = serde_json::from_str(trimmed).ok()?;
    serde_json::to_string_pretty(&val).ok()
}

pub fn extract_email(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 254 || trimmed.contains(['\n', '\r', ' ', '\t']) {
        return None;
    }
    let (local, domain) = trimmed.split_once('@')?;
    if local.is_empty() || local.len() > 64 || domain.is_empty() || domain.len() > 253 {
        return None;
    }
    if re_email().is_match(trimmed) {
        Some(trimmed.to_string())
    } else {
        None
    }
}

/// Pure in-memory check for a single-line Windows drive-letter local path.
///
/// Strips paired outer quotes (`"` or `'`), rejects UNC network paths (`\\...`
/// or `//...`) to avoid blocking shell lookups, and intentionally never calls
/// `Path::exists()`.
pub fn extract_candidate_local_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 1024 || trimmed.contains(['\n', '\r', '\0']) {
        return None;
    }
    let unquoted = if (trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2)
        || (trimmed.starts_with('\'') && trimmed.ends_with('\'') && trimmed.len() >= 2)
    {
        trimmed[1..trimmed.len() - 1].trim()
    } else {
        trimmed
    };
    if unquoted.is_empty() || unquoted.starts_with(r"\\") || unquoted.starts_with("//") {
        return None;
    }
    let bytes = unquoted.as_bytes();
    if bytes.len() < 3
        || !bytes[0].is_ascii_alphabetic()
        || bytes[1] != b':'
        || (bytes[2] != b'\\' && bytes[2] != b'/')
    {
        return None;
    }
    if unquoted[3..]
        .chars()
        .any(|c| matches!(c, '<' | '>' | '"' | '|' | '?' | '*') || c.is_control())
    {
        return None;
    }
    Some(unquoted.to_string())
}

/// Truncates a long filename in the middle while preserving its prefix, `...`,
/// and file extension. Safe for multi-byte UTF-8/CJK characters.
pub fn middle_truncate_filename(name: &str, max_chars: usize) -> String {
    const ELLIPSIS: &str = "...";
    const ELLIPSIS_LEN: usize = 3;

    let chars: Vec<char> = name.chars().collect();
    if chars.len() <= max_chars {
        return name.to_string();
    }
    if max_chars <= ELLIPSIS_LEN {
        return chars.into_iter().take(max_chars).collect();
    }

    let last_sep = chars.iter().rposition(|&c| c == '/' || c == '\\');
    let last_dot = chars.iter().rposition(|&c| c == '.');
    let ext_start = match last_dot {
        Some(dot) if dot > 0 && last_sep.is_none_or(|sep| dot > sep + 1) => Some(dot),
        _ => None,
    };

    if let Some(dot) = ext_start {
        let ext_len = chars.len() - dot;
        if ext_len + ELLIPSIS_LEN < max_chars {
            let head_len = max_chars - ELLIPSIS_LEN - ext_len;
            let mut out = String::with_capacity(name.len());
            out.extend(&chars[..head_len]);
            out.push_str(ELLIPSIS);
            out.extend(&chars[dot..]);
            return out;
        }
    }

    let budget = max_chars - ELLIPSIS_LEN;
    let tail_len = budget / 2;
    let head_len = budget - tail_len;
    let mut out = String::with_capacity(name.len());
    out.extend(&chars[..head_len]);
    out.push_str(ELLIPSIS);
    out.extend(&chars[chars.len() - tail_len..]);
    out
}

pub fn analyze_card_meta(content: &str, is_image: bool, is_file: bool) -> CardSmartMeta {
    if is_image || is_file || content.trim().is_empty() {
        return CardSmartMeta {
            color_swatch: None,
            extracted_url: None,
            extracted_email: None,
            extracted_local_path: None,
            is_json: false,
        };
    }
    CardSmartMeta {
        color_swatch: parse_color_swatch(content),
        extracted_url: extract_single_line_url(content),
        extracted_email: extract_email(content),
        extracted_local_path: extract_candidate_local_path(content),
        is_json: is_valid_json_container(content),
    }
}

pub fn normalize_plain_text(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let s = raw.replace("\r\n", "\n").replace('\r', "\n");
    let s = re_trailing_spaces().replace_all(&s, "\n");
    let s = re_multi_newlines().replace_all(&s, "\n\n");
    s.trim().to_string()
}

pub fn normalize_single_line_text(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let normalized = raw
        .replace("\r\n", "\n")
        .replace(['\r', '\u{2028}', '\u{2029}'], "\n");
    let raw_lines: Vec<&str> = normalized.split('\n').collect();
    let Some(last_non_empty_idx) = raw_lines.iter().rposition(|line| !line.trim().is_empty())
    else {
        return String::new();
    };

    let mut parts: Vec<&str> = Vec::with_capacity(raw_lines.len());
    for (idx, line) in raw_lines.into_iter().enumerate() {
        let mut segment = line.trim_end_matches([' ', '\t']);
        if idx < last_non_empty_idx {
            if let Some(without_cont) = segment.strip_suffix(['\\', '`', '^']) {
                if without_cont.ends_with([' ', '\t']) {
                    segment = without_cont;
                }
            }
        }
        let trimmed = segment.trim();
        if !trimmed.is_empty() {
            parts.push(trimmed);
        }
    }

    parts.join(" ")
}

pub fn detect_is_code(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    if (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'))
        || (trimmed.starts_with('<') && trimmed.ends_with('>'))
    {
        return true;
    }
    let lower = text.to_ascii_lowercase();
    const CODE_KEYWORDS: &[&str] = &[
        "function",
        "class ",
        "public ",
        "private ",
        "protected ",
        "return ",
        "const ",
        "let ",
        "var ",
        "import ",
        "export ",
        "from ",
        "def ",
        "if (",
        "for (",
        "while (",
        "select ",
        "insert into",
        "update ",
        "namespace ",
        "using system",
        "console.log",
        "printf",
        "std::",
        "fn ",
        "pub fn ",
        "impl ",
    ];
    CODE_KEYWORDS.iter().any(|kw| lower.contains(kw))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeTokenKind {
    Key,
    Colon,
    StringLit,
    Brace,
    NumberOrKeyword,
    Plain,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeToken {
    pub text: String,
    pub kind: CodeTokenKind,
}

fn re_code_token() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"(?P<Key>"[^"\r\n]+"\s*:)|(?P<String>"[^"\r\n]*")|(?P<Brace>[{}\[\],:])|(?P<Number>\b\d+(?:\.\d+)?\b)|(?P<Keyword>\b(?:true|false|null|const|let|var|function|return|if|else|import|export|pub|fn|struct|impl|use|match)\b)|(?P<Other>[^"{}\[\],:\d\s]+|\s+)"#,
        )
        .expect("code token regex")
    })
}

pub fn tokenize_code_preview(raw: &str) -> Vec<CodeToken> {
    tokenize_code_with_limit(raw, 420)
}

pub fn tokenize_code_with_limit(raw: &str, max_chars: usize) -> Vec<CodeToken> {
    if raw.is_empty() {
        return Vec::new();
    }
    let preview: String = if raw.chars().count() > max_chars {
        let mut s: String = raw.chars().take(max_chars).collect();
        s.push_str("...");
        s
    } else {
        raw.to_string()
    };

    let mut out = Vec::new();
    for caps in re_code_token().captures_iter(&preview) {
        if let Some(m) = caps.name("Key") {
            let v = m.as_str();
            if let Some(colon) = v.rfind(':') {
                if colon > 0 {
                    out.push(CodeToken {
                        text: v[..colon].to_string(),
                        kind: CodeTokenKind::Key,
                    });
                    out.push(CodeToken {
                        text: ":".to_string(),
                        kind: CodeTokenKind::Colon,
                    });
                    continue;
                }
            }
            out.push(CodeToken {
                text: v.to_string(),
                kind: CodeTokenKind::Key,
            });
        } else if let Some(m) = caps.name("String") {
            out.push(CodeToken {
                text: m.as_str().to_string(),
                kind: CodeTokenKind::StringLit,
            });
        } else if let Some(m) = caps.name("Brace") {
            out.push(CodeToken {
                text: m.as_str().to_string(),
                kind: CodeTokenKind::Brace,
            });
        } else if let Some(m) = caps.name("Number").or_else(|| caps.name("Keyword")) {
            out.push(CodeToken {
                text: m.as_str().to_string(),
                kind: CodeTokenKind::NumberOrKeyword,
            });
        } else if let Some(m) = caps.name("Other") {
            out.push(CodeToken {
                text: m.as_str().to_string(),
                kind: CodeTokenKind::Plain,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_color_swatch_supports_hex4_rgba_distinct_from_hex8_argb() {
        // 4-digit hex uses CSS #RGBA
        assert_eq!(
            parse_color_swatch("#F08C"),
            Some(Rgba::new(0xFF, 0x00, 0x88, 0xCC))
        );
        assert_eq!(
            parse_color_swatch("#0f08"),
            Some(Rgba::new(0x00, 0xFF, 0x00, 0x88))
        );
        // 8-digit hex keeps WPF #AARRGGBB convention
        assert_eq!(
            parse_color_swatch("#80FF00AA"),
            Some(Rgba::new(0xFF, 0x00, 0xAA, 0x80))
        );
        // Existing 3/6/rgb/rgba still work
        assert_eq!(
            parse_color_swatch("#0af"),
            Some(Rgba::new(0x00, 0xAA, 0xFF, 0xFF))
        );
        assert_eq!(
            parse_color_swatch("#112233"),
            Some(Rgba::new(0x11, 0x22, 0x33, 0xFF))
        );
        assert_eq!(
            parse_color_swatch("rgba(10, 20, 30, 0.5)"),
            Some(Rgba::new(10, 20, 30, 128))
        );
    }

    #[test]
    fn parse_color_swatch_supports_hsl_and_hsla() {
        assert_eq!(
            parse_color_swatch("hsl(0, 100%, 50%)"),
            Some(Rgba::new(255, 0, 0, 255))
        );
        assert_eq!(
            parse_color_swatch("hsl(120, 100%, 50%)"),
            Some(Rgba::new(0, 255, 0, 255))
        );
        assert_eq!(
            parse_color_swatch("hsl(240, 100%, 50%)"),
            Some(Rgba::new(0, 0, 255, 255))
        );
        // Negative and >360 hue normalization + decimals
        assert_eq!(
            parse_color_swatch("hsl(-120, 100%, 50%)"),
            Some(Rgba::new(0, 0, 255, 255))
        );
        assert_eq!(
            parse_color_swatch("hsl(480.0, 100%, 50%)"),
            Some(Rgba::new(0, 255, 0, 255))
        );
        assert_eq!(
            parse_color_swatch("hsla(180, 100%, 50%, 0.5)"),
            Some(Rgba::new(0, 255, 255, 128))
        );
        assert_eq!(
            parse_color_swatch("hsla(-330.5, 50.0%, 50.0%, 0.25)"),
            Some(Rgba::new(191, 126, 64, 64))
        );
        // Invalid ranges
        assert!(parse_color_swatch("hsl(0, 101%, 50%)").is_none());
        assert!(parse_color_swatch("hsl(0, 50%, 101%)").is_none());
        assert!(parse_color_swatch("hsla(0, 50%, 50%, 1.5)").is_none());
    }

    #[test]
    fn extract_email_validates_format_and_bounds() {
        assert_eq!(
            extract_email("  user.name+tag@sub.example.com  "),
            Some("user.name+tag@sub.example.com".to_string())
        );
        assert!(extract_email("").is_none());
        assert!(extract_email("not-an-email").is_none());
        assert!(extract_email("a@b").is_none());
        assert!(extract_email("a@b.c").is_none());
        assert!(extract_email("user name@example.com").is_none());
        assert!(extract_email("user@example.com\nline2").is_none());
        assert!(extract_email(".leading@example.com").is_none());
        assert!(extract_email("double..dot@example.com").is_none());
        assert!(extract_email("user@-bad.com").is_none());
        // Must align with win::sys_ctrl::validate_mailto_address.
        assert!(extract_email("o'brien@example.com").is_none());
        assert!(extract_email("a&b@example.com").is_none());
        assert!(extract_email("a?b@example.com").is_none());
        assert!(extract_email("a#b@example.com").is_none());
        let too_long_local = format!("{}@example.com", "a".repeat(65));
        assert!(extract_email(&too_long_local).is_none());
        let too_long_total = format!("{}@{}.com", "a".repeat(60), "b".repeat(200));
        assert!(extract_email(&too_long_total).is_none());
    }

    #[test]
    fn extract_candidate_local_path_handles_quotes_and_skips_unc() {
        assert_eq!(
            extract_candidate_local_path(r"C:\Users\demo\report.pdf"),
            Some(r"C:\Users\demo\report.pdf".to_string())
        );
        assert_eq!(
            extract_candidate_local_path(r"d:/workspace/app/main.rs"),
            Some(r"d:/workspace/app/main.rs".to_string())
        );
        assert_eq!(
            extract_candidate_local_path(r#"  "C:\Program Files\My App\app.exe"  "#),
            Some(r"C:\Program Files\My App\app.exe".to_string())
        );
        assert_eq!(
            extract_candidate_local_path(r"'E:\资料\测试 文件.docx'"),
            Some(r"E:\资料\测试 文件.docx".to_string())
        );
        // Non-existent virtual path is accepted (no Path::exists call)
        assert_eq!(
            extract_candidate_local_path(r"Z:\__does_not_exist__\file.txt"),
            Some(r"Z:\__does_not_exist__\file.txt".to_string())
        );
        // Skips UNC network paths and invalid inputs
        assert!(extract_candidate_local_path(r"\\server\share\file.txt").is_none());
        assert!(extract_candidate_local_path(r#""\\server\share\file.txt""#).is_none());
        assert!(extract_candidate_local_path("//server/share/file.txt").is_none());
        assert!(extract_candidate_local_path("C:\nD:\\a.txt").is_none());
        assert!(extract_candidate_local_path(r"relative\path.txt").is_none());
        assert!(extract_candidate_local_path(r"C:\bad*name?.txt").is_none());
        assert!(extract_candidate_local_path("C:").is_none());
        assert!(extract_candidate_local_path(r#""""#).is_none());
    }

    #[test]
    fn analyze_card_meta_populates_email_and_local_path_for_text_only() {
        let email_meta = analyze_card_meta("dev@clipvertex.app", false, false);
        assert_eq!(
            email_meta.extracted_email.as_deref(),
            Some("dev@clipvertex.app")
        );
        assert_eq!(email_meta.extracted_local_path, None);

        let path_meta = analyze_card_meta(r#""C:\temp\demo.txt""#, false, false);
        assert_eq!(
            path_meta.extracted_local_path.as_deref(),
            Some(r"C:\temp\demo.txt")
        );
        assert_eq!(path_meta.extracted_email, None);

        let image_meta = analyze_card_meta(r"C:\temp\demo.png", true, false);
        assert_eq!(image_meta.extracted_local_path, None);
        assert_eq!(image_meta.extracted_email, None);

        let file_meta = analyze_card_meta("dev@clipvertex.app", false, true);
        assert_eq!(file_meta.extracted_email, None);
        assert_eq!(file_meta.extracted_local_path, None);
    }

    #[test]
    fn middle_truncate_filename_preserves_prefix_and_ext_with_cjk_safety() {
        assert_eq!(middle_truncate_filename("short.txt", 20), "short.txt");
        assert_eq!(
            middle_truncate_filename("very_long_report_filename_2026_final.pdf", 16),
            "very_long....pdf"
        );
        // CJK multi-byte characters
        let cjk = "这是一个非常非常长的文件名报告最终版本.docx";
        let truncated = middle_truncate_filename(cjk, 12);
        assert_eq!(truncated, "这是一个....docx");
        assert_eq!(truncated.chars().count(), 12);

        // No extension / dotfile
        let no_ext = "abcdefghijklmnopqrstuvwxyz";
        let truncated_no_ext = middle_truncate_filename(no_ext, 10);
        assert_eq!(truncated_no_ext, "abcd...xyz");
        assert_eq!(truncated_no_ext.chars().count(), 10);

        // Very small limits never panic
        assert_eq!(middle_truncate_filename("你好世界.txt", 0), "");
        assert_eq!(middle_truncate_filename("你好世界.txt", 2), "你好");
        assert_eq!(middle_truncate_filename("你好世界.txt", 3), "你好世");

        // Extension longer than budget falls back to head+...+tail
        let long_ext = "file.supercalifragilisticexpialidocious";
        let fallback = middle_truncate_filename(long_ext, 10);
        assert_eq!(fallback.chars().count(), 10);
        assert!(fallback.contains("..."));
    }

    #[test]
    fn normalize_single_line_text_handles_continuations_and_preserves_quotes() {
        // Bash line continuation with CRLF, trailing spaces, indentation, and blank-ish continuation line
        let bash = "git commit \\\r\n  -m \"fix:  indent\" \\   \n  \\\n  --amend";
        assert_eq!(
            normalize_single_line_text(bash),
            "git commit -m \"fix:  indent\" --amend"
        );

        // PowerShell backtick and CMD caret continuations
        let ps = "git log `\n  --oneline `\t\n  -n 5";
        assert_eq!(normalize_single_line_text(ps), "git log --oneline -n 5");

        let cmd = "git push ^\r\n  origin main ^ \r\n  --force-with-lease";
        assert_eq!(
            normalize_single_line_text(cmd),
            "git push origin main --force-with-lease"
        );

        // Plain newlines, blank lines, and Unicode line separators
        assert_eq!(
            normalize_single_line_text("  line1\r\n\r\n\tline2\rline3\u{2028}line4\u{2029}line5  "),
            "line1 line2 line3 line4 line5"
        );

        // Preserves Windows trailing backslash, escaped backslash, and trailing continuation on last non-empty line
        assert_eq!(
            normalize_single_line_text("dir C:\\Users\\demo\\\necho next"),
            "dir C:\\Users\\demo\\ echo next"
        );
        assert_eq!(
            normalize_single_line_text("echo \\\\\nnext"),
            "echo \\\\ next"
        );
        assert_eq!(
            normalize_single_line_text("git status \\\n\n  "),
            "git status \\"
        );

        // Empty, whitespace-only, and single-line inputs
        assert_eq!(normalize_single_line_text(""), "");
        assert_eq!(normalize_single_line_text("   \r\n\t\n  "), "");
        assert_eq!(normalize_single_line_text("  git status  "), "git status");
    }
}
