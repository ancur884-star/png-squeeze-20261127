//! DEFLATE block emission: a bit writer (bits go in LSB-first), dynamic
//! Huffman headers with RLE of the code lengths, and fixed-Huffman blocks.
//! A block is emitted both ways and the smaller kept.

use crate::huffman::{build_lengths, canonical_codes, reverse_bits};
use crate::tables::*;
use alloc::vec::Vec;
use alloc::vec;

/// One parsed operation: a literal byte, or a match (length, distance).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Literal(u8),
    Match { len: u16, dist: u16 },
}

/// Bits accumulate here LSB-first: `write_bits(v, n)` appends the low n
/// bits of v, lowest first.
pub struct BitWriter {
    pub out: Vec<u8>,
    bit_buf: u32,
    bit_count: u32,
}

impl BitWriter {
    pub fn new() -> Self {
        BitWriter { out: Vec::new(), bit_buf: 0, bit_count: 0 }
    }

    #[inline]
    pub fn write_bits(&mut self, value: u32, count: u8) {
        debug_assert!(count <= 16);
        self.bit_buf |= value << self.bit_count;
        self.bit_count += count as u32;
        while self.bit_count >= 8 {
            self.out.push((self.bit_buf & 0xff) as u8);
            self.bit_buf >>= 8;
            self.bit_count -= 8;
        }
    }

    /// Write a Huffman code (already bit-reversed) of `len` bits.
    #[inline]
    pub fn write_code(&mut self, code: u32, len: u8) {
        self.write_bits(code, len);
    }

    /// Flush to a byte boundary (pad with zero bits).
    pub fn align(&mut self) {
        if self.bit_count > 0 {
            self.out.push((self.bit_buf & 0xff) as u8);
            self.bit_buf = 0;
            self.bit_count = 0;
        }
    }

    pub fn into_bytes(mut self) -> Vec<u8> {
        self.align();
        self.out
    }

    pub fn bit_len(&self) -> usize {
        self.out.len() * 8 + self.bit_count as usize
    }

    /// Append another writer's bits (its complete bytes, then its partial
    /// byte) into this one, preserving the exact bit sequence.
    pub fn append(&mut self, other: &BitWriter) {
        for &b in &other.out {
            self.write_bits(b as u32, 8);
        }
        if other.bit_count > 0 {
            self.write_bits(other.bit_buf, other.bit_count as u8);
        }
    }
}

/// Frequencies of the literal/length and distance symbols an op list uses
/// (EOB, symbol 256, counted once).
pub fn op_frequencies(ops: &[Op]) -> ([u32; 288], [u32; 30]) {
    let mut lit = [0u32; 288];
    let mut dist = [0u32; 30];
    for op in ops {
        match *op {
            Op::Literal(b) => lit[b as usize] += 1,
            Op::Match { len, dist: d } => {
                lit[257 + length_code(len)] += 1;
                dist[dist_code(d)] += 1;
            }
        }
    }
    lit[256] = 1;
    (lit, dist)
}

/// RLE of a code-length list into (symbol, extra value) pairs: 16 repeats
/// the previous length 3-6 times (extra = repeats - 3), 17 repeats zero
/// 3-10 times (extra = repeats - 3), 18 repeats zero 11-138 times
/// (extra = repeats - 11). Other symbols are literal lengths (extra 0).
fn rle_lengths(lengths: &[u8]) -> Vec<(u8, u8)> {
    let mut out: Vec<(u8, u8)> = Vec::new();
    let mut i = 0;
    while i < lengths.len() {
        let v = lengths[i];
        if v == 0 {
            let mut run = 1;
            while i + run < lengths.len() && lengths[i + run] == 0 {
                run += 1;
            }
            let mut left = run;
            while left >= 11 {
                let take = left.min(138);
                out.push((18, (take - 11) as u8));
                left -= take;
            }
            if left >= 3 {
                out.push((17, (left - 3) as u8));
                left = 0;
            }
            while left > 0 {
                out.push((0, 0));
                left -= 1;
            }
            i += run;
        } else {
            out.push((v, 0));
            let mut run = 1;
            while i + run < lengths.len() && lengths[i + run] == v {
                run += 1;
            }
            let mut left = run - 1;
            while left >= 3 {
                let take = left.min(6);
                out.push((16, (take - 3) as u8));
                left -= take;
            }
            while left > 0 {
                out.push((v, 0));
                left -= 1;
            }
            i += run;
        }
    }
    out
}

/// The extra bits a code-length RLE symbol carries (16: 2, 17: 3, 18: 7).
fn cl_extra(sym: u8) -> u8 {
    match sym {
        16 => 2,
        17 => 3,
        18 => 7,
        _ => 0,
    }
}

/// Emit one dynamic-Huffman block into `w` (`is_final` sets BFINAL). The
/// lengths are built from the ops' own frequencies. Blocks are packed
/// back-to-back in the bit stream, so this never aligns to a byte.
pub fn emit_dynamic(w: &mut BitWriter, ops: &[Op], is_final: bool) {
    let (lit_freq, dist_freq) = op_frequencies(ops);
    let lit_lengths = build_lengths(&lit_freq, MAX_BITS);
    let mut dist_lengths = build_lengths(&dist_freq, MAX_BITS);
    // A block with no matches has no distance symbol at all; DEFLATE still
    // wants one distance code, so give code 0 a length of 1.
    if dist_freq.iter().all(|&f| f == 0) {
        dist_lengths = vec![0u8; 30];
        dist_lengths[0] = 1;
    }
    // HLIT/HDIST: one past the last nonzero length (EOB at 256 always keeps
    // HLIT at 257 or more). A zero gap inside the range does not trim it.
    let mut hlit = 257;
    for (i, &l) in lit_lengths.iter().enumerate() {
        if l != 0 && i + 1 > hlit {
            hlit = i + 1;
        }
    }
    let mut hdist = 1;
    for (i, &l) in dist_lengths.iter().enumerate() {
        if l != 0 && i + 1 > hdist {
            hdist = i + 1;
        }
    }
    // The RLE symbols for the lit/len lengths (hlit of them) and the dist
    // lengths (hdist of them).
    let mut all_lengths: Vec<u8> = Vec::with_capacity(hlit + hdist);
    all_lengths.extend_from_slice(&lit_lengths[..hlit]);
    all_lengths.extend_from_slice(&dist_lengths[..hdist]);
    let rle = rle_lengths(&all_lengths);
    let mut cl_freq = [0u32; 19];
    for &(s, _) in &rle {
        cl_freq[s as usize] += 1;
    }
    let cl_lengths = build_lengths(&cl_freq, MAX_CL_BITS);
    // HCLEN: the number of code-length lengths written (4..=19), trimmed so
    // the last one written is nonzero.
    let mut hclen = 19;
    while hclen > 4 && cl_lengths[CL_ORDER[hclen - 1]] == 0 {
        hclen -= 1;
    }
    let cl_codes = canonical_codes(&cl_lengths);
    let lit_codes = canonical_codes(&lit_lengths);
    let dist_codes = canonical_codes(&dist_lengths);

    w.write_bits(if is_final { 1 } else { 0 }, 1);
    w.write_bits(2, 2); // BTYPE = 10 (dynamic)
    w.write_bits((hlit - 257) as u32, 5);
    w.write_bits((hdist - 1) as u32, 5);
    w.write_bits((hclen - 4) as u32, 4);
    for k in 0..hclen {
        w.write_bits(cl_lengths[CL_ORDER[k]] as u32, 3);
    }
    // The RLE symbols, each with its code-length code and extra bits.
    for &(sym, extra_val) in &rle {
        let (code, len) = cl_codes[sym as usize];
        w.write_code(code, len);
        let extra = cl_extra(sym);
        if extra > 0 {
            w.write_bits(extra_val as u32, extra);
        }
    }
    // The ops.
    for op in ops {
        match *op {
            Op::Literal(b) => {
                let (code, len) = lit_codes[b as usize];
                w.write_code(code, len);
            }
            Op::Match { len, dist: d } => {
                let lc = length_code(len);
                let (code, clen) = lit_codes[257 + lc];
                w.write_code(code, clen);
                w.write_bits((len - LENGTH_BASE[lc]) as u32, LENGTH_EXTRA[lc]);
                let dc = dist_code(d);
                let (dcode, dlen) = dist_codes[dc];
                w.write_code(dcode, dlen);
                w.write_bits((d - DIST_BASE[dc]) as u32, DIST_EXTRA[dc]);
            }
        }
    }
    // End of block.
    let (code, len) = lit_codes[256];
    w.write_code(code, len);
}

/// Emit one fixed-Huffman block into `w`.
pub fn emit_fixed(w: &mut BitWriter, ops: &[Op], is_final: bool) {
    w.write_bits(if is_final { 1 } else { 0 }, 1);
    w.write_bits(1, 2); // BTYPE = 01 (fixed)
    for op in ops {
        match *op {
            Op::Literal(b) => {
                let sym = b as usize;
                let len = fixed_lit_len(sym);
                let code = fixed_code(sym, len);
                w.write_code(code, len);
            }
            Op::Match { len, dist: d } => {
                let lc = length_code(len);
                let sym = 257 + lc;
                let len_bits = fixed_lit_len(sym);
                w.write_code(fixed_code(sym, len_bits), len_bits);
                w.write_bits((len - LENGTH_BASE[lc]) as u32, LENGTH_EXTRA[lc]);
                let dc = dist_code(d);
                w.write_code(reverse_bits(dc as u32, 5), 5);
                w.write_bits((d - DIST_BASE[dc]) as u32, DIST_EXTRA[dc]);
            }
        }
    }
    // EOB (256) is 7 bits, code 0.
    w.write_code(0, 7);
}

/// A fixed-Huffman code value (bit-reversed, ready to write): canonical
/// codes for the fixed lengths.
fn fixed_code(sym: usize, len: u8) -> u32 {
    // The fixed table's canonical codes, computed directly:
    // 0-143: 8 bits, codes 0x30..0xBF; 144-255: 9 bits, 0x190..0x1FF;
    // 256-279: 7 bits, 0..23; 280-287: 8 bits, 0xC0..0xC7.
    let code: u32 = match sym {
        0..=143 => 0x30 + sym as u32,
        144..=255 => 0x190 + (sym as u32 - 144),
        256..=279 => sym as u32 - 256,
        _ => 0xC0 + (sym as u32 - 280),
    };
    reverse_bits(code, len)
}
