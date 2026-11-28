//! Hash-chain match finder: for every position, the longest match (length
//! and distance) starting there, up to 258 bytes and a 32 KiB window.
//!
//! The finder is the part that decides whether the optimal parse beats
//! zlib: a weak finder (short chains) misses the long matches the DP needs.
//! It uses a 15-bit hash table of 3-byte sequences, chains of previous
//! positions, a 1024-entry chain cap that shrinks when a good match is
//! already in hand, and a shifted-match seed — the match at the previous
//! position, moved one byte forward, is a valid match here, so the chain
//! only has to beat it. Matches are compared 8 bytes at a time.

use alloc::vec::Vec;
use alloc::vec;

const HASH_BITS: usize = 15;
const HASH_SIZE: usize = 1 << HASH_BITS;
const MAX_MATCH: usize = 258;
const MAX_DIST: usize = 32768;
const MAX_CHAIN: usize = 2048;
/// A match this long shrinks the chain search to a quarter.
const GOOD_LENGTH: usize = 32;
/// A match this long shrinks it to a sixteenth.
const NICE_LENGTH: usize = 128;

/// The 3-byte hash: a multiplicative mix, top HASH_BITS bits.
#[inline]
fn hash3(data: &[u8], i: usize) -> usize {
    let v = ((data[i] as u32) << 16) | ((data[i + 1] as u32) << 8) | (data[i + 2] as u32);
    ((v.wrapping_mul(0x9E37_79B1) >> (32 - HASH_BITS)) as usize) & (HASH_SIZE - 1)
}

/// Match length of data[j..] against data[i..], at most `limit` bytes.
/// Compares 8 bytes at a time; `limit` is at most n - i, so every u64 read
/// stays inside the input.
#[inline]
fn match_length(data: &[u8], i: usize, j: usize, limit: usize) -> usize {
    let mut len = 0;
    while len + 8 <= limit {
        let a = unsafe { core::ptr::read_unaligned(data.as_ptr().add(i + len) as *const u64) };
        let b = unsafe { core::ptr::read_unaligned(data.as_ptr().add(j + len) as *const u64) };
        let xor = a ^ b;
        if xor == 0 {
            len += 8;
        } else {
            len += (xor.trailing_zeros() / 8) as usize;
            return len;
        }
    }
    while len < limit && data[i + len] == data[j + len] {
        len += 1;
    }
    len
}

/// The longest match at every position: `lens[i]` is its length (0 when
/// under 3) and `dists[i]` its distance. Positions are scanned in order,
/// each inserted into its hash chain before the chain is walked.
pub fn find_matches(data: &[u8]) -> (Vec<u16>, Vec<u16>) {
    let n = data.len();
    let mut lens = vec![0u16; n];
    let mut dists = vec![0u16; n];
    if n < 3 {
        return (lens, dists);
    }
    let mut head = vec![-1i32; HASH_SIZE];
    let mut prev = vec![-1i32; n];

    for i in 0..n {
        if i + 3 > n {
            break;
        }
        let h = hash3(data, i);
        let cand = head[h];
        prev[i] = cand;
        head[h] = i as i32;

        // Seed from the previous position's match, shifted one byte: if the
        // match at i-1 had length L at distance d, then i has a match of
        // length L-1 at the same distance. The chain only has to beat it.
        let mut best = 0usize;
        let mut best_dist = 0usize;
        if i > 0 {
            let pl = lens[i - 1] as usize;
            if pl >= 2 {
                best = pl - 1;
                best_dist = dists[i - 1] as usize;
            }
        }
        let max_possible = MAX_MATCH.min(n - i);
        if best >= max_possible {
            lens[i] = best as u16;
            dists[i] = best_dist as u16;
            continue;
        }
        // Chain cap: a good seed means a short search is enough.
        let mut chain_limit = MAX_CHAIN;
        if best >= NICE_LENGTH {
            chain_limit = 64;
        } else if best >= GOOD_LENGTH {
            chain_limit = 256;
        }
        let mut tried = 0usize;
        let mut c = cand;
        while c >= 0 && tried < chain_limit {
            let j = c as usize;
            let dist = i - j;
            if dist > MAX_DIST {
                break; // Older candidates are only further away.
            }
            tried += 1;
            c = prev[j];
            // To beat `best`, the candidate must agree at byte `best` (and
            // at `best - 1` when best > 0); anything else cannot help.
            if data[j + best] != data[i + best] {
                continue;
            }
            if best > 0 && data[j + best - 1] != data[i + best - 1] {
                continue;
            }
            let len = match_length(data, i, j, max_possible);
            if len > best {
                best = len;
                best_dist = dist;
                if best >= max_possible {
                    break;
                }
                if best >= NICE_LENGTH {
                    chain_limit = 64;
                } else if best >= GOOD_LENGTH {
                    chain_limit = 256;
                }
            }
        }
        if best >= 3 {
            lens[i] = best as u16;
            dists[i] = best_dist as u16;
        }
    }
    (lens, dists)
}
