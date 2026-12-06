//! CBV5 cross-PC UDP synchronization crypto.
//!
//! Wire format (all integers big-endian):
//! ```text
//! [4B "CBV5"][16B salt][12B nonce][8B unix timestamp][1B sender len]
//! [sender id bytes][AES-256-GCM ciphertext][16B tag]
//! ```
//!
//! * Key = PBKDF2-HMAC-SHA256(pin, salt, 200_000 rounds, 32 bytes).
//! * AAD binds the protocol magic, salt, timestamp and sender id so a packet
//!   cannot be replayed under a different identity, salt, or time.
//! * Decryption enforces a ±60s window and a bounded `(sender, nonce)` replay
//!   cache (entries are recorded only after AEAD authentication succeeds).
//! * The shared peer PIN must be non-empty, at least 10 characters, and contain
//!   both ASCII letters and digits; there is deliberately **no** `"0000"` fallback.

use std::collections::{HashSet, VecDeque};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aes_gcm::aead::{AeadInPlace, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce, Tag};
use rand::RngCore;
use sha2::Sha256;
use subtle::ConstantTimeEq;

use crate::error::{CoreError, CoreResult};

const MAGIC: &[u8; 4] = b"CBV5";
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;
const TIMESTAMP_LEN: usize = 8;
const SENDER_LEN_LEN: usize = 1;
const MIN_PACKET_LEN: usize = MAGIC.len() + SALT_LEN + NONCE_LEN + TIMESTAMP_LEN + SENDER_LEN_LEN;
const PBKDF2_ROUNDS: u32 = 200_000;
/// Maximum allowed clock skew for incoming packets.
pub const MAX_CLOCK_SKEW_SECS: u64 = 60;
/// Minimum accepted peer PIN length.
pub const MIN_PEER_PIN_LEN: usize = 10;
/// Token length in bytes (128-bit).
pub const SESSION_TOKEN_BYTES: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecryptedPeerPacket {
    pub sender_id: String,
    pub text: String,
    pub timestamp: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ReplayKey {
    sender: String,
    nonce: [u8; NONCE_LEN],
}

/// Bounded TTL + LRU-style replay cache keyed by `(sender, nonce)`.
pub struct ReplayGuard {
    seen: HashSet<ReplayKey>,
    order: VecDeque<(ReplayKey, Instant)>,
    capacity: usize,
    ttl: Duration,
}

impl Default for ReplayGuard {
    fn default() -> Self {
        Self::new(1024)
    }
}

impl ReplayGuard {
    pub fn new(capacity: usize) -> Self {
        Self::with_ttl(capacity, Duration::from_secs(MAX_CLOCK_SKEW_SECS * 2))
    }

    pub fn with_ttl(capacity: usize, ttl: Duration) -> Self {
        Self {
            seen: HashSet::new(),
            order: VecDeque::new(),
            capacity: capacity.max(1),
            ttl,
        }
    }

    fn evict_expired(&mut self) {
        let now = Instant::now();
        while let Some((_, recorded_at)) = self.order.front() {
            if now.duration_since(*recorded_at) <= self.ttl {
                break;
            }
            if let Some((evicted, _)) = self.order.pop_front() {
                self.seen.remove(&evicted);
            }
        }
    }

    /// Evicts expired entries and checks whether `(sender, nonce)` was already
    /// seen, without inserting it.
    pub fn contains(&mut self, sender: &str, nonce: &[u8; NONCE_LEN]) -> bool {
        self.evict_expired();
        let key = ReplayKey {
            sender: sender.to_string(),
            nonce: *nonce,
        };
        self.seen.contains(&key)
    }

    /// Records a `(sender, nonce)` pair after AEAD authentication succeeds.
    pub fn record(&mut self, sender: &str, nonce: [u8; NONCE_LEN]) {
        self.evict_expired();
        let key = ReplayKey {
            sender: sender.to_string(),
            nonce,
        };
        if self.seen.insert(key.clone()) {
            self.order.push_back((key, Instant::now()));
            while self.order.len() > self.capacity {
                if let Some((evicted, _)) = self.order.pop_front() {
                    self.seen.remove(&evicted);
                }
            }
        }
    }
}

/// Trims and validates a peer PIN, returning the trimmed value.
pub fn validate_peer_pin(pin: &str) -> CoreResult<&str> {
    let trimmed = pin.trim();
    if trimmed.chars().count() < MIN_PEER_PIN_LEN {
        return Err(CoreError::InvalidInput(format!(
            "peer PIN must be at least {MIN_PEER_PIN_LEN} characters"
        )));
    }
    let has_letter = trimmed.chars().any(|c| c.is_ascii_alphabetic());
    let has_digit = trimmed.chars().any(|c| c.is_ascii_digit());
    if !has_letter || !has_digit {
        return Err(CoreError::InvalidInput(
            "peer PIN must contain both ASCII letters and digits".to_string(),
        ));
    }
    Ok(trimmed)
}

/// Generates a 128-bit high-entropy pairing secret that satisfies `validate_peer_pin`.
pub fn generate_peer_secret() -> String {
    loop {
        let candidate = generate_session_token();
        if validate_peer_pin(&candidate).is_ok() {
            return candidate;
        }
    }
}

/// Reads the unencrypted `sender_id` header without running PBKDF2.
pub fn peek_packet_sender_id(packet: &[u8]) -> Option<&str> {
    if packet.len() < MIN_PACKET_LEN + TAG_LEN || &packet[0..4] != MAGIC {
        return None;
    }
    let sender_len_pos = MAGIC.len() + SALT_LEN + NONCE_LEN + TIMESTAMP_LEN;
    let sender_len = packet[sender_len_pos] as usize;
    let sender_start = sender_len_pos + SENDER_LEN_LEN;
    if sender_len == 0 || packet.len() < sender_start + sender_len + TAG_LEN {
        return None;
    }
    std::str::from_utf8(&packet[sender_start..sender_start + sender_len]).ok()
}

/// Generates a 128-bit random session token encoded as 32 lowercase hex chars.
pub fn generate_session_token() -> String {
    let mut bytes = [0u8; SESSION_TOKEN_BYTES];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// Lowercase hex SHA-256 (delegates to the frozen model helper).
pub fn sha256_hex(bytes: &[u8]) -> String {
    crate::models::sha256_hex(bytes)
}

/// Constant-time byte comparison for session tokens / MACs.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.ct_eq(b).into()
}

pub fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn derive_key(pin: &str, salt: &[u8]) -> [u8; 32] {
    pbkdf2::pbkdf2_hmac_array::<Sha256, 32>(pin.as_bytes(), salt, PBKDF2_ROUNDS)
}

fn build_aad(salt: &[u8], timestamp: u64, sender: &[u8]) -> Vec<u8> {
    let mut aad = Vec::with_capacity(
        MAGIC.len() + salt.len() + TIMESTAMP_LEN + SENDER_LEN_LEN + sender.len(),
    );
    aad.extend_from_slice(MAGIC);
    aad.extend_from_slice(salt);
    aad.extend_from_slice(&timestamp.to_be_bytes());
    aad.push(sender.len() as u8);
    aad.extend_from_slice(sender);
    aad
}

/// Encrypts `text` with an explicit timestamp (test/automation hook).
pub fn encrypt_peer_packet_at(
    text: &str,
    pin: &str,
    sender_id: &str,
    timestamp: u64,
) -> CoreResult<Vec<u8>> {
    let pin = validate_peer_pin(pin)?;
    if sender_id.is_empty() || sender_id.len() > u8::MAX as usize {
        return Err(CoreError::InvalidInput(
            "sender id must be 1..=255 bytes".to_string(),
        ));
    }

    let mut salt = [0u8; SALT_LEN];
    rand::thread_rng().fill_bytes(&mut salt);
    let mut nonce_bytes = [0u8; NONCE_LEN];
    rand::thread_rng().fill_bytes(&mut nonce_bytes);

    let key = derive_key(pin, &salt);
    let cipher = Aes256Gcm::new_from_slice(&key)
        .map_err(|e| CoreError::Crypto(format!("invalid key: {e}")))?;

    let mut buffer = text.as_bytes().to_vec();
    let aad = build_aad(&salt, timestamp, sender_id.as_bytes());
    let tag = cipher
        .encrypt_in_place_detached(Nonce::from_slice(&nonce_bytes), &aad, &mut buffer)
        .map_err(|e| CoreError::Crypto(format!("encrypt failed: {e}")))?;

    let mut packet = Vec::with_capacity(MIN_PACKET_LEN + sender_id.len() + buffer.len() + TAG_LEN);
    packet.extend_from_slice(MAGIC);
    packet.extend_from_slice(&salt);
    packet.extend_from_slice(&nonce_bytes);
    packet.extend_from_slice(&timestamp.to_be_bytes());
    packet.push(sender_id.len() as u8);
    packet.extend_from_slice(sender_id.as_bytes());
    packet.extend_from_slice(&buffer);
    packet.extend_from_slice(tag.as_slice());
    Ok(packet)
}

/// Encrypts using the current wall clock.
pub fn encrypt_peer_packet(text: &str, pin: &str, sender_id: &str) -> CoreResult<Vec<u8>> {
    encrypt_peer_packet_at(text, pin, sender_id, unix_now_secs())
}

/// Decrypts a packet with an explicit `now` timestamp and replay guard.
pub fn decrypt_peer_packet_at(
    packet: &[u8],
    pin: &str,
    replay: &mut ReplayGuard,
    now: u64,
) -> CoreResult<DecryptedPeerPacket> {
    let pin = validate_peer_pin(pin)?;
    if packet.len() < MIN_PACKET_LEN + TAG_LEN {
        return Err(CoreError::Crypto("packet too short".to_string()));
    }
    if &packet[0..4] != MAGIC {
        if packet.starts_with(b"CBV") {
            let ver = String::from_utf8_lossy(&packet[0..4]);
            return Err(CoreError::Crypto(format!(
                "incompatible protocol version {ver} (expected CBV5)"
            )));
        }
        return Err(CoreError::Crypto("bad CBV5 magic".to_string()));
    }

    let mut cursor = MAGIC.len();
    let salt = &packet[cursor..cursor + SALT_LEN];
    cursor += SALT_LEN;
    let nonce_bytes = &packet[cursor..cursor + NONCE_LEN];
    cursor += NONCE_LEN;
    let timestamp = u64::from_be_bytes(
        packet[cursor..cursor + TIMESTAMP_LEN]
            .try_into()
            .map_err(|_| CoreError::Crypto("bad timestamp".to_string()))?,
    );
    cursor += TIMESTAMP_LEN;
    let sender_len = packet[cursor] as usize;
    cursor += SENDER_LEN_LEN;
    if sender_len == 0 || packet.len() < cursor + sender_len + TAG_LEN {
        return Err(CoreError::Crypto("bad sender field".to_string()));
    }
    let sender_bytes = &packet[cursor..cursor + sender_len];
    cursor += sender_len;

    if now.abs_diff(timestamp) > MAX_CLOCK_SKEW_SECS {
        return Err(CoreError::Crypto("packet outside ±60s window".to_string()));
    }

    let sender_id = String::from_utf8(sender_bytes.to_vec())
        .map_err(|_| CoreError::Crypto("sender id is not UTF-8".to_string()))?;

    let mut nonce_array = [0u8; NONCE_LEN];
    nonce_array.copy_from_slice(nonce_bytes);
    if replay.contains(&sender_id, &nonce_array) {
        return Err(CoreError::Crypto("replayed packet rejected".to_string()));
    }

    let tag_start = packet.len() - TAG_LEN;
    let tag = Tag::from_slice(&packet[tag_start..]);
    let mut buffer = packet[cursor..tag_start].to_vec();

    let key = derive_key(pin, salt);
    let cipher = Aes256Gcm::new_from_slice(&key)
        .map_err(|e| CoreError::Crypto(format!("invalid key: {e}")))?;
    let aad = build_aad(salt, timestamp, sender_bytes);
    cipher
        .decrypt_in_place_detached(Nonce::from_slice(nonce_bytes), &aad, &mut buffer, tag)
        .map_err(|_| CoreError::Crypto("decrypt/authentication failed".to_string()))?;

    let text = String::from_utf8(buffer)
        .map_err(|_| CoreError::Crypto("plaintext is not UTF-8".to_string()))?;

    replay.record(&sender_id, nonce_array);

    Ok(DecryptedPeerPacket {
        sender_id,
        text,
        timestamp,
    })
}

/// Decrypts using the current wall clock.
pub fn decrypt_peer_packet(
    packet: &[u8],
    pin: &str,
    replay: &mut ReplayGuard,
) -> CoreResult<DecryptedPeerPacket> {
    decrypt_peer_packet_at(packet, pin, replay, unix_now_secs())
}
