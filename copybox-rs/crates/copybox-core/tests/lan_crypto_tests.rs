use copybox_core::lan_crypto::{
    constant_time_eq, decrypt_peer_packet_at, encrypt_peer_packet, encrypt_peer_packet_at,
    generate_session_token, unix_now_secs, ReplayGuard, MAX_CLOCK_SKEW_SECS,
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
