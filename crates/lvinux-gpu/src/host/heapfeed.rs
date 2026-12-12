//! The transport of the title's graphics heap into one buffer in the card's
//! memory (`LVINUX_HEAP_FEED=1`; diagnostics builds, off by default; stage 2
//! of `target/heap-feed-plan.md`).
//!
//! Announcements (`crate::heapfeed::written`) have their bytes taken from
//! title memory at once, on the announcing thread, into upload memory of
//! ours ([`announce`]); the heap's whole range is taken once, when the first
//! frame-heap flip names it ([`fill`]). At the next submission's preparation
//! the queue is drained into one closed list of copies for a COPY queue of
//! our own ([`prepare`], beside the card takes in `Host::submit`), and
//! [`Run::send`] puts that list behind everything already on the drawing
//! queue and makes the drawing queue wait for it, before the submission's
//! lists (`send_published`, and the two send paths of `Host::submit`). That
//! is the ordering of darner `crates/darner-gpu/src/host/heapfeed.rs:124-208`,
//! the minimal shape the plan asks for (§3.4.3, stage 2 detail): the copy
//! queue first waits for what the drawing queue has, because the bytes it
//! carries were taken while that work still read the same title memory.
//!
//! A bind of the heap gets the fed buffer itself as its copy
//! (`crate::shadow::Shadow::fed`): the descriptor views the buffer at the
//! title address's offset, nothing is placed in the card's memory and nothing
//! is write-watched. A fed copy is no mirror: every site of the copy
//! machinery returns at once for it (`Shadow::not_a_mirror` in
//! `crate::shadow`), so no refresh copies the heap up and nothing is copied
//! back. The plan's stage 4 retires the rest of the compare/merge accounting
//! for the heap's ranges; stage 2 leaves that machinery in place for every
//! other copy, and a range already placed in the title's own memory (port #1
//! or in place) is not fed (§3.6, [`fill`]).
//!
//! With the switch off nothing here exists: [`on`] is read once through
//! `asked_for!`, no buffer, queue, fence or upload memory is made, and
//! [`prepare`] returns before it takes the feed's lock.
//!
//! If the COPY queue cannot be made (`CreateCommandQueue` refused; vkd3d
//! under Proton can refuse it), the copies are recorded for the drawing
//! queue and run there before the submission's lists, and the run's rooms and
//! list retire on a fence signalled behind that run on the same queue — never
//! ahead of it, which would let the next preparation take a room whose bytes
//! the run still reads and reset a list still in flight: correct, slower
//! (§3.7), and counted on the frame line. An upload allocation refused is
//! counted and its range is not fed; the check (`LVINUX_HEAP_CHECK`) then
//! reports the list that reads stale bytes.

use super::*;
use crate::heapfeed::{Place, RESERVED, ROOM, Room, clip, pieces, refused, room_for};
use std::sync::atomic::AtomicU64;

/// `LVINUX_HEAP_FEED=1`: the transport is asked for, read once. With it off
/// this module does nothing at all.
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::asked_for!("LVINUX_HEAP_FEED");
        if on {
            tracing::info!(
                "LVINUX_HEAP_FEED=1: the title's graphics heap is fed into one buffer in the card's memory; the \
                 copies queued at its announcements go up on a copy queue of their own before each submission"
            );
        }
        on
    })
}

/// One buffer in the card's memory: the heap's one copy.
struct Fed {
    buffer: ID3D12Resource,
    gpu: u64,
    start: u64,
    span: u64,
}

/// A copy queued, not yet in a run: the upload buffer, where in it, where in
/// the fed buffer, and how many bytes.
struct Queued {
    upload: usize,
    offset: u64,
    at: u64,
    len: u64,
}

/// A copy list kept for reuse, and the fence value behind its last run.
struct Kept {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    after: u64,
}

struct Feed {
    fed: Option<Fed>,
    /// None: the COPY queue could not be made; runs go on the drawing queue.
    queue: Option<ID3D12CommandQueue>,
    /// Signalled on the copy queue behind each run of copies.
    copied: ID3D12Fence,
    copied_sent: u64,
    /// Signalled on the drawing queue ahead of each run of copies (and behind
    /// the fallback's own run, which retires its upload memory by it).
    drawn: ID3D12Fence,
    drawn_sent: u64,
    /// Upload memory of ours, and the room arithmetic of each buffer (same
    /// indices). The mapped bytes are an address, so the feed is `Send`.
    uploads: Vec<(ID3D12Resource, usize)>,
    rooms: Vec<Room>,
    queued: Vec<Queued>,
    free: Vec<Kept>,
}

// SAFETY: free-threaded D3D12 objects and plain data, all used under `FEED`'s
// lock.
unsafe impl Send for Feed {}

static FEED: Mutex<Option<Feed>> = Mutex::new(None);

fn feed_lock() -> std::sync::MutexGuard<'static, Option<Feed>> {
    FEED.lock().unwrap_or_else(|e| e.into_inner())
}

/// Since the last frame line: runs sent, copies, their bytes, the fill's
/// bytes, announcements refused, and runs that went on the drawing queue.
static STATS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
const RUNS: usize = 0;
const COPIES: usize = 1;
const BYTES: usize = 2;
const FILLED: usize = 3;
const REFUSED: usize = 4;
const STAYED: usize = 5;

fn count(at: usize, n: u64) {
    STATS[at].fetch_add(n, Ordering::Relaxed);
}

/// The fences of the feed, and its COPY queue if the device gives one.
fn make_feed(device: &ID3D12Device) -> Option<Feed> {
    // SAFETY: plain object creation.
    let fences = unsafe {
        (|| -> windows::core::Result<(ID3D12Fence, ID3D12Fence)> {
            Ok((device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?, device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?))
        })()
    };
    let (copied, drawn) = match fences {
        Ok(fences) => fences,
        Err(e) => {
            tracing::warn!(error = %e, "the heap's feed: no fences; the old path stays");
            return None;
        }
    };
    // SAFETY: plain object creation.
    let queue = unsafe {
        device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_COPY,
            ..Default::default()
        })
    };
    let queue = match queue {
        Ok(queue) => {
            name(&queue, || "ours: the heap feed's copy queue".into());
            Some(queue)
        }
        Err(e) => {
            tracing::warn!(
                error = %e,
                "the heap's feed: no copy queue; its copies run on the drawing queue before the submission's lists, and \
                 retire on a fence behind them (correct, slower)"
            );
            None
        }
    };
    Some(Feed {
        fed: None,
        queue,
        copied,
        copied_sent: 0,
        drawn,
        drawn_sent: 0,
        uploads: Vec::new(),
        rooms: Vec::new(),
        queued: Vec::new(),
        free: Vec::new(),
    })
}

/// The value the fence behind a run has reached: the copy queue's, or the
/// drawing queue's in the fallback.
fn completed(feed: &Feed) -> u64 {
    // SAFETY: a plain query on our own fence.
    unsafe {
        if feed.queue.is_some() {
            feed.copied.GetCompletedValue()
        } else {
            feed.drawn.GetCompletedValue()
        }
    }
}

/// The first frame-heap flip named the heap's title range `[start,
/// start + span)`: makes it one buffer in the card's memory and queues its
/// whole range, once, in pieces of [`ROOM`]. Later calls do nothing.
pub(crate) fn fill(start: u64, span: u64) {
    if span == 0 || !on() {
        return;
    }
    let Some(host) = super::host() else { return };
    // The plan's §3.6 exclusion: a copy of this range already placed in the
    // title's own memory (port #1 or in place) is the card's side, and the
    // feed's buffer would be a second one for the same bytes. Asked before
    // the feed's lock: the lookup path takes the buffers' lock and then the
    // feed's (`copy_for`), so this order is the only one that cannot deadlock.
    if crate::shadow::placed_in_title(start, span) == Some(true) {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                start = format_args!("{start:#x}"),
                span,
                "the heap's feed (LVINUX_HEAP_FEED=1): the title's graphics heap is already placed in the title's own \
                 memory (port #1 or in place); it is not fed (said once)"
            );
        });
        return;
    }
    let mut guard = feed_lock();
    if guard.is_none() {
        let Some(made) = make_feed(&host.device) else { return };
        *guard = Some(made);
    }
    let feed = guard.as_mut().expect("made just above");
    if feed.fed.is_some() {
        return;
    }
    let Some(buffer) = host.uav_buffer(span) else {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                span,
                "the heap's feed: no buffer in the card's memory for the title's graphics heap; the old path stays"
            )
        });
        return;
    };
    name(&buffer, || format!("the title's graphics heap {start:#x}+{span:#x}, fed"));
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    feed.fed = Some(Fed { buffer, gpu, start, span });
    drop(guard);
    tracing::info!(
        start = format_args!("{start:#x}"),
        span,
        "the heap's feed (LVINUX_HEAP_FEED=1): the title's graphics heap is one buffer in the card's memory, filled \
         once from title memory and then fed as the title announces each range"
    );
    let mut filled = 0;
    for (offset, len) in pieces(span, ROOM) {
        queue(start + offset, offset, len);
        filled += len;
    }
    count(FILLED, filled);
}

/// Title memory `[address, address + len)` is final now: takes what of it
/// lies in the fed buffer and queues its copy there. Called from any title
/// thread.
pub(crate) fn announce(address: usize, len: usize) {
    if len == 0 || !on() {
        return;
    }
    let (title, at, n) = {
        let guard = feed_lock();
        let Some(fed) = guard.as_ref().and_then(|feed| feed.fed.as_ref()) else { return };
        let Some((at, n)) = clip(address, len, fed.start, fed.span) else { return };
        (fed.start + at, at, n)
    };
    queue(title, at, n);
}

/// The fed buffer, at the GPU address of title address `start`, if it is
/// this shadow's whole range (`crate::shadow::lookup_buffer`'s fed branch).
pub(crate) fn copy_for(start: u64, len: u64) -> Option<(ID3D12Resource, u64)> {
    if !on() {
        return None;
    }
    let guard = feed_lock();
    let fed = guard.as_ref()?.fed.as_ref()?;
    (fed.start == start && fed.span >= len).then(|| (fed.buffer.clone(), fed.gpu))
}

/// Takes `len` bytes of title memory at `title` into upload memory now and
/// queues their copy into the fed buffer at `at`. Under the feed's lock the
/// bytes are taken, so the queue is one order of takes whatever threads
/// announce, and the bytes of a range a later announcement carries over are
/// copied after it and win.
fn queue(title: u64, at: u64, len: u64) {
    if len == 0 {
        return;
    }
    let mut guard = feed_lock();
    let Some(feed) = guard.as_mut() else { return };
    if feed.fed.is_none() {
        return;
    }
    let done = completed(feed);
    match room_for(&mut feed.rooms, len, done, ROOM) {
        Place::At(upload, offset) => {
            if !queue_in(feed, upload, offset, at, len, title) {
                refused(&mut feed.rooms, upload, offset);
            }
        }
        Place::Want(size) => {
            drop(guard);
            let Some((buffer, data)) = super::host().and_then(|host| host.upload_buffer(size)) else {
                count(REFUSED, 1);
                return;
            };
            guard = feed_lock();
            let Some(feed) = guard.as_mut() else { return };
            if feed.fed.is_none() {
                return;
            }
            // (The room's size is the allocation's; the copy takes it from
            // its start and the rest is reused later.)
            feed.rooms.push(Room {
                size,
                used: len,
                after: 0,
            });
            feed.uploads.push((buffer, data as usize));
            let upload = feed.rooms.len() - 1;
            if !queue_in(feed, upload, 0, at, len, title) {
                // A refused copy leaves no room (and no upload buffer)
                // behind: nothing would fill its bytes and no run would come
                // to reset them. (The room and its upload were pushed last,
                // under this lock, so nothing has taken them.)
                feed.rooms.pop();
                feed.uploads.pop();
            }
        }
    }
}

/// [`queue`]'s take and enqueue into a room already chosen for it. False if
/// the bytes could not be taken (the copy is refused; the caller gives the
/// room's bytes back).
fn queue_in(feed: &mut Feed, upload: usize, offset: u64, at: u64, len: u64, title: u64) -> bool {
    let data = feed.uploads[upload].1 as *mut u8;
    // SAFETY: the room holds `size >= offset + len` (it was taken for this
    // copy), and the source is title memory the title has just announced;
    // `safecopy` takes the fault of a page that is not readable.
    let taken = unsafe { crate::safecopy::copy(data.add(offset as usize), title as *const u8, len as usize) };
    if !taken {
        count(REFUSED, 1);
        return false;
    }
    feed.queued.push(Queued {
        upload,
        offset,
        at,
        len,
    });
    true
}

/// A closed list of the copies queued so far, not sent yet ([`Run::send`]).
pub(super) struct Run {
    kept: Kept,
    copies: u64,
    bytes: u64,
    /// The upload buffers it reads, to be retired when its fence is reached.
    uploads: Vec<usize>,
    on_drawing: bool,
}

/// Drains the copies queued since the last submission into a list for the
/// copy queue. None: the switch is off, nothing is queued, or no list could
/// be made (counted; the copies stay queued for the next submission).
///
/// # Safety
/// The fed buffer and the upload buffers are ours and live while the feed
/// does; the caller runs [`Run::send`] before the submission's lists.
pub(super) unsafe fn prepare(host: &Host) -> Option<Run> {
    if !on() {
        return None;
    }
    let mut guard = feed_lock();
    let feed = guard.as_mut()?;
    if feed.queued.is_empty() {
        return None;
    }
    let fed_buffer = feed.fed.as_ref()?.buffer.clone();
    let on_drawing = feed.queue.is_none();
    let kind = if on_drawing {
        D3D12_COMMAND_LIST_TYPE_DIRECT
    } else {
        D3D12_COMMAND_LIST_TYPE_COPY
    };
    let done = completed(feed);
    let kept = feed
        .free
        .iter()
        .position(|kept| kept.after <= done)
        .map(|i| feed.free.swap_remove(i));
    let queued = std::mem::take(&mut feed.queued);
    // SAFETY: our own upload buffers and the fed buffer are live; the list
    // is closed before it is returned.
    let made = unsafe {
        (|| -> windows::core::Result<Kept> {
            let kept = match kept {
                Some(kept) => kept,
                None => {
                    let allocator = host.device.CreateCommandAllocator(kind)?;
                    let list: ID3D12GraphicsCommandList = host.device.CreateCommandList(0, kind, &allocator, None)?;
                    list.Close()?;
                    Kept {
                        allocator,
                        list,
                        after: 0,
                    }
                }
            };
            kept.allocator.Reset()?;
            kept.list.Reset(&kept.allocator, None)?;
            for copy in &queued {
                kept.list.CopyBufferRegion(
                    &fed_buffer,
                    copy.at,
                    &feed.uploads[copy.upload].0,
                    copy.offset,
                    copy.len,
                );
            }
            kept.list.Close()?;
            Ok(kept)
        })()
    };
    match made {
        Ok(kept) => {
            let mut uploads: Vec<usize> = queued.iter().map(|copy| copy.upload).collect();
            uploads.sort_unstable();
            uploads.dedup();
            // A run not sent yet holds its rooms: no other copy may take them.
            for &upload in &uploads {
                feed.rooms[upload].after = RESERVED;
            }
            Some(Run {
                kept,
                copies: queued.len() as u64,
                bytes: queued.iter().map(|copy| copy.len).sum(),
                uploads,
                on_drawing,
            })
        }
        Err(e) => {
            tracing::warn!(error = %e, "the heap's feed: no copy list; its copies stay queued");
            count(REFUSED, 1);
            feed.queued = queued;
            None
        }
    }
}

/// One operation [`Run::send`] performs on the queues, in the order it
/// performs them ([`steps`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Step {
    /// The drawing queue signals `drawn` ahead of a copy-queue run: the copy
    /// queue waits for what the drawing queue had, and the bytes were taken
    /// while that work still read the same title memory.
    DrawnAhead,
    /// The copy queue waits for `drawn`, when the drawing queue has not
    /// already reached the value.
    WaitDrawn,
    /// The run's list on the copy queue.
    ExecuteCopy,
    /// The copy queue signals `copied` behind the run, and the drawing queue
    /// waits for it.
    CopiedBehind,
    /// The run's list on the drawing queue itself: the fallback for a device
    /// that gave no COPY queue.
    ExecuteDrawing,
    /// The drawing queue signals `drawn` behind the run: the fallback's
    /// retirement fence. The same queue runs the signal in order, so its
    /// value is reached only once the run's copies have run.
    DrawnBehind,
}

/// The [`Step`]s of a run's send, in order, by whether it goes on the drawing
/// queue. One list for [`Run::send`] and its test: with no COPY queue the
/// run's list goes on the drawing queue and its retirement fence (`drawn`)
/// is signalled *behind* it, never ahead — a fence reached before the run
/// executed would let the next `prepare` take a room whose bytes the run
/// still reads and reset a list still in flight (a room is freed only at the
/// fence behind its run, `crate::heapfeed::room_for`, and [`RESERVED`] holds
/// one until its run is sent).
fn steps(on_drawing: bool) -> &'static [Step] {
    if on_drawing {
        &[Step::ExecuteDrawing, Step::DrawnBehind]
    } else {
        &[Step::DrawnAhead, Step::WaitDrawn, Step::ExecuteCopy, Step::CopiedBehind]
    }
}

impl Run {
    /// Puts the run's copies on the copy queue behind everything on
    /// `drawing` so far, and `drawing` behind them; with no copy queue, runs
    /// the list on `drawing` itself, before the submission's lists, and
    /// retires its rooms and the list on a fence behind that run. Called
    /// right before the submission's `ExecuteCommandLists`, with nothing
    /// sent to `drawing` in between. Returns the fence value the run lands
    /// at: the `drawing` wait put here does not order a submission whose
    /// first group is a compute list, so `Host::send_routed` repeats it
    /// there.
    pub(super) fn send(self, drawing: &ID3D12CommandQueue) -> Option<PendingWait> {
        let mut guard = feed_lock();
        let Some(feed) = guard.as_mut() else {
            fail(format_args!("the heap's feed: a run of copies with no feed (LVINUX_HEAP_FEED)"));
        };
        let Run {
            mut kept,
            copies,
            bytes,
            uploads,
            on_drawing,
        } = self;
        // SAFETY: our queues and fences; the list is closed and its buffers
        // are ours and live while the feed is.
        let sent = unsafe {
            (|| -> windows::core::Result<()> {
                let list: ID3D12CommandList = kept.list.cast()?;
                for step in steps(on_drawing) {
                    match *step {
                        Step::DrawnAhead | Step::DrawnBehind => {
                            feed.drawn_sent += 1;
                            drawing.Signal(&feed.drawn, feed.drawn_sent)?;
                        }
                        Step::WaitDrawn => {
                            let queue = feed.queue.as_ref().expect("a copy queue or the drawing path");
                            if feed.drawn.GetCompletedValue() < feed.drawn_sent {
                                queue.Wait(&feed.drawn, feed.drawn_sent)?;
                            }
                        }
                        Step::ExecuteCopy => {
                            let queue = feed.queue.as_ref().expect("a copy queue or the drawing path");
                            queue.ExecuteCommandLists(&[Some(list.clone())]);
                        }
                        Step::CopiedBehind => {
                            let queue = feed.queue.as_ref().expect("a copy queue or the drawing path");
                            feed.copied_sent += 1;
                            queue.Signal(&feed.copied, feed.copied_sent)?;
                            drawing.Wait(&feed.copied, feed.copied_sent)?;
                        }
                        Step::ExecuteDrawing => drawing.ExecuteCommandLists(&[Some(list.clone())]),
                    }
                }
                Ok(())
            })()
        };
        if let Err(e) = sent {
            fail(format_args!("the heap's feed: its copies could not be ordered on the copy queue ({e})"));
        }
        let after = if on_drawing { feed.drawn_sent } else { feed.copied_sent };
        for upload in uploads {
            feed.rooms[upload].after = after;
        }
        kept.after = after;
        feed.free.push(kept);
        count(RUNS, 1);
        count(COPIES, copies);
        count(BYTES, bytes);
        if on_drawing {
            count(STAYED, 1);
        }
        // (A list per run in flight; a few frames' worth is plenty.)
        if feed.free.len() > 64 {
            let done = completed(feed);
            feed.free.retain(|kept| kept.after > done);
        }
        let (fence, value) = if on_drawing {
            (feed.drawn.clone(), after)
        } else {
            (feed.copied.clone(), after)
        };
        Some(PendingWait::new(fence, value))
    }
}

/// The frame line: since the last, the runs sent and their copies, the fill,
/// and what could not be fed. Nothing when the switch is off or nothing
/// happened.
pub(super) fn line(frames: f64) {
    if !on() || frames <= 0.0 {
        return;
    }
    let [runs, copies, bytes, filled, refused, stayed] =
        [RUNS, COPIES, BYTES, FILLED, REFUSED, STAYED].map(|i| STATS[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if runs == 0.0 && filled == 0.0 && refused == 0.0 {
        return;
    }
    let span = feed_lock()
        .as_ref()
        .and_then(|feed| feed.fed.as_ref())
        .map_or(0, |fed| fed.span);
    tracing::info!(
        "the heap's feed (LVINUX_HEAP_FEED=1), per frame: {runs:.1} copy-queue runs ({stayed:.1} on the drawing \
         queue), {copies:.0} copies, {:.2} MB; the fill {:.2} MB into a buffer of {:.1} MB; {refused:.1} \
         announcements refused",
        bytes / 1048576.0,
        filled / 1048576.0,
        span as f64 / 1048576.0,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The fallback's retirement fence is signalled behind its
    /// `ExecuteCommandLists`, never ahead: the drawing queue runs them in
    /// order, so a fence value reached is a run executed. Signalled ahead (as
    /// it was), the value is reached as soon as the signal runs while the
    /// copies are still in flight — the next `prepare` would free the run's
    /// rooms (`crate::heapfeed::room_for` at a `done` past their `after`) and
    /// reset a command list still executing. A live timeline cannot be driven
    /// here: every queue path needs a real `ID3D12CommandQueue`, a device and
    /// an adapter, and the tests run without one. So the test checks the order
    /// [`Run::send`] executes, from the same [`steps`] list it walks.
    ///
    /// Sabotage: swap the fallback's two steps (signal ahead of the execute)
    /// and the first assertion fails.
    #[test]
    fn a_run_on_the_drawing_queue_retires_behind_its_execute() {
        let fallback = steps(true);
        let at = |step: Step| fallback.iter().position(|&s| s == step).expect("the fallback's steps");
        assert!(
            at(Step::ExecuteDrawing) < at(Step::DrawnBehind),
            "the retirement fence is signalled behind the run's execute"
        );
        assert!(!fallback.contains(&Step::ExecuteCopy), "the fallback has no copy queue");
        // The copy-queue path: the copy queue waits for the drawing queue
        // and the run retires on `copied` behind it (the drawing queue waits
        // for that), never on `drawn` behind it.
        let copy = steps(false);
        let at = |step: Step| copy.iter().position(|&s| s == step).expect("the copy path's steps");
        assert!(at(Step::DrawnAhead) < at(Step::ExecuteCopy), "the copy queue waits for what the drawing queue had");
        assert!(at(Step::ExecuteCopy) < at(Step::CopiedBehind), "`copied` is signalled behind the run");
        assert!(!copy.contains(&Step::DrawnBehind), "a copy-queue run does not retire on `drawn`");
    }
}
