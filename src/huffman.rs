//! Length-limited Huffman codes: build optimal code lengths from symbol
//! frequencies (heap-built tree, with a greedy repair when a length would
//! exceed the limit), then assign canonical codes.
//!
//! The repair is deliberately simple and verifiable: lengths are capped at
//! the limit, which pushes the Kraft sum over 1, and the least-frequent
//! symbols still below the limit are lengthened one bit at a time until the
//! Kraft sum is back to at most 1. The repair can overshoot below 1, so a
//! completion step then shortens the longest code until the Kraft sum is
//! exactly 1 — zlib's inflate rejects an incomplete code (for the
//! code-length code outright, and for the lit/len and dist codes unless
//! there is a single code), so completeness is not optional. Any set of
//! lengths with Kraft sum exactly 1 is a valid complete prefix code, and
//! canonical codes can be assigned to it. The overflow case is rare here
//! (the symbol distributions are fairly flat), so the repair's small
//! suboptimality does not matter.

use alloc::collections::BinaryHeap;
use alloc::vec::Vec;
use alloc::vec;
use core::cmp::Reverse;

/// Build code lengths (0 for unused symbols) from frequencies, each length
/// at most `max_bits`. Deterministic: ties in the heap break by node id.
pub fn build_lengths(freqs: &[u32], max_bits: usize) -> Vec<u8> {
    let n = freqs.len();
    let mut lengths = vec![0u8; n];
    let symbols: Vec<usize> = (0..n).filter(|&i| freqs[i] > 0).collect();
    if symbols.is_empty() {
        return lengths;
    }
    if symbols.len() == 1 {
        lengths[symbols[0]] = 1;
        return lengths;
    }

    // Huffman tree: leaves are symbols (node id = symbol index), internal
    // nodes get fresh ids. Each heap entry is (frequency, node id); the
    // smallest frequency — then the smallest id — is popped first.
    // nodes[id] = (left child id, right child id); leaves have None children.
    let mut nodes: Vec<(Option<usize>, Option<usize>)> = (0..n).map(|_| (None, None)).collect();
    let mut heap: BinaryHeap<Reverse<(u32, usize)>> = BinaryHeap::new();
    for &s in &symbols {
        heap.push(Reverse((freqs[s], s)));
    }
    let mut next_id = n;
    while heap.len() > 1 {
        let Reverse((f1, a)) = heap.pop().unwrap();
        let Reverse((f2, b)) = heap.pop().unwrap();
        nodes.push((Some(a), Some(b)));
        heap.push(Reverse((f1 + f2, next_id)));
        next_id += 1;
    }
    let root = heap.pop().unwrap().0 .1;

    // Depths by walking the tree.
    let mut stack = vec![(root, 0u8)];
    while let Some((id, depth)) = stack.pop() {
        let (l, r) = nodes[id];
        match (l, r) {
            (Some(a), Some(b)) => {
                stack.push((a, depth + 1));
                stack.push((b, depth + 1));
            }
            _ => {
                lengths[id] = depth;
            }
        }
    }

    // Repair when a length exceeds the limit.
    let max_len = *lengths.iter().max().unwrap();
    if max_len as usize <= max_bits {
        return lengths;
    }
    // Cap at the limit, then lengthen the least-frequent symbols still
    // below it until the Kraft sum (in units of 2^-max_bits) is at most
    // 2^max_bits. Each lengthening of a symbol at length b removes
    // 2^(max_bits - b - 1) units, so the loop always makes progress.
    for l in lengths.iter_mut() {
        if *l > max_bits as u8 {
            *l = max_bits as u8;
        }
    }
    let mut kraft: u64 = lengths
        .iter()
        .filter(|&&l| l > 0)
        .map(|&l| 1u64 << (max_bits - l as usize))
        .sum();
    let limit = 1u64 << max_bits;
    // Symbols sorted by frequency ascending, then by index: the order the
    // repair lengthens in.
    let mut order: Vec<usize> = symbols.clone();
    order.sort_by_key(|&s| (freqs[s], s));
    let mut idx = 0;
    while kraft > limit {
        // Find the next symbol in the order that is still below the limit.
        // The order is scanned cyclically; a symbol lengthened once may be
        // lengthened again when the scan comes back to it.
        let mut advanced = false;
        for _ in 0..order.len() {
            let s = order[idx % order.len()];
            idx += 1;
            if (lengths[s] as usize) < max_bits {
                let b = lengths[s] as usize;
                lengths[s] += 1;
                kraft -= 1u64 << (max_bits - b - 1);
                advanced = true;
                break;
            }
        }
        if !advanced {
            // Every used symbol is at the limit; the Kraft sum is then the
            // number of used symbols, which is below 2^max_bits for every
            // alphabet here, so this cannot happen.
            break;
        }
    }
    // Completion: the repair can overshoot below 1, leaving an incomplete
    // code, and zlib's inflate rejects an incomplete code — for the
    // code-length code outright, and for the lit/len and dist codes unless
    // there is a single code. So shorten the longest code one bit at a
    // time until the Kraft sum is exactly 1. Shortening the longest code
    // (length L) raises the sum by 2^(max_bits - L), and that power of two
    // always divides the deficit (every term of the Kraft sum is a
    // multiple of it), so it lands on exactly 1 and never overshoots.
    while kraft < limit {
        let mut longest = symbols[0];
        for &s in &symbols {
            if lengths[s] > lengths[longest] {
                longest = s;
            }
        }
        let l = lengths[longest] as usize;
        // At least two symbols are used and the repair ran, so the longest
        // length is at least 2; shortening it is safe.
        debug_assert!(l >= 2);
        lengths[longest] -= 1;
        kraft += 1u64 << (max_bits - l);
    }
    lengths
}

/// Reverse the low `len` bits of `code` (DEFLATE writes Huffman codes with
/// their bits reversed).
pub fn reverse_bits(code: u32, len: u8) -> u32 {
    let mut rev = 0u32;
    let mut c = code;
    for _ in 0..len {
        rev = (rev << 1) | (c & 1);
        c >>= 1;
    }
    rev
}

/// Canonical codes from lengths: for each symbol, (bit-reversed code, bit
/// length); (0, 0) for unused symbols.
pub fn canonical_codes(lengths: &[u8]) -> Vec<(u32, u8)> {
    let max_len = lengths.iter().copied().max().unwrap_or(0) as usize;
    let mut bl_count = vec![0u32; max_len + 1];
    for &l in lengths {
        if l > 0 {
            bl_count[l as usize] += 1;
        }
    }
    let mut next_code = vec![0u32; max_len + 1];
    let mut code = 0u32;
    for bits in 1..=max_len {
        code = (code + bl_count[bits - 1]) << 1;
        next_code[bits] = code;
    }
    let mut out = vec![(0u32, 0u8); lengths.len()];
    for (sym, &len) in lengths.iter().enumerate() {
        if len > 0 {
            let c = next_code[len as usize];
            next_code[len as usize] += 1;
            out[sym] = (reverse_bits(c, len), len);
        }
    }
    out
}

/// The bit cost of a symbol under `lengths` (its code length, 0 if unused).
#[inline]
pub fn cost_of(lengths: &[u8], sym: usize) -> u32 {
    lengths[sym] as u32
}
