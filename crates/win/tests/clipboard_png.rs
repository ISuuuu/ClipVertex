//! In-memory PNG codec regression tests (audit S-04).
//!
//! These tests exercise the real WIC encoder/decoder but never touch an
//! interactive desktop and never write to disk. They assert both pixel
//! fidelity and that no `cb_enc_*.png` temporary file is produced.

use std::collections::BTreeSet;
use std::fs;

use win::clipboard::{
    build_dib_bytes, decode_image_bytes_to_bgra, encode_bgra_to_png, parse_dib_bytes,
};
use win::com::ComGuard;

fn temp_encoding_files() -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let Ok(entries) = fs::read_dir(std::env::temp_dir()) else {
        return names;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("cb_enc_") {
            names.insert(name);
        }
    }
    names
}

fn sample_bgra(width: u32, height: u32) -> Vec<u8> {
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            pixels.push((x * 17 % 256) as u8); // B
            pixels.push((y * 29 % 256) as u8); // G
            pixels.push(((x + y) * 11 % 256) as u8); // R
            pixels.push(255); // A, opaque so the roundtrip is byte-exact
        }
    }
    pixels
}

#[test]
fn png_roundtrip_is_lossless_and_creates_no_temp_file() {
    let _com = ComGuard::mta();
    let before = temp_encoding_files();

    let width = 13;
    let height = 7;
    let pixels = sample_bgra(width, height);
    let png = encode_bgra_to_png(width, height, &pixels).expect("encode png");
    assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);

    let decoded = decode_image_bytes_to_bgra(&png).expect("decode png");
    assert_eq!(decoded.width, width as i32);
    assert_eq!(decoded.height, height as i32);
    assert_eq!(decoded.bgra, pixels, "PNG roundtrip must be lossless");

    let after = temp_encoding_files();
    assert_eq!(
        before, after,
        "encoding must not create cb_enc_* files in %TEMP%"
    );
}

#[test]
fn dib_to_png_to_dib_roundtrip() {
    let _com = ComGuard::mta();
    let width = 5;
    let height = 3;
    let pixels = sample_bgra(width, height);

    let dib = build_dib_bytes(width as i32, height as i32, &pixels).expect("build dib");
    let parsed = parse_dib_bytes(&dib).expect("parse dib");
    assert_eq!(parsed.bgra, pixels);

    let png = encode_bgra_to_png(width, height, &pixels).expect("encode");
    let decoded = decode_image_bytes_to_bgra(&png).expect("decode");
    assert_eq!(decoded.bgra, pixels);
}

#[test]
fn encoder_rejects_invalid_arguments() {
    let _com = ComGuard::mta();
    assert!(encode_bgra_to_png(0, 4, &[]).is_none());
    assert!(encode_bgra_to_png(4, 0, &[]).is_none());
    assert!(encode_bgra_to_png(2, 2, &[0u8; 8]).is_none());
    assert!(decode_image_bytes_to_bgra(&[]).is_none());
    assert!(decode_image_bytes_to_bgra(b"not an image").is_none());
}

#[test]
fn dib_parser_never_panics_on_truncated_input() {
    let pixels = sample_bgra(4, 4);
    let full = build_dib_bytes(4, 4, &pixels).expect("build dib");
    for len in 0..full.len() {
        let _ = parse_dib_bytes(&full[..len]);
    }
    // Also exercise a bitmap header truncated inside the V5 mask area.
    let mut v5 = full.clone();
    v5[0..4].copy_from_slice(&124u32.to_le_bytes());
    for len in 0..v5.len().min(160) {
        let _ = parse_dib_bytes(&v5[..len]);
    }
}

#[test]
fn dib_32bpp_bi_rgb_with_bi_clr_used_skips_color_table() {
    // 2x1 top-down 32bpp BI_RGB BITMAPINFOHEADER with 4 RGBQUAD palette entries.
    let mut dib = vec![0u8; 40];
    dib[0..4].copy_from_slice(&40u32.to_le_bytes());
    dib[4..8].copy_from_slice(&2i32.to_le_bytes());
    dib[8..12].copy_from_slice(&(-1i32).to_le_bytes());
    dib[12..14].copy_from_slice(&1u16.to_le_bytes());
    dib[14..16].copy_from_slice(&32u16.to_le_bytes());
    dib[16..20].copy_from_slice(&0u32.to_le_bytes()); // BI_RGB
    dib[32..36].copy_from_slice(&4u32.to_le_bytes()); // biClrUsed = 4 (16 bytes)

    // Dummy 16-byte color table that must NOT bleed into pixels.
    dib.extend_from_slice(&[0xAA; 16]);
    // Actual BGRA pixels for 2x1.
    let expected = vec![10, 20, 30, 255, 40, 50, 60, 255];
    dib.extend_from_slice(&expected);

    let parsed = parse_dib_bytes(&dib).expect("32bpp DIB with biClrUsed must parse");
    assert_eq!(parsed.width, 2);
    assert_eq!(parsed.height, 1);
    assert_eq!(parsed.bgra, expected);
}

#[test]
fn dib_32bpp_v5_bi_bitfields_with_bi_clr_used_skips_color_table() {
    // 1x1 32bpp BI_BITFIELDS BITMAPV5HEADER (124 bytes) with 3 RGBQUAD entries.
    let mut dib = vec![0u8; 124];
    dib[0..4].copy_from_slice(&124u32.to_le_bytes());
    dib[4..8].copy_from_slice(&1i32.to_le_bytes());
    dib[8..12].copy_from_slice(&1i32.to_le_bytes());
    dib[12..14].copy_from_slice(&1u16.to_le_bytes());
    dib[14..16].copy_from_slice(&32u16.to_le_bytes());
    dib[16..20].copy_from_slice(&3u32.to_le_bytes()); // BI_BITFIELDS
    dib[32..36].copy_from_slice(&3u32.to_le_bytes()); // biClrUsed = 3 (12 bytes)
    dib[40..44].copy_from_slice(&0x00FF_0000u32.to_le_bytes());
    dib[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes());
    dib[48..52].copy_from_slice(&0x0000_00FFu32.to_le_bytes());
    dib[52..56].copy_from_slice(&0xFF00_0000u32.to_le_bytes());
    dib.extend_from_slice(&[0xEE; 12]);
    dib.extend_from_slice(&[0x11, 0x22, 0x33, 0xFF]);

    let parsed = parse_dib_bytes(&dib).expect("V5 DIB with biClrUsed must parse");
    assert_eq!(parsed.bgra, vec![0x11, 0x22, 0x33, 0xFF]);
}

#[test]
fn dib_32bpp_rejects_oversized_bi_clr_used_before_allocating() {
    let mut dib = vec![0u8; 40];
    dib[0..4].copy_from_slice(&40u32.to_le_bytes());
    dib[4..8].copy_from_slice(&1i32.to_le_bytes());
    dib[8..12].copy_from_slice(&1i32.to_le_bytes());
    dib[12..14].copy_from_slice(&1u16.to_le_bytes());
    dib[14..16].copy_from_slice(&32u16.to_le_bytes());
    dib[32..36].copy_from_slice(&0x2000_0000u32.to_le_bytes());
    assert!(parse_dib_bytes(&dib).is_err());
}
