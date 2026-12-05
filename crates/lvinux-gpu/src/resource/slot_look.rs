//! Slot eviction's look, off the submitting thread (`LVINUX_SLOT_EVICT=1`).
//!
//! With the card over its line, every [`super::slot_evict`] pass looked at
//! every title texture under the textures table's lock and then at every slot
//! of every heap ([`crate::descriptor::evictable_slots`]), on the thread that
//! submitted: 28-79 ms a second on an 8 GB card (#1644), 57-104 ms a sweep on
//! an RTX 4080 16 GB at 4K output with about 58,000 title textures (a fork's
//! run R8, 2026-11-29, 200 sweeps of 20 ms or more). The look moves to
//! `lvinux-slot-look`, one look at a time, holding the table
//! [`SLOT_LOOK_PART`] entries at a time; the choice it makes is carried out at
//! the next sweep ([`slot_evict_ready`]), each texture looked at again first
//! ([`slot_still_victim`]). The rules, the order and the caps are the same;
//! only where and when the look runs moves. A flush (F7, F8) still looks on
//! the calling thread, and so does every pass when no look thread can be
//! started: the old inline look is the fallback for good.
//!
//! Ported from `origin/main` 5a1c053f, 8c82f6e4, 846517fd and 1de7f34f
//! (memory stack by skornuta, skornuta/victory-memory-stack 57fb136,
//! GPL-3.0).

use super::{fills, oldest_covering, textures, Resource, FLUSH_HARD, KINDS, SLOT_EVICT, SLOT_STATE};
use crate::object::This;
use std::sync::atomic::{AtomicBool, Ordering};

/// What a [`super::slot_evict`] pass asks for: the bytes to let go, how long
/// and for how many frames a copy must have been unused, the frame of the
/// pass and the frame `evict_idle_ms` before it, how long a texture that came
/// back is not taken again, and the flush asked for (0: none).
#[derive(Clone, Copy)]
pub(super) struct SlotJob {
    pub(super) need: u64,
    pub(super) evict_idle_ms: u64,
    pub(super) frames: u64,
    pub(super) frame: u64,
    pub(super) cutoff: u64,
    pub(super) protect_ms: u64,
    pub(super) flush: u8,
}

/// What [`slot_look`] found: the idle copies (address, last use, bytes) and
/// the host texture of each (raw pointer to address).
#[derive(Default)]
pub(super) struct SlotLook {
    copies: Vec<(usize, u64, u64)>,
    raws: std::collections::HashMap<usize, usize>,
}

/// A texture [`slot_choose`] picked: its address, its host texture (raw
/// pointer) and its slots (heap, index, picked by index).
pub(super) struct SlotVictim {
    at: usize,
    raw: usize,
    slots: Vec<crate::descriptor::EvictionSlot>,
}

/// [`super::slot_evict`]'s look at title texture `at`; the caller holds the
/// table.
pub(super) fn slot_look(at: usize, job: &SlotJob, look: &mut SlotLook) {
    use std::sync::atomic::Ordering::Relaxed;
    // SAFETY: as in `let_go_idle` (the caller holds the table).
    let r = unsafe { &*(at as *const Resource) };
    if !fills(&r.desc) || crate::texture::host_wrote(at) {
        return;
    }
    let back = r.host.slot_returned.load(Relaxed);
    if job.flush != FLUSH_HARD && back != 0 && !crate::host::long_ago(back, job.protect_ms, 0) {
        return;
    }
    let stamp = r.host.used.load(Relaxed);
    if stamp == 0 || !crate::host::long_ago(stamp, job.evict_idle_ms, job.frames) {
        return;
    }
    let made = r.host.made.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((host, _)) = made.as_ref()
        && std::sync::Arc::strong_count(host) == 1
    {
        look.copies.push((at, stamp & 0xffff_ffff, host.bytes));
        look.raws.insert(windows::core::Interface::as_raw(&host.texture) as usize, at);
    }
}

/// Of what [`slot_look`] found, the textures whose slots may all be let go
/// (`crate::descriptor::evictable_slots`), the oldest first, until their
/// bytes cover the job's need.
pub(super) fn slot_choose(look: SlotLook, job: &SlotJob) -> Vec<SlotVictim> {
    use std::sync::atomic::Ordering::Relaxed;
    let SlotLook { mut copies, raws } = look;
    if copies.is_empty() {
        return Vec::new();
    }
    let (mut slots, kept, blocked, cold) = crate::descriptor::evictable_slots(&raws, job.frame, job.cutoff);
    SLOT_STATE[3].store(raws.len() as u64, Relaxed);
    SLOT_STATE[2].store(blocked, Relaxed);
    SLOT_STATE[1].store(kept, Relaxed);
    {
        let cold: std::collections::HashSet<usize> = cold.into_iter().collect();
        let bytes: u64 = copies.iter().filter(|c| cold.contains(&c.0)).map(|c| c.2).sum();
        crate::sampled::COLD[0].store(blocked, Relaxed);
        crate::sampled::COLD[1].store(cold.len() as u64, Relaxed);
        crate::sampled::COLD[2].store(bytes, Relaxed);
    }
    copies.retain(|&(at, ..)| slots.contains_key(&at));
    let raw_of: std::collections::HashMap<usize, usize> = raws.iter().map(|(&raw, &at)| (at, raw)).collect();
    oldest_covering(copies, job.need)
        .into_iter()
        .filter_map(|at| Some(SlotVictim { at, raw: *raw_of.get(&at)?, slots: slots.remove(&at)? }))
        .collect()
}

/// Whether [`super::slot_evict`]'s look runs on a thread of its own
/// (`LVINUX_SLOT_EVICT=1`, the feature's switch: off unless `1`; a
/// diagnostics A/B run can turn it off while the title runs). With it off,
/// or when no look thread can be started, the whole pass looks on the
/// calling thread, as before.
pub(super) fn slot_evict_aside() -> bool {
    crate::asked_for!("LVINUX_SLOT_EVICT")
}

/// Since the start, of slot eviction aside: looks, their microseconds, the
/// longest look's; textures let go at the next sweep, those kept at their
/// second look, and the longest carrying out (microseconds).
static SLOT_ASIDE: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// The table's entries looked at under one hold of its lock, aside.
const SLOT_LOOK_PART: usize = 4096;

/// Up to `most` entries of the table `all` from `from` on, and where the
/// next part begins (`None`: that was the last).
fn table_part(all: &std::collections::BTreeSet<usize>, from: usize, most: usize) -> (Vec<usize>, Option<usize>) {
    let part: Vec<usize> = all.range(from..).take(most).copied().collect();
    let next = match part.last() {
        Some(&last) if part.len() == most => last.checked_add(1),
        _ => None,
    };
    (part, next)
}

/// The state of the look aside, one per process: one look at a time, the
/// newest choice kept for the next sweep, and whether a look thread could
/// ever be started. A type of its own so that tests exercise the states
/// without the process's look (and without a GPU).
struct LookState {
    /// A look is running; a request while one does is dropped (the next
    /// sweep asks again with the then-current numbers).
    looking: AtomicBool,
    /// No look thread could be started: every pass looks on its calling
    /// thread, as before, for good.
    no_thread: AtomicBool,
    /// The choice of the last look, waiting for the next sweep. A newer
    /// look's choice replaces one not yet carried out: the newest wins.
    ready: std::sync::Mutex<Option<(SlotJob, Vec<SlotVictim>)>>,
    has_ready: AtomicBool,
}

impl LookState {
    const fn new() -> Self {
        LookState {
            looking: AtomicBool::new(false),
            no_thread: AtomicBool::new(false),
            ready: std::sync::Mutex::new(None),
            has_ready: AtomicBool::new(false),
        }
    }

    /// The right to run a look now; `None` while one runs. The token clears
    /// the flag when dropped, a panic included.
    fn begin(&self) -> Option<LookToken<'_>> {
        (!self.looking.swap(true, Ordering::AcqRel)).then(|| LookToken(self))
    }

    fn thread_failed(&self) -> bool {
        self.no_thread.load(Ordering::Acquire)
    }

    fn note_thread_failed(&self) {
        self.no_thread.store(true, Ordering::Release);
    }

    /// Keeps `job`'s choice as the one the next sweep carries out.
    fn store(&self, job: SlotJob, victims: Vec<SlotVictim>) {
        *self.ready.lock().unwrap_or_else(|e| e.into_inner()) = Some((job, victims));
        self.has_ready.store(true, Ordering::Release);
    }

    /// Takes the waiting choice, if any.
    fn take(&self) -> Option<(SlotJob, Vec<SlotVictim>)> {
        if !self.has_ready.load(Ordering::Acquire) || !self.has_ready.swap(false, Ordering::AcqRel) {
            return None;
        }
        self.ready.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

/// Clears [`LookState::looking`] however the look ends.
struct LookToken<'a>(&'a LookState);

impl Drop for LookToken<'_> {
    fn drop(&mut self) {
        self.0.looking.store(false, Ordering::Release);
    }
}

/// The process's look aside.
static SLOT_LOOK: LookState = LookState::new();

/// Begins [`super::slot_evict`]'s look on a thread of its own, unless one
/// runs. `true` when this pass need not look itself: a look started, or one
/// was already running. `false` when no look thread can be started (then,
/// and for every later pass, the caller looks on its own thread, as before).
pub(super) fn slot_look_aside(job: SlotJob) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    let state: &'static LookState = &SLOT_LOOK;
    if state.thread_failed() {
        return false;
    }
    let Some(token) = state.begin() else {
        // One look runs; this job is dropped, and the next sweep asks again.
        return true;
    };
    let look = move || {
        // Cleared however the look ends, a panic included, by the token.
        let _token = token;
        let began = std::time::Instant::now();
        let mut look = SlotLook::default();
        let mut from = 0usize;
        loop {
            let all = textures();
            let (part, next) = table_part(&all, from, SLOT_LOOK_PART);
            for &at in &part {
                slot_look(at, &job, &mut look);
            }
            drop(all);
            match next {
                Some(next) => from = next,
                None => break,
            }
        }
        // (The slots after the table: a thread making a slot takes the
        // table under the slot's lock.)
        let victims = slot_choose(look, &job);
        let us = began.elapsed().as_micros() as u64;
        SLOT_ASIDE[0].fetch_add(1, Relaxed);
        SLOT_ASIDE[1].fetch_add(us, Relaxed);
        SLOT_ASIDE[2].fetch_max(us, Relaxed);
        if !victims.is_empty() {
            state.store(job, victims);
        }
        let n = SLOT_ASIDE[0].load(Relaxed);
        if n.is_power_of_two() || n.is_multiple_of(64) {
            let s = SLOT_ASIDE.each_ref().map(|c| c.load(Relaxed));
            tracing::info!(
                "slot eviction aside (LVINUX_SLOT_EVICT=1), since the start: {} looks off the submitting thread, {:.1} ms each, \
                 the longest {:.1}; {} textures let go at the next sweep, {} kept at their second look, the longest carrying out {:.2} ms",
                s[0],
                s[1] as f64 / 1e3 / s[0].max(1) as f64,
                s[2] as f64 / 1e3,
                s[3],
                s[4],
                s[5] as f64 / 1e3
            );
        }
    };
    if std::thread::Builder::new().name("lvinux-slot-look".into()).spawn(look).is_err() {
        // The token died with the closure. Look on this thread from now on.
        state.note_thread_failed();
        return false;
    }
    true
}

/// At every sweep before the textures' pass: carries out the choice a look
/// aside made, if one is waiting ([`slot_evict_aside`]).
pub(super) fn slot_evict_ready() {
    use std::sync::atomic::Ordering::Relaxed;
    let Some((job, victims)) = SLOT_LOOK.take() else {
        return;
    };
    let began = std::time::Instant::now();
    slot_apply(victims, &job, true);
    SLOT_ASIDE[5].fetch_max(began.elapsed().as_micros() as u64, Relaxed);
}

/// Whether `victim`, chosen by a look aside a while ago, may still be let
/// go: still in the table, still unused for the job's idle time, the same
/// host copy held by its texture alone, and every one of its slots still
/// showing it and still safe to put back to waiting
/// (`crate::descriptor::slots_still_evictable`). A slot made of the copy
/// since was a use of it (`hosted` stamps `used`), so it fails the second.
fn slot_still_victim(victim: &SlotVictim, job: &SlotJob) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    let same = {
        let all = textures();
        all.contains(&victim.at) && {
            // SAFETY: in the table, which is held.
            let r = unsafe { &*(victim.at as *const Resource) };
            let stamp = r.host.used.load(Relaxed);
            stamp != 0
                && crate::host::long_ago(stamp, job.evict_idle_ms, job.frames)
                && r.host.made.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|(host, _)| {
                    std::sync::Arc::strong_count(host) == 1
                        && windows::core::Interface::as_raw(&host.texture) as usize == victim.raw
                })
        }
    };
    // (The slots after the table, as in the look.)
    same && crate::descriptor::slots_still_evictable(victim.raw, &victim.slots, crate::frame::current(), job.cutoff)
}

/// Whether [`slot_apply`] must keep a chosen texture whole: a slot was busy
/// or had changed under the plan (`changed`), even when other slots of the
/// texture were already put back to waiting. The copy stays, and the slots
/// already reset are queued for restoration; `texture_made` is not called.
fn keeps_texture(changed: bool) -> bool {
    changed
}

/// Lets go of the host copies of `victims` with their slots; how many and
/// their bytes. `again`: they were chosen a while ago, aside, and each is
/// looked at once more first ([`slot_still_victim`]), and kept unless it
/// passes.
pub(super) fn slot_apply(victims: Vec<SlotVictim>, job: &SlotJob, again: bool) -> (u64, u64) {
    use std::sync::atomic::Ordering::Relaxed;
    let &SlotJob { evict_idle_ms, frames, .. } = job;
    let (mut n, mut bytes) = (0u64, 0u64);
    for victim in victims {
        if again && !slot_still_victim(&victim, job) {
            SLOT_ASIDE[4].fetch_add(1, Relaxed);
            continue;
        }
        let SlotVictim { at, raw, slots } = victim;
        // Keep the texture if a slot is busy or has changed, even if some
        // of its other slots were already reset.
        let (reset, changed) = crate::descriptor::evict_slots(at, raw, &slots);
        SLOT_EVICT[2].fetch_add(reset, Relaxed);
        if keeps_texture(changed) {
            SLOT_EVICT[6].fetch_add(1, Relaxed);
            continue;
        }
        let outcome = {
            let all = textures();
            if !all.contains(&at) {
                None
            } else {
                // SAFETY: `at` is still in `TEXTURES` under the held lock.
                let r = unsafe { &*(at as *const Resource) };
                let gone = {
                    let mut made = r.host.made.lock().unwrap_or_else(|e| e.into_inner());
                    let idle = made.as_ref().is_some_and(|(host, _)| {
                        crate::host::long_ago(r.host.used.load(Relaxed), evict_idle_ms, frames)
                            && std::sync::Arc::strong_count(host) == 1
                            && windows::core::Interface::as_raw(&host.texture) as usize == raw
                    });
                    if idle {
                        // As the sweep lets a copy go (`let_go_idle`).
                        crate::texture::unstage(at as This);
                        r.host.wanted.store(u32::MAX, Relaxed);
                        r.host.used.store(0, Relaxed);
                        r.host.slot_evicted.store(crate::host::moment().max(1), Relaxed);
                        made.take()
                    } else {
                        None
                    }
                };
                if gone.is_some() {
                    r.host.gone.store(true, Relaxed);
                }
                Some(gone)
            }
        };
        match outcome {
            Some(Some((host, _))) => {
                KINDS[2].fetch_add(1, Relaxed);
                KINDS[3].fetch_add(host.bytes, Relaxed);
                SLOT_EVICT[0].fetch_add(1, Relaxed);
                SLOT_EVICT[1].fetch_add(host.bytes, Relaxed);
                n += 1;
                bytes += host.bytes;
                SLOT_ASIDE[3].fetch_add(u64::from(again), Relaxed);
                crate::host::retire(host);
            }
            Some(None) => {
                // Used meanwhile: its slots are made again before the next
                // submission.
                SLOT_EVICT[6].fetch_add(1, Relaxed);
                crate::descriptor::texture_made(at);
            }
            None => {}
        }
    }
    if n > 0 {
        crate::host::trail(|| format!("sweep: {n} host copies let go with their slots under pressure ({} KiB)", bytes >> 10));
    }
    (n, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(need: u64) -> SlotJob {
        SlotJob {
            need,
            evict_idle_ms: 5_000,
            frames: 4,
            frame: 100,
            cutoff: 50,
            protect_ms: crate::resource::PROTECT_MS,
            flush: 0,
        }
    }

    fn victim(raw: usize) -> SlotVictim {
        SlotVictim { at: 0x1000, raw, slots: Vec::new() }
    }

    /// The look aside walks the table a part at a time: every entry once,
    /// in order, whatever the part's size, and an empty table in one part.
    #[test]
    fn the_table_is_walked_in_parts_every_entry_once() {
        let all: std::collections::BTreeSet<usize> = (0..10_000).map(|i| 0x1000 + i * 0x40).collect();
        for most in [1, 7, 4096, 10_000, 20_000] {
            let (mut seen, mut from, mut parts) = (Vec::new(), 0usize, 0);
            loop {
                let (part, next) = table_part(&all, from, most);
                assert!(part.len() <= most);
                seen.extend(part);
                parts += 1;
                match next {
                    Some(next) => from = next,
                    None => break,
                }
            }
            assert_eq!(seen, all.iter().copied().collect::<Vec<_>>(), "parts of {most}");
            assert!(parts <= all.len() / most + 1);
        }
        let (part, next) = table_part(&std::collections::BTreeSet::new(), 0, 16);
        assert!(part.is_empty() && next.is_none());
        // The highest address ends the walk.
        let top: std::collections::BTreeSet<usize> = [usize::MAX].into();
        assert_eq!(table_part(&top, 0, 1), (vec![usize::MAX], None));
    }

    /// One look runs at a time: a request while one does starts nothing and
    /// is dropped; the next may look once the first is done. Of two choices
    /// made before a sweep carries one out, the newest is the one it takes.
    #[test]
    fn the_look_runs_one_at_a_time_and_the_newest_choice_wins() {
        let state = LookState::new();
        let first = state.begin().expect("a look starts when none runs");
        assert!(state.begin().is_none(), "a look already runs: no second one");
        drop(first);
        assert!(state.begin().is_some(), "the next look starts once the first is done");
        // The sweep takes only the newest choice waiting.
        state.store(job(1), vec![victim(0x20)]);
        state.store(job(2), vec![victim(0x30)]);
        let (job, victims) = state.take().expect("a choice waits");
        assert_eq!((job.need, victims[0].raw), (2, 0x30), "the newest look's choice wins");
        assert!(state.take().is_none(), "taken once");
        // A look thread that could not start keeps the inline fallback.
        assert!(!state.thread_failed());
        state.note_thread_failed();
        assert!(state.thread_failed());
    }

    /// A slot re-made, re-pointed or replaced with another heap instance
    /// since the look is not the descriptor the plan named: the texture is
    /// kept whole (846517fd). A slot that no longer shows the planned
    /// resource at all has nothing to unmake, and does not block.
    #[test]
    fn a_descriptor_remade_since_the_look_keeps_its_texture() {
        let slot = crate::descriptor::EvictionSlot { heap: 0x30, heap_id: 7, index: 3, indexed: false, key: 0x10 };
        // Still exactly the descriptor the look found: it may go back to waiting.
        assert_eq!(slot.evicted(7, 0x10, Some(0x2000), 0x2000), Some(true));
        assert!(slot.still(7, Some(0x10), Some(0x2000), 0x2000));
        // Re-made under the plan (a new key): keep the texture.
        assert_eq!(slot.evicted(7, 0x11, Some(0x2000), 0x2000), None, "re-made descriptor");
        assert!(!slot.still(7, Some(0x11), Some(0x2000), 0x2000));
        // It now shows another host resource: keep it too.
        assert_eq!(slot.evicted(7, 0x10, Some(0x3000), 0x2000), None, "another host resource");
        assert!(!slot.still(7, Some(0x10), Some(0x3000), 0x2000));
        // A different heap instance at the same address: keep.
        assert_eq!(slot.evicted(8, 0x10, Some(0x2000), 0x2000), None, "another heap instance");
        assert!(!slot.still(8, Some(0x10), Some(0x2000), 0x2000));
        // `make_again` invalidated the key but the old view still shows it: keep.
        assert_eq!(slot.evicted(7, 0, Some(0x2000), 0x2000), None, "keyless but still shown");
        // No key and no longer showing it: nothing to unmake.
        assert_eq!(slot.evicted(7, 0, Some(0x3000), 0x2000), Some(false));
        // The second look wants the same identity, key included.
        assert!(!slot.still(7, None, Some(0x2000), 0x2000), "no key now");
    }

    /// A slot busy under the plan keeps its texture whole even when other
    /// slots of the same texture were already put back to waiting (8c82f6e4).
    #[test]
    fn a_busy_descriptor_slot_keeps_its_texture() {
        assert!(keeps_texture(true), "a busy or changed slot keeps the host copy whole");
        assert!(!keeps_texture(false), "with every slot dealt with the copy may go if idle");
    }
}
