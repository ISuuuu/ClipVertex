//! Native ISO/IEC 18004 QR encoder (byte mode, ECC level L).
//!
//! Versions 1..=10 are supported, giving a byte-mode capacity of 271 bytes
//! (Version 10), comfortably above the 256-byte requirement for paired LAN URLs
//! carrying a 128-bit token. Oversized payloads return an explicit error rather
//! than silently truncating. Output is a frozen [`crate::models::QrMatrix`].

use crate::error::{CoreError, CoreResult};
use crate::models::QrMatrix;

const MIN_VERSION: usize = 1;
const MAX_VERSION: usize = 10;

struct VersionSpec {
    total_codewords: usize,
    data_codewords: usize,
    ec_per_block: usize,
    /// (number of blocks, data codewords per block)
    blocks: &'static [(usize, usize)],
}

const SPECS: [VersionSpec; MAX_VERSION + 1] = [
    // Index 0 is unused.
    VersionSpec {
        total_codewords: 0,
        data_codewords: 0,
        ec_per_block: 0,
        blocks: &[],
    },
    VersionSpec {
        total_codewords: 26,
        data_codewords: 19,
        ec_per_block: 7,
        blocks: &[(1, 19)],
    },
    VersionSpec {
        total_codewords: 44,
        data_codewords: 34,
        ec_per_block: 10,
        blocks: &[(1, 34)],
    },
    VersionSpec {
        total_codewords: 70,
        data_codewords: 55,
        ec_per_block: 15,
        blocks: &[(1, 55)],
    },
    VersionSpec {
        total_codewords: 100,
        data_codewords: 80,
        ec_per_block: 20,
        blocks: &[(1, 80)],
    },
    VersionSpec {
        total_codewords: 134,
        data_codewords: 108,
        ec_per_block: 26,
        blocks: &[(1, 108)],
    },
    VersionSpec {
        total_codewords: 172,
        data_codewords: 136,
        ec_per_block: 18,
        blocks: &[(2, 68)],
    },
    VersionSpec {
        total_codewords: 196,
        data_codewords: 156,
        ec_per_block: 20,
        blocks: &[(2, 78)],
    },
    VersionSpec {
        total_codewords: 242,
        data_codewords: 194,
        ec_per_block: 24,
        blocks: &[(2, 97)],
    },
    VersionSpec {
        total_codewords: 292,
        data_codewords: 232,
        ec_per_block: 30,
        blocks: &[(2, 116)],
    },
    VersionSpec {
        total_codewords: 346,
        data_codewords: 274,
        ec_per_block: 18,
        blocks: &[(2, 68), (2, 69)],
    },
];

fn alignment_coords(version: usize) -> &'static [usize] {
    match version {
        1 => &[],
        2 => &[6, 18],
        3 => &[6, 22],
        4 => &[6, 26],
        5 => &[6, 30],
        6 => &[6, 34],
        7 => &[6, 22, 38],
        8 => &[6, 24, 42],
        9 => &[6, 26, 46],
        10 => &[6, 28, 50],
        _ => &[],
    }
}

fn length_field_bits(version: usize) -> usize {
    if version < 10 {
        8
    } else {
        16
    }
}

/// Smallest byte-mode payload capacity (in bytes) for a given version.
fn byte_capacity(version: usize) -> usize {
    let spec = &SPECS[version];
    let data_bits = spec.data_codewords * 8;
    let overhead = 4 + length_field_bits(version);
    data_bits.saturating_sub(overhead) / 8
}

/// Encodes `text` into a QR matrix, returning an explicit error when the
/// payload exceeds Version 10 capacity.
pub fn encode_to_matrix(text: &str) -> CoreResult<QrMatrix> {
    let payload = text.as_bytes();
    let version = (MIN_VERSION..=MAX_VERSION)
        .find(|&v| payload.len() <= byte_capacity(v))
        .ok_or_else(|| {
            CoreError::InvalidInput(format!(
                "QR payload of {} bytes exceeds max capacity {} bytes (version {})",
                payload.len(),
                byte_capacity(MAX_VERSION),
                MAX_VERSION
            ))
        })?;

    let spec = &SPECS[version];
    let data_cw = build_data_codewords(payload, spec.data_codewords, version);
    let all_cw = build_final_message(&data_cw, spec);

    let size = 17 + 4 * version;
    let mut modules = vec![false; size * size];
    let mut is_function = vec![false; size * size];

    draw_function_patterns(&mut modules, &mut is_function, version, size);
    draw_codewords(&mut modules, &is_function, &all_cw, size);

    let mut best_mask = 0u8;
    let mut min_penalty = usize::MAX;
    for mask in 0..8u8 {
        let mut candidate = modules.clone();
        let mut fn_copy = is_function.clone();
        apply_mask(&mut candidate, &fn_copy, mask, size);
        draw_format_bits(&mut candidate, &mut fn_copy, mask, size);
        let penalty = calculate_penalty(&candidate, size);
        if penalty < min_penalty {
            min_penalty = penalty;
            best_mask = mask;
        }
    }

    apply_mask(&mut modules, &is_function, best_mask, size);
    draw_format_bits(&mut modules, &mut is_function, best_mask, size);
    Ok(QrMatrix::new(size, modules))
}

fn build_data_codewords(payload: &[u8], capacity_bytes: usize, version: usize) -> Vec<u8> {
    let max_bits = capacity_bytes * 8;
    let mut bits: Vec<u8> = Vec::with_capacity(max_bits);

    let append_bits = |bits: &mut Vec<u8>, val: usize, len: usize| {
        for i in (0..len).rev() {
            if bits.len() < max_bits {
                bits.push(((val >> i) & 1) as u8);
            }
        }
    };

    append_bits(&mut bits, 0b0100, 4);
    append_bits(&mut bits, payload.len(), length_field_bits(version));
    for &byte in payload {
        append_bits(&mut bits, byte as usize, 8);
    }

    let terminator = 4.min(max_bits.saturating_sub(bits.len()));
    append_bits(&mut bits, 0, terminator);

    if !bits.len().is_multiple_of(8) {
        let pad_zero = 8 - (bits.len() % 8);
        append_bits(&mut bits, 0, pad_zero);
    }

    let mut result = vec![0u8; capacity_bytes];
    let byte_count = (bits.len() / 8).min(capacity_bytes);
    for (i, slot) in result.iter_mut().take(byte_count).enumerate() {
        let mut byte = 0u8;
        for j in 0..8 {
            byte = (byte << 1) | bits[i * 8 + j];
        }
        *slot = byte;
    }

    const PAD: [u8; 2] = [0xEC, 0x11];
    for (idx, slot) in result[byte_count..].iter_mut().enumerate() {
        *slot = PAD[idx & 1];
    }
    result
}

fn build_final_message(data_cw: &[u8], spec: &VersionSpec) -> Vec<u8> {
    let mut data_blocks: Vec<&[u8]> = Vec::new();
    let mut cursor = 0usize;
    for &(count, data_len) in spec.blocks {
        for _ in 0..count {
            let end = cursor + data_len;
            data_blocks.push(&data_cw[cursor..end]);
            cursor = end;
        }
    }

    let mut ec_blocks: Vec<Vec<u8>> = Vec::with_capacity(data_blocks.len());
    for block in &data_blocks {
        ec_blocks.push(compute_reed_solomon(block, spec.ec_per_block));
    }

    let max_data_len = data_blocks.iter().map(|b| b.len()).max().unwrap_or(0);
    let mut message = Vec::with_capacity(spec.total_codewords);
    for i in 0..max_data_len {
        for block in &data_blocks {
            if i < block.len() {
                message.push(block[i]);
            }
        }
    }
    for i in 0..spec.ec_per_block {
        for block in &ec_blocks {
            message.push(block[i]);
        }
    }
    message
}

fn compute_reed_solomon(data: &[u8], degree: usize) -> Vec<u8> {
    let mut gen = vec![0u8; degree];
    gen[degree - 1] = 1;
    let mut root: u8 = 1;
    for _ in 0..degree {
        for j in 0..degree {
            gen[j] = gf_multiply(gen[j], root);
            if j + 1 < degree {
                gen[j] ^= gen[j + 1];
            }
        }
        root = gf_multiply(root, 0x02);
    }

    let mut result = vec![0u8; degree];
    for &byte in data {
        let factor = byte ^ result[0];
        result.copy_within(1..degree, 0);
        result[degree - 1] = 0;
        for j in 0..degree {
            result[j] ^= gf_multiply(gen[j], factor);
        }
    }
    result
}

fn gf_multiply(x: u8, y: u8) -> u8 {
    let mut z: u16 = 0;
    for i in (0..8).rev() {
        z = (z << 1) ^ ((z >> 7) * 0x11D);
        z ^= (((y >> i) & 1) as u16) * (x as u16);
    }
    z as u8
}

#[inline]
fn set_fn(modules: &mut [bool], is_fn: &mut [bool], r: usize, c: usize, size: usize, dark: bool) {
    let idx = r * size + c;
    modules[idx] = dark;
    is_fn[idx] = true;
}

fn draw_function_patterns(modules: &mut [bool], is_fn: &mut [bool], version: usize, size: usize) {
    // Timing patterns.
    for i in 0..size {
        set_fn(modules, is_fn, 6, i, size, i % 2 == 0);
        set_fn(modules, is_fn, i, 6, size, i % 2 == 0);
    }

    // Finder patterns + separators.
    draw_finder(modules, is_fn, 3, 3, size);
    draw_finder(modules, is_fn, (size - 4) as isize, 3, size);
    draw_finder(modules, is_fn, 3, (size - 4) as isize, size);

    // Alignment patterns: every row/column combination except the three that
    // collide with the finder patterns.
    let coords = alignment_coords(version);
    if !coords.is_empty() {
        let last = *coords.last().unwrap_or(&6) as isize;
        for &cr in coords {
            for &cc in coords {
                let (cr, cc) = (cr as isize, cc as isize);
                if (cr == 6 && cc == 6) || (cr == 6 && cc == last) || (cr == last && cc == 6) {
                    continue;
                }
                draw_alignment(modules, is_fn, cr, cc, size);
            }
        }
    }

    // Version information block for versions 7 and above.
    if version >= 7 {
        draw_version_bits(modules, is_fn, version, size);
    }

    // Placeholder format bits (overwritten once the mask is chosen).
    draw_format_bits(modules, is_fn, 0, size);
}

fn draw_alignment(modules: &mut [bool], is_fn: &mut [bool], cr: isize, cc: isize, size: usize) {
    let limit = size as isize;
    for dy in -2..=2isize {
        for dx in -2..=2isize {
            let r = cr + dy;
            let c = cc + dx;
            if r >= 0 && r < limit && c >= 0 && c < limit {
                let dark = dx.abs().max(dy.abs()) != 1;
                set_fn(modules, is_fn, r as usize, c as usize, size, dark);
            }
        }
    }
}

fn draw_finder(modules: &mut [bool], is_fn: &mut [bool], cr: isize, cc: isize, size: usize) {
    let limit = size as isize;
    for dy in -4..=4isize {
        for dx in -4..=4isize {
            let r = cr + dy;
            let c = cc + dx;
            if r >= 0 && r < limit && c >= 0 && c < limit {
                let dist = dx.abs().max(dy.abs());
                set_fn(
                    modules,
                    is_fn,
                    r as usize,
                    c as usize,
                    size,
                    dist != 2 && dist != 4,
                );
            }
        }
    }
}

fn draw_version_bits(modules: &mut [bool], is_fn: &mut [bool], version: usize, size: usize) {
    let data = version as u32;
    let mut rem = data;
    for _ in 0..12 {
        rem = (rem << 1) ^ ((rem >> 11) * 0x1F25);
    }
    let bits = (data << 12) | (rem & 0x0FFF);

    for i in 0..18usize {
        let dark = ((bits >> i) & 1) != 0;
        let r = i / 3;
        let c = i % 3 + size - 11;
        set_fn(modules, is_fn, r, c, size, dark);
        set_fn(modules, is_fn, c, r, size, dark);
    }
}

fn draw_format_bits(modules: &mut [bool], is_fn: &mut [bool], mask: u8, size: usize) {
    // ECC level L = 0b01.
    let data: u32 = (0b01 << 3) | (mask as u32);
    let mut rem = data;
    for _ in 0..10 {
        rem = (rem << 1) ^ ((rem >> 9) * 0x537);
    }
    let bits = ((data << 10) | (rem & 0x3FF)) ^ 0x5412;

    for i in 0..=5usize {
        set_fn(modules, is_fn, i, 8, size, ((bits >> i) & 1) != 0);
    }
    set_fn(modules, is_fn, 7, 8, size, ((bits >> 6) & 1) != 0);
    set_fn(modules, is_fn, 8, 8, size, ((bits >> 7) & 1) != 0);
    set_fn(modules, is_fn, 8, 7, size, ((bits >> 8) & 1) != 0);
    for i in 9..15usize {
        set_fn(modules, is_fn, 8, 14 - i, size, ((bits >> i) & 1) != 0);
    }
    for i in 0..8usize {
        set_fn(
            modules,
            is_fn,
            8,
            size - 1 - i,
            size,
            ((bits >> i) & 1) != 0,
        );
    }
    for i in 8..15usize {
        set_fn(
            modules,
            is_fn,
            size - 15 + i,
            8,
            size,
            ((bits >> i) & 1) != 0,
        );
    }
    // Permanently dark module.
    set_fn(modules, is_fn, size - 8, 8, size, true);
}

fn draw_codewords(modules: &mut [bool], is_fn: &[bool], all_cw: &[u8], size: usize) {
    let mut i = 0usize;
    let total_bits = all_cw.len() * 8;
    let mut right = (size - 1) as isize;
    while right >= 1 {
        if right == 6 {
            right = 5;
        }
        for vert in 0..size {
            for j in 0..2isize {
                let c = (right - j) as usize;
                let upward = ((right + 1) & 2) == 0;
                let r = if upward { size - 1 - vert } else { vert };
                let idx = r * size + c;
                if !is_fn[idx] && i < total_bits {
                    modules[idx] = ((all_cw[i >> 3] >> (7 - (i & 7))) & 1) != 0;
                    i += 1;
                }
            }
        }
        right -= 2;
    }
}

fn apply_mask(modules: &mut [bool], is_fn: &[bool], mask: u8, size: usize) {
    for r in 0..size {
        for c in 0..size {
            let idx = r * size + c;
            if is_fn[idx] {
                continue;
            }
            let invert = match mask {
                0 => (r + c) % 2 == 0,
                1 => r % 2 == 0,
                2 => c % 3 == 0,
                3 => (r + c) % 3 == 0,
                4 => (r / 2 + c / 3) % 2 == 0,
                5 => (r * c) % 2 + (r * c) % 3 == 0,
                6 => ((r * c) % 2 + (r * c) % 3) % 2 == 0,
                _ => ((r + c) % 2 + (r * c) % 3) % 2 == 0,
            };
            if invert {
                modules[idx] = !modules[idx];
            }
        }
    }
}

fn calculate_penalty(modules: &[bool], size: usize) -> usize {
    let mut penalty = 0usize;

    for r in 0..size {
        let mut run_len = 1usize;
        for c in 1..size {
            if modules[r * size + c] == modules[r * size + c - 1] {
                run_len += 1;
                if run_len == 5 {
                    penalty += 3;
                } else if run_len > 5 {
                    penalty += 1;
                }
            } else {
                run_len = 1;
            }
        }
    }
    for c in 0..size {
        let mut run_len = 1usize;
        for r in 1..size {
            if modules[r * size + c] == modules[(r - 1) * size + c] {
                run_len += 1;
                if run_len == 5 {
                    penalty += 3;
                } else if run_len > 5 {
                    penalty += 1;
                }
            } else {
                run_len = 1;
            }
        }
    }

    // 2x2 blocks of the same colour.
    for r in 0..size.saturating_sub(1) {
        for c in 0..size.saturating_sub(1) {
            let v = modules[r * size + c];
            if v == modules[r * size + c + 1]
                && v == modules[(r + 1) * size + c]
                && v == modules[(r + 1) * size + c + 1]
            {
                penalty += 3;
            }
        }
    }
    penalty
}
