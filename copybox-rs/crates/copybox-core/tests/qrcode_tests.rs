use copybox_core::qrcode::encode_to_matrix;

#[test]
fn encodes_short_pairing_url() {
    let qr = encode_to_matrix("http://192.168.1.10:28560/?t=abcd1234").expect("encode url");
    assert_eq!(qr.size % 4, 1, "QR size must be 17 + 4*version");
    assert_eq!(qr.modules.len(), qr.size * qr.size);
    assert!(qr.get(0, 0), "top-left finder corner is dark");
    assert!(qr.get(qr.size - 1, 0), "top-right finder corner is dark");
    assert!(qr.get(0, qr.size - 1), "bottom-left finder corner is dark");
    assert!(qr.get(3, 3), "finder centre is dark");
}

#[test]
fn encodes_256_byte_payload() {
    let payload = "A".repeat(256);
    let qr = encode_to_matrix(&payload).expect("256 bytes must fit version 10");
    assert!(qr.size >= 57, "version 10 is 57x57");
    assert_eq!(qr.modules.len(), qr.size * qr.size);
    assert!(qr.get(0, 0));
}

#[test]
fn encodes_200_byte_payload() {
    let payload = "https://example.test/".to_string() + &"x".repeat(200);
    let qr = encode_to_matrix(&payload).expect("200+ bytes must fit");
    assert!(qr.size >= 53);
}

#[test]
fn rejects_oversized_payload_explicitly() {
    let payload = "B".repeat(272);
    let err = encode_to_matrix(&payload).expect_err("over capacity must error");
    let message = err.to_string();
    assert!(message.contains("exceeds max capacity"), "got: {message}");
}
