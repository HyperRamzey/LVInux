//! The placeline mover: a copy of a title buffer that fell back to the
//! PC's memory, asked for again, gets a side in the card's own memory while
//! no shader writes it (`LVINUX_PLACE_MOVE=1`, exact `1`; off by default,
//! and inert when off — the copy is made once by [`super::lookup_buffer`]
//! and never moved again).
//!
//! A title buffer's copy takes a side in the card's memory only while
//! [`super::card_admission`] admits it ([`super::card_room_for`]); a copy
//! turned down stays in the PC's memory for as long as the title keeps the
//! buffer, and nothing asks again (`lookup_buffer` asks once). The mover
//! revisits those copies once a frame: one asked for in this frame or the
//! one before, never declared written by a shader and with no write in
//! flight may be given a device-local side, under the same budget that
//! refused it and no more than 64 MiB a frame.
//!
//! Ported from skuza-oss/vodka `crates/larp-gpu/src/cardmem/placeline.rs` at
//! `6185e400` (GPL-3.0; this tree is GPL-3.0). There `LARP_PLACE_MOVE` is on
//! by default (`placeline.rs:15`), the mover runs under the submission lock
//! before a flight is planned (`placeline.rs:79-80`), and the changelog
//! states the win as "promoting hot spilled read-only shadows back into
//! VRAM up to 64 MiB/frame" (`CHANGELOG.md:267`). The rule there: a copy is
//! a candidate when it spilled (`Mark::spilled`, `placeline.rs:27`), was
//! asked for with a draw read in the last frame or the one before
//! (`Mark::asked`, `:33`; `Mark::recent`, `:62`), and was never written
//! (`Mark::wrote`, `:48`, makes it terminal), and at the move no flight
//! writes its range (`host::flights_write`, `:117`) and none of its own
//! writes is pending (`copy.writes_pending`, `:118`). Its `place_move`
//! (`crates/larp-gpu/src/shadow.rs:5318`) builds a replacement copy, swaps
//! it into the table that names it, and retires the old copy past the
//! submissions in the air.
//!
//! What is not ported, and why: the fork's mover runs over every spilled
//! copy, including ray-tracing arenas of title memory. Ours spill under
//! their own cap ([`super::ARENA_SPILLED_BYTES`]) in [`super::by_address`],
//! but they are writable by any shader that reaches them through the
//! title-memory directory (`crate::memory`), and such a write is not
//! declared to the copy — `by_address`'s own doc says what shaders write
//! there "is not brought back, so the copy is the only place that has it".
//! Read-only cannot be proven for them, which is the invariant the fork's
//! rule rests on. Their GPU binding is also a descriptor slot written once
//! for the heap's life (`crate::memory::ready`'s `heap.raw_uav_at`); a
//! re-point would need that heap's record and a rewrite synchronised with
//! flights, neither of which this pass can reach from `shadow`. The
//! registered title buffers below are the class the fork's own first lines
//! name — copies that "fell back to system memory under the VRAM placement
//! line or the shadow pools' caps" (`placeline.rs:1-2`). Windows outside
//! buffers already have the same second chance in-tree
//! ([`super::card_late_windows`], `LVINUX_CARD_WINDOWS_LATE`), built the
//! same way this pass builds its replacement.
//!
//! Safety: a promotion changes the table's entry under the table's write
//! lock, so a lookup hands out the old copy or the new one, never half of
//! each. The old copy's buffer becomes the new copy's CPU side
//! ([`super::CardCpu::Shared`]), so it stays alive and is still the bytes
//! every refresh and send reads. The old shadow goes to `crate::host::retire`,
//! which drops it only after every submission that may name it has finished
//! (the bury lag covers lists recorded and not yet sent), so a flight still
//! reading the old buffer reads the same bytes from it.
//!
//! Nothing else may still show that buffer. A descriptor slot made before
//! the move goes on binding it, and after the move that buffer is the
//! replacement's CPU side: a shader write through such a slot would land in
//! the staging, where the card-side compare never looks, would never be
//! copied back, and the next refresh would overwrite it from title memory.
//! So a copy whose buffer any slot, list or table still holds a reference
//! to is not moved ([`Why::Bound`], [`bound`]): the mover asks again next
//! frame, and the binding goes when its heap is remade or its list retires.
//! Such a copy gains nothing from a move while the slot lasts — that read
//! goes through the slot's buffer either way — and the copies this pass
//! does move are the ones bound by address, whose GPU address the next
//! lookup hands out as the card buffer's. A list that kept the buffer for
//! a recorded barrier (`crate::list`, `HostList::keep`) holds a reference
//! too and refuses the move the same way; that list retires in about two
//! frames (`crate::host::bury_lag`), and the mover asks again.
//!
//! The fork needs no such test: its heap pass remakes slots taken over, and
//! that pass is reached only with
//! `LVINUX_WINDOW_GROW` (`crate::draw`), which also changes how windows
//! grow — neither is reachable from this pass. A copy a shader never
//! declared a write to is not enough on its own: the declaration would
//! land on the new copy, while the stale slot writes the old buffer.
//!
//! A copy is moved only while the table and this pass's own clone are its
//! only holders, checked under the write lock: no recording thread can then
//! declare a write to it between the check and the swap, and the pair is
//! read in the one order that cannot miss a just-declared write
//! ([`held_then_pending`]). And only copies a shader never declared a write
//! to are considered: their bytes are what title memory gave them, and the
//! new copy's first refresh copies title memory in whole (`copied` zero,
//! never asked), so the card side starts from those same bytes.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use super::{Arena, Card, CardCpu, Shadow, buffers, buffers_read, card_room_for, carded};

/// The most bytes the pass places in one frame: the fork's cap
/// (`placeline.rs:10`), with none of ours to keep below.
const PER_FRAME: u64 = 64 << 20;

/// `LVINUX_PLACE_MOVE=1` (exact `1`; off by default): the mover runs.
fn enabled() -> bool {
    crate::asked_for!("LVINUX_PLACE_MOVE")
}

/// The copy was asked for by a bind ([`super::find`]): note the frame, for
/// [`recent`] — the fork's `Mark::asked` (`placeline.rs:33`). Inert when the
/// switch is off.
pub(super) fn note_recent(shadow: &Shadow) {
    if !enabled() {
        return;
    }
    // The frame first: a copy asked for again within the frame it was last
    // asked for is the common case, and this spares the clock.
    let frame = crate::frame::current();
    if shadow.used.load(Ordering::Relaxed) >> 32 == frame {
        return;
    }
    shadow.used.store(crate::host::moment(), Ordering::Relaxed);
    shadow.frames.fetch_add(1, Ordering::Relaxed);
}

/// Whether the copy was asked for in this frame or the one before: the
/// fork's `Mark::recent` (`placeline.rs:62`).
fn recent(shadow: &Shadow, frame: u64) -> bool {
    frame.saturating_sub(shadow.used.load(Ordering::Relaxed) >> 32) <= 1
}

/// Whether the copy is a plain title buffer's, the kind this pass moves: not
/// a window, not one the CPU maps, not in place, not fed, not sparse, and
/// not an arena of title memory by address.
fn plain(shadow: &Shadow) -> bool {
    !shadow.window
        && !shadow.mapped
        && shadow.place.is_none()
        && !shadow.fed
        && shadow.sparse.is_none()
        && !shadow.changes_only.load(Ordering::Relaxed)
}

/// What a copy is, for [`decide`]: the facts the fork's rule asks of its
/// `Mark` and of `Shadow`, without the copy.
#[derive(Clone, Copy, Debug)]
pub(super) struct Shape {
    /// It has a device-local side already.
    pub(super) on_card: bool,
    /// [`plain`].
    pub(super) plain: bool,
    /// Shaders ever declared a write to it ([`Shadow::written`]).
    pub(super) written: bool,
    /// A declared write is not copied back yet ([`Shadow::writes_pending`]).
    pub(super) pending: bool,
    /// A descriptor slot, list or table still shows the copy's buffer
    /// ([`bound`]): after a move that buffer is the replacement's CPU side,
    /// and a write through that binding would never reach the card side.
    pub(super) bound: bool,
    /// Something besides the table (and, at the swap, this pass's own
    /// clone) holds it: a list not yet run, or a thread recording one.
    pub(super) held: bool,
    /// [`recent`].
    pub(super) recent: bool,
    /// The bytes to place, rounded as a copy makes them.
    pub(super) bytes: u64,
}

/// Why a copy is not moved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Why {
    /// The switch is off (`LVINUX_PLACE_MOVE`, exact `1`).
    Off,
    /// It has a device-local side already.
    OnCard,
    /// Not a plain title buffer's copy.
    NotPlain,
    /// Shaders ever declared a write to it.
    Written,
    /// A declared write is not copied back yet.
    Pending,
    /// A descriptor slot or list still shows the copy's buffer.
    Bound,
    /// Something besides the table and this pass holds it.
    Held,
    /// Not asked for in the last frame.
    Cold,
    /// No room under this frame's cap or the card's budget.
    NoRoom,
}

/// What to do with one candidate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Skip(Why),
    Promote {
        bytes: u64,
        /// The old buffer is kept alive until every submission that may name
        /// it has retired. Always true for a promotion: the replacement's CPU
        /// side is the old buffer (`moved_shadow`), and `host::retire` holds
        /// the old shadow past the flights.
        keep_alive: bool,
    },
}

/// The fork's mover for one copy (`placeline.rs:110-123`), without the GPU.
/// `room`: the bytes this pass may still place this frame. The card's own
/// room is asked per copy at the call site ([`card_room_for`], the same
/// admission that refused the copy).
pub(super) fn decide(enabled: bool, shape: Shape, room: u64) -> Step {
    if !enabled {
        return Step::Skip(Why::Off);
    }
    if shape.on_card {
        return Step::Skip(Why::OnCard);
    }
    if !shape.plain {
        return Step::Skip(Why::NotPlain);
    }
    if shape.written {
        return Step::Skip(Why::Written);
    }
    if shape.pending {
        return Step::Skip(Why::Pending);
    }
    if shape.bound {
        return Step::Skip(Why::Bound);
    }
    if shape.held {
        return Step::Skip(Why::Held);
    }
    if !shape.recent {
        return Step::Skip(Why::Cold);
    }
    if shape.bytes == 0 || shape.bytes > room {
        return Step::Skip(Why::NoRoom);
    }
    Step::Promote {
        bytes: shape.bytes,
        keep_alive: true,
    }
}

/// Whether anything else still shows the copy's buffer: a descriptor slot,
/// a list's kept view or a table's cache, each of which holds a reference
/// to it (`crate::host::references`). After a move the old buffer is the
/// replacement's CPU side, so a write through such a binding would land
/// where the card-side compare never looks. `besides` is the references
/// this pass itself added to it (the replacement's CPU side is a clone of
/// the old buffer, made before the swap and checked again under the write
/// lock).
fn bound(shadow: &Shadow, besides: u32) -> bool {
    crate::host::references(&shadow.buffer) > 1 + besides
}

/// [`Shape::held`] and [`Shape::pending`] as one reading: the clone count
/// first, then the declared write.
///
/// The recorder's order is take a clone, declare the write, drop the clone.
/// Read the other way round and one that declares and drops between the two
/// loads is seen as neither held nor pending — the write then lands under
/// the swap. Read this way, a declaration made after the count is still
/// seen by the second load (a load of an atomic location reads a store that
/// happened before it), and one made before it belongs to a clone the count
/// saw, or to one already dropped — which the second load sees as pending.
fn held_then_pending(shadow: &Arc<Shadow>, ours: usize) -> (bool, bool) {
    held_then_pending_between(shadow, ours, || {})
}

/// [`held_then_pending`] with `between` run after the clone count and
/// before the declared write: where the test puts a declaration and a
/// dropped clone, the seam the two loads must not straddle.
fn held_then_pending_between(shadow: &Arc<Shadow>, ours: usize, between: impl FnOnce()) -> (bool, bool) {
    let held = Arc::strong_count(shadow) > 1 + ours;
    between();
    let pending = shadow.has_pending.load(Ordering::Acquire);
    (held, pending)
}

/// The facts of one copy, for [`decide`]: `ours` is how many clones this
/// pass holds (0 while scanning under the table's read lock, 1 at the
/// swap), and `besides` the references to its buffer this pass itself
/// added (0, or 1 once the replacement holds the old buffer as its CPU
/// side).
fn shape_of(shadow: &Arc<Shadow>, frame: u64, bytes: u64, ours: usize, besides: u32) -> Shape {
    let (held, pending) = held_then_pending(shadow, ours);
    Shape {
        on_card: shadow.card.is_some(),
        plain: plain(shadow),
        written: shadow.written.load(Ordering::Relaxed),
        bound: bound(shadow, besides),
        pending,
        held,
        recent: recent(shadow, frame),
        bytes,
    }
}

/// Called under the submission lock before a flight is planned
/// (`crate::shadow::preparing`), once a frame: the fork's `mover`
/// (`placeline.rs:79-80`).
pub(super) fn mover() {
    if !enabled() || !super::cards() {
        return;
    }
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);
    let frame = crate::frame::current();
    if LAST.swap(frame, Ordering::Relaxed) == frame {
        return;
    }
    let candidates: Vec<((u64, usize), Arc<Shadow>)> = {
        let map = buffers_read();
        map.map
            .iter()
            .filter_map(|(&key, entry)| {
                let shadow = entry.shadow.as_ref()?;
                let bytes = shadow.len.next_multiple_of(1 << 16);
                let shape = shape_of(shadow, frame, bytes, 0, 0);
                matches!(decide(enabled(), shape, PER_FRAME), Step::Promote { .. })
                    .then(|| (key, shadow.clone()))
            })
            .collect()
    };
    if candidates.is_empty() {
        return;
    }
    // The card's use, asked once for the pass: the same test
    // ([`crate::resource::card_copy_fits`]) the placement line makes, before
    // the allocation asks the card again ([`card_room_for`]).
    let memory = crate::host::host().and_then(|host| host.video_memory());
    let mut moved = 0u64;
    for (key, old) in candidates {
        let bytes = old.len.next_multiple_of(1 << 16);
        let room = PER_FRAME.saturating_sub(moved);
        let shape = shape_of(&old, frame, bytes, 1, 0);
        let Step::Promote { bytes, keep_alive } = decide(enabled(), shape, room) else {
            continue;
        };
        debug_assert!(keep_alive, "a promotion always keeps its old buffer alive for the flights");
        if let Some([budget, used, ..]) = memory
            && !crate::resource::card_copy_fits(budget, used, bytes)
        {
            continue;
        }
        let Some(buffer) = card_room_for(bytes, true) else {
            continue;
        };
        let replacement = moved_shadow(&old, buffer, bytes);
        let swapped = {
            let mut map = buffers();
            if let Some(entry) = map.map.get_mut(&key)
                && entry.shadow.as_ref().is_some_and(|s| Arc::ptr_eq(s, &old))
                && matches!(decide(enabled(), shape_of(&old, frame, bytes, 1, 1), room), Step::Promote { .. })
            {
                entry.shadow.replace(replacement.clone())
            } else {
                None
            }
        };
        if let Some(previous) = swapped {
            moved += bytes;
            // Its room was given up when the creation's ask was refused; the
            // bytes now count in `CARD_BYTES`, so keeping both would count
            // them twice.
            super::reclaim_given_up(old.start);
            crate::host::retire(previous);
        }
    }
    if moved != 0 {
        tracing::debug!(
            frame,
            mib = (moved as f64) / ((1 << 20) as f64),
            "card memory: promoted read-only shadows (LVINUX_PLACE_MOVE)"
        );
    }
}

/// The replacement copy of `old` on `buffer`: its CPU side is the old
/// buffer, with the same bytes, so every refresh and send reads what the
/// copy had (the construction of [`super::card_late_windows`], with the
/// counters of an asked-for copy carried over). Nothing but the flights
/// already in the air may still read the old buffer — [`bound`] refuses the
/// copy while a slot, list or table shows it.
fn moved_shadow(old: &Arc<Shadow>, buffer: ID3D12Resource, size: u64) -> Arc<Shadow> {
    let (start, len) = (old.start, old.len);
    crate::host::name(&buffer, || {
        format!("title buffer {start:#x}+{len:#x} on the card, moved (LVINUX_PLACE_MOVE)")
    });
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    let mut shadow = Shadow::new(buffer, old.data, gpu, start, len);
    shadow.card = Some(Card {
        staging: CardCpu::Shared(old.buffer.clone()),
        before: std::sync::OnceLock::new(),
        before_lock: std::sync::Mutex::new(()),
        dirty: std::sync::Mutex::default(),
        sent: std::sync::Mutex::default(),
        touched: Default::default(),
        me: std::sync::OnceLock::new(),
        size,
        arena: Arena::No,
        gpu_only: std::sync::Mutex::new(super::gpu_only::Tracker::default()),
        gpu_only_bitmap: super::gpu_only::bitmap_for(start, len),
    });
    for (to, from) in [
        (&shadow.used, &old.used),
        (&shadow.asked[0], &old.asked[0]),
        (&shadow.asked[1], &old.asked[1]),
        (&shadow.unsized_asks, &old.unsized_asks),
    ] {
        to.store(from.load(Ordering::Relaxed), Ordering::Relaxed);
    }
    shadow.frames.store(old.frames.load(Ordering::Relaxed), Ordering::Relaxed);
    let shadow = Arc::new(shadow);
    carded(&shadow);
    shadow
}

#[cfg(test)]
mod tests {
    use super::{Shape, Step, Why, decide, held_then_pending_between, shape_of};
    use crate::shadow::Shadow;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    /// A copy that may be moved: off the card, plain, never written, nothing
    /// in flight, only the table holds it, asked for this frame, 4 MiB.
    fn ready() -> Shape {
        Shape {
            on_card: false,
            plain: true,
            written: false,
            pending: false,
            bound: false,
            held: false,
            recent: true,
            bytes: 4 << 20,
        }
    }

    #[test]
    fn the_switch_off_returns_nothing() {
        assert_eq!(decide(false, ready(), 64 << 20), Step::Skip(Why::Off));
    }

    #[test]
    fn a_pending_write_blocks_promotion() {
        let shape = Shape { pending: true, ..ready() };
        assert_eq!(decide(true, shape, 64 << 20), Step::Skip(Why::Pending));
    }

    #[test]
    fn a_write_ever_declared_blocks_promotion() {
        let shape = Shape { written: true, ..ready() };
        assert_eq!(decide(true, shape, 64 << 20), Step::Skip(Why::Written));
    }

    #[test]
    fn a_flight_that_still_holds_the_copy_blocks_it_and_a_move_keeps_the_old_buffer_alive() {
        // A list not yet run, or a thread recording one, holds the copy: the
        // swap would catch it between its check and its write declaration.
        let held = Shape { held: true, ..ready() };
        assert_eq!(decide(true, held, 64 << 20), Step::Skip(Why::Held));
        // Only the table holds it: the move goes ahead, and the old buffer is
        // kept alive for whatever recorded flight still reads it.
        match decide(true, ready(), 64 << 20) {
            Step::Promote { bytes, keep_alive } => {
                assert_eq!(bytes, 4 << 20);
                assert!(keep_alive, "the old buffer must outlive the flights that may read it");
            }
            other => panic!("not promoted: {other:?}"),
        }
    }

    #[test]
    fn a_slot_still_showing_the_old_buffer_blocks_promotion() {
        // A descriptor slot, a list's kept view or a table's cache holds the
        // copy's buffer: after a move that buffer is the replacement's CPU
        // side, and a write through the binding would never reach the card
        // side. The mover asks again next frame; the binding may be gone.
        let shape = Shape { bound: true, ..ready() };
        assert_eq!(decide(true, shape, 64 << 20), Step::Skip(Why::Bound));
    }

    #[test]
    fn a_budget_shortfall_blocks_promotion() {
        let shape = Shape { bytes: 8 << 20, ..ready() };
        assert_eq!(decide(true, shape, (8 << 20) - 1), Step::Skip(Why::NoRoom));
        assert!(matches!(decide(true, shape, 8 << 20), Step::Promote { .. }));
    }

    #[test]
    fn the_per_frame_cap_is_respected() {
        // Three 30 MiB copies under the fork's 64 MiB cap: two go, the third
        // finds what is left short of its bytes.
        let cap = 64u64 << 20;
        let (mut moved, mut taken) = (0u64, 0u32);
        for size in [30u64 << 20, 30 << 20, 30 << 20] {
            let room = cap.saturating_sub(moved);
            if let Step::Promote { bytes, .. } = decide(true, Shape { bytes: size, ..ready() }, room) {
                moved += bytes;
                taken += 1;
            }
        }
        assert_eq!(taken, 2, "two of the three 30 MiB copies fit under 64 MiB");
        assert!(moved <= cap);
    }

    #[test]
    fn a_copy_made_or_asked_for_long_ago_is_cold() {
        let shape = Shape { recent: false, ..ready() };
        assert_eq!(decide(true, shape, 64 << 20), Step::Skip(Why::Cold));
    }

    /// A recorder's order is take a clone, declare the write, drop the clone.
    /// Done between the two loads, the declaration must still be seen: the
    /// second load reads the just-set flag, so the copy is treated as held
    /// (or pending — either refuses). Read the other way round (pending
    /// first, then the clone count) the pair would be (false, false) and the
    /// write would land under the swap.
    ///
    /// Sabotage: swap the two loads in [`held_then_pending_between`] and
    /// `pending` is false after the seam.
    #[test]
    fn a_write_declared_and_its_clone_dropped_between_the_loads_is_seen() {
        let mut side = vec![0u8; 4096];
        let start = side.as_ptr() as u64;
        let shadow = Shadow::unbacked(start, side.as_mut_ptr(), 4096, false);
        let clone = shadow.clone();
        // Besides the local `shadow`: `unbacked` leaks one clone
        // (`std::mem::forget`) and this test holds one more.
        let (held, pending) = held_then_pending_between(&shadow, 2, || {
            // The declaration, then the clone it was made under.
            clone.has_pending.store(true, Ordering::Release);
            drop(clone);
        });
        assert!(!held, "the clone was dropped before the count; only the flag can speak");
        assert!(pending, "a write declared and dropped between the two loads was missed");
    }

    /// The guard against a real descriptor slot, on a real COM reference
    /// count: a copy with no slot may move; one a slot keeps is refused; the
    /// reference this pass itself adds (the replacement's CPU side is a
    /// clone of the old buffer) is not a binding; and the slot released, the
    /// copy may move again. Needs a D3D12 adapter — skipped where the runner
    /// has none (the lane runs it under Proton).
    ///
    /// Sabotage: make [`bound`] false and the first refusal fails; count the
    /// pass's own clone as a binding and the promotion after `drop(heap)`
    /// fails.
    #[test]
    fn a_descriptor_slot_showing_the_old_buffer_is_seen_and_blocks_the_move() {
        use crate::descriptor::host::HostHeap;
        let Some(host) = crate::host::host() else {
            eprintln!("no D3D12 host; skipped");
            return;
        };
        let Some(heap) = HostHeap::new(false, 4) else {
            eprintln!("no descriptor heap; skipped");
            return;
        };
        // (Not `ahead::SIZE`: a buffer made ahead for real copies is not
        // this test's.)
        let Some(buffer) = host.uav_buffer(1 << 17) else {
            eprintln!("no card buffer; skipped");
            return;
        };
        let mut side = vec![0u8; 1 << 17];
        let start = side.as_ptr() as u64;
        // The copy's own handle is the only reference: no other handle is
        // kept in this test.
        let shadow = Arc::new(Shadow::new(buffer, side.as_mut_ptr(), 0, start, 1 << 17));
        let bytes = 1 << 17;
        let ours = 1;
        let frame = crate::frame::current();
        assert_eq!(crate::host::references(&shadow.buffer), 1);
        let shape = shape_of(&shadow, frame, bytes, ours, 0);
        assert!(!shape.bound, "nothing shows it");
        assert!(matches!(decide(true, shape, 64 << 20), Step::Promote { .. }));
        // The title makes a view of it: the slot keeps the buffer.
        heap.raw_at(0, &shadow.buffer, 0, bytes);
        assert_eq!(crate::host::references(&shadow.buffer), 2, "the slot holds one reference");
        let shape = shape_of(&shadow, frame, bytes, ours, 0);
        assert!(shape.bound, "the slot's reference was not seen");
        assert_eq!(decide(true, shape, 64 << 20), Step::Skip(Why::Bound));
        // The heap remade: the slot lets it go.
        drop(heap);
        let shape = shape_of(&shadow, frame, bytes, ours, 0);
        assert!(!shape.bound, "a released slot still counts");
        assert!(matches!(decide(true, shape, 64 << 20), Step::Promote { .. }));
        // What the mover itself adds — the replacement's CPU side, a clone
        // of the old buffer made before the swap — is not a binding: the
        // under-lock check would otherwise refuse this pass's own work.
        let staging = shadow.buffer.clone();
        assert_eq!(crate::host::references(&shadow.buffer), 2);
        let shape = shape_of(&shadow, frame, bytes, ours, 1);
        assert!(!shape.bound, "this pass's own clone was taken for a slot");
        assert!(matches!(decide(true, shape, 64 << 20), Step::Promote { .. }));
        drop(staging);
    }
}
