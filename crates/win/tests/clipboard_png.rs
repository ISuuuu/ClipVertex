//! In-memory PNG codec regression tests (audit S-04).
//!
//! These tests exercise the real WIC encoder/decoder but never touch an
//! interactive desktop and never write to disk. They assert both pixel
//! fidelity and that no `cb_enc_*.png` temporary file is produced.

use std::collections::BTreeSet;
use std::fs;

use win::clipboard::{
    build_cf_html_bytes, build_dib_bytes, cf_html_format, cf_png_format, cf_rtf_format,
    decode_image_bytes_to_bgra, encode_bgra_to_png, extract_html_fragment, parse_dib_bytes,
    validate_png_dimensions,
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

#[test]
fn cf_html_roundtrip_handles_multibyte_utf8_and_nul() {
    let fragment = "<p>你好，<b>ClipVertex</b> 🚀 &amp; 中文</p>";
    let cf_html = build_cf_html_bytes(fragment);
    assert_eq!(cf_html.last().copied(), Some(0));
    assert!(cf_html.starts_with(b"Version:0.9\r\nStartHTML:"));

    let extracted = extract_html_fragment(&cf_html).expect("extract html fragment");
    assert_eq!(extracted, fragment);

    let without_nul = &cf_html[..cf_html.len() - 1];
    assert_eq!(
        extract_html_fragment(without_nul).as_deref(),
        Some(fragment)
    );
}

#[test]
fn cf_html_header_offsets_are_fixed_ten_digits_and_byte_accurate() {
    let fragment = "<span>字节偏移测试</span>";
    let cf_html = build_cf_html_bytes(fragment);
    let text = std::str::from_utf8(&cf_html[..cf_html.len() - 1]).expect("utf8");

    let mut headers = std::collections::HashMap::new();
    for line in text.lines() {
        if line.starts_with('<') {
            break;
        }
        let (k, v) = line.split_once(':').expect("header colon");
        headers.insert(k, v);
    }

    for key in ["StartHTML", "EndHTML", "StartFragment", "EndFragment"] {
        let val = headers.get(key).expect(key);
        assert_eq!(val.len(), 10, "{key} must be 10 decimal digits");
        assert!(val.bytes().all(|b| b.is_ascii_digit()));
    }

    let start_frag: usize = headers["StartFragment"].parse().unwrap();
    let end_frag: usize = headers["EndFragment"].parse().unwrap();
    assert_eq!(&text.as_bytes()[start_frag..end_frag], fragment.as_bytes());
}

#[test]
fn cf_html_truncated_and_out_of_bounds_offsets_never_panic() {
    assert!(extract_html_fragment(b"").is_none());
    assert!(extract_html_fragment(b"\0\0\0").is_none());

    let full = build_cf_html_bytes("<div>你好世界</div>");
    for len in 0..full.len() {
        let _ = extract_html_fragment(&full[..len]);
    }

    let oob =
        b"Version:0.9\r\nStartFragment:0000000999\r\nEndFragment:0000001200\r\n<html></html>\0";
    assert!(extract_html_fragment(oob).is_none());

    let inverted =
        b"Version:0.9\r\nStartFragment:0000000080\r\nEndFragment:0000000060\r\n<html></html>\0";
    assert!(extract_html_fragment(inverted).is_none());

    let garbage = b"Version:0.9\r\nStartFragment:abc\r\nEndFragment:xyz\r\n<html></html>\0";
    assert!(extract_html_fragment(garbage).is_none());
}

#[test]
fn cf_html_falls_back_to_markers_when_offsets_invalid_or_split_utf8() {
    let with_bad_offsets = b"Version:0.9\r\n\
StartFragment:0000009999\r\n\
EndFragment:0000010000\r\n\
<html><body><!--StartFragment--><b>fallback \xe4\xb8\xad\xe6\x96\x87</b><!--EndFragment--></body></html>\0";
    assert_eq!(
        extract_html_fragment(with_bad_offsets).as_deref(),
        Some("<b>fallback 中文</b>")
    );

    let without_header =
        b"<html><body><!--StartFragment--><em>marker</em><!--EndFragment--></body></html>";
    assert_eq!(
        extract_html_fragment(without_header).as_deref(),
        Some("<em>marker</em>")
    );

    // Build a payload whose StartFragment lands inside a multi-byte UTF-8 sequence.
    let mut split_utf8 = build_cf_html_bytes("中文内容");
    let header_end = split_utf8
        .windows(16)
        .position(|w| w == b"StartFragment:00")
        .expect("StartFragment header")
        + "StartFragment:".len();
    let orig: usize = std::str::from_utf8(&split_utf8[header_end..header_end + 10])
        .unwrap()
        .parse()
        .unwrap();
    let shifted = format!("{:010}", orig + 1);
    split_utf8[header_end..header_end + 10].copy_from_slice(shifted.as_bytes());
    assert_eq!(
        extract_html_fragment(&split_utf8).as_deref(),
        Some("中文内容")
    );

    let empty_markers = b"<html><body><!--StartFragment--><!--EndFragment--></body></html>";
    assert!(extract_html_fragment(empty_markers).is_none());
}

#[test]
fn validate_png_dimensions_preserves_alpha_and_tolerates_padding() {
    let _com = ComGuard::mta();
    let width = 4u32;
    let height = 3u32;
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for i in 0..(width * height) {
        let alpha = if i % 2 == 0 { 0u8 } else { 128u8 };
        pixels.extend_from_slice(&[10, 20, 30, alpha]);
    }

    let png = encode_bgra_to_png(width, height, &pixels).expect("encode transparent png");
    assert_eq!(validate_png_dimensions(&png), Some((width, height)));

    let decoded = decode_image_bytes_to_bgra(&png).expect("decode transparent png");
    assert_eq!(
        decoded.bgra[3], 0,
        "fully transparent pixel must be preserved"
    );
    assert_eq!(
        decoded.bgra[7], 128,
        "semi-transparent alpha must be preserved"
    );

    let mut padded = png.clone();
    padded.extend_from_slice(&[0u8; 24]);
    assert_eq!(validate_png_dimensions(&padded), Some((width, height)));
}

#[test]
fn validate_png_dimensions_rejects_invalid_and_truncated_png() {
    let _com = ComGuard::mta();
    assert!(validate_png_dimensions(&[]).is_none());
    assert!(validate_png_dimensions(b"not a png at all").is_none());
    assert!(validate_png_dimensions(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]).is_none());

    let pixels = sample_bgra(6, 5);
    let png = encode_bgra_to_png(6, 5, &pixels).expect("encode png");
    for len in 0..png.len() {
        assert!(
            validate_png_dimensions(&png[..len]).is_none(),
            "truncated PNG of length {len} (full {}) must be rejected",
            png.len()
        );
    }

    // Wrong magic even if remainder is intact.
    let mut bad_magic = png;
    bad_magic[0] = 0x00;
    assert!(validate_png_dimensions(&bad_magic).is_none());
}

#[test]
fn cached_rich_clipboard_formats_are_stable() {
    let html = cf_html_format().expect("HTML Format");
    let rtf = cf_rtf_format().expect("Rich Text Format");
    let png = cf_png_format().expect("PNG");
    assert_eq!(cf_html_format(), Some(html));
    assert_eq!(cf_rtf_format(), Some(rtf));
    assert_eq!(cf_png_format(), Some(png));
    assert_ne!(html, rtf);
    assert_ne!(html, png);
    assert_ne!(rtf, png);
}
