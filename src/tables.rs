//! DEFLATE's fixed tables: length codes, distance codes, and the fixed
//! Huffman costs. All values are from the DEFLATE specification (RFC 1951).

/// Length-code bases (codes 257..=285), in code order.
pub const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];

/// Length-code extra bits (codes 257..=285), in code order.
pub const LENGTH_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];

/// Distance-code bases (codes 0..=29), in code order.
pub const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];

/// Distance-code extra bits (codes 0..=29), in code order.
pub const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

/// The largest length a length code stands for (base + 2^extra - 1), except
/// code 27 (227-257: the extra value 31 would also read as 258, which is
/// code 28's length alone, so it is never emitted) and code 28 (258).
pub fn length_code_max(code: usize) -> u16 {
    if code == 28 {
        258
    } else if code == 27 {
        257
    } else {
        LENGTH_BASE[code] + ((1u16 << LENGTH_EXTRA[code]) - 1)
    }
}

/// The length code a length belongs to (0..=28, meaning codes 257..=285).
pub fn length_code(len: u16) -> usize {
    // Linear scan from the top: 29 entries, and this is called rarely
    // enough (once per candidate) that a scan is fine.
    let mut code = 28;
    while code > 0 && LENGTH_BASE[code] > len {
        code -= 1;
    }
    code
}

/// The distance code a distance belongs to (0..=29).
pub fn dist_code(dist: u16) -> usize {
    let mut code = 29;
    while code > 0 && DIST_BASE[code] > dist {
        code -= 1;
    }
    code
}

/// The fixed Huffman bit lengths for literal/length symbols 0..=287.
pub fn fixed_lit_len(sym: usize) -> u8 {
    match sym {
        0..=143 => 8,
        144..=255 => 9,
        256..=279 => 7,
        _ => 8,
    }
}

/// The fixed Huffman bit length for every distance symbol: 5.
pub const FIXED_DIST_LEN: u8 = 5;

/// The code-length code's symbol order (the order the dynamic header writes
/// the 19 code-length lengths in).
pub const CL_ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

/// Maximum code length for literal/length and distance codes.
pub const MAX_BITS: usize = 15;
/// Maximum code length for the code-length code.
pub const MAX_CL_BITS: usize = 7;
