//! GPU-only copyback for copies in the card's memory (`LVINUX_GPU_COPYBACK`,
//! **off by default**; mode 2 is the recommended form): pieces the card keeps
//! writing are left on the card, and a `PAGE_NOACCESS` tripwire on title
//! memory catches the first host read that needs them.
//!
//! Ported from xbygone's `victory-gpu/src/shadow.rs` (GPL-3.0; mode-2 piece
//! promotion, `PAGE_NOACCESS` tripwires, demotion; its `watch.rs` tripwire
//! registry and `shadow.rs` tracker). The reference ships the mechanism on by
//! default and records no A/B numbers in its tree; what it attacks here is
//! our 56.6 ms/frame `copying back` block (run 7: ~44.8 ms waiting for
//! flights and ~53.2 ms landing, `docs/optimizations.md`), and this port has
//! **not yet been A/B'd under Proton** — treat the win as expected, not
//! measured.
//!
//! What it does. A copy in the card's memory is normally compared on the card
//! after every submission that declares writes, the pieces that differ are
//! fetched and merged into title memory, and the CPU's side takes the result.
//! When one 64 KiB piece comes back with GPU bytes on [`MODE2_CONSECUTIVE`]
//! consecutive writebacks and no CPU upload, a run of at least
//! [`MODE2_MIN_RUN_PIECES`] such pieces is *promoted*: its compare spans are
//! trimmed out of the plan, its gathers return no bytes, and its merges are
//! skipped, so no fetch waits and no landing runs for it. The bytes stay on
//! the card, where the shaders that write them read them next time. Mode 1
//! (`LVINUX_GPU_COPYBACK=1`) is the reference's legacy whole-buffer form:
//! after [`WARMUP_FRAMES`] frames and [`MIN_FETCHED_PIECES`] fetched pieces
//! the whole buffer is promoted.
//!
//! The trade, and why the tripwire is the safety net. Promotion assumes the
//! title's CPU never reads those bytes — the reference measured that pattern
//! on its title, we have not on ours. If the CPU does read or write a promoted
//! piece, the pages are `PAGE_NOACCESS` and the first access faults; the
//! vectored handler restores `PAGE_READWRITE`, demotes the run (sticky: the
//! piece is never promoted again), and the access reruns. The faulting read
//! may see bytes as old as the last merge, which is the accepted one-read
//! trade. Recovery after demotion is the ordinary compare: promoted pieces
//! were not merged, so `Card::before`'s hash is older than the card's bytes
//! and the first compare after demotion flags them and fetches them back.
//! (`card_merge`/`land_card` read title memory through `crate::host::read_into`;
//! for a promoted piece those calls are gated out before any read happens —
//! [`note_skip`] counts each one, which is what the tests check.)
//!
//! What it does not do, unlike the reference: decommit the CPU staging of
//! promoted pieces (our `CardCpu` variants have no per-piece commit), and mark
//! `Card::before` hashes stale on demotion (without the stale machinery the
//! next compare flags the piece instead — recovering the bytes, never
//! merging a stale card side over a newer title one). The remaining
//! difference from the reference is that an arm failure demotes here where
//! the reference promotes without a tripwire; silently serving stale title
//! bytes is the one outcome this module must not produce.
//!
//! The switches, read once: `LVINUX_GPU_COPYBACK` (`0` default; `2` the
//! recommended piece-level mode, `1` the legacy whole-buffer mode; forced off
//! with `LVINUX_UPCOPY_CHECK=1`), `LVINUX_GPU_TRIPWIRE` (on unless `0`, and
//! only when the mode is not 0) and `LVINUX_GPU_ONLY_MIN_MB` (default 1 MiB).
//! The default is off because this is a new data path on our title and has no
//! A/B measurement yet; the reference ships it on, our rig has not earned that.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE, VirtualProtect, VirtualQuery,
};

use super::{PIECE, Shadow};
use crate::watch::PAGE;

/// Observing: no piece or buffer promoted yet (Mode-1's and the default state).
pub(super) const OBSERVING: u8 = 0;
/// The whole buffer is promoted (Mode 1).
const PROMOTED: u8 = 1;
/// Sticky: the buffer was demoted and is never promoted again (Mode 1).
const DEMOTED: u8 = 2;

/// Mode-1 warmup: frames and fetched pieces before a whole buffer promotes.
const WARMUP_FRAMES: u64 = 60;
const MIN_FETCHED_PIECES: u64 = 16;
/// Mode-2: a promoted run is at least this many 64 KiB pieces (256 KiB).
const MODE2_MIN_RUN_PIECES: usize = 4;
/// Mode-2: consecutive GPU writebacks with no CPU upload before a run promotes.
const MODE2_CONSECUTIVE: u16 = 8;

/// `LVINUX_GPU_COPYBACK`: `0` (default) off, `2` the recommended piece-level
/// Mode-2 with per-run tripwires, `1` the reference's whole-buffer Mode-1.
/// Forced off when the upload checker is on (`crate::host::upcheck`), which is
/// a diagnostic that must see every copyback.
pub(super) fn mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| {
        if crate::host::upcheck::on() {
            return 0;
        }
        match std::env::var("LVINUX_GPU_COPYBACK").as_deref().map(str::trim) {
            Ok("1") => 1,
            Ok("2") => 2,
            _ => 0,
        }
    })
}

/// `LVINUX_GPU_TRIPWIRE`: on unless `0`, and only when a mode is on. Without
/// it a promoted run has no way back, so promotion refuses to arm.
pub(super) fn tripwire_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| mode() > 0 && std::env::var_os("LVINUX_GPU_TRIPWIRE").is_none_or(|v| v != "0"))
}

/// `LVINUX_GPU_ONLY_MIN_MB`, default 1 MiB: copies smaller than this are not
/// worth a tripwire and a registry entry.
fn min_bytes() -> u64 {
    static MIN: OnceLock<u64> = OnceLock::new();
    *MIN.get_or_init(|| {
        std::env::var("LVINUX_GPU_ONLY_MIN_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(1) << 20
    })
}

/// Whether a copy may take part: the switch is on and its shape is one the
/// card path owns.
fn eligible(shadow: &Shadow) -> bool {
    mode() > 0 && eligible_shape(shadow)
}

/// The mode-free part of [`eligible`], for [`note_upload_mode`] and the tests.
fn eligible_shape(shadow: &Shadow) -> bool {
    super::cards()
        && shadow.card.is_some()
        && !shadow.window
        && !shadow.mapped
        && shadow.place.is_none()
        && shadow.len >= min_bytes()
}

/// The copy's own `Arc`, if it is in one (a card copy is, [`super::carded`]).
fn me(shadow: &Shadow) -> Option<Arc<Shadow>> {
    shadow.card.as_ref()?.me.get()?.upgrade()
}

/// One bit per 64 KiB piece for [`Card::gpu_only_bitmap`], sized as the piece
/// numbering is (a copy whose start is not on a 64 KiB line has one more).
pub(super) fn bitmap_for(start: u64, len: u64) -> Vec<AtomicU64> {
    let pieces = if len == 0 { 0 } else { super::pieces_of(start as usize, 0, len as usize).end };
    (0..pieces.div_ceil(64).max(1)).map(|_| AtomicU64::new(0)).collect()
}

/// Per-copy GPU-only state, under [`super::Card::gpu_only`]. Mode-1 uses the
/// warmup window; Mode-2 the per-piece counters, bitmaps and active runs.
/// The lock-free checks read [`Card::gpu_only_bitmap`], not these mirrors;
/// both are updated under this lock.
#[derive(Default)]
pub(super) struct Tracker {
    /// Mode-1: the frame the observation window opened in, and fetched pieces since.
    window_start: Option<u64>,
    fetched_pieces: u64,
    /// Mode-2: consecutive GPU writebacks since the last CPU upload, per piece.
    piece_fetches: Vec<u16>,
    /// Mode-2: the promoted pieces (mirrors the atomic bitmap) and the sticky
    /// demoted ones.
    piece_promoted: Vec<u64>,
    piece_demoted: Vec<u64>,
    /// Mode-2: promoted runs `(run_id, piece_lo, piece_hi)`, armed or not.
    active_runs: Vec<(u64, usize, usize)>,
}

impl Tracker {
    fn set_bit(bits: &mut Vec<u64>, piece: usize) {
        let word = piece / 64;
        if word >= bits.len() {
            bits.resize(word + 1, 0);
        }
        bits[word] |= 1u64 << (piece % 64);
    }

    fn clear_bit(bits: &mut [u64], piece: usize) {
        if let Some(word) = bits.get_mut(piece / 64) {
            *word &= !(1u64 << (piece % 64));
        }
    }

    fn has_bit(bits: &[u64], piece: usize) -> bool {
        bits.get(piece / 64).is_some_and(|&word| (word >> (piece % 64)) & 1 != 0)
    }

    /// Mode-1: records fetched pieces at `frame`; `true` when the warmup is
    /// over and the buffer may promote.
    fn note_fetched_mode1(&mut self, frame: u64, pieces: &[usize]) -> bool {
        if pieces.is_empty() {
            return false;
        }
        let first = *self.window_start.get_or_insert(frame);
        self.fetched_pieces += pieces.len() as u64;
        self.fetched_pieces >= MIN_FETCHED_PIECES && frame.saturating_sub(first) >= WARMUP_FRAMES
    }

    /// Mode-1: a CPU upload. Promoted, it demotes the buffer; otherwise it
    /// restarts the observation window (a buffer the CPU is still feeding is
    /// not GPU-only yet).
    fn note_upload_mode1(&mut self, promoted: bool) -> bool {
        if promoted {
            return true;
        }
        self.window_start = None;
        self.fetched_pieces = 0;
        false
    }

    /// Mode-2: a CPU upload over `[first_piece, last_piece)`: counters reset,
    /// and every promoted run overlapping it comes back.
    fn note_upload_mode2(&mut self, first_piece: usize, last_piece: usize) -> Vec<(u64, usize, usize)> {
        if first_piece >= last_piece {
            return Vec::new();
        }
        for piece in first_piece..last_piece {
            if let Some(count) = self.piece_fetches.get_mut(piece) {
                *count = 0;
            }
        }
        self.demote_overlapping_runs(first_piece, last_piece)
    }

    fn demote_overlapping_runs(&mut self, first_piece: usize, last_piece: usize) -> Vec<(u64, usize, usize)> {
        if first_piece >= last_piece {
            return Vec::new();
        }
        let mut hit = Vec::new();
        let mut i = 0;
        while i < self.active_runs.len() {
            let (_, lo, hi) = self.active_runs[i];
            if lo < last_piece && hi > first_piece {
                let run = self.active_runs.swap_remove(i);
                for piece in run.1..run.2 {
                    Self::clear_bit(&mut self.piece_promoted, piece);
                    Self::set_bit(&mut self.piece_demoted, piece);
                    if let Some(count) = self.piece_fetches.get_mut(piece) {
                        *count = 0;
                    }
                }
                hit.push(run);
            } else {
                i += 1;
            }
        }
        hit
    }

    /// Marks one run demoted; `true` if it was active.
    fn demote_run_id(&mut self, run_id: u64, piece_lo: usize, piece_hi: usize) -> bool {
        let was_active = if let Some(pos) = self.active_runs.iter().position(|run| run.0 == run_id) {
            self.active_runs.swap_remove(pos);
            true
        } else {
            false
        };
        for piece in piece_lo..piece_hi {
            Self::clear_bit(&mut self.piece_promoted, piece);
            Self::set_bit(&mut self.piece_demoted, piece);
            if let Some(count) = self.piece_fetches.get_mut(piece) {
                *count = 0;
            }
        }
        was_active
    }

    /// Mode-2: counts writebacks for `pieces` and returns the maximal
    /// contiguous runs of at least `min_run` pieces ready to promote.
    fn note_fetched_mode2(&mut self, pieces: &[usize], total: usize, min_consecutive: u16, min_run: usize) -> Vec<(usize, usize)> {
        if pieces.is_empty() || total < min_run {
            return Vec::new();
        }
        if self.piece_fetches.len() < total {
            self.piece_fetches.resize(total, 0);
        }
        let mut any_ready = false;
        for &piece in pieces {
            if piece >= total {
                continue;
            }
            if Self::has_bit(&self.piece_promoted, piece) || Self::has_bit(&self.piece_demoted, piece) {
                continue;
            }
            let count = self.piece_fetches[piece].saturating_add(1);
            self.piece_fetches[piece] = count;
            if count >= min_consecutive {
                any_ready = true;
            }
        }
        if !any_ready {
            return Vec::new();
        }
        let mut runs = Vec::new();
        let mut piece = 0;
        while piece < total {
            let ready = self.piece_fetches[piece] >= min_consecutive
                && !Self::has_bit(&self.piece_promoted, piece)
                && !Self::has_bit(&self.piece_demoted, piece);
            if !ready {
                piece += 1;
                continue;
            }
            let lo = piece;
            piece += 1;
            while piece < total
                && self.piece_fetches[piece] >= min_consecutive
                && !Self::has_bit(&self.piece_promoted, piece)
                && !Self::has_bit(&self.piece_demoted, piece)
            {
                piece += 1;
            }
            if piece - lo >= min_run {
                runs.push((lo, piece));
            }
        }
        runs
    }

    fn note_run_promoted(&mut self, run_id: u64, piece_lo: usize, piece_hi: usize) {
        self.active_runs.push((run_id, piece_lo, piece_hi));
        for piece in piece_lo..piece_hi {
            Self::set_bit(&mut self.piece_promoted, piece);
        }
    }

    fn mark_pieces_demoted(&mut self, piece_lo: usize, piece_hi: usize) {
        for piece in piece_lo..piece_hi {
            Self::clear_bit(&mut self.piece_promoted, piece);
            Self::set_bit(&mut self.piece_demoted, piece);
            if let Some(count) = self.piece_fetches.get_mut(piece) {
                *count = 0;
            }
        }
    }
}

/// Since the last frame line: promotions, promoted bytes, demotions, tripwire
/// faults, and the merges skipped since the last line with their bytes.
mod st {
    pub(super) const PROMOTED: usize = 0;
    pub(super) const PROMOTED_BYTES: usize = 1;
    pub(super) const DEMOTED: usize = 2;
    pub(super) const TRIPPED: usize = 3;
    pub(super) const SKIPPED_CALLS: usize = 4;
    pub(super) const SKIPPED_BYTES: usize = 5;
    pub(super) const COUNT: usize = 6;
}

static STATS: [AtomicU64; st::COUNT] = [const { AtomicU64::new(0) }; st::COUNT];

/// A merge that would have read a promoted piece was gated out before any
/// host read: `bytes` of fetched bytes left on the card. Counted even with the
/// switch off: the gates call it only when a promotion exists, and the tests
/// drive promotions without an environment.
pub(super) fn note_skip(bytes: u64) {
    STATS[st::SKIPPED_CALLS].fetch_add(1, Ordering::Relaxed);
    STATS[st::SKIPPED_BYTES].fetch_add(bytes, Ordering::Relaxed);
}

fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

/// Whether the whole buffer is promoted (Mode 1): no compare, gather or merge
/// of it runs.
pub(super) fn skip(shadow: &Shadow) -> bool {
    shadow.gpu_only_state.load(Ordering::Acquire) == PROMOTED
}

/// Whether 64 KiB piece `piece` is promoted (whole buffer or Mode-2 run);
/// lock-free, for the compare, gather and merge paths.
pub(super) fn piece_is_gpu_only(shadow: &Shadow, piece: usize) -> bool {
    if skip(shadow) {
        return true;
    }
    if shadow.gpu_only_promoted_pieces.load(Ordering::Acquire) == 0 {
        return false;
    }
    shadow.card.as_ref().is_some_and(|card| {
        card.gpu_only_bitmap
            .get(piece / 64)
            .is_some_and(|word| (word.load(Ordering::Acquire) >> (piece % 64)) & 1 != 0)
    })
}

/// Whether any piece of the copy is promoted (Mode 2).
pub(super) fn any_piece(shadow: &Shadow) -> bool {
    shadow.gpu_only_promoted_pieces.load(Ordering::Acquire) != 0
}

/// Whether every 64 KiB piece intersecting copy offsets `[from, to)` is
/// promoted (`from < to`).
pub(super) fn range_all(shadow: &Shadow, from: usize, to: usize) -> bool {
    if from >= to {
        return false;
    }
    if skip(shadow) {
        return true;
    }
    if shadow.gpu_only_promoted_pieces.load(Ordering::Acquire) == 0 {
        return false;
    }
    let Some(card) = &shadow.card else {
        return false;
    };
    for piece in shadow.pieces(from, to) {
        let bit = card
            .gpu_only_bitmap
            .get(piece / 64)
            .is_some_and(|word| (word.load(Ordering::Acquire) >> (piece % 64)) & 1 != 0);
        if !bit {
            return false;
        }
    }
    true
}

/// Records GPU-fetched ranges `(lo, hi)` (copy offsets) of a card copy and
/// promotes what is ready. Called after the batch's merges have run, so a
/// promotion never arms a tripwire under the very merge that triggered it.
pub(super) fn note_fetched(shadow: &Shadow, ranges: &[(usize, usize)]) {
    if ranges.is_empty() || !eligible(shadow) {
        return;
    }
    if mode() == 1 {
        note_fetched_mode1(shadow, ranges);
        return;
    }
    let Some(shadow) = me(shadow) else {
        return;
    };
    note_fetched_mode2(&shadow, ranges, MODE2_CONSECUTIVE, tripwire_on());
}

fn note_fetched_mode1(shadow: &Shadow, ranges: &[(usize, usize)]) {
    if shadow.gpu_only_state.load(Ordering::Acquire) != OBSERVING {
        return;
    }
    let Some(card) = &shadow.card else {
        return;
    };
    let frame = crate::frame::current();
    let mut pieces = Vec::new();
    for &(lo, hi) in ranges {
        if lo < hi {
            pieces.extend(shadow.pieces(lo, hi));
        }
    }
    let promote = locked(&card.gpu_only).note_fetched_mode1(frame, &pieces);
    if !promote {
        return;
    }
    // The whole-buffer tripwire covers the buffer's interior pages only, and
    // every byte whose copyback is elided must be covered: unaligned edges
    // demote the buffer instead of leaving them silently stale.
    let unaligned = !(shadow.start as usize).is_multiple_of(PAGE) || !((shadow.start + shadow.len) as usize).is_multiple_of(PAGE);
    if tripwire_on() && unaligned {
        shadow.gpu_only_state.store(DEMOTED, Ordering::Release);
        tracing::debug!(
            start = format_args!("{:#x}", shadow.start),
            len = shadow.len,
            "gpu-only whole-buffer promotion refused: edges are not 4 KiB aligned, so a tripwire would leave bytes unguarded"
        );
        return;
    }
    let Some(shadow) = me(shadow) else {
        return;
    };
    promote_whole(&shadow);
}

fn promote_whole(shadow: &Arc<Shadow>) {
    if shadow.gpu_only_state.load(Ordering::Acquire) != OBSERVING {
        return;
    }
    let (start, end) = (shadow.start, shadow.start + shadow.len);
    if overlaps_other(shadow, start, end) {
        shadow.gpu_only_state.store(DEMOTED, Ordering::Release);
        tracing::debug!(
            start = format_args!("{:#x}", shadow.start),
            len = shadow.len,
            "gpu-only whole-buffer promotion refused: another copy overlaps it"
        );
        return;
    }
    // The reference's order: the merge stripes and the CPU side's lock keep a
    // concurrent `land_card`/`card_merge_relay`/`merge_under_writes` out
    // while the state flips and the pages are made no-access.
    let _merging = shadow.merge_write_pages(start as usize / PAGE, (end as usize).div_ceil(PAGE));
    let _side = locked(&shadow.before);
    if shadow.gpu_only_state.compare_exchange(OBSERVING, PROMOTED, Ordering::AcqRel, Ordering::Acquire).is_err() {
        return;
    }
    if tripwire_on() {
        let spec = Spec {
            shadow_id: shadow.id,
            shadow: Arc::downgrade(shadow),
            start: start as usize,
            end: end as usize,
            piece_lo: 0,
            piece_hi: shadow.gpu_only_total,
            mode2: false,
        };
        if arm(spec).is_none() {
            shadow.gpu_only_state.store(DEMOTED, Ordering::Release);
            tracing::debug!(
                start = format_args!("{:#x}", shadow.start),
                len = shadow.len,
                "gpu-only whole-buffer promotion refused: the tripwire could not be armed"
            );
            return;
        }
    }
    drop(_side);
    drop(_merging);
    STATS[st::PROMOTED].fetch_add(1, Ordering::Relaxed);
    STATS[st::PROMOTED_BYTES].fetch_add(shadow.len, Ordering::Relaxed);
    tracing::info!(
        start = format_args!("{:#x}", shadow.start),
        len = shadow.len,
        tripwire = tripwire_on(),
        "gpu-only whole-buffer promotion: no compare, fetch or merge of this copy (LVINUX_GPU_COPYBACK=1)"
    );
}

/// Mode-2: counts writebacks and promotes contiguous runs of at least
/// [`MODE2_MIN_RUN_PIECES`] pieces. `min_consecutive` and `arm_tripwire` are
/// parameters so the tests can drive the state machine without an environment.
/// Without `arm_tripwire` nothing promotes: a promoted run's copyback is
/// elided, and the tripwire is the only way back ([`tripwire_on`]).
fn note_fetched_mode2(shadow: &Arc<Shadow>, ranges: &[(usize, usize)], min_consecutive: u16, arm_tripwire: bool) {
    if shadow.gpu_only_state.load(Ordering::Acquire) == DEMOTED {
        return;
    }
    let Some(card) = &shadow.card else {
        return;
    };
    let total = shadow.gpu_only_total;
    if total < MODE2_MIN_RUN_PIECES {
        return;
    }
    let mut pieces = Vec::new();
    for &(lo, hi) in ranges {
        if lo < hi {
            pieces.extend(shadow.pieces(lo, hi));
        }
    }
    pieces.sort_unstable();
    pieces.dedup();
    let candidates = locked(&card.gpu_only).note_fetched_mode2(&pieces, total, min_consecutive, MODE2_MIN_RUN_PIECES);
    // A promotion elides the run's copyback; without the tripwire there is
    // no way back to normal copyback when the title's CPU reads those bytes,
    // so promotion refuses to arm (module docs). The candidates are demoted
    // exactly as an arm failure below demotes them, so they are not offered
    // again (review-gpu-diffs, 2026-12-06).
    if !arm_tripwire {
        static SAID: AtomicBool = AtomicBool::new(false);
        if let Some(&(piece_lo, piece_hi)) = candidates.first()
            && !SAID.swap(true, Ordering::Relaxed)
        {
            tracing::warn!(
                start = format_args!("{:#x}", shadow.start),
                len = shadow.len,
                pieces = format_args!("{piece_lo}..{piece_hi}"),
                "gpu-only piece run promotion refused: the tripwire is off (LVINUX_GPU_TRIPWIRE=0), so a promoted run would have no way back"
            );
        }
        for (piece_lo, piece_hi) in candidates {
            locked(&card.gpu_only).mark_pieces_demoted(piece_lo, piece_hi);
        }
        return;
    }
    for (mut piece_lo, mut piece_hi) in candidates {
        // Every byte whose copyback is elided must be covered by the
        // tripwire: trim unaligned head/tail pieces and refuse a run that
        // shrinks below the minimum ([`arm_with`] then re-checks that the
        // trimmed bounds are page-aligned and refuses anything it could not
        // cover exactly).
        if piece_lo == 0 && !(shadow.start as usize).is_multiple_of(PAGE) {
            piece_lo += 1;
        }
        if piece_hi == total && !((shadow.start + shadow.len) as usize).is_multiple_of(PAGE) {
            piece_hi = piece_hi.saturating_sub(1);
        }
        if piece_hi.saturating_sub(piece_lo) < MODE2_MIN_RUN_PIECES {
            continue;
        }
        let (off_lo, _) = shadow.piece(piece_lo);
        let (_, off_hi) = shadow.piece(piece_hi - 1);
        if off_lo >= off_hi {
            continue;
        }
        let va_start = shadow.start + off_lo as u64;
        let va_len = (off_hi - off_lo) as u64;
        if overlaps_other(shadow, va_start, va_start + va_len) {
            locked(&card.gpu_only).mark_pieces_demoted(piece_lo, piece_hi);
            continue;
        }
        let _merging = shadow.merge_write_pages(
            (shadow.start as usize + off_lo) / PAGE,
            (shadow.start as usize + off_hi).div_ceil(PAGE),
        );
        let _side = locked(&shadow.before);
        // Re-check under the locks: a concurrent upload or an earlier
        // promotion in this batch must not be promoted over.
        let still = {
            let dirty = locked(&card.dirty);
            let no_upload = !dirty.iter().any(|&(a, b)| a < off_hi && b > off_lo);
            drop(dirty);
            no_upload
                && {
                    let tracker = locked(&card.gpu_only);
                    (piece_lo..piece_hi).all(|piece| {
                        !Tracker::has_bit(&tracker.piece_promoted, piece) && !Tracker::has_bit(&tracker.piece_demoted, piece)
                    })
                }
        };
        if !still {
            continue;
        }
        let run_id = next_id();
        let spec = Spec {
            shadow_id: shadow.id,
            shadow: Arc::downgrade(shadow),
            start: va_start as usize,
            end: (va_start + va_len) as usize,
            piece_lo,
            piece_hi,
            mode2: true,
        };
        if arm_with(spec, run_id).is_none() {
            locked(&card.gpu_only).mark_pieces_demoted(piece_lo, piece_hi);
            continue;
        }
        for piece in piece_lo..piece_hi {
            if let Some(word) = card.gpu_only_bitmap.get(piece / 64) {
                word.fetch_or(1u64 << (piece % 64), Ordering::Release);
            }
        }
        let count = piece_hi - piece_lo;
        let previous = shadow.gpu_only_promoted_pieces.fetch_add(count, Ordering::AcqRel);
        locked(&card.gpu_only).note_run_promoted(run_id, piece_lo, piece_hi);
        drop(_side);
        drop(_merging);
        if previous == 0 {
            STATS[st::PROMOTED].fetch_add(1, Ordering::Relaxed);
        }
        STATS[st::PROMOTED_BYTES].fetch_add((count * PIECE) as u64, Ordering::Relaxed);
        tracing::info!(
            start = format_args!("{:#x}", shadow.start),
            len = shadow.len,
            pieces = format_args!("{piece_lo}..{piece_hi}"),
            run_kb = va_len >> 10,
            tripwire = arm_tripwire,
            "gpu-only piece run promotion: no compare, fetch or merge of this run (LVINUX_GPU_COPYBACK=2)"
        );
    }
}

/// Records a CPU upload into a card copy: counters reset, and a promoted run
/// it overlaps demotes before the card takes the bytes.
pub(super) fn note_upload(shadow: &Shadow, ranges: &[(usize, usize)]) {
    note_upload_mode(mode(), shadow, ranges);
}

/// `mode` is a parameter so the tests can drive Mode 2 with the switch off;
/// production passes [`mode`] through [`note_upload`].
fn note_upload_mode(mode: u8, shadow: &Shadow, ranges: &[(usize, usize)]) {
    if mode == 0 || ranges.is_empty() || !eligible_shape(shadow) {
        return;
    }
    let Some(card) = &shadow.card else {
        return;
    };
    if mode == 2 {
        let hits = {
            let mut tracker = locked(&card.gpu_only);
            let mut hits = Vec::new();
            for &(a, b) in ranges {
                if a >= b {
                    continue;
                }
                let pieces = shadow.pieces(a, b);
                hits.extend(tracker.note_upload_mode2(pieces.start, pieces.end));
            }
            hits
        };
        for (run_id, piece_lo, piece_hi) in hits {
            let _ = disarm_run(run_id);
            demote_mode2_run(shadow, run_id, piece_lo, piece_hi, "cpu upload", None);
        }
        return;
    }
    let promoted = shadow.gpu_only_state.load(Ordering::Acquire) == PROMOTED;
    let mut demote = false;
    {
        let mut tracker = locked(&card.gpu_only);
        for &(a, b) in ranges {
            if a >= b {
                continue;
            }
            demote |= tracker.note_upload_mode1(promoted);
        }
    }
    if demote {
        demote_whole(shadow, "cpu upload");
    }
}

/// Mode-2: releases one promoted run, keeping the copy's other runs.
fn demote_mode2_run(shadow: &Shadow, run_id: u64, piece_lo: usize, piece_hi: usize, reason: &'static str, fault: Option<(usize, usize)>) {
    let Some(card) = &shadow.card else {
        return;
    };
    let was_active = locked(&card.gpu_only).demote_run_id(run_id, piece_lo, piece_hi);
    let mut cleared = 0u64;
    for piece in piece_lo..piece_hi {
        if let Some(word) = card.gpu_only_bitmap.get(piece / 64) {
            let bit = 1u64 << (piece % 64);
            if word.fetch_and(!bit, Ordering::AcqRel) & bit != 0 {
                cleared += 1;
            }
        }
    }
    if cleared > 0 {
        let previous = shadow.gpu_only_promoted_pieces.fetch_sub(cleared as usize, Ordering::AcqRel);
        STATS[st::PROMOTED_BYTES].fetch_sub(cleared * PIECE as u64, Ordering::Relaxed);
        if previous == cleared as usize {
            STATS[st::PROMOTED].fetch_sub(1, Ordering::Relaxed);
        }
    }
    if cleared > 0 || was_active {
        STATS[st::DEMOTED].fetch_add(1, Ordering::Relaxed);
        if let Some((at, access)) = fault {
            tracing::warn!(
                start = format_args!("{:#x}", shadow.start),
                len = shadow.len,
                pieces = format_args!("{piece_lo}..{piece_hi}"),
                fault = format_args!("{at:#x}"),
                access = if access == 0 { "read" } else { "write" },
                reason,
                "gpu-only tripwire fired: restored PAGE_READWRITE and demoted the piece run back to normal copyback"
            );
        } else {
            tracing::info!(
                start = format_args!("{:#x}", shadow.start),
                len = shadow.len,
                pieces = format_args!("{piece_lo}..{piece_hi}"),
                reason,
                "gpu-only piece run demoted back to normal copyback"
            );
        }
    }
}

/// Releases every promotion of `shadow` (whole buffer and piece runs),
/// restores the pages and adjusts the gauges. Returns what was released.
fn release_all(shadow: &Shadow) -> (bool, usize) {
    let Some(card) = &shadow.card else {
        return (false, 0);
    };
    let was_whole = shadow.gpu_only_state.swap(DEMOTED, Ordering::AcqRel) == PROMOTED;
    for run in remove_shadow(shadow.id) {
        let _ = run;
    }
    let pieces = shadow.gpu_only_promoted_pieces.swap(0, Ordering::AcqRel);
    {
        let mut tracker = locked(&card.gpu_only);
        tracker.active_runs.clear();
        for word in &card.gpu_only_bitmap {
            word.store(0, Ordering::Release);
        }
    }
    if was_whole {
        STATS[st::PROMOTED].fetch_sub(1, Ordering::Relaxed);
        STATS[st::PROMOTED_BYTES].fetch_sub(shadow.len, Ordering::Relaxed);
    }
    if pieces > 0 {
        STATS[st::PROMOTED].fetch_sub(1, Ordering::Relaxed);
        STATS[st::PROMOTED_BYTES].fetch_sub((pieces * PIECE) as u64, Ordering::Relaxed);
    }
    STATS[st::DEMOTED].fetch_add(u64::from(was_whole) + u64::from(pieces > 0), Ordering::Relaxed);
    (was_whole, pieces)
}

fn demote_whole(shadow: &Shadow, reason: &'static str) {
    let (was_whole, pieces) = release_all(shadow);
    if was_whole || pieces > 0 {
        tracing::warn!(
            start = format_args!("{:#x}", shadow.start),
            len = shadow.len,
            reason,
            "gpu-only promotion released: normal copyback resumes"
        );
    }
}

/// The copy is going or is being demoted wholesale: release every tripwire
/// of it, in [`Shadow`]'s `Drop`.
pub(super) fn disarm_all(shadow: &Shadow) {
    if mode() == 0 {
        return;
    }
    release_all(shadow);
}

fn note_fault(reason: &'static str, run: Run, at: usize, access: usize) {
    STATS[st::TRIPPED].fetch_add(1, Ordering::Relaxed);
    let Some(shadow) = run.shadow.upgrade() else {
        return;
    };
    if run.mode2 {
        demote_mode2_run(&shadow, run.id, run.piece_lo, run.piece_hi, reason, Some((at, access)));
    } else {
        demote_whole(&shadow, reason);
    }
}

/// Whether another live copy (buffer, loose window, placed copy) overlaps
/// `[start, end)`. A tripwire over shared title memory would fire on the
/// other copy's own reads and drag it down with this one.
fn overlaps_other(shadow: &Shadow, start: u64, end: u64) -> bool {
    let mut hit = false;
    super::for_each_overlapping(start, end.saturating_sub(start), |other| {
        if other.id != shadow.id && other.start < end && other.start.saturating_add(other.len) > start {
            hit = true;
        }
    });
    if hit {
        return true;
    }
    let placed = locked(&super::PLACED);
    placed.iter().any(|weak| {
        weak.upgrade().is_some_and(|other| {
            other.id != shadow.id && other.place.is_some() && other.start < end && other.start.saturating_add(other.len) > start
        })
    })
}

/// Frame line: one line a frame while a mode is on.
pub(super) fn log(frames: f64) {
    let mode = mode();
    if mode == 0 {
        return;
    }
    let promoted = STATS[st::PROMOTED].load(Ordering::Relaxed);
    let bytes = STATS[st::PROMOTED_BYTES].load(Ordering::Relaxed);
    let demoted = STATS[st::DEMOTED].load(Ordering::Relaxed);
    let tripped = STATS[st::TRIPPED].load(Ordering::Relaxed);
    let calls = STATS[st::SKIPPED_CALLS].swap(0, Ordering::Relaxed) as f64 / frames.max(1.0);
    let skipped = STATS[st::SKIPPED_BYTES].swap(0, Ordering::Relaxed) as f64 / 1e6 / frames.max(1.0);
    let armed = locked(&REGISTRY).runs.len();
    tracing::info!(
        "gpu-only copyback (LVINUX_GPU_COPYBACK={mode}, min={} MB, tripwire={}): {promoted} copies promoted ({:.1} MB), {demoted} \
         demoted ({tripped} by tripwire, {armed} runs armed); {calls:.1} merges/f skipped ({skipped:.1} MB/f)",
        min_bytes() >> 20,
        if tripwire_on() { "on" } else { "off" },
        bytes as f64 / (1 << 20) as f64,
    );
}

/// One armed `PAGE_NOACCESS` range: a Mode-1 whole buffer or a Mode-2 piece
/// run. The registry is also the fault handler's map back to the copy.
struct Run {
    id: u64,
    start: usize,
    end: usize,
    piece_lo: usize,
    piece_hi: usize,
    shadow_id: u64,
    shadow: Weak<Shadow>,
    mode2: bool,
    /// The committed sub-ranges made no-access, to restore.
    protected: Vec<(usize, usize)>,
}

/// What [`arm`] needs to know about the run it is arming.
struct Spec {
    shadow_id: u64,
    shadow: Weak<Shadow>,
    start: usize,
    end: usize,
    piece_lo: usize,
    piece_hi: usize,
    mode2: bool,
}

struct Registry {
    runs: Vec<Run>,
    /// Ranges restored in the last few disarms: a fault that was already in
    /// the handler chain when another thread disarmed finds its address here
    /// and, if the page is readable again, simply resumes.
    disarmed: Vec<(usize, usize)>,
}

static REGISTRY: Mutex<Registry> = Mutex::new(Registry { runs: Vec::new(), disarmed: Vec::new() });
static NEXT_RUN: AtomicU64 = AtomicU64::new(1);
static ARMED: AtomicUsize = AtomicUsize::new(0);
static LO: AtomicUsize = AtomicUsize::new(usize::MAX);
static HI: AtomicUsize = AtomicUsize::new(0);

fn refresh(registry: &mut Registry) {
    let mut lo = usize::MAX;
    let mut hi = 0usize;
    for run in &registry.runs {
        lo = lo.min(run.start);
        hi = hi.max(run.end);
    }
    LO.store(lo, Ordering::Relaxed);
    HI.store(hi, Ordering::Relaxed);
    ARMED.store(registry.runs.len(), Ordering::Release);
}

fn push_disarmed(registry: &mut Registry, start: usize, end: usize) {
    const KEPT: usize = 64;
    if registry.disarmed.len() >= KEPT {
        registry.disarmed.remove(0);
    }
    registry.disarmed.push((start, end));
}

/// Whether `at` falls in one of the ranges disarmed lately.
fn was_disarmed(registry: &Registry, at: usize) -> bool {
    registry.disarmed.iter().any(|&(start, end)| start <= at && at < end)
}

fn install() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: the handler only touches this module's registry and protections.
        unsafe {
            AddVectoredExceptionHandler(1, Some(on_fault));
        }
    });
}

fn next_id() -> u64 {
    NEXT_RUN.fetch_add(1, Ordering::Relaxed)
}

fn arm(spec: Spec) -> Option<u64> {
    arm_with(spec, next_id())
}

/// Arms `spec` under `run_id`: the committed, read-write pages of its
/// 4 KiB-aligned interior are made `PAGE_NOACCESS`. `None` if nothing could
/// be protected (the caller then demotes rather than elide unguarded bytes).
fn arm_with(spec: Spec, run_id: u64) -> Option<u64> {
    // The tripwire can only make the page-aligned interior of the run
    // no-access, so a spec with an unaligned bound would leave bytes of the
    // run unguarded while the caller elides their copyback. Callers trim
    // their runs to page bounds first; this refuses any spec that would not
    // be covered exactly, and the caller demotes it instead
    // (review-gpu-diffs, 2026-12-06).
    if spec.start.next_multiple_of(PAGE) != spec.start || spec.end & !(PAGE - 1) != spec.end {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                start = format_args!("{:#x}", spec.start),
                end = format_args!("{:#x}", spec.end),
                page = PAGE,
                "gpu-only tripwire refused: the run's bounds are not 4 KiB aligned, so part of it would be unguarded"
            );
        }
        return None;
    }
    if spec.start >= spec.end {
        return None;
    }
    install();
    let arm_start = spec.start.next_multiple_of(PAGE);
    let arm_end = spec.end & !(PAGE - 1);
    if arm_start >= arm_end {
        return None;
    }
    // Open any read-only guards first: their bookkeeping must not believe a
    // page is guarded while it is no-access, and their handler must not see
    // these pages as its own.
    crate::watch::landing_open_guards(arm_start, arm_end - arm_start);
    // A mapping change between the query and the protection would make the
    // ranges lie; holding the reading guard keeps it out.
    let _reading = crate::watch::title_memory_reading_now()?;
    // The committed read-write/read-only sub-ranges, without touching
    // unmapped, reserved or already no-access memory.
    let mut candidates: Vec<(usize, usize)> = Vec::new();
    let mut at = arm_start;
    while at < arm_end {
        // SAFETY: plain out buffer for the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        let n = unsafe { VirtualQuery(at as *const _, &mut info, std::mem::size_of_val(&info)) };
        if n == 0 {
            break;
        }
        let region_end = (info.BaseAddress as usize).saturating_add(info.RegionSize).min(arm_end);
        if region_end <= at {
            break;
        }
        if info.State == MEM_COMMIT && matches!(info.Protect, PAGE_READWRITE | PAGE_READONLY) {
            candidates.push((at, region_end - at));
        }
        at = region_end;
    }
    if candidates.is_empty() {
        return None;
    }
    // Hold the registry while protecting, so a fault on the first sub-range
    // blocks until arming finishes and then finds the whole run.
    let mut registry = locked(&REGISTRY);
    if registry.runs.iter().any(|run| run.start < arm_end && run.end > arm_start) {
        return None;
    }
    let mut protected: Vec<(usize, usize)> = Vec::with_capacity(candidates.len());
    for (start, len) in candidates {
        let mut old = 0u32;
        // SAFETY: committed title memory verified by the query above.
        let ok = unsafe { VirtualProtect(start as *const _, len, PAGE_NOACCESS, &mut old) } != 0;
        if ok && matches!(old, PAGE_READWRITE | PAGE_READONLY) {
            protected.push((start, len));
        } else if ok {
            // SAFETY: restore a protection that was not ours to change.
            unsafe { VirtualProtect(start as *const _, len, old, &mut old) };
        }
    }
    if protected.is_empty() {
        return None;
    }
    registry.runs.push(Run {
        id: run_id,
        start: arm_start,
        end: arm_end,
        piece_lo: spec.piece_lo,
        piece_hi: spec.piece_hi,
        shadow_id: spec.shadow_id,
        shadow: spec.shadow,
        mode2: spec.mode2,
        protected,
    });
    refresh(&mut registry);
    Some(run_id)
}

/// Disarms one run by id (`None` if it is not armed).
fn disarm_run(run_id: u64) -> Option<Run> {
    if ARMED.load(Ordering::Acquire) == 0 {
        return None;
    }
    let mut registry = locked(&REGISTRY);
    let position = registry.runs.iter().position(|run| run.id == run_id)?;
    let run = registry.runs.swap_remove(position);
    // SAFETY: pages this module made no-access.
    unsafe { restore(&run.protected) };
    push_disarmed(&mut registry, run.start, run.end);
    refresh(&mut registry);
    Some(run)
}

/// Disarms every run of `shadow_id` and returns them.
fn remove_shadow(shadow_id: u64) -> Vec<Run> {
    if ARMED.load(Ordering::Acquire) == 0 {
        return Vec::new();
    }
    let mut registry = locked(&REGISTRY);
    let mut removed = Vec::new();
    let mut i = 0;
    while i < registry.runs.len() {
        if registry.runs[i].shadow_id == shadow_id {
            let run = registry.runs.swap_remove(i);
            // SAFETY: pages this module made no-access.
            unsafe { restore(&run.protected) };
            push_disarmed(&mut registry, run.start, run.end);
            removed.push(run);
        } else {
            i += 1;
        }
    }
    if !removed.is_empty() {
        refresh(&mut registry);
    }
    removed
}

/// Restores `PAGE_READWRITE` for ranges [`arm_with`] made no-access.
///
/// # Safety
/// The ranges are committed title memory this module made `PAGE_NOACCESS`.
unsafe fn restore(protected: &[(usize, usize)]) {
    for &(start, len) in protected {
        let mut old = 0u32;
        // SAFETY: as the caller promises.
        let ok = unsafe { VirtualProtect(start as *const _, len, PAGE_READWRITE, &mut old) } != 0;
        if ok && !matches!(old, PAGE_NOACCESS | PAGE_READWRITE | PAGE_READONLY) {
            // SAFETY: put back a protection that was not ours to change.
            unsafe { VirtualProtect(start as *const _, len, old, &mut old) };
        }
    }
}

/// Whether `at` is committed and readable (`access` 0) or writable, after a
/// concurrent handler restored the run this fault belonged to.
fn accessible(at: usize, access: usize) -> bool {
    // SAFETY: plain out struct.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer.
    let n = unsafe { VirtualQuery(at as *const _, &mut info, std::mem::size_of_val(&info)) };
    if n == 0 || info.State != MEM_COMMIT {
        return false;
    }
    if access == 0 {
        matches!(info.Protect, PAGE_READWRITE | PAGE_READONLY)
    } else {
        info.Protect == PAGE_READWRITE
    }
}

/// The first access to a promoted run: restores its pages, demotes it, and
/// resumes the access. Reads and writes both count (`EXCEPTION_CONTINUE_SEARCH`
/// leaves other faults to `crate::watch` and the crash reporter).
unsafe extern "system" fn on_fault(info: *mut EXCEPTION_POINTERS) -> i32 {
    // SAFETY: the system passes the exception being dispatched.
    let record = unsafe { &*(*info).ExceptionRecord };
    if record.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS || record.NumberParameters < 2 {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let access = record.ExceptionInformation[0];
    if !matches!(access, 0 | 1) {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    if ARMED.load(Ordering::Acquire) == 0 {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let at = record.ExceptionInformation[1];
    if at < LO.load(Ordering::Relaxed) || at >= HI.load(Ordering::Relaxed) {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let tripped = {
        let mut registry = locked(&REGISTRY);
        if let Some(position) = registry.runs.iter().position(|run| run.start <= at && at < run.end) {
            let run = registry.runs.swap_remove(position);
            // SAFETY: pages this module made no-access.
            unsafe { restore(&run.protected) };
            push_disarmed(&mut registry, run.start, run.end);
            refresh(&mut registry);
            Some(run)
        } else if was_disarmed(&registry, at) {
            drop(registry);
            // Another thread disarmed this run while this fault was on its
            // way through the handler chain: the page is readable again, so
            // the access can simply rerun.
            return if accessible(at, access) { EXCEPTION_CONTINUE_EXECUTION } else { EXCEPTION_CONTINUE_SEARCH };
        } else {
            return EXCEPTION_CONTINUE_SEARCH;
        }
    };
    if let Some(run) = tripped {
        note_fault("cpu tripwire fault", run, at, access);
        return EXCEPTION_CONTINUE_EXECUTION;
    }
    EXCEPTION_CONTINUE_SEARCH
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{MEM_RESERVE, VirtualAlloc};

    /// Sixteen 64 KiB pieces, the minimum the copy needs to be eligible.
    const LEN: usize = 1 << 20;

    /// A 64 KiB-aligned, committed, read-write block of our own.
    fn aligned_memory(len: usize) -> usize {
        // SAFETY: fresh pages of our own; never let go (the copy holds no buffer to release).
        let base = unsafe { VirtualAlloc(std::ptr::null(), len + PIECE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
        assert_ne!(base, 0, "VirtualAlloc failed");
        (base + PIECE - 1) & !(PIECE - 1)
    }

    fn carded(start: usize, len: usize) -> Arc<Shadow> {
        let shadow = Shadow::unbacked(start as u64, start as *mut u8, len as u64, true);
        let _ = shadow.card.as_ref().unwrap().me.set(Arc::downgrade(&shadow));
        shadow
    }

    fn protection(at: usize) -> u32 {
        // SAFETY: plain out struct.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer.
        let n = unsafe { VirtualQuery(at as *const _, &mut info, std::mem::size_of_val(&info)) };
        assert_ne!(n, 0, "VirtualQuery failed");
        info.Protect
    }

    fn armed_over(start: usize, end: usize) -> bool {
        let registry = locked(&REGISTRY);
        registry.runs.iter().any(|run| run.start < end && run.end > start)
    }

    /// A run promotes only once every piece of it has come back
    /// `MODE2_CONSECUTIVE` times, and then the compare/gather seams stop
    /// offering its pieces to the fetch path.
    #[test]
    fn a_piece_run_promotes_only_after_consecutive_writebacks() {
        let start = aligned_memory(LEN);
        let shadow = carded(start, LEN);
        for round in 1..MODE2_CONSECUTIVE {
            note_fetched_mode2(&shadow, &[(0, LEN)], MODE2_CONSECUTIVE, true);
            assert!(!any_piece(&shadow), "promoted after {round} writebacks");
        }
        note_fetched_mode2(&shadow, &[(0, LEN)], MODE2_CONSECUTIVE, true);
        assert!(any_piece(&shadow), "not promoted after {MODE2_CONSECUTIVE} writebacks");
        assert!(range_all(&shadow, 0, LEN), "only part of the run is promoted");
        assert!(shadow.card_span(start, start + LEN).is_none(), "the promoted span is still offered to the compare");
        let span = shadow.card_run(0, LEN);
        for i in 0..span.pieces {
            let (lo, hi) = shadow.card_piece(&span, i);
            assert_eq!(lo, hi, "piece {i} is still offered to the fetch path");
        }
        // Leave no armed range behind: with the switch off `Shadow`'s drop
        // does not disarm.
        note_upload_mode(2, &shadow, &[(0, LEN)]);
        assert!(!armed_over(start, start + LEN), "the demoted run was left armed");
    }

    /// A merge of a promoted piece is gated before any host read, and the
    /// instrumentation counts it.
    #[test]
    fn a_promoted_piece_is_not_merged_from_the_card() {
        let start = aligned_memory(LEN);
        let shadow = carded(start, LEN);
        for _ in 0..MODE2_CONSECUTIVE {
            note_fetched_mode2(&shadow, &[(0, LEN)], MODE2_CONSECUTIVE, true);
        }
        assert!(range_all(&shadow, 0, LEN));
        let mut title = vec![0x5a; 4096];
        let gpu = vec![0xff; PIECE];
        let before = STATS[st::SKIPPED_CALLS].load(Ordering::Relaxed);
        assert_eq!(shadow.card_merge(0, &gpu, &mut title), 0);
        assert_eq!(
            STATS[st::SKIPPED_CALLS].load(Ordering::Relaxed),
            before + 1,
            "the merge did not take the promoted-piece gate"
        );
        assert_eq!(title, vec![0x5a; 4096], "the skipped merge touched title scratch or title memory");
        note_upload_mode(2, &shadow, &[(0, LEN)]);
        assert!(!armed_over(start, start + LEN), "the demoted run was left armed");
    }

    /// A CPU read of a promoted run faults on `PAGE_NOACCESS`, the handler
    /// restores the page, and the run is demoted — the read resumes with the
    /// old bytes (the documented one-read trade).
    #[test]
    fn a_host_read_trips_the_tripwire_and_demotes_the_run() {
        let start = aligned_memory(LEN);
        let shadow = carded(start, LEN);
        for _ in 0..MODE2_CONSECUTIVE {
            note_fetched_mode2(&shadow, &[(0, LEN)], MODE2_CONSECUTIVE, true);
        }
        assert!(any_piece(&shadow), "not promoted");
        assert!(armed_over(start, start + LEN), "the promoted run is not armed");
        assert_eq!(protection(start), PAGE_NOACCESS, "the promoted run's pages are not no-access");
        let tripped = STATS[st::TRIPPED].load(Ordering::Relaxed);
        // SAFETY: our own page; the tripwire handler restores it and resumes this read.
        let byte = unsafe { std::ptr::read_volatile(start as *const u8) };
        let _ = byte;
        assert_eq!(protection(start), PAGE_READWRITE, "the handler did not restore the page");
        assert!(!any_piece(&shadow), "the run was not demoted");
        assert!(!piece_is_gpu_only(&shadow, 0));
        assert!(!range_all(&shadow, 0, LEN));
        assert!(shadow.card_span(start, start + LEN).is_some(), "the span is still elided after demotion");
        assert!(!armed_over(start, start + LEN), "the demoted run is still armed");
        assert!(STATS[st::TRIPPED].load(Ordering::Relaxed) > tripped, "the fault was not counted");
    }

    /// A CPU write trips the same way, and a demoted piece is never promoted
    /// again (sticky), so a fight between CPU and GPU writes cannot arm and
    /// disarm a tripwire every frame.
    #[test]
    fn a_host_write_trips_the_tripwire_and_the_piece_stays_demoted() {
        let start = aligned_memory(LEN);
        let shadow = carded(start, LEN);
        for _ in 0..MODE2_CONSECUTIVE {
            note_fetched_mode2(&shadow, &[(0, LEN)], MODE2_CONSECUTIVE, true);
        }
        assert!(any_piece(&shadow));
        // SAFETY: our own page; the tripwire handler restores it and resumes this write.
        unsafe { std::ptr::write_volatile(start as *mut u8, 7) };
        assert_eq!(protection(start), PAGE_READWRITE, "the handler did not restore the page");
        assert!(!any_piece(&shadow));
        for _ in 0..2 * MODE2_CONSECUTIVE {
            note_fetched_mode2(&shadow, &[(0, LEN)], MODE2_CONSECUTIVE, true);
        }
        assert!(!any_piece(&shadow), "a demoted piece was promoted again");
        assert!(!armed_over(start, start + LEN), "a demoted piece was armed again");
        assert_eq!(protection(start), PAGE_READWRITE, "a demoted piece's pages were made no-access again");
    }

    /// A CPU upload into a promoted run demotes it without a fault: the
    /// upload path is not a read, so no tripwire fires; the run is disarmed
    /// and its pages restored.
    #[test]
    fn a_cpu_upload_demotes_an_overlapping_promoted_run() {
        let start = aligned_memory(LEN);
        let shadow = carded(start, LEN);
        for _ in 0..MODE2_CONSECUTIVE {
            note_fetched_mode2(&shadow, &[(0, LEN)], MODE2_CONSECUTIVE, true);
        }
        assert!(any_piece(&shadow));
        note_upload_mode(2, &shadow, &[(0, PIECE)]);
        assert!(!any_piece(&shadow), "the upload did not demote the run");
        assert!(!range_all(&shadow, 0, LEN));
        assert!(shadow.card_span(start, start + LEN).is_some());
    }

    /// Without a tripwire a promotion has no way back, so the candidate run
    /// is refused and demoted: no piece is promoted, no copyback is elided.
    /// Sabotage: skip the refusal and promote anyway (the pre-fix
    /// behaviour), and the first `any_piece` assertion fails
    /// (review-gpu-diffs, 2026-12-06).
    #[test]
    fn a_run_never_promotes_without_a_tripwire() {
        let start = aligned_memory(LEN);
        let shadow = carded(start, LEN);
        for _ in 0..MODE2_CONSECUTIVE {
            note_fetched_mode2(&shadow, &[(0, LEN)], MODE2_CONSECUTIVE, false);
        }
        assert!(!any_piece(&shadow), "promoted without a tripwire");
        assert!(!range_all(&shadow, 0, LEN), "pieces are marked gpu-only without a tripwire");
        assert!(!armed_over(start, start + LEN), "a run was armed with the tripwire off");
        assert_eq!(protection(start), PAGE_READWRITE, "the pages were made no-access");
        // No copyback elision: the span is still offered, and every piece of
        // it has bytes to fetch.
        let span = shadow.card_span(start, start + LEN).expect("the unpromoted span is still compared");
        for i in 0..span.pieces {
            let (lo, hi) = shadow.card_piece(&span, i);
            assert!(lo < hi, "piece {i} is offered empty without a promotion");
        }
        // The refused candidate was demoted (sticky), as an arm failure
        // would leave it: arming later in the same run cannot promote it.
        for _ in 0..2 * MODE2_CONSECUTIVE {
            note_fetched_mode2(&shadow, &[(0, LEN)], MODE2_CONSECUTIVE, true);
        }
        assert!(!any_piece(&shadow), "a refused piece was promoted on a later pass");
        assert!(!armed_over(start, start + LEN), "a refused piece was armed on a later pass");
    }

    /// The tripwire must cover every byte of the run whose copyback it
    /// makes safe: a spec whose bounds are not page-aligned is refused (the
    /// caller demotes), and an aligned one arms exactly its interior.
    /// Sabotage: return the pre-fix `Some` for an unaligned spec (rounding
    /// its bounds), and the first two assertions fail (review-gpu-diffs,
    /// 2026-12-06).
    #[test]
    fn arm_with_refuses_a_spec_it_cannot_cover_exactly() {
        let start = aligned_memory(LEN);
        let shadow = carded(start, LEN);
        let spec = |start: usize, end: usize| Spec {
            shadow_id: shadow.id,
            shadow: Arc::downgrade(&shadow),
            start,
            end,
            piece_lo: 0,
            piece_hi: shadow.gpu_only_total,
            mode2: true,
        };
        // One byte at the front outside the page-aligned interior.
        assert_eq!(arm_with(spec(start + 1, start + LEN), next_id()), None, "an unaligned start was armed");
        // One byte at the back.
        assert_eq!(arm_with(spec(start, start + LEN - 1), next_id()), None, "an unaligned end was armed");
        assert_eq!(protection(start), PAGE_READWRITE, "a refused spec touched the pages");
        assert!(!armed_over(start, start + LEN), "a refused spec armed a run");
        // Page-aligned bounds arm, and disarm restores the pages.
        let id = arm_with(spec(start, start + LEN), next_id()).expect("an aligned spec was refused");
        assert!(armed_over(start, start + LEN), "the aligned spec did not arm");
        assert_eq!(protection(start), PAGE_NOACCESS, "the armed run's pages are not no-access");
        assert_eq!(disarm_run(id).map(|run| run.id), Some(id), "the armed run was not found by its id");
        assert_eq!(protection(start), PAGE_READWRITE, "disarm did not restore the pages");
    }
}
