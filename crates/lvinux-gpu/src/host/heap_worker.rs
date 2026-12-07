//! The pass that uploads textures picked by index, on a thread of its own
//! (`LVINUX_HEAP_WORKER=1`; off by default; needs `LVINUX_LATE_WAIT`).
//!
//! [`crate::draw::State::heap_textures`] runs on whichever thread of the
//! title records the frame's first shader that picks textures by index: it
//! asks what of each due texture is mapped, makes the host texture, makes a
//! staging buffer and records the copy, and the threads waiting for that
//! list wait with it. With the switch the pass runs here, and the recording
//! thread only wakes it.
//!
//! Taken from mandy `crates/victory-gpu/src/heap_worker.rs` and xbygone's
//! (GPL-3.0, adapted): the same `Batch`/`Ready`/`take_ready` shape, with
//! this tree's publication carried by the deferred flips the pass already
//! records ([`crate::descriptor::host::texture_slot_show_after`]), not by a
//! publish call of ours.
//!
//! **Status in this tree: switched off (`LVINUX_HEAP_WORKER=1` turns it
//! on), and inert until a submission hooks it.** The hook is in
//! `Host::submit` (`host.rs`): under the submission lock it calls
//! [`take_ready`], `runs_with_ahead` puts what it returns in front of the
//! submission's runs before the plans (settling, `card_steps`, the waits)
//! are made from them, and the taken lists are carried in `Sent` and then
//! the flight (`Sent::ahead`, `Flight::ahead`) until it lands;
//! `crate::list::recycle_hosts` then resets and keeps them. Without the
//! switch [`take_ready`] returns before taking a lock and the submission's
//! lists are the ones it was given, exactly as before. The [`HOOKED`] latch
//! is still deliberate: it is set by the first [`take_ready`], so a build
//! with the switch but without the hook would keep [`on`] false and leave
//! the pass on the recording thread — a worker that recorded lists nobody
//! submitted would leave every slot it touched showing what it showed before
//! (a grey one, with `LVINUX_SHOW_AFTER`), which is worse than the stall it
//! was to remove.
//!
//! What keeps the picture as it was once the hook lands:
//! - the uploads are recorded into host lists of ours ([`Batch`]), which the
//!   next submission of the title's runs ahead of its own lists
//!   ([`take_ready`]): texture states are settled by submission order, as
//!   between any two lists;
//! - a slot is given its new view only after the submission that runs its
//!   upload has finished: the pass records its deferred flip into the same
//!   upload list, and `flip.after` is that submission's number, so no list
//!   recorded before the upload can observe the new view
//!   (`crate::descriptor::host::HostHeap::texture_slots_flip`);
//! - a title texture the pass works on is held ([`crate::resource::hold`]),
//!   and so is the title's heap ([`HeldHeap`]);
//! - a kick that arrives while a pass is still queued is kept, not dropped:
//!   the due heaps wait in a small bounded queue ([`Pending`]), where the
//!   single slot this module started with overwrote the pending heap and
//!   lost its pass for good (review-gpu-diffs, 2026-12-06);
//! - the uploads before the title's decoration bake, which must be there
//!   for that draw, still run on the recording thread; the worker makes way
//!   for them ([`urgent`], [`make_way`]).
//!
//! shortcut: what a submission shows for a texture is up to a frame later
//! than when the recording thread did it all; with a backlog it is earlier,
//! since the pass has the whole frame instead of a slice of it.
//! shortcut: detiling stays where it is (the submission's `Batch`, on the
//! submitting thread). The forks detile the batch here before closing it
//! (`HostList::refresh_textures_ahead`); this tree's `HostList` has no such
//! method yet, and adding it means touching `host.rs` — a follow-up of its
//! own, not part of the submission hook.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};

use crate::descriptor::Heap;
use crate::host::HostList;
use crate::object::This;

/// Whether the pass runs on its own thread now: the switch, `late`, and a
/// submission that has asked for the ready lists at least once.
pub(crate) fn on() -> bool {
    asked() && HOOKED.load(Relaxed)
}

/// Whether the switch's value turns the worker on: only the exact value `1`
/// does, and no value at all leaves it off. A pure function of the value, so
/// the test drives both branches without an environment — and a switch set by
/// hand cannot make the test vacuous (review-gpu-diffs, 2026-12-06).
fn enabled_from(value: Option<&str>) -> bool {
    value == Some("1")
}

/// The switch and `late`, read once: the worker's ordering argument needs
/// late submissions (a waited submission runs its lists where they are).
fn asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| enabled_from(std::env::var("LVINUX_HEAP_WORKER").ok().as_deref()) && crate::host::late())
}

/// Set by the first [`take_ready`]: a submission in this build takes the
/// worker's lists (the hook in the module docs). Without it [`on`] is false
/// and the pass never leaves the recording thread.
static HOOKED: AtomicBool = AtomicBool::new(false);

/// For the frame line and the worker's own line, since the start:
/// nanoseconds the worker was at work; batches closed; batches taken by a
/// submission; textures in those batches.
pub(crate) static STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// One upload list holds at most this much texture memory, or this many
/// milliseconds of work, so newly streamed mips show promptly on scene cuts
/// without fragmenting into single-texture command lists. (After xbygone,
/// which lowered mandy's 48 MiB/40 ms for the same reason.)
const LIST_BYTES: u64 = 16 << 20;
const LIST_MS: u128 = 12;

#[inline]
fn should_flush(bytes: u64, elapsed_ms: u128) -> bool {
    bytes >= LIST_BYTES || elapsed_ms >= LIST_MS
}

/// Holds a reference to a title heap.
struct HeldHeap(This);
// SAFETY: a reference counted title object, of which only the count and the
// parts behind locks are touched.
unsafe impl Send for HeldHeap {}

impl HeldHeap {
    fn new(heap: &Heap) -> Self {
        let this = std::ptr::from_ref(heap).cast();
        crate::object::add_ref(this);
        HeldHeap(this)
    }

    fn heap(&self) -> &Heap {
        crate::descriptor::heap(self.0)
    }
}

impl Drop for HeldHeap {
    fn drop(&mut self) {
        crate::object::release_boxed::<Heap>(self.0);
    }
}

/// A closed upload list, with the heap it is over.
struct Ready {
    list: Option<HostList>,
    /// The slots the list's uploads cover: the ordering test reads them to
    /// tell batches apart. No production reader exists — a slot's new view is
    /// published by the deferred flips the pass records in the list itself
    /// ([`crate::descriptor::host::texture_slot_show_after`]), and
    /// [`take_ready`] hands a submission lists only — so the field is built in
    /// test builds alone (review-gpu-diffs, 2026-12-06).
    #[cfg(test)]
    slots: Vec<u32>,
    _heap: Option<HeldHeap>,
}
// SAFETY: D3D12 objects are free-threaded; the list is closed and touched by
// nobody until it is taken out, and the heap reference is only counted.
unsafe impl Send for Ready {}

static READY: Mutex<Vec<Ready>> = Mutex::new(Vec::new());

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A batch is closed: it joins the back of the line a submission takes from
/// the front, so an upload recorded earlier is always sent before one
/// recorded later.
fn closed(ready: &mut Vec<Ready>, list: Option<HostList>, slots: Vec<u32>, heap: Option<HeldHeap>) {
    STATS[1].fetch_add(1, Relaxed);
    // The count is kept for both builds; the slots themselves only for the
    // test build, whose ordering test is their sole reader (see `Ready`).
    STATS[3].fetch_add(slots.len() as u64, Relaxed);
    #[cfg(test)]
    let batch = Ready { list, slots, _heap: heap };
    #[cfg(not(test))]
    let batch = Ready { list, _heap: heap };
    ready.push(batch);
}

/// Every batch closed so far, oldest first: what one submission runs ahead
/// of the title's lists.
fn drain(ready: &mut Vec<Ready>) -> Vec<Ready> {
    std::mem::take(ready)
}

/// What a pass on the worker's thread records into: one upload list after
/// the other, made when first needed, and the slots in each.
pub(crate) struct Batch {
    heap: This,
    list: Option<HostList>,
    slots: Vec<u32>,
    bytes: u64,
    began: std::time::Instant,
}

impl Batch {
    pub(crate) fn new(heap: &Heap) -> Self {
        Batch {
            heap: std::ptr::from_ref(heap).cast(),
            list: None,
            slots: Vec::new(),
            bytes: 0,
            began: std::time::Instant::now(),
        }
    }

    /// The open upload list, made when first needed.
    pub(crate) fn list(&mut self) -> Option<&HostList> {
        if self.list.is_none() {
            self.list = crate::host::host().and_then(|host| host.new_list().ok());
            self.began = std::time::Instant::now();
            if self.list.is_none() {
                static SAID: AtomicBool = AtomicBool::new(false);
                if !SAID.swap(true, Relaxed) {
                    tracing::warn!("no host list for the textures picked by index (LVINUX_HEAP_WORKER)");
                }
            }
        }
        self.list.as_ref()
    }

    /// Slot `index`'s upload is in the open list, `bytes` of texture memory;
    /// the list is closed and handed to the next submission when it holds
    /// enough. Called once all of the slot's steps are recorded.
    pub(crate) fn uploaded(&mut self, index: u32, bytes: u64) {
        self.slots.push(index);
        self.bytes += bytes;
        if should_flush(self.bytes, self.began.elapsed().as_millis()) {
            self.flush();
        }
    }

    /// Closes the open list and hands it to the next submission, with the
    /// heap it is over kept alive until that submission has taken it.
    fn flush(&mut self) {
        self.bytes = 0;
        let slots = std::mem::take(&mut self.slots);
        let Some(list) = self.list.take() else {
            return;
        };
        list.close();
        let heap = HeldHeap::new(crate::descriptor::heap(self.heap));
        closed(&mut lock(&READY), Some(list), slots, Some(heap));
    }
}

impl Drop for Batch {
    fn drop(&mut self) {
        self.flush();
    }
}

/// The upload lists closed now, for the submission about to be made, which
/// runs them ahead of its own and of `make_waiting`: a texture state is
/// settled by submission order, and the slot flips recorded in these lists
/// are keyed to the submission that runs them.
///
/// Called by `Host::submit` under its submission lock. Every call latches
/// [`HOOKED`], so the worker starts on the frame after the first submission
/// asks. Returns before taking a lock when no worker was ever started (the
/// switch off), so the hook costs a `OnceLock` read and an atomic store.
pub(crate) fn take_ready() -> Vec<HostList> {
    HOOKED.store(true, Relaxed);
    if JOB.get().is_none() {
        return Vec::new();
    }
    let ready = drain(&mut lock(&READY));
    STATS[2].fetch_add(ready.len() as u64, Relaxed);
    ready.into_iter().filter_map(|r| r.list).collect()
}

/// How many due passes may wait for the worker. Past it the oldest is
/// dropped: a worker this far behind is better served by the newest heaps
/// than by a frame it has already missed.
const PENDING_MAX: usize = 8;

/// The line of due passes, oldest first, bounded to [`PENDING_MAX`].
///
/// The single slot this module started with dropped a pass whenever a kick
/// landed before the worker had taken the previous heap: the overwriting
/// kick discarded the pending [`HeldHeap`], so that heap's index-picked
/// textures never got the worker pass `take_ready` carries (review-gpu-diffs,
/// 2026-12-06). A queue keeps every kick within the cap, and the worker takes
/// one per pass in the order they were kicked.
struct Pending<T> {
    queue: VecDeque<T>,
    /// Passes dropped at the cap since the start; logged once per power of
    /// two of this.
    dropped: u64,
}

impl<T> Pending<T> {
    fn new() -> Self {
        Pending { queue: VecDeque::new(), dropped: 0 }
    }

    /// The hot path: one lock held for one push. At the cap the oldest pass
    /// is dropped and the newest kept, counted and (once per doubling)
    /// logged, rather than overwriting the pending pass silently.
    fn push(&mut self, item: T) {
        if self.queue.len() >= PENDING_MAX {
            self.queue.pop_front();
            self.dropped += 1;
            if self.dropped.is_power_of_two() {
                tracing::warn!(
                    dropped = self.dropped,
                    max = PENDING_MAX,
                    "textures picked by index: the worker is behind, so the oldest queued pass was dropped (LVINUX_HEAP_WORKER)"
                );
            }
        }
        self.queue.push_back(item);
    }

    fn pop(&mut self) -> Option<T> {
        self.queue.pop_front()
    }
}

/// The passes due and what wakes the worker.
struct Job {
    due: Mutex<Pending<HeldHeap>>,
    wake: Condvar,
}

static JOB: OnceLock<Job> = OnceLock::new();
/// Held by whoever runs the pass.
static PASS: Mutex<()> = Mutex::new(());
/// A recording thread waits for [`PASS`].
static URGENT: AtomicBool = AtomicBool::new(false);

/// A pass over `heap` is due (once a frame). False if there is no worker:
/// the caller runs the pass itself.
pub(crate) fn kick(heap: &Heap) -> bool {
    if !on() {
        return false;
    }
    static STARTED: OnceLock<bool> = OnceLock::new();
    let started = *STARTED.get_or_init(|| {
        JOB.get_or_init(|| Job { due: Mutex::new(Pending::new()), wake: Condvar::new() });
        match std::thread::Builder::new().name("lvinux-heap".into()).spawn(worker) {
            Ok(_) => {
                tracing::info!("textures picked by index are uploaded by a thread of their own (LVINUX_HEAP_WORKER)");
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, "no thread for textures picked by index");
                false
            }
        }
    });
    let Some(job) = JOB.get().filter(|_| started) else {
        return false;
    };
    lock(&job.due).push(HeldHeap::new(heap));
    job.wake.notify_one();
    true
}

/// Takes the pass from the worker for the caller, which cannot wait for a
/// later submission (a bake draw's uploads must be there for that draw):
/// what the worker has recorded so far is handed over first, so the caller's
/// list runs behind it.
pub(crate) fn urgent() -> MutexGuard<'static, ()> {
    if let Ok(pass) = PASS.try_lock() {
        return pass;
    }
    URGENT.store(true, Relaxed);
    let pass = lock(&PASS);
    URGENT.store(false, Relaxed);
    pass
}

/// Whether the worker is to stop where it is ([`urgent`]).
pub(crate) fn make_way() -> bool {
    URGENT.load(Relaxed)
}

fn worker() {
    let Some(job) = JOB.get() else {
        return;
    };
    loop {
        let heap = {
            let mut next = lock(&job.due);
            loop {
                match next.pop() {
                    Some(heap) => break heap,
                    None => next = job.wake.wait(next).unwrap_or_else(|e| e.into_inner()),
                }
            }
        };
        let started = std::time::Instant::now();
        {
            let _pass = lock(&PASS);
            let heap = heap.heap();
            if let Some(host) = heap.host() {
                let mut batch = Batch::new(heap);
                crate::draw::State::heap_textures_ahead(&mut batch, heap, host);
                // Closed and handed to the next submission, whatever the
                // pass got to.
                drop(batch);
            }
        }
        let took = started.elapsed().as_nanos() as u64;
        let n = STATS[0].fetch_add(took, Relaxed) + took;
        // (One line every 256 passes, with the mean over all of them.)
        static PASSES: AtomicU64 = AtomicU64::new(0);
        let passes = PASSES.fetch_add(1, Relaxed) + 1;
        if passes.is_multiple_of(256) {
            tracing::info!(
                passes,
                mean_ms = n as f64 / passes as f64 / 1e6,
                batches = STATS[1].load(Relaxed),
                taken = STATS[2].load(Relaxed),
                textures = STATS[3].load(Relaxed),
                "textures picked by index, their own thread (LVINUX_HEAP_WORKER): the pass at work"
            );
        }
        // Whoever wants the pass now has it first.
        while make_way() {
            std::thread::yield_now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The order a submission sees: batches are closed at the back and one
    /// submission takes the line from the front, so the slots of an upload
    /// recorded earlier are sent before those of a later one, and a taken
    /// batch is never taken twice. Sabotage: `closed` inserts at the front
    /// (`ready.insert(0, ...)`), and the order below comes out reversed.
    #[test]
    fn uploads_reach_a_submission_in_the_order_their_lists_were_closed() {
        let mut ready = Vec::new();
        closed(&mut ready, None, vec![3], None);
        closed(&mut ready, None, vec![7, 11], None);
        // Nothing is taken before a submission asks: the two batches wait.
        assert_eq!(ready.len(), 2, "closed batches wait for a submission");
        let taken = drain(&mut ready);
        let order: Vec<u32> = taken.iter().flat_map(|r| r.slots.iter().copied()).collect();
        assert_eq!(order, [3, 7, 11], "the earlier upload list goes first");
        assert!(drain(&mut ready).is_empty(), "a taken batch is never taken twice");
    }

    /// Two kicks before the worker takes the first pass are both queued: the
    /// newer heap does not overwrite the pending one, so the first heap's
    /// pass is not lost (review-gpu-diffs, 2026-12-06). Sabotage: clear the
    /// line before the push (the old single slot), and only the second heap
    /// is queued.
    #[test]
    fn a_second_kick_before_a_pass_keeps_the_first_queued() {
        let mut pending = Pending::new();
        pending.push(3u32);
        pending.push(7);
        assert_eq!(pending.queue.len(), 2, "the second kick overwrote the first");
        assert_eq!(pending.pop(), Some(3), "the first pass goes first");
        assert_eq!(pending.pop(), Some(7), "the second pass goes second");
        assert_eq!(pending.pop(), None, "an empty line leaves the worker waiting");
    }

    /// Past the cap the oldest pass is dropped and the newest kept, and the
    /// drop is counted: a worker that far behind converges on the current
    /// frames instead of replaying a backlog it has already missed.
    #[test]
    fn a_backlog_beyond_the_cap_drops_the_oldest_and_keeps_the_newest() {
        let mut pending = Pending::new();
        for heap in 0..(PENDING_MAX as u32 + 3) {
            pending.push(heap);
        }
        assert_eq!(pending.queue.len(), PENDING_MAX, "the line is bounded");
        assert_eq!(pending.dropped, 3, "the overflow was not counted");
        assert_eq!(pending.pop(), Some(3), "the three oldest passes were the ones dropped");
    }

    /// A batch is closed for good once it holds 16 MiB or has been open for
    /// 12 ms, so its textures show without waiting for the whole pass.
    #[test]
    fn a_batch_flushes_at_16_mib_or_12_ms() {
        assert_eq!(LIST_BYTES, 16 << 20);
        assert_eq!(LIST_MS, 12);
        assert!(!should_flush(0, 0));
        assert!(!should_flush(LIST_BYTES - 1, LIST_MS - 1));
        assert!(should_flush(LIST_BYTES, 0), "the byte line alone closes it");
        assert!(should_flush(0, LIST_MS), "the time line alone closes it");
    }

    /// The switch is on only for the value `1`: no value, `0`, `true` and the
    /// empty value all leave it off. Exercised on the pure decision, so both
    /// branches run in CI without an environment; the old `on()` probe could
    /// only fail when the switch had been set by hand
    /// (review-gpu-diffs, 2026-12-06). Sabotage: invert the `Some("1")`
    /// branch, and the first two assertions fail.
    #[test]
    fn the_switch_is_on_only_for_the_value_one() {
        assert!(enabled_from(Some("1")), "the switch is off for \"1\"");
        assert!(!enabled_from(None), "the switch is on with no value");
        assert!(!enabled_from(Some("0")), "the switch is on for \"0\"");
        assert!(!enabled_from(Some("")), "the switch is on for the empty value");
        assert!(!enabled_from(Some("true")), "the switch is on for \"true\"");
    }
}
