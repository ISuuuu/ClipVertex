use std::time::Duration;

use domain::lan_crypto::{
    constant_time_eq, decrypt_peer_packet_at, encrypt_peer_packet, encrypt_peer_packet_at,
    generate_session_token, unix_now_secs, validate_peer_pin, ReplayGuard, MAX_CLOCK_SKEW_SECS,
};

const PIN: &str = "correct-horse";

#[test]
fn cbv4_roundtrip() {
    let packet = encrypt_peer_packet("hello 局域网", PIN, "peer-a").expect("encrypt");
    assert_eq!(&packet[0..4], b"CBV4");
    let mut replay = ReplayGuard::default();
    let now = unix_now_secs();
    let decoded = decrypt_peer_packet_at(&packet, PIN, &mut replay, now).expect("decrypt");
    assert_eq!(decoded.sender_id, "peer-a");
    assert_eq!(decoded.text, "hello 局域网");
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
    // 5 chars ("密码123") = 9 UTF-8 bytes; must still be rejected (< 6 chars).
    assert!(validate_peer_pin("密码123").is_err());
    assert!(validate_peer_pin("密码1234").is_ok());
}
