//! The fused interior-payload rounds of the lanes on AVX2.
//!
//! [`fused_rounds`] is the vectorised form of the scalar loop in
//! [`super::lanes_strip`]: the same schedule, the same per-lane bookkeeping
//! and the same records, byte for byte. Only the parts that vectorise without
//! moving the schedule did: the round's input bytes reach the lanes through
//! one `pshufb` (the take mask's bits say which lane takes which byte) and the
//! round's symbols are published with one masked blend into the record strip.
//! Fragment headers, fragment ends, drains, the flushed-fragment zero restore
//! and terminal validation stay in the scalar [`super::Lane::step_slow`],
//! which remains the authority.
//!
//! Ported from the bogdy fork's AVX2 lane loop (`bogdy-engine` branch
//! `engine-v1`, `crates/bogdy-formats/src/bcpack/avx2.rs`, GPL-3.0-or-later),
//! which was ported from readmet3xt-lab/foxhound's `lanes_slice_avx2`
//! (commit `2262afb`, Texbirds) via larp's `dilih-formats` `bcpack/avx2.rs`
//! (commit `e4d8ad75c`). The fork's loop vectorises its own lane model, which
//! carries no per-lane output budget, no drain phase and no terminal checks;
//! this crate's scalar model does, so what is kept here is the fork's
//! mechanism (bit-mask lane state, the scatter, the masked emit), not its
//! state machine. The schedule remains the one the scalar lanes and the
//! goldens pin.
//!
//! The rounds run on AVX2 only where [`on`] says so: the CPU must report AVX2
//! and `LVINUX_BCPACK_SCALAR` must not be `1`.

use super::{Error, Lane, Tables, LOW, NONE, ROUND_BYTES};
use std::arch::x86_64::*;

/// For each 8-lane mask, `SCATTER_SHUF[m][j]` is lane `j`'s rank among the
/// mask's set bits, or `0x80` (a zero byte in `pshufb`) where the bit is
/// clear. A shuffle with it gives the lane whose bit is set the k-th input
/// byte of the round, in lane order.
const SCATTER_SHUF: [[u8; 8]; 256] = {
    let mut table = [[0x80u8; 8]; 256];
    let mut m = 0usize;
    while m < 256 {
        let mut idx = 0u8;
        let mut bit = 0usize;
        while bit < 8 {
            if (m >> bit) & 1 != 0 {
                table[m][bit] = idx;
                idx += 1;
            }
            bit += 1;
        }
        m += 1;
    }
    table
};

/// The lowest `k` set bits of `m` (`k <= 8`): the high-lane group keeps the
/// earliest lanes when the round's eight-byte budget runs out.
#[inline]
fn keep_low_bits(k: u32, m: u32) -> u32 {
    let (mut keep, mut left, mut n) = (0, m, k);
    while n > 0 && left != 0 {
        let low = left & left.wrapping_neg();
        keep |= low;
        left ^= low;
        n -= 1;
    }
    keep
}

/// Whether the AVX2 fused rounds run, read once per process: where the CPU
/// has AVX2, unless `LVINUX_BCPACK_SCALAR=1` forces the scalar lanes.
pub(super) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::is_x86_feature_detected!("avx2")
            && !std::env::var_os("LVINUX_BCPACK_SCALAR").is_some_and(|v| v == "1")
    })
}

#[cfg(test)]
std::thread_local! {
    /// Fused rounds this thread has run, so the differential test can prove
    /// the AVX2 path executed rather than silently falling to the scalar one.
    static FUSED_ROUNDS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The count [`fused_rounds`] has run on this thread (tests only).
#[cfg(test)]
pub(super) fn fused_rounds_run() -> u64 {
    FUSED_ROUNDS.with(std::cell::Cell::get)
}

/// The 16 lane bits of `m` as 16 bytes, each `0xff` where the bit is set.
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn mask16_to_epi8(m: u32) -> __m128i {
    // The low 32 bits of `m` hold bytes 0 and 1 of the vector after the
    // first shuffle; the second copies each to its own lane.
    let shuf = _mm_setr_epi8(0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1);
    let v = _mm_shuffle_epi8(_mm_cvtsi32_si128(m as i32), shuf);
    let bits = _mm_setr_epi8(1, 2, 4, 8, 16, 32, 64, -128, 1, 2, 4, 8, 16, 32, 64, -128);
    _mm_cmpeq_epi8(_mm_and_si128(v, bits), bits)
}

/// Runs the fused rounds [`super::lanes_strip`] would run, on AVX2.
///
/// `rounds` is the scalar loop's count of safe rounds; it, `pos`, `slots`,
/// `idle` and `src_pos` are advanced exactly as the scalar loop advances them.
/// Returns `true` when the caller must return `Ok(())` at once: a non-final
/// strip ended (`pos == symbols`).
///
/// # Safety
/// The CPU must have AVX2 (see [`on`]); `LANES` is at most 16, `PER` is 1 or
/// 2, and `STRIDE == LANES * PER`.
#[allow(clippy::too_many_arguments)] // the scalar loop's live state, one reference each
#[target_feature(enable = "avx2")]
pub(super) unsafe fn fused_rounds<const LANES: usize, const PER: usize, const STRIDE: usize>(
    t: &Tables,
    lanes: &mut [Lane; LANES],
    src: &[u8],
    src_pos: &mut usize,
    records: &mut [[u8; STRIDE]],
    pos: &mut usize,
    slots: &mut u32,
    rounds: &mut usize,
    idle: &mut usize,
    final_strip: bool,
    symbols: usize,
) -> Result<bool, Error> {
    debug_assert!(LANES <= 16);
    debug_assert!(PER == 1 || PER == 2);
    debug_assert_eq!(STRIDE, LANES * PER);

    let full = (1u32 << LANES) - 1;
    let mut xs = [0u32; 16];
    let mut lefts = [0u32; 16];
    let mut rems = [0usize; 16];
    let mut models = [0u8; 16];
    let mut latches = [0u8; 16];
    let mut outs = [0u8; 16];
    let mut latch_mask = 0u32;
    let mut out_mask = 0u32;
    for (j, lane) in lanes.iter().enumerate() {
        xs[j] = lane.x;
        lefts[j] = lane.left;
        rems[j] = lane.remaining;
        models[j] = lane.model;
        if lane.latch >= 0 {
            latches[j] = lane.latch as u8;
            latch_mask |= 1 << j;
        }
        if lane.out >= 0 {
            outs[j] = lane.out as u8;
            out_mask |= 1 << j;
        }
    }
    let mut at = *src_pos;
    let mut at_pos = *pos;
    let mut done = *slots;
    let mut safe = *rounds;
    let mut still = *idle;
    let mut status = Ok(false);

    'rounds: while safe > 0 && src.len() - at >= ROUND_BYTES {
        #[cfg(test)]
        FUSED_ROUNDS.with(|n| n.set(n.get() + 1));

        // A lane whose pending symbol's slot for this position is already
        // filled sits the round out, exactly as the scalar loop skips it.
        let active = full & !(out_mask & done);
        let want = active & !latch_mask;
        // The round's eight bytes go to the lowest-numbered lanes that want
        // one; a wanting lane past the budget sits the round out too.
        let lo = want & 0xff;
        let cnt_lo = lo.count_ones();
        let hi = (want >> 8) & 0xff;
        let budget = ROUND_BYTES as u32 - cnt_lo;
        let hi_take = keep_low_bits(budget, hi);
        let taken = lo | (hi_take << 8);
        let take_n = taken.count_ones() as usize;
        let effective = active & !(want & !taken);

        // The round's bytes in one shuffle: the k-th lane of the take mask
        // gets input byte k of the round.
        if take_n > 0 {
            // SAFETY: the loop condition leaves at least `ROUND_BYTES` bytes
            // from `at`, and `take_n <= ROUND_BYTES`.
            let eight = u64::from_le_bytes(unsafe { *(src.as_ptr().add(at) as *const [u8; 8]) });
            // `cnt_lo < 8` guards the shift by a whole u64.
            let (src_lo, src_hi) = (
                _mm_cvtsi64_si128(eight as i64),
                if cnt_lo < 8 {
                    _mm_cvtsi64_si128((eight >> (cnt_lo * 8)) as i64)
                } else {
                    _mm_setzero_si128()
                },
            );
            // SAFETY: both indices are 8-bit masks and the tables have 256
            // rows; AVX2.
            let (shuf_lo, shuf_hi) = unsafe {
                (
                    _mm_loadl_epi64(SCATTER_SHUF[lo as usize].as_ptr().cast::<__m128i>()),
                    _mm_loadl_epi64(SCATTER_SHUF[hi_take as usize].as_ptr().cast::<__m128i>()),
                )
            };
            // SAFETY: AVX2; the 16-byte load and store are of the local
            // latch array, and the blend leaves lanes outside `taken` alone.
            unsafe {
                let new = _mm_unpacklo_epi64(
                    _mm_shuffle_epi8(src_lo, shuf_lo),
                    _mm_shuffle_epi8(src_hi, shuf_hi),
                );
                let old = _mm_loadu_si128(latches.as_ptr().cast::<__m128i>());
                let merged = _mm_blendv_epi8(old, new, mask16_to_epi8(taken));
                _mm_storeu_si128(latches.as_mut_ptr().cast::<__m128i>(), merged);
            }
            latch_mask |= taken;
            at += take_n;
        }

        // Publish this round's symbols, one masked store per position. The
        // blend touches only the bytes the emitting lanes own.
        let emit = out_mask & effective;
        if emit != 0 {
            let flat = records.as_flattened_mut();
            let base = (at_pos / PER) * STRIDE;
            let sub = at_pos % PER;
            // SAFETY: AVX2; `outs` is a local 16-byte array.
            let outs_v = unsafe { _mm_loadu_si128(outs.as_ptr().cast::<__m128i>()) };
            if PER == 1 {
                if base + 16 <= flat.len() {
                    // SAFETY: the check leaves 16 readable and writable bytes
                    // from `base`; a neighbouring block's bytes are read and
                    // written back unchanged.
                    unsafe {
                        let dst = flat.as_mut_ptr().add(base).cast::<__m128i>();
                        let merged =
                            _mm_blendv_epi8(_mm_loadu_si128(dst), outs_v, mask16_to_epi8(emit));
                        _mm_storeu_si128(dst, merged);
                    }
                } else {
                    let rec = &mut flat[base..base + STRIDE];
                    let mut bits = emit;
                    while bits != 0 {
                        let j = bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        rec[j] = outs[j];
                    }
                }
            } else if base + 32 <= flat.len() {
                // SAFETY: as above with 32 bytes; lane `j` owns byte
                // `j * PER + sub` of the two-byte pair and the blend leaves
                // the other byte alone.
                unsafe {
                    let dst = flat.as_mut_ptr().add(base).cast::<__m256i>();
                    let (mut vals, mut take) = (
                        _mm256_cvtepu8_epi16(outs_v),
                        _mm256_cvtepu8_epi16(mask16_to_epi8(emit)),
                    );
                    if sub != 0 {
                        vals = _mm256_slli_epi16(vals, 8);
                        take = _mm256_slli_epi16(take, 8);
                    }
                    let merged = _mm256_blendv_epi8(_mm256_loadu_si256(dst), vals, take);
                    _mm256_storeu_si256(dst, merged);
                }
            } else {
                let rec = &mut flat[base..base + STRIDE];
                let mut bits = emit;
                while bits != 0 {
                    let j = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    rec[j * PER + sub] = outs[j];
                }
            }
            out_mask &= !emit;
        }

        // Consume the round's bytes and decode, as the scalar lane turn does
        // after its publish. The round bound keeps `left` and `remaining`
        // above zero throughout.
        let mut bits = effective;
        while bits != 0 {
            let j = bits.trailing_zeros() as usize;
            let bit = 1u32 << j;
            bits &= bits - 1;
            let mut x = xs[j];
            if x < LOW && latch_mask & bit != 0 {
                x = (x << 8) | u32::from(latches[j]);
                latch_mask &= !bit;
                lefts[j] -= 1;
            }
            if x > LOW {
                if x as u16 == 0 {
                    status = Err(Error("unused rANS slot"));
                    break 'rounds;
                }
                let (sym, next) = Lane::decode_symbol(&t.models[usize::from(models[j])], x);
                xs[j] = next;
                outs[j] = sym;
                out_mask |= bit;
                rems[j] -= 1;
            } else {
                xs[j] = x;
            }
        }

        done |= emit;
        let moved = take_n > 0 || emit != 0;
        if done == full {
            done = 0;
            at_pos += 1;
            if !final_strip && at_pos == symbols {
                status = Ok(true);
                break 'rounds;
            }
        }
        still = if moved { 0 } else { still + 1 };
        if still > 64 {
            status = Err(Error("the stream ends early or is corrupt"));
            break 'rounds;
        }
        safe -= 1;
    }

    *src_pos = at;
    *pos = at_pos;
    *slots = done;
    *rounds = safe;
    *idle = still;
    for (j, lane) in lanes.iter_mut().enumerate() {
        lane.x = xs[j];
        lane.left = lefts[j];
        lane.remaining = rems[j];
        lane.model = models[j];
        lane.latch = if latch_mask & (1u32 << j) != 0 {
            i16::from(latches[j])
        } else {
            NONE
        };
        lane.out = if out_mask & (1u32 << j) != 0 {
            i16::from(outs[j])
        } else {
            NONE
        };
    }
    status
}
