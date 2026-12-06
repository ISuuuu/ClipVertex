use std::time::Duration;

use domain::lan_crypto::{
    constant_time_eq, decrypt_peer_packet_at, encrypt_peer_packet, encrypt_peer_packet_at,
    generate_peer_secret, generate_session_token, peek_packet_sender_id, unix_now_secs,
    validate_peer_pin, ReplayGuard, MAX_CLOCK_SKEW_SECS,
};

const PIN: &str = "correct-horse-99";

#[test]
fn cbv5_roundtrip() {
    let packet = encrypt_peer_packet("hello 局域网", PIN, "peer-a").expect("encrypt");
    assert_eq!(&packet[0..4], b"CBV5");
    let mut replay = ReplayGuard::default();
    let now = unix_now_secs();
    let decoded = decrypt_peer_packet_at(&packet, PIN, &mut replay, now).expect("decrypt");
    assert_eq!(decoded.sender_id, "peer-a");
    assert_eq!(decoded.text, "hello 局域网");
}

#[test]
fn legacy_cbv4_packet_reports_incompatible_version() {
    let mut packet = encrypt_peer_packet("hello", PIN, "peer-a").expect("encrypt");
    packet[..4].copy_from_slice(b"CBV4");
    let mut replay = ReplayGuard::default();
    let err = decrypt_peer_packet_at(&packet, PIN, &mut replay, unix_now_secs()).unwrap_err();
    assert!(
        err.to_string()
            .contains("incompatible protocol version CBV4"),
        "unexpected error: {err}"
    );
}

#[test]
fn wrong_pin_and_weak_pin_are_rejected() {
    let packet = encrypt_peer_packet("secret", PIN, "peer-a").expect("encrypt");
    let mut replay = ReplayGuard::default();
    let now = unix_now_secs();
    assert!(decrypt_peer_packet_at(&packet, "wrong-pin", &mut replay, now).is_err());

    assert!(encrypt_peer_packet("x", "", "peer").is_err(), "empty pin");
    assert!(
        encrypt_peer_packet("x", "abc", "peer").is_err(),
        "short pin"
    );
}

#[test]
fn expired_and_future_packets_are_rejected() {
    let now = unix_now_secs();
    let stale = encrypt_peer_packet_at("old", PIN, "peer", now - MAX_CLOCK_SKEW_SECS - 5)
        .expect("encrypt stale");
    let mut replay = ReplayGuard::default();
    assert!(decrypt_peer_packet_at(&stale, PIN, &mut replay, now).is_err());

    let future = encrypt_peer_packet_at("future", PIN, "peer", now + MAX_CLOCK_SKEW_SECS + 5)
        .expect("encrypt future");
    assert!(decrypt_peer_packet_at(&future, PIN, &mut replay, now).is_err());
}

#[test]
fn replayed_packet_is_rejected() {
    let now = unix_now_secs();
    let packet = encrypt_peer_packet_at("once", PIN, "peer", now).expect("encrypt");
    let mut replay = ReplayGuard::default();
    assert!(decrypt_peer_packet_at(&packet, PIN, &mut replay, now).is_ok());
    let second = decrypt_peer_packet_at(&packet, PIN, &mut replay, now);
    assert!(second.is_err(), "same (sender, nonce) must be rejected");
    assert!(second.unwrap_err().to_string().contains("replay"));
}

#[test]
fn session_tokens_are_128_bit_hex() {
    let a = generate_session_token();
    let b = generate_session_token();
    assert_eq!(a.len(), 32);
    assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
    assert_ne!(a, b);
    assert!(constant_time_eq(a.as_bytes(), a.as_bytes()));
    assert!(!constant_time_eq(a.as_bytes(), b.as_bytes()));
    assert!(!constant_time_eq(b"abc", b"abcd"));
}

#[test]
fn failed_decrypt_does_not_poison_replay_guard_and_salt_is_bound() {
    let now = unix_now_secs();
    let packet = encrypt_peer_packet_at("authentic", PIN, "peer-x", now).expect("encrypt");
    let mut tampered_tag = packet.clone();
    let last = tampered_tag.len() - 1;
    tampered_tag[last] ^= 0xFF;

    let mut replay = ReplayGuard::default();
    assert!(decrypt_peer_packet_at(&tampered_tag, PIN, &mut replay, now).is_err());

    // Authentic packet with the exact same (sender, nonce) must still succeed.
    let decoded = decrypt_peer_packet_at(&packet, PIN, &mut replay, now)
        .expect("forged failure must not pollute replay cache");
    assert_eq!(decoded.text, "authentic");

    // Mutating salt must fail AEAD verification because salt is bound in AAD.
    let mut tampered_salt = packet;
    tampered_salt[4] ^= 0x01;
    let mut fresh_replay = ReplayGuard::default();
    assert!(decrypt_peer_packet_at(&tampered_salt, PIN, &mut fresh_replay, now).is_err());
}

#[test]
fn replay_guard_contains_evicts_expired_without_inserting() {
    let mut guard = ReplayGuard::with_ttl(4, Duration::from_millis(20));
    let nonce = [7u8; 12];
    assert!(!guard.contains("peer", &nonce));
    assert!(!guard.contains("peer", &nonce), "contains must not insert");

    guard.record("peer", nonce);
    assert!(guard.contains("peer", &nonce));
    std::thread::sleep(Duration::from_millis(35));
    assert!(!guard.contains("peer", &nonce), "expired entry evicted");
}

#[test]
fn unicode_pin_checks_character_count() {
    // 8 chars ("密码abc123") = 12 UTF-8 bytes; must still be rejected (< 10 chars).
    assert!(validate_peer_pin("密码abc123").is_err());
    assert!(validate_peer_pin("密码abcd1234").is_ok());
}

#[test]
fn weak_digits_only_or_letters_only_pins_are_rejected_and_generated_secret_is_valid() {
    assert!(validate_peer_pin("123456").is_err());
    assert!(validate_peer_pin("1234567890").is_err());
    assert!(validate_peer_pin("abcdefghij").is_err());
    assert!(validate_peer_pin("short1234").is_err());
    assert!(validate_peer_pin("ClipVertex-Peer-99").is_ok());

    let s1 = generate_peer_secret();
    let s2 = generate_peer_secret();
    assert_ne!(s1, s2);
    assert_eq!(s1.len(), 32);
    assert!(validate_peer_pin(&s1).is_ok());
    assert!(validate_peer_pin(&s2).is_ok());
}

#[test]
fn peek_packet_sender_id_parses_valid_and_rejects_malformed() {
    let packet = encrypt_peer_packet("hello", PIN, "node-alpha-42").expect("encrypt");
    assert_eq!(peek_packet_sender_id(&packet), Some("node-alpha-42"));

    // Too short / truncated header.
    assert_eq!(peek_packet_sender_id(&[]), None);
    assert_eq!(peek_packet_sender_id(&packet[..40]), None);
    assert_eq!(peek_packet_sender_id(&packet[..56]), None);

    // Bad magic.
    let mut bad_magic = packet.clone();
    bad_magic[0] = b'X';
    assert_eq!(peek_packet_sender_id(&bad_magic), None);

    // Zero sender length.
    let mut zero_sender = packet.clone();
    zero_sender[4 + 16 + 12 + 8] = 0;
    assert_eq!(peek_packet_sender_id(&zero_sender), None);

    // Non-UTF-8 sender id.
    let mut bad_utf8 = packet;
    bad_utf8[4 + 16 + 12 + 8 + 1] = 0xFF;
    assert_eq!(peek_packet_sender_id(&bad_utf8), None);
}
