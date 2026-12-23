//! Sensitive-data detection and masking (single-pass span merge).
//!
//! Sequential replacement could re-match an earlier substitution containing
//! `••••` and corrupt it. This implementation uses a single pass:
//! 1. collects every candidate match as a byte span + priority + replacement;
//! 2. sorts and merges overlapping spans (higher priority wins, bounds unified);
//! 3. assembles the masked output once.
//!
//! Detectors cover private keys (PEM/PGP), JWT, common API keys, bearer tokens,
//! `password = "..."` pairs (quoted values included), URL `user:pass@host`
//! credentials, GB 11643/18-digit ID cards (mod-11 check) and bank cards
//! (Luhn check).

use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::sync::OnceLock;

use regex::Regex;

/// Result returned to the host. `masked_text` and `badge_key` map directly onto
/// the frozen `ui::contracts::SensitiveView`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SensitiveInspection {
    pub is_sensitive: bool,
    pub is_high_confidence_credential: bool,
    pub badge_key: &'static str,
    pub masked_text: String,
    pub spans: Vec<SensitiveSpan>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SensitiveSpan {
    pub start: usize,
    pub end: usize,
    pub badge_key: &'static str,
}

#[derive(Debug, Clone)]
struct Candidate {
    start: usize,
    end: usize,
    priority: u8,
    badge: &'static str,
    replacement: String,
}

const PRIO_PRIVATE_KEY: u8 = 100;
const PRIO_JWT: u8 = 90;
const PRIO_API_KEY: u8 = 88;
const PRIO_URL_CRED: u8 = 80;
const PRIO_PASSWORD: u8 = 75;
const PRIO_ID_CARD: u8 = 60;
const PRIO_BANK_CARD: u8 = 50;
const PRIO_PHONE: u8 = 40;

fn re_private_key() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?s)-----BEGIN (?:[A-Z0-9 ]*PRIVATE KEY|PGP PRIVATE KEY BLOCK)-----.+?-----END (?:[A-Z0-9 ]*PRIVATE KEY|PGP PRIVATE KEY BLOCK)-----",
        )
        .expect("private key regex")
    })
}

fn re_jwt() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\beyJ[A-Za-z0-9_-]{6,}\.[A-Za-z0-9_-]{6,}\.[A-Za-z0-9_-]{6,}")
            .expect("jwt regex")
    })
}

fn re_api_key() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)\b(?:sk-[a-z0-9_\-]{12,}|gh[pousr]_[a-z0-9_]{16,}|github_pat_[a-z0-9_]{16,}|AKIA[0-9A-Z]{16}|AIza[0-9A-Za-z\-_]{25,}|xox[baprs]-[0-9a-zA-Z\-]{10,})",
        )
        .expect("api key regex")
    })
}

fn re_bearer() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\bBearer\s+([A-Za-z0-9\-._~+/]{12,}=*)").expect("bearer regex")
    })
}

fn re_password_kv() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"(?i)(?:["']?\b(?:password|passwd|pwd|secret|api_key|apikey|access_key|secret_key|private_key|auth_token|access_token|client_secret)\b["']?\s*[:=]\s*|(?:密码|口令|密钥)\s*[：:=]\s*)(?:"([^"\r\n]{4,})"|'([^'\r\n]{4,})'|([^\s"',;}\]\r\n]{4,}))"#,
        )
        .expect("password kv regex")
    })
}

fn re_url_cred() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b([a-z][a-z0-9+.\-]*://)([^/:@\s]*):([^/:@\s]{3,})@")
            .expect("url credential regex")
    })
}

fn re_id_card() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"[1-9]\d{5}(?:18|19|20)\d{2}(?:0[1-9]|1[0-2])(?:0[1-9]|[12]\d|3[01])\d{3}[\dXx]",
        )
        .expect("id card regex")
    })
}

fn re_bank_card() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?:[3-6]\d{3}(?:[ \t\-]?\d{4}){2,3}(?:[ \t\-]?\d{1,3})?|[3-6]\d{12,18})")
            .expect("bank card regex")
    })
}

fn re_phone() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"1[3-9]\d{9}").expect("phone regex"))
}

fn has_digit_boundary(haystack: &str, start: usize, end: usize) -> bool {
    let prev_is_digit = haystack[..start]
        .chars()
        .next_back()
        .is_some_and(|c| c.is_ascii_digit());
    let next_is_digit = haystack[end..]
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_digit());
    !prev_is_digit && !next_is_digit
}

fn has_alnum_boundary(haystack: &str, start: usize, end: usize) -> bool {
    let prev_ok = haystack[..start]
        .bytes()
        .next_back()
        .is_none_or(|b| !b.is_ascii_alphanumeric());
    let next_ok = haystack[end..]
        .bytes()
        .next()
        .is_none_or(|b| !b.is_ascii_alphanumeric());
    prev_ok && next_ok
}

fn has_token_end_boundary(haystack: &str, end: usize) -> bool {
    haystack[end..]
        .bytes()
        .next()
        .is_none_or(|b| !b.is_ascii_alphanumeric() && b != b'_' && b != b'-')
}

fn mask_token_middle(token: &str, keep_start: usize, keep_end: usize) -> String {
    let chars: Vec<char> = token.chars().collect();
    if chars.is_empty() {
        return "••••••".to_string();
    }
    if chars.len() <= keep_start + keep_end + 2 {
        let s = (chars.len() / 3).min(2);
        let head: String = chars[..s].iter().collect();
        return format!("{head}••••••");
    }
    let head: String = chars[..keep_start].iter().collect();
    let tail: String = chars[chars.len() - keep_end..].iter().collect();
    format!("{head}••••••••{tail}")
}

fn mask_password_value(val: &str) -> String {
    let chars: Vec<char> = val.chars().collect();
    if chars.is_empty() {
        return "••••••••".to_string();
    }
    if chars.len() <= 4 {
        return "••••••".to_string();
    }
    format!("{}••••••{}", chars[0], chars[chars.len() - 1])
}

/// Luhn checksum over an ASCII digit string (13..=19 digits expected).
pub fn luhn_valid(digits: &str) -> bool {
    if digits.len() < 13 || digits.len() > 19 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let mut sum: u32 = 0;
    let mut double = false;
    for ch in digits.bytes().rev() {
        let mut d = u32::from(ch - b'0');
        if double {
            d *= 2;
            if d > 9 {
                d -= 9;
            }
        }
        sum += d;
        double = !double;
    }
    sum.is_multiple_of(10)
}

/// GB 11643 / ISO 7064 MOD 11-2 check for an 18-character mainland ID number.
pub fn id_card_valid(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.len() != 18 || !bytes[..17].iter().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let weights = [7u32, 9, 10, 5, 8, 4, 2, 1, 6, 3, 7, 9, 10, 5, 8, 4, 2];
    let check_codes = *b"10X98765432";
    let mut sum: u32 = 0;
    for (i, b) in bytes[..17].iter().enumerate() {
        sum += u32::from(b - b'0') * weights[i];
    }
    let expected = check_codes[(sum % 11) as usize];
    bytes[17].to_ascii_uppercase() == expected
}

fn add_simple_matches(
    input: &str,
    re: &Regex,
    priority: u8,
    badge: &'static str,
    make_replacement: impl Fn(&str) -> String,
    out: &mut Vec<Candidate>,
) {
    for m in re.find_iter(input) {
        out.push(Candidate {
            start: m.start(),
            end: m.end(),
            priority,
            badge,
            replacement: make_replacement(m.as_str()),
        });
    }
}

fn contains_ascii_ci(haystack: &str, needle: &[u8]) -> bool {
    let bytes = haystack.as_bytes();
    let nlen = needle.len();
    if nlen == 0 || bytes.len() < nlen {
        return nlen == 0;
    }
    let first_lo = needle[0].to_ascii_lowercase();
    let first_hi = needle[0].to_ascii_uppercase();
    let limit = bytes.len() - nlen;
    let mut i = 0usize;
    while i <= limit {
        let b = bytes[i];
        if (b == first_lo || b == first_hi) && bytes[i..i + nlen].eq_ignore_ascii_case(needle) {
            return true;
        }
        i += 1;
    }
    false
}

fn collect_candidates_with_mode(input: &str, use_prefilter: bool) -> Vec<Candidate> {
    let mut out: Vec<Candidate> = Vec::new();

    // Single-pass trigger check for expensive regex prefiltering avoids rescanning
    // multi-megabyte inputs 10+ times under debug builds.
    let (has_punct_api, has_digit, has_colon_eq, has_dot, has_at) = if use_prefilter {
        let mut api = false;
        let mut digit = false;
        let mut sep = false;
        let mut dot = false;
        let mut at = false;
        for &b in input.as_bytes() {
            match b {
                b'_' | b'-' => api = true,
                b'0'..=b'9' => digit = true,
                b':' | b'=' => sep = true,
                b'.' => dot = true,
                b'@' => at = true,
                _ => {}
            }
            if api && digit && sep && dot && at {
                break;
            }
        }
        (api, digit, sep, dot, at)
    } else {
        (true, true, true, true, true)
    };

    // Private keys / PGP blocks: replace the whole block with a placeholder.
    if !use_prefilter || (input.contains("PRIVATE KEY") && input.contains("-----BEGIN ")) {
        add_simple_matches(
            input,
            re_private_key(),
            PRIO_PRIVATE_KEY,
            "MaskTagSecret",
            |_| {
                "-----BEGIN PRIVATE KEY-----\n••••••••••••••••••••••••••••••••\n-----END PRIVATE KEY-----".to_string()
            },
            &mut out,
        );
    }

    // JWT tokens.
    if !use_prefilter || (has_dot && input.contains("eyJ")) {
        for m in re_jwt().find_iter(input) {
            if has_token_end_boundary(input, m.end()) {
                out.push(Candidate {
                    start: m.start(),
                    end: m.end(),
                    priority: PRIO_JWT,
                    badge: "MaskTagApiKey",
                    replacement: mask_token_middle(m.as_str(), 6, 4),
                });
            }
        }
    }

    // Well-known API key shapes.
    if !use_prefilter
        || has_punct_api
        || contains_ascii_ci(input, b"akia")
        || contains_ascii_ci(input, b"aiza")
    {
        for m in re_api_key().find_iter(input) {
            if has_token_end_boundary(input, m.end()) {
                out.push(Candidate {
                    start: m.start(),
                    end: m.end(),
                    priority: PRIO_API_KEY,
                    badge: "MaskTagApiKey",
                    replacement: mask_token_middle(m.as_str(), 5, 4),
                });
            }
        }
    }

    // `Authorization: Bearer <token>` — mask only the token capture.
    if !use_prefilter || contains_ascii_ci(input, b"bearer") {
        for cap in re_bearer().captures_iter(input) {
            if let Some(token) = cap.get(1) {
                out.push(Candidate {
                    start: token.start(),
                    end: token.end(),
                    priority: PRIO_API_KEY,
                    badge: "MaskTagApiKey",
                    replacement: mask_token_middle(token.as_str(), 5, 4),
                });
            }
        }
    }

    // URL userinfo credentials (`scheme://user:secret@host`) — mask the secret.
    if !use_prefilter || (has_at && has_colon_eq && input.contains("://")) {
        for cap in re_url_cred().captures_iter(input) {
            if let Some(secret) = cap.get(3) {
                out.push(Candidate {
                    start: secret.start(),
                    end: secret.end(),
                    priority: PRIO_URL_CRED,
                    badge: "MaskTagPassword",
                    replacement: "••••••••".to_string(),
                });
            }
        }
    }

    // `password = "..."` style pairs — mask only the value capture.
    if !use_prefilter || has_colon_eq || input.contains('：') {
        for cap in re_password_kv().captures_iter(input) {
            if let Some(val) = cap.get(1).or_else(|| cap.get(2)).or_else(|| cap.get(3)) {
                out.push(Candidate {
                    start: val.start(),
                    end: val.end(),
                    priority: PRIO_PASSWORD,
                    badge: "MaskTagPassword",
                    replacement: mask_password_value(val.as_str()),
                });
            }
        }
    }

    // Numeric PII detectors can be skipped completely when no ASCII digit exists.
    if !use_prefilter || has_digit {
        // ID cards require the mod-11 checksum to avoid false positives.
        for m in re_id_card().find_iter(input) {
            if !has_digit_boundary(input, m.start(), m.end()) {
                continue;
            }
            let raw = m.as_str();
            if !id_card_valid(raw) {
                continue;
            }
            let chars: Vec<char> = raw.chars().collect();
            let replacement = format!(
                "{}••••••••{}",
                chars[..6].iter().collect::<String>(),
                chars[chars.len() - 4..].iter().collect::<String>()
            );
            out.push(Candidate {
                start: m.start(),
                end: m.end(),
                priority: PRIO_ID_CARD,
                badge: "MaskTagIdCard",
                replacement,
            });
        }

        // Bank cards require the Luhn checksum (after normalizing separators).
        for m in re_bank_card().find_iter(input) {
            if !has_digit_boundary(input, m.start(), m.end()) {
                continue;
            }
            let digits: String = m.as_str().chars().filter(|c| c.is_ascii_digit()).collect();
            if !luhn_valid(&digits) {
                continue;
            }
            let replacement = format!("{} •••• •••• {}", &digits[..4], &digits[digits.len() - 4..]);
            out.push(Candidate {
                start: m.start(),
                end: m.end(),
                priority: PRIO_BANK_CARD,
                badge: "MaskTagBankCard",
                replacement,
            });
        }

        // Mainland mobile numbers.
        for m in re_phone().find_iter(input) {
            if !has_alnum_boundary(input, m.start(), m.end()) {
                continue;
            }
            let chars: Vec<char> = m.as_str().chars().collect();
            let replacement = format!(
                "{}••••{}",
                chars[..3].iter().collect::<String>(),
                chars[7..].iter().collect::<String>()
            );
            out.push(Candidate {
                start: m.start(),
                end: m.end(),
                priority: PRIO_PHONE,
                badge: "MaskTagPhone",
                replacement,
            });
        }
    }

    out
}

struct OrderedCandidate(Candidate);

impl PartialEq for OrderedCandidate {
    fn eq(&self, other: &Self) -> bool {
        (self.0.start, self.0.priority, self.0.end)
            == (other.0.start, other.0.priority, other.0.end)
    }
}

impl Eq for OrderedCandidate {}

impl PartialOrd for OrderedCandidate {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for OrderedCandidate {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .0
            .start
            .cmp(&self.0.start)
            .then(self.0.priority.cmp(&other.0.priority))
            .then(self.0.end.cmp(&other.0.end))
    }
}

fn merge_candidates(candidates: Vec<Candidate>) -> Vec<Candidate> {
    let mut heap: BinaryHeap<OrderedCandidate> =
        candidates.into_iter().map(OrderedCandidate).collect();
    let mut merged: Vec<Candidate> = Vec::new();

    while let Some(OrderedCandidate(cand)) = heap.pop() {
        let Some(last) = merged.last_mut() else {
            merged.push(cand);
            continue;
        };
        if cand.start >= last.end {
            merged.push(cand);
            continue;
        }

        // Overlapping span: higher priority wins on the shared region while
        // any uncovered prefix/suffix of the lower-priority secret remains
        // masked rather than silently dropped or exposed.
        if cand.priority > last.priority {
            if last.end > cand.end {
                heap.push(OrderedCandidate(Candidate {
                    start: cand.end,
                    end: last.end,
                    priority: last.priority,
                    badge: last.badge,
                    replacement: "••••••".to_string(),
                }));
            }
            if cand.start > last.start {
                last.end = cand.start;
                last.replacement = "••••••".to_string();
                merged.push(cand);
            } else {
                *last = cand;
            }
        } else if cand.end > last.end {
            heap.push(OrderedCandidate(Candidate {
                start: last.end,
                end: cand.end,
                priority: cand.priority,
                badge: cand.badge,
                replacement: "••••••".to_string(),
            }));
        }
    }
    merged
}

/// Inspect and mask a single text payload.
pub fn inspect_and_mask(input: &str) -> SensitiveInspection {
    inspect_and_mask_inner(input, true)
}

/// Test-only unprefiltered inspection helper used to verify fast-path equivalence.
#[doc(hidden)]
pub fn inspect_and_mask_no_prefilter(input: &str) -> SensitiveInspection {
    inspect_and_mask_inner(input, false)
}

fn inspect_and_mask_inner(input: &str, use_prefilter: bool) -> SensitiveInspection {
    if input.trim().is_empty() {
        return SensitiveInspection {
            is_sensitive: false,
            is_high_confidence_credential: false,
            badge_key: "",
            masked_text: input.to_string(),
            spans: Vec::new(),
        };
    }

    let candidates = collect_candidates_with_mode(input, use_prefilter);
    if candidates.is_empty() {
        return SensitiveInspection {
            is_sensitive: false,
            is_high_confidence_credential: false,
            badge_key: "",
            masked_text: input.to_string(),
            spans: Vec::new(),
        };
    }

    let merged = merge_candidates(candidates);
    let mut masked_text = String::with_capacity(input.len());
    let mut cursor = 0usize;
    let mut badge_key: &'static str = "";
    let mut best_priority = 0u8;
    let mut spans = Vec::with_capacity(merged.len());

    for span in &merged {
        masked_text.push_str(&input[cursor..span.start]);
        masked_text.push_str(&span.replacement);
        cursor = span.end;
        spans.push(SensitiveSpan {
            start: span.start,
            end: span.end,
            badge_key: span.badge,
        });
        if span.priority >= best_priority {
            best_priority = span.priority;
            badge_key = span.badge;
        }
    }
    masked_text.push_str(&input[cursor..]);

    SensitiveInspection {
        is_sensitive: true,
        is_high_confidence_credential: best_priority >= PRIO_PASSWORD,
        badge_key,
        masked_text,
        spans,
    }
}
