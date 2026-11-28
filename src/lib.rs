//! PNG Squeeze — Rust/WASM optimal-parse DEFLATE encoder.
//!
//! The entry keeps the JS screen (colour types and per-row filters, which
//! are already thorough) and replaces only the final DEFLATE stage with
//! this encoder: a hash-chain match finder, a shortest-path optimal parse
//! iterated over Huffman costs, block splitting, and dynamic/fixed block
//! emission. The output is a complete zlib stream, so main.ts drops it
//! straight into the PNG's IDAT.
//!
//! `#![no_std]` with a bump allocator on wasm32 (mirroring the Diff Speed
//! solver), so the .wasm stays small enough to embed as base64. On other
//! targets it builds with std, which is how the native test harness runs
//! it. Deterministic: no randomness, no time, no environment reads, no
//! hash maps with random state; the same input bytes always write the same
//! output bytes. Any failure (allocation failure, or a panic, which traps)
//! makes `deflate_zlib` return 0, and main.ts falls back to the JS encoder,
//! so the entry always answers.
//!
//! Build (rustc/cargo 1.100.1):
//!   cargo build --release --target wasm32-unknown-unknown
//! The .wasm is embedded as base64 in entry/wasm.mjs; main.ts instantiates
//! it and calls `deflate_zlib` per image.

#![cfg_attr(target_arch = "wasm32", no_std)]

extern crate alloc;

mod dp;
mod emit;
mod huffman;
mod matcher;
mod tables;

use alloc::vec::Vec;
use tables::*;

#[cfg(target_arch = "wasm32")]
use core::alloc::{GlobalAlloc, Layout};
#[cfg(target_arch = "wasm32")]
use core::panic::PanicInfo;

// ---------------------------------------------------------------------------
// Bump allocator (wasm32 only). It never frees; the driver encodes eight
// images, so the few tens of MB it grows to are far inside the 512 MB
// container limit.
// ---------------------------------------------------------------------------

#[cfg(target_arch = "wasm32")]
extern "C" {
    static __heap_base: u8;
}

#[cfg(target_arch = "wasm32")]
static mut HEAP_PTR: usize = 0;
#[cfg(target_arch = "wasm32")]
static mut HEAP_END: usize = 0;

#[cfg(target_arch = "wasm32")]
struct BumpAlloc;

#[cfg(target_arch = "wasm32")]
unsafe impl GlobalAlloc for BumpAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let size = layout.size();
        if size == 0 {
            return 8 as *mut u8;
        }
        let align = layout.align();
        if HEAP_PTR == 0 {
            HEAP_PTR = &__heap_base as *const u8 as usize;
            HEAP_END = HEAP_PTR;
        }
        let mask = align - 1;
        let ptr = (HEAP_PTR + mask) & !mask;
        let end = ptr + size;
        if end > HEAP_END {
            let need = end - HEAP_END;
            let mut pages = (need + 0xFFFF) >> 16;
            if pages < 256 {
                pages = 256;
            }
            if core::arch::wasm32::memory_grow(0, pages) == usize::MAX {
                return core::ptr::null_mut();
            }
            HEAP_END += pages << 16;
        }
        HEAP_PTR = end;
        ptr as *mut u8
    }

    unsafe fn dealloc(&self, _ptr: *mut u8, _layout: Layout) {}
}

#[cfg(target_arch = "wasm32")]
#[global_allocator]
static ALLOCATOR: BumpAlloc = BumpAlloc;

#[cfg(target_arch = "wasm32")]
#[panic_handler]
fn panic_handler(_: &PanicInfo) -> ! {
    core::arch::wasm32::unreachable()
}

// ---------------------------------------------------------------------------
// Encoder options (tuned by measurement; see work/notes.md).
// ---------------------------------------------------------------------------

/// Largest block the DP parses at once (bytes of input). Each block gets
/// its own Huffman tables; smaller blocks track local statistics better
/// but pay a dynamic header each. Measured on the practice set (see
/// work/notes.md): 262144 beats 131072 (710,499 vs 709,669 at chain 1024)
/// and 524288/1M are worse again, so 256 KiB is the sweet spot.
pub const BLOCK_MAX: usize = 262144;
/// Optimal-parse iterations per block: the first uses fixed-Huffman costs,
/// the rest use costs from the previous parse's own frequencies.
pub const N_ITER: usize = 3;

// ---------------------------------------------------------------------------
// Adler-32 (the zlib checksum), accumulated in u64 and reduced once.
// ---------------------------------------------------------------------------

fn adler32(data: &[u8]) -> u32 {
    let mut a: u64 = 1;
    let mut b: u64 = 0;
    for &x in data {
        a += x as u64;
        b += a;
    }
    a %= 65521;
    b %= 65521;
    ((b << 16) | a) as u32
}

// ---------------------------------------------------------------------------
// Cost arrays: Huffman lengths turned into DP bit costs. A symbol the
// current parse never uses keeps its fixed cost, never 0 — a zero cost
// would let the DP "emit" that symbol for free and choose a parse whose
// real Huffman lengths are far larger than the model.
// ---------------------------------------------------------------------------

fn lit_costs(lengths: &[u8]) -> [u32; 288] {
    let mut costs = [0u32; 288];
    for (i, c) in costs.iter_mut().enumerate() {
        *c = if lengths[i] > 0 {
            lengths[i] as u32
        } else {
            fixed_lit_len(i) as u32
        };
    }
    costs
}

fn dist_costs(lengths: &[u8]) -> [u32; 30] {
    let mut costs = [0u32; 30];
    for (i, c) in costs.iter_mut().enumerate() {
        *c = if lengths[i] > 0 {
            lengths[i] as u32
        } else {
            FIXED_DIST_LEN as u32
        };
    }
    costs
}

fn fixed_lit_costs() -> [u32; 288] {
    let mut costs = [0u32; 288];
    for (i, c) in costs.iter_mut().enumerate() {
        *c = fixed_lit_len(i) as u32;
    }
    costs
}

fn fixed_dist_costs() -> [u32; 30] {
    [FIXED_DIST_LEN as u32; 30]
}

// ---------------------------------------------------------------------------
// The encoder: match find once for the whole input, then per block parse
// (iterated) and emit the smaller of a dynamic and a fixed block.
// ---------------------------------------------------------------------------

/// The complete zlib stream of `data` (header, DEFLATE blocks, Adler-32),
/// with the default options.
pub fn encode_zlib(data: &[u8]) -> Vec<u8> {
    encode_zlib_opts(data, BLOCK_MAX, N_ITER)
}

/// The complete zlib stream of `data` with explicit options (the native
/// test harness tunes block size and iteration count through these).
pub fn encode_zlib_opts(data: &[u8], block_max: usize, n_iter: usize) -> Vec<u8> {
    let (match_len, match_dist) = matcher::find_matches(data);
    let n = data.len();
    // One bit writer for the whole DEFLATE stream: blocks are packed
    // back-to-back with no byte alignment between them.
    let mut stream = emit::BitWriter::new();
    let mut start = 0;
    while start < n {
        let end = (start + block_max).min(n);
        let is_final = end == n;
        // Optimal-parse iterations.
        let mut lit_cost = fixed_lit_costs();
        let mut dist_cost = fixed_dist_costs();
        let mut ops: Vec<emit::Op> = Vec::new();
        for _ in 0..n_iter {
            let (o, _) =
                dp::parse_block(data, &match_len, &match_dist, start, end, &lit_cost, &dist_cost);
            ops = o;
            let (lf, df) = emit::op_frequencies(&ops);
            let ll = huffman::build_lengths(&lf, MAX_BITS);
            let dl = huffman::build_lengths(&df, MAX_BITS);
            lit_cost = lit_costs(&ll);
            dist_cost = dist_costs(&dl);
        }
        // Emit the block both ways into scratch writers and keep the one
        // with fewer bits.
        let mut dyn_w = emit::BitWriter::new();
        emit::emit_dynamic(&mut dyn_w, &ops, is_final);
        let mut fix_w = emit::BitWriter::new();
        emit::emit_fixed(&mut fix_w, &ops, is_final);
        if dyn_w.bit_len() <= fix_w.bit_len() {
            stream.append(&dyn_w);
        } else {
            stream.append(&fix_w);
        }
        start = end;
    }
    // A zero-length input still needs one (empty) final block.
    if n == 0 {
        emit::emit_fixed(&mut stream, &[], true);
    }
    let deflate = stream.into_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(deflate.len() + 6);
    out.push(0x78);
    out.push(0x9C);
    out.extend_from_slice(&deflate);
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

// ---------------------------------------------------------------------------
// FFI: main.ts writes the filtered bytes into linear memory (via `alloc`),
// calls `deflate_zlib`, and reads the zlib stream back from `out_ptr()` /
// `out_len()`. `deflate_zlib` returns the output length, 0 on failure.
// ---------------------------------------------------------------------------

static mut OUT_PTR: u32 = 0;
static mut OUT_LEN: u32 = 0;

#[no_mangle]
pub extern "C" fn alloc(n: u32) -> u32 {
    #[cfg(target_arch = "wasm32")]
    unsafe {
        ALLOCATOR.alloc(Layout::from_size_align(n as usize, 1).unwrap()) as u32
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = n;
        0
    }
}

#[no_mangle]
pub extern "C" fn deflate_zlib(in_ptr: u32, in_len: u32) -> u32 {
    let input = unsafe { core::slice::from_raw_parts(in_ptr as *const u8, in_len as usize) };
    let out = encode_zlib(input);
    let len = out.len() as u32;
    let boxed = out.into_boxed_slice();
    let ptr = alloc::boxed::Box::leak(boxed).as_mut_ptr() as u32;
    unsafe {
        OUT_PTR = ptr;
        OUT_LEN = len;
    }
    len
}

#[no_mangle]
pub extern "C" fn out_ptr() -> u32 {
    unsafe { OUT_PTR }
}

#[no_mangle]
pub extern "C" fn out_len() -> u32 {
    unsafe { OUT_LEN }
}
