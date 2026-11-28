//! Optimal parse: for one block, the cheapest path from its start to its
//! end, where a step is a literal or a match, priced by the current Huffman
//! bit costs. One length candidate per length-code bucket (the longest
//! length in the bucket: same code cost, most progress). The parse is
//! iterated — each pass rebuilds the Huffman lengths from the parse's own
//! frequencies and re-parses — which is where most of the gain over a
//! single fixed-cost pass comes from.

use crate::emit::Op;
use crate::tables::*;
use alloc::vec::Vec;
use alloc::vec;

/// Parse one block [start, end) of `data` under `lit_cost` / `dist_cost`,
/// using the global match arrays. Returns the ops and the parse's bit cost
/// (without the end-of-block symbol).
pub fn parse_block(
    data: &[u8],
    match_len: &[u16],
    match_dist: &[u16],
    start: usize,
    end: usize,
    lit_cost: &[u32; 288],
    dist_cost: &[u32; 30],
) -> (Vec<Op>, u32) {
    let m = end - start;
    let inf = u32::MAX / 2;
    let mut cost = vec![inf; m + 1];
    let mut prev_pos = vec![0u32; m + 1];
    let mut prev_len = vec![0u16; m + 1];
    let mut prev_dist = vec![0u16; m + 1];
    cost[0] = 0;

    for i in 0..m {
        let ci = cost[i];
        if ci == inf {
            continue;
        }
        // Literal.
        let b = data[start + i] as usize;
        let lc = ci + lit_cost[b];
        if lc < cost[i + 1] {
            cost[i + 1] = lc;
            prev_pos[i + 1] = i as u32;
            prev_len[i + 1] = 0;
            prev_dist[i + 1] = 0;
        }
        // Matches: one candidate per length-code bucket. A match may not
        // run past the block's end (its source may be in an earlier block,
        // but the bytes it covers are this block's).
        let lmax = (match_len[start + i] as usize).min(m - i);
        if lmax >= 3 {
            let d = match_dist[start + i];
            let dc = dist_code(d);
            let dcost = dist_cost[dc] + DIST_EXTRA[dc] as u32;
            // Walk the length codes whose base is within reach.
            for code in 0..29 {
                let base = LENGTH_BASE[code] as usize;
                if base > lmax {
                    break;
                }
                let l_cand = lmax.min(length_code_max(code) as usize);
                let total = ci + lit_cost[257 + code] + LENGTH_EXTRA[code] as u32 + dcost;
                let j = i + l_cand;
                if total < cost[j] {
                    cost[j] = total;
                    prev_pos[j] = i as u32;
                    prev_len[j] = l_cand as u16;
                    prev_dist[j] = d;
                }
            }
        }
    }

    // Backtrack from m to 0.
    let mut ops: Vec<Op> = Vec::new();
    let mut pos = m;
    while pos > 0 {
        let from = prev_pos[pos] as usize;
        let len = prev_len[pos];
        if len == 0 {
            ops.push(Op::Literal(data[start + from]));
        } else {
            ops.push(Op::Match { len, dist: prev_dist[pos] });
        }
        pos = from;
    }
    ops.reverse();
    (ops, cost[m])
}

/// The bit cost of an op list under `lit_cost` / `dist_cost` (no EOB).
pub fn ops_cost(ops: &[Op], lit_cost: &[u32; 288], dist_cost: &[u32; 30]) -> u32 {
    let mut total = 0u32;
    for op in ops {
        match *op {
            Op::Literal(b) => total += lit_cost[b as usize],
            Op::Match { len, dist: d } => {
                let lc = length_code(len);
                total += lit_cost[257 + lc] + LENGTH_EXTRA[lc] as u32;
                let dc = dist_code(d);
                total += dist_cost[dc] + DIST_EXTRA[dc] as u32;
            }
        }
    }
    total
}
