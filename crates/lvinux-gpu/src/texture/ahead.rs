//! First uploads of textures picked by index on a copy queue of their own
//! (`LVINUX_UPLOAD_AHEAD`): read, detiled and copied by threads of ours as
//! soon as the texture pass has made them, and the slots that wait for them
//! shown when the copy has run. Recorded into the pass's list, as every other
//! upload is, the copy ran with the frame that needs it, so a slot that shows
//! its texture only after its upload ([`crate::descriptor::host::show_after`])
//! was black or grey in that frame, and in the next.
//!
//! Only a texture that no list has used is taken: made in the last second,
//! in the common state, and never asked for an upload before
//! ([`crate::resource::HostTexture::ahead`]). It stays in the common state
//! (a copy queue's copies leave it there), from which the card's shaders read
//! it as any texture.
//!
//! A batch whose copies fail writes nothing: its jobs settle FAILED rather
//! than DONE ([`FAILED`]), so nothing waits for them, [`there`] does not
//! claim their textures, and none of their `then` callbacks runs. The next
//! list uploads each texture from its staging buffer.
//!
//! The RTX 4070 run found that a dedicated upload COPY queue could double
//! DIRECT pass times (findings-rtx4070 §5.6). The optional admission control
//! uses the submitter's GPU wait share as a proxy for this contention, keeping
//! the first-upload path but limiting its backlog and spacing COPY submissions.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering::{Acquire, Relaxed}};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::{Digest, Staging};
use crate::object::This;
use crate::resource::HostTexture;

/// [`HostTexture::ahead`]: no upload was asked for yet; one is on its way
/// here; it has run; one was recorded into a list; its copies ran not.
pub(crate) const NONE: u8 = 0;
const PENDING: u8 = 1;
/// The copies ran: the texture holds what the staging buffer held
/// ([`there`]).
const DONE: u8 = 2;
pub(crate) const LISTED: u8 = 3;
/// Terminal like [`DONE`], but the copies did not run: nothing was written,
/// so [`there`] is false and the next list uploads the texture itself.
const FAILED: u8 = 4;

/// Bytes of title memory on their way at most: past it uploads go into the
/// lists, as before.
const MOST: u64 = 96 << 20;
/// Bytes and textures of one submission at most.
const BATCH: (u64, usize) = (16 << 20, 64);
const SECOND: u64 = 1_000_000;
static WAITED_US: AtomicU64 = AtomicU64::new(0);
static TRACKING: AtomicBool = AtomicBool::new(false);
static CONTENDED: AtomicBool = AtomicBool::new(false);
static DEFERRED_BYTES: AtomicU64 = AtomicU64::new(0);
static SPACED_BATCHES: AtomicU64 = AtomicU64::new(0);

fn admit() -> bool {
    crate::asked_for!("LVINUX_AHEAD_ADMIT")
}

fn wait_pct() -> u64 {
    static PCT: OnceLock<u64> = OnceLock::new();
    *PCT.get_or_init(|| std::env::var("LVINUX_AHEAD_ADMIT_WAIT_PCT").ok()
        .and_then(|v| v.parse::<u64>().ok()).unwrap_or(25).min(100))
}

fn admit_bytes() -> u64 {
    static BYTES: OnceLock<u64> = OnceLock::new();
    *BYTES.get_or_init(|| std::env::var("LVINUX_AHEAD_ADMIT_MB").ok()
        .and_then(|v| v.parse::<u64>().ok()).unwrap_or(16).saturating_mul(1 << 20))
}

fn gap_us() -> u64 {
    static GAP: OnceLock<u64> = OnceLock::new();
    *GAP.get_or_init(|| std::env::var("LVINUX_AHEAD_ADMIT_GAP_MS").ok()
        .and_then(|v| v.parse::<u64>().ok()).unwrap_or(33).saturating_mul(1000))
}

/// Totals over the same window. Dividing both by the frame count gives the
/// per-frame wait and duration without rounding either before the comparison.
fn contended(waited_us: u64, frame_us: u64, pct: u64) -> bool {
    frame_us != 0 && u128::from(waited_us) * 100 > u128::from(frame_us) * u128::from(pct)
}

#[derive(Default)]
struct Contention {
    active: bool,
    quiet_since: Option<u64>,
}

impl Contention {
    fn update(&mut self, now: u64, busy: bool) {
        if busy {
            self.active = true;
            self.quiet_since = None;
        } else if self.active && now - *self.quiet_since.get_or_insert(now) >= 2 * SECOND {
            self.active = false;
        }
    }
}

/// Called under the submission lock. The present samples a separate counter
/// so the card-clock report can still consume its own measurements.
pub(crate) fn submit_waited(us: u64) {
    if TRACKING.load(Relaxed) {
        WAITED_US.fetch_add(us, Relaxed);
    }
}

#[derive(Default)]
struct Samples {
    window: VecDeque<(u64, u64)>,
    contention: Contention,
    mode_us: u64,
    reported: u64,
}

pub(crate) fn presented() {
    let enabled = admit();
    if !enabled && !TRACKING.load(Relaxed) {
        return;
    }
    static SAMPLES: Mutex<Option<Samples>> = Mutex::new(None);
    // Present owns the history. Neither submit nor a COPY worker takes this
    // lock, and a concurrent present may skip a sample.
    let Ok(mut samples) = SAMPLES.try_lock() else { return };
    if !enabled {
        TRACKING.store(false, Relaxed);
        if let Some(samples) = samples.as_mut()
            && !samples.window.is_empty()
        {
            samples.window.clear();
            samples.contention = Contention::default();
            CONTENDED.store(false, Relaxed);
        }
        return;
    }
    let now = crate::host::now_us();
    let waited = WAITED_US.load(Relaxed);
    TRACKING.store(true, Relaxed);
    let samples = samples.get_or_insert_with(Samples::default);
    if let Some(&(last, _)) = samples.window.back()
        && samples.contention.active
    {
        samples.mode_us += now - last;
    }
    samples.window.push_back((now, waited));
    while samples.window.get(1).is_some_and(|&(at, _)| now - at >= SECOND) {
        samples.window.pop_front();
    }
    if let Some(&(start, waited_then)) = samples.window.front() {
        samples.contention.update(now, contended(waited.wrapping_sub(waited_then), now - start, wait_pct()));
    }
    CONTENDED.store(samples.contention.active, Relaxed);
    if now - samples.reported >= 5 * SECOND {
        samples.reported = now;
        tracing::info!(
            active = samples.contention.active,
            contended_ms = samples.mode_us / 1000,
            deferred_bytes = DEFERRED_BYTES.load(Relaxed),
            spaced_batches = SPACED_BATCHES.load(Relaxed),
            "texture COPY admission since the start"
        );
    }
}

fn reservation(in_flight: u64, bytes: u64, limit: u64) -> Option<u64> {
    in_flight.checked_add(bytes).filter(|&total| total <= limit)
}

fn remaining_gap(now: u64, last: Option<u64>, gap: u64) -> u64 {
    last.map_or(0, |last| gap.saturating_sub(now - last))
}

/// Shared only by the two COPY workers, at queue submission itself. A
/// worker's fence wait is outside this lock.
static LAST_SEND: Mutex<Option<u64>> = Mutex::new(None);

/// Whether it is on (`LVINUX_UPLOAD_AHEAD`; off).
pub(crate) fn on() -> bool {
    #[cfg(any(feature = "diagnostics", feature = "ab"))]
    if let Some(on) = crate::ab::pick("LVINUX_UPLOAD_AHEAD") {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LVINUX_UPLOAD_AHEAD").is_some_and(|v| v != "0"))
}

/// A job's `then` callbacks ([`Job::then`]): queued while its copies are on
/// their way, run when they have run, dropped when the batch's copies did
/// not run.
struct Then(Mutex<Option<Vec<Box<dyn FnOnce() + Send>>>>);

impl Then {
    /// Open: the copies are on their way.
    fn pending() -> Then {
        Then(Mutex::new(Some(Vec::new())))
    }

    /// Calls `f` when the copy has run: now if it has. A callback arriving
    /// after a failed batch is dropped: the slot it would flip would show a
    /// texture that was never written ([`copies_ran`]).
    ///
    /// The state is loaded under this queue's lock, in the settled arm:
    /// [`completed`] stores DONE or FAILED before [`settle`] takes the lock,
    /// so a caller that finds the queue settled reads the state the worker
    /// stored. (A load before the lock could read PENDING after the worker
    /// had stored DONE and settled an empty queue: the callback was then
    /// dropped although the copy ran, and the slot stayed neutral until its
    /// next preparation.)
    fn queue(&self, f: impl FnOnce() + Send + 'static, ahead: &AtomicU8) {
        let mut then = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match then.as_mut() {
            Some(then) => then.push(Box::new(f)),
            None => {
                let copied = copies_ran(ahead.load(Acquire));
                drop(then);
                if copied {
                    f();
                }
            }
        }
    }

    /// The batch is done: runs the callbacks if its copies ran, drops them
    /// if they did not. A failed batch uploaded nothing, and the slots its
    /// callbacks would flip would show a texture that was never written.
    fn settle(&self, copied: bool) {
        let queued = self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
        if !copied {
            return;
        }
        for f in queued.into_iter().flatten() {
            f();
        }
    }
}

/// An upload on its way.
pub(crate) struct Job {
    staging: Arc<Staging>,
    copy: Arc<HostTexture>,
    /// The title texture it fills: a host copy or resolve of it recorded
    /// while the job is on its way must be the last write to the host
    /// texture, and the completion must not claim the staging's bytes
    /// ([`written`], [`finish`]).
    resource: usize,
    asked: std::time::Instant,
    /// What to do when it has run; settled (`None`): it has.
    then: Then,
}

impl Job {
    /// Calls `f` when the copy has run: now if it has. The state is read by
    /// [`Then::queue`] under its lock, not here: a caller may take this
    /// path after the worker has stored DONE and settled the queue.
    pub(crate) fn then(&self, f: impl FnOnce() + Send + 'static) {
        self.then.queue(f, &self.copy.ahead);
    }
}

/// What a texture asked for here gets.
pub(crate) enum Taken {
    /// A job of its own, to be [`send`] once what follows it is added.
    New(Arc<Job>),
    /// One already on its way, or that has run.
    Known(Arc<Job>),
}

static QUEUE: (Mutex<VecDeque<Arc<Job>>>, Condvar) = (Mutex::new(VecDeque::new()), Condvar::new());
/// Those on their way, by host copy ([`HostTexture::serial`]).
static ON_THEIR_WAY: Mutex<Vec<(u64, Arc<Job>)>> = Mutex::new(Vec::new());
static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
static LANDED: Condvar = Condvar::new();
static BYTES: AtomicU64 = AtomicU64::new(0);
/// Since the start: uploads, bytes, microseconds from the asking until the
/// copy had run, the longest; askings turned down; waits of lists.
static STATS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// Takes the first upload of `resource`'s levels from `first` on, `there` of
/// whose bytes are mapped (`u64::MAX`: not known). `None`: the list's.
pub(crate) fn take(resource: This, first: u32, there: u64) -> Option<Taken> {
    if on() { claim(resource, first, there) } else { None }
}

fn claim(resource: This, first: u32, there: u64) -> Option<Taken> {
    workers()?;
    let turned_down = || {
        STATS[4].fetch_add(1, Relaxed);
        None
    };
    let copy = crate::resource::host_copy(resource)?;
    if copy.ahead.load(Relaxed) == PENDING {
        let way = ON_THEIR_WAY.lock().unwrap_or_else(|e| e.into_inner());
        return way.iter().find(|(serial, _)| *serial == copy.serial).map(|(_, job)| Taken::Known(job.clone()));
    }
    let most = if crate::residency::limited_host_ram() { 32 << 20 } else { MOST };
    if !crate::residency::allow_staging_growth(false)
        || copy.flags() & 0x7 != 0
        || copy.state.load(Relaxed) != 0
        || copy.grown.load(Relaxed)
        || copy.tiled.is_some()
        || copy.holds.lock().unwrap_or_else(|e| e.into_inner()).is_some()
        || !crate::pool::fresh(&copy.texture)
        || super::host_wrote(resource as usize)
        || crate::resource::is_aliased(resource)
    {
        return turned_down();
    }
    if copy.ahead.compare_exchange(NONE, PENDING, Relaxed, Relaxed).is_err() {
        return turned_down();
    }
    super::PICKING.set(Some(there));
    let staging = super::staging(resource, &copy, first);
    super::PICKING.set(None);
    let Some(staging) = staging.filter(|s| {
        !s.on_demand && !s.is_gpu() && s.first == s.level0 && !s.uploaded.load(Relaxed) && s.once.load(Relaxed)
    }) else {
        copy.ahead.store(LISTED, Relaxed);
        return turned_down();
    };
    let bytes = staging.read as u64;
    let contained = CONTENDED.load(Relaxed) && admit();
    let limit = if contained { most.min(admit_bytes()) } else { most };
    // The check and the add are one atomic step ([`reservation`]): a load
    // before the add let two claims on different threads both pass the line,
    // so the backlog could exceed the cap it states. Production-only, and
    // deliberately untested: with one thread a load-then-add and this loop
    // admit exactly the same claims, so no single-threaded test can tell
    // them apart, and a two-thread test that interleaves them in the window
    // between the load and the add could only pass by timing luck, not
    // discriminate. The revert breaks the cap: two claims that each fit
    // alone can together pass `limit`, and the backlog stays over it until a
    // completion brings it back down.
    if BYTES.try_update(Relaxed, Relaxed, |used| reservation(used, bytes, limit)).is_err() {
        DEFERRED_BYTES.fetch_add(bytes, Relaxed);
        copy.ahead.store(LISTED, Relaxed);
        return turned_down();
    }
    if super::no_wait() && super::fill_unlocked() {
        staging.expected.store(if there == u64::MAX { super::mapped_bytes(staging.memory, staging.read) } else { there }, Relaxed);
    }
    let job = Arc::new(Job {
        staging,
        copy,
        resource: resource as usize,
        asked: std::time::Instant::now(),
        then: Then::pending(),
    });
    {
        let mut way = ON_THEIR_WAY.lock().unwrap_or_else(|e| e.into_inner());
        way.push((job.copy.serial, job.clone()));
        IN_FLIGHT.store(way.len(), std::sync::atomic::Ordering::Release);
    }
    Some(Taken::New(job))
}

/// Sends a job of [`take`] on its way.
pub(crate) fn send(job: &Arc<Job>) {
    QUEUE.0.lock().unwrap_or_else(|e| e.into_inner()).push_back(job.clone());
    QUEUE.1.notify_one();
}

/// Waits until every upload currently on its way here has finished copying
/// and settled its completion callbacks — run when the batch's copies ran,
/// dropped when they did not (queuing slot flips into `FLIPS`) — which
/// [`finish`] does before it takes the job off the way list this waits on.
/// Returns how many jobs were waited for.
pub(crate) fn drain() -> usize {
    if IN_FLIGHT.load(std::sync::atomic::Ordering::Acquire) == 0 {
        return 0;
    }
    let mut way = ON_THEIR_WAY.lock().unwrap_or_else(|e| e.into_inner());
    let waiting = way.len();
    let started = std::time::Instant::now();
    while !way.is_empty() && started.elapsed().as_millis() < 2000 {
        way = LANDED
            .wait_timeout(way, std::time::Duration::from_millis(50))
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
    waiting
}

/// A list is about to record an upload into `copy`: one on its way here runs
/// first, and no other is taken after it.
pub(crate) fn listed(copy: &HostTexture) {
    if copy.ahead.compare_exchange(NONE, LISTED, Relaxed, Relaxed) != Err(PENDING) {
        return;
    }
    STATS[5].fetch_add(1, Relaxed);
    let mut way = ON_THEIR_WAY.lock().unwrap_or_else(|e| e.into_inner());
    let started = std::time::Instant::now();
    while way.iter().any(|(serial, _)| *serial == copy.serial) && started.elapsed() < WAIT_MOST {
        way = LANDED.wait_timeout(way, std::time::Duration::from_millis(50)).unwrap_or_else(|e| e.into_inner()).0;
    }
}

/// A host copy or resolve of `resource` is being recorded
/// ([`super::host_written`]): an upload of it on its way must have run before
/// this copy's list is submitted, so the copy's bytes are the last ones
/// written to the host texture. Its completion must not mark the staging
/// buffer clean either (the texture then holds the copy's bytes, not the
/// staging's; [`finish`]).
pub(crate) fn written(resource: This) {
    let Some(copy) = crate::resource::host_copy(resource) else { return };
    // No upload starts from here on. One that already passed its own
    // host-write check (recorded after that check, before the write was
    // noted) is waited for below.
    let _ = copy.ahead.compare_exchange(NONE, LISTED, Relaxed, Relaxed);
    let way = ON_THEIR_WAY.lock().unwrap_or_else(|e| e.into_inner());
    // `finish` notifies once the job has left the way list; a claim that was
    // turned down after its state turned PENDING notifies no one, hence the
    // timeout.
    let (_way, stuck) = wait_for_upload(
        |way: &std::sync::MutexGuard<'_, Vec<(u64, Arc<Job>)>>| {
            (copy.ahead.load(Relaxed), way.iter().any(|(serial, _)| *serial == copy.serial))
        },
        way,
        |way| {
            LANDED
                .wait_timeout(way, std::time::Duration::from_millis(50))
                .unwrap_or_else(|e| e.into_inner())
                .0
        },
    );
    if stuck {
        // A copy that has not run in a second is the card's, not the
        // recording thread's: the host copy proceeds rather than stall it.
        // Should the upload land after the copy all the same, the texture
        // shows the staging's bytes (the one case the wait does not cover);
        // this line says it happened.
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!(
                resource = format_args!("{:#x}", resource as usize),
                "a host copy waited a second for an upload of its texture on its way"
            );
        });
    }
}

/// The wait of [`written`] for an upload of its texture on its way: while
/// `state` (given the way list) says the job must be waited for and
/// [`WAIT_MOST`] has not passed, `pause` waits for it. Returns the way list as
/// `pause` left it, and whether the job was still unsettled when the wait
/// ended — the case [`written`] warns once about.
///
/// The wait is its own function so that a test can drive it with a synthetic
/// job that never settles: the tests that call [`written`] need a device, and
/// on a runner without an adapter they return early, which would leave the
/// deadline untested.
fn wait_for_upload<T, S, P>(mut state: S, mut way: T, mut pause: P) -> (T, bool)
where
    S: FnMut(&T) -> (u8, bool),
    P: FnMut(T) -> T,
{
    let started = std::time::Instant::now();
    loop {
        let (ahead, on_way) = state(&way);
        if !waits_more(ahead, on_way, started.elapsed()) {
            break;
        }
        way = pause(way);
    }
    let (ahead, on_way) = state(&way);
    (way, waits(ahead, on_way))
}

/// The deadline of [`written`]'s wait and of [`listed`]'s: a second. Both
/// read it, so the test that pins this value pins both.
const WAIT_MOST: std::time::Duration = std::time::Duration::from_secs(1);

/// Whether a host copy recorded now must wait for an upload of the texture:
/// its job is in [`ON_THEIR_WAY`] (its copies may not have run, or `finish`
/// has not taken it off), or it was taken (PENDING) and has not pushed its
/// job onto the way list yet. `LISTED` with a job on the way cannot arise:
/// `listed` leaves PENDING, DONE or FAILED, and a claim turned down after
/// PENDING sets LISTED only when it has given the job up.
fn waits(ahead: u8, on_way: bool) -> bool {
    on_way || ahead == PENDING
}

/// Whether the wait of [`written`] goes on: the job is not settled, and
/// [`WAIT_MOST`] has not passed.
fn waits_more(ahead: u8, on_way: bool, waited: std::time::Duration) -> bool {
    waits(ahead, on_way) && waited < WAIT_MOST
}

/// Whether a completion may mark the staging buffer clean: the copy was
/// recorded from the buffer a later list would upload ([`Staging::once`]),
/// and no host copy or resolve of the texture was recorded while the job was
/// on its way ([`written`]: the host texture then holds the host's bytes, and
/// claiming the staging's would be false).
fn cleans(once: bool, host_wrote: bool) -> bool {
    once && !host_wrote
}

/// Whether the copies of an upload ran ([`DONE`]). [`there`] claims a
/// texture only then, and a `then` callback arriving after its job settled
/// acts only then: a failed batch ([`FAILED`]) wrote nothing, and its
/// retry is the next list's upload of the texture.
fn copies_ran(ahead: u8) -> bool {
    ahead == DONE
}

/// The copy queue and its threads, made on first use.
fn workers() -> Option<&'static ID3D12CommandQueue> {
    /// Free-threaded.
    struct Queue(ID3D12CommandQueue);
    // SAFETY: a command queue is free-threaded.
    unsafe impl Send for Queue {}
    // SAFETY: as above.
    unsafe impl Sync for Queue {}
    static WORKERS: OnceLock<Option<Queue>> = OnceLock::new();
    WORKERS
        .get_or_init(|| {
            let host = crate::host::host()?;
            // SAFETY: plain object creation.
            let queue: ID3D12CommandQueue = unsafe {
                host.device
                    .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                        Type: D3D12_COMMAND_LIST_TYPE_COPY,
                        ..Default::default()
                    })
                    .ok()?
            };
            for n in 0..2 {
                let worker = Worker::new(&host.device, queue.clone()).ok()?;
                std::thread::Builder::new()
                    .name(format!("uploads ahead {n}"))
                    .spawn(move || {
                        crate::cores::keep_off_the_frames_cores("uploads ahead");
                        worker.work()
                    })
                    .ok()?;
            }
            Some(Queue(queue))
        })
        .as_ref()
        .map(|q| &q.0)
}

struct Worker {
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
}

// SAFETY: a worker's objects are its thread's own; the queue is free-threaded.
unsafe impl Send for Worker {}

impl Worker {
    fn new(device: &ID3D12Device, queue: ID3D12CommandQueue) -> windows::core::Result<Worker> {
        // SAFETY: plain object creation.
        unsafe {
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None)?;
            list.Close()?;
            Ok(Worker { queue, allocator, list, fence: device.CreateFence(0, D3D12_FENCE_FLAG_NONE)? })
        }
    }

    fn work(self) {
        let mut value = 0;
        loop {
            let mut jobs = Vec::new();
            {
                let mut queue = QUEUE.0.lock().unwrap_or_else(|e| e.into_inner());
                while queue.is_empty() {
                    queue = QUEUE.1.wait(queue).unwrap_or_else(|e| e.into_inner());
                }
                let mut bytes = 0;
                while bytes < BATCH.0 && jobs.len() < BATCH.1
                    && let Some(job) = queue.pop_front()
                {
                    bytes += job.staging.read as u64;
                    jobs.push(job);
                }
            }
            value += 1;
            let copied = match self.copy(&jobs, value) {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!(error = %e, "uploads ahead did not run");
                    false
                }
            };
            finish(jobs, copied);
        }
    }

    fn copy(&self, jobs: &[Arc<Job>], value: u64) -> windows::core::Result<()> {
        for job in jobs {
            job.staging.refresh();
        }
        // SAFETY: this worker's allocator and list, whose last submission has
        // run; the jobs hold what the list names until after the wait.
        unsafe {
            self.allocator.Reset()?;
            self.list.Reset(&self.allocator, None)?;
            for job in jobs {
                job.record(&self.list);
            }
            self.list.Close()?;
            let lists = [Some(self.list.cast()?)];
            let mut last = admit().then(|| LAST_SEND.lock().unwrap_or_else(|e| e.into_inner()));
            if let Some(last) = last.as_deref()
                && CONTENDED.load(Relaxed)
            {
                let gap = remaining_gap(crate::host::now_us(), *last, gap_us());
                if gap != 0 {
                    SPACED_BATCHES.fetch_add(1, Relaxed);
                    let began = crate::host::now_us();
                    while admit() && CONTENDED.load(Relaxed) {
                        let left = gap.saturating_sub(crate::host::now_us() - began);
                        if left == 0 {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_micros(left.min(33_000)));
                    }
                }
            }
            crate::host::before_send(&self.queue);
            self.queue.ExecuteCommandLists(&lists);
            if let Some(last) = last.as_deref_mut() {
                *last = Some(crate::host::now_us());
            }
            drop(last);
            self.queue.Signal(&self.fence, value)?;
            // (Without an event: this waits.)
            self.fence.SetEventOnCompletion(value, windows::Win32::Foundation::HANDLE::default())?;
        }
        Ok(())
    }
}

impl Job {
    /// # Safety
    /// `list` is an open copy list, and the job lives until it has run.
    unsafe fn record(&self, list: &ID3D12GraphicsCommandList) {
        let (s, texture) = (&self.staging, &self.copy.texture);
        for (i, footprint) in s.footprints.iter().enumerate() {
            let to = D3D12_TEXTURE_COPY_LOCATION {
                // SAFETY: a borrowed pointer the location never releases.
                pResource: unsafe { std::mem::transmute_copy(texture) },
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: s.first - s.level0 + i as u32 },
            };
            let from = D3D12_TEXTURE_COPY_LOCATION {
                // SAFETY: as above.
                pResource: unsafe { std::mem::transmute_copy(&s.buffer) },
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: s.base + footprint.Offset, ..*footprint },
                },
            };
            // SAFETY: the caller's.
            unsafe { list.CopyTextureRegion(&to, 0, 0, 0, &from, None) };
        }
    }
}

/// One job's completion: the staging-buffer state it may clean, and how it
/// judges it.
struct Completion<'a> {
    /// Whether the batch's copies ran. After a failure the staging stays
    /// dirty and the next list uploads the texture itself.
    copied: bool,
    /// [`Staging::once`] and whether a host copy or resolve of the texture
    /// was recorded while the job was on its way ([`cleans`]).
    once: bool,
    host_wrote: bool,
    /// Set DONE when the batch's copies ran, FAILED when they did not: from
    /// here the job is settled and sends no more waits of its own, but it
    /// may still be on the way list until [`finish`] removes it, and a host
    /// copy recorded while it is still there waits for that removal
    /// ([`waits`]: a moment, not a copy).
    ahead: &'a AtomicU8,
    uploaded: &'a AtomicBool,
    dirty: &'a AtomicBool,
    holds: &'a Mutex<Option<(u32, Digest)>>,
    hash: Option<Digest>,
    first: u32,
}

/// A job's completion. Only a copy that ran may mark the staging buffer
/// clean ([`cleans`]): a failed one leaves it dirty and ends FAILED, so the
/// job still settles (lists waiting for it are not stuck) but [`there`]
/// does not claim the texture was written: the next list uploads it from
/// the staging buffer.
fn completed(c: Completion<'_>) {
    if c.copied && cleans(c.once, c.host_wrote) {
        c.uploaded.store(true, Relaxed);
        c.dirty.store(false, Relaxed);
        *c.holds.lock().unwrap_or_else(|e| e.into_inner()) = c.hash.map(|hash| (c.first, hash));
    }
    c.ahead.store(if c.copied { DONE } else { FAILED }, Relaxed);
}

/// The jobs' copies have run — `copied` says whether the batch's did. A
/// failed batch still settles its jobs (FAILED, off the way list), but marks
/// none clean and runs none of their `then` callbacks: the slots those would
/// flip show a texture that was never written.
fn finish(jobs: Vec<Arc<Job>>, copied: bool) {
    for job in &jobs {
        let staging = &job.staging;
        {
            let last = staging.last.lock().unwrap_or_else(|e| e.into_inner());
            // A list that kept this staging buffer after [`listed`] timed out
            // refreshes it at its submission, and sets `once` false before
            // that refresh detiles under this lock. Only the buffer the copy
            // was recorded from may be marked clean: a refresh that ran after
            // the copy left newer contents here, which the copy never brought.
            // (From darner `ahead.rs:515-532`.) Nor may a completion whose
            // texture a host copy or resolve was recorded into while the job
            // was on its way ([`written`]): the host texture holds the copy's
            // bytes now, and a clean mark would claim the staging's. Nor may
            // one whose copies did not run ([`Completion::copied`]).
            completed(Completion {
                copied,
                once: staging.once.load(Relaxed),
                host_wrote: copied && super::host_wrote(job.resource),
                ahead: &job.copy.ahead,
                uploaded: &staging.uploaded,
                dirty: &staging.dirty,
                holds: &staging.holds,
                hash: last.hash,
                first: staging.first,
            });
        }
        BYTES.fetch_sub(staging.read as u64, Relaxed);
    }
    // The stats are of copies that ran: a failed batch uploaded nothing.
    let counted: &[Arc<Job>] = if copied { &jobs } else { &[] };
    for job in counted {
        let us = job.asked.elapsed().as_micros() as u64;
        let n = STATS[0].fetch_add(1, Relaxed) + 1;
        let bytes = STATS[1].fetch_add(job.staging.read as u64, Relaxed) + job.staging.read as u64;
        let all = STATS[2].fetch_add(us, Relaxed) + us;
        let most = STATS[3].fetch_max(us, Relaxed).max(us);
        if n == 1 || n.is_multiple_of(5000) {
            tracing::info!(
                "textures uploaded ahead of the lists (LVINUX_UPLOAD_AHEAD=1), since the start: {n}, {} MB, {:.1} ms from the asking until they were there, the longest {:.0}; {} turned down, {} waited for by lists",
                bytes >> 20,
                all as f64 / n as f64 / 1e3,
                most as f64 / 1e3,
                STATS[4].load(Relaxed),
                STATS[5].load(Relaxed)
            );
        }
    }
    // The callbacks too: a failed batch's would flip slots to a texture that
    // was never written, so [`Then::settle`] drops them. Every job is
    // settled, so callbacks queued between the state store above and here
    // are dropped now rather than held until the job is released.
    for job in &jobs {
        job.then.settle(copied);
    }
    // Remove from `ON_THEIR_WAY` only after `job.then` callbacks have queued
    // their `FLIPS` entries so `drain()` observes every flip ready to apply.
    {
        let mut way = ON_THEIR_WAY.lock().unwrap_or_else(|e| e.into_inner());
        way.retain(|(serial, _)| !jobs.iter().any(|job| job.copy.serial == *serial));
        IN_FLIGHT.store(way.len(), std::sync::atomic::Ordering::Release);
        LANDED.notify_all();
    }
    crate::descriptor::host::flip_now();
}

/// Whether `resource`'s host copy was filled here: no list still brings what
/// it shows. Only an upload whose copies ran says so ([`copies_ran`]): one
/// whose batch failed wrote nothing, and the next list uploads it.
pub(crate) fn there(resource: This) -> bool {
    crate::resource::made_copy(resource).is_some_and(|copy| copies_ran(copy.ahead.load(Relaxed)))
}

/// The state of [`HostTexture::ahead`] of a new host copy.
pub(crate) fn fresh() -> AtomicU8 {
    AtomicU8::new(NONE)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The host device, or `None` on a runner without an adapter. Prints
    /// which happened: a device test that early-returns looks exactly like
    /// one that ran in a plain `cargo test` line, so the logs of a rig run
    /// say it.
    fn device(what: &str) -> Option<&'static crate::host::Host> {
        match crate::host::host() {
            Some(host) => {
                eprintln!("texture::ahead: {what} runs on the D3D12 adapter");
                Some(host)
            }
            None => {
                eprintln!("texture::ahead: {what} early-returns: no D3D12 adapter on this runner");
                None
            }
        }
    }

    #[test]
    fn a_quiet_card_admits_everything() {
        assert!(!contended(24, 100, 25));
        assert!(!contended(25, 100, 25));
        assert!(!contended(u64::MAX, 0, 25));
    }

    #[test]
    fn a_waiting_submitter_holds_uploads_back() {
        assert!(contended(26, 100, 25));
        assert!(contended(u64::MAX, u64::MAX, 25));
        assert!(!contended(u64::MAX, u64::MAX, 100));
    }

    #[test]
    fn contention_needs_two_quiet_seconds_to_clear() {
        let mut state = Contention::default();
        state.update(0, true);
        assert!(state.active);
        state.update(SECOND, false);
        state.update(2 * SECOND, true);
        state.update(3 * SECOND, false);
        state.update(5 * SECOND - 1, false);
        assert!(state.active);
        state.update(5 * SECOND, false);
        assert!(!state.active);
    }

    #[test]
    fn the_contended_queue_admits_only_what_fits() {
        let limit = 16 << 20;
        assert_eq!(reservation(limit - 1, 1, limit), Some(limit));
        assert_eq!(reservation(limit, 1, limit), None);
        assert_eq!(reservation(limit, 1, MOST), Some(limit + 1));
        assert_eq!(reservation(MOST, 1, MOST), None);
        assert_eq!(reservation(u64::MAX, 1, u64::MAX), None);
    }

    #[test]
    fn two_copy_workers_share_the_same_gap() {
        let gap = 33_000;
        assert_eq!(remaining_gap(100, None, gap), 0);
        assert_eq!(remaining_gap(100, Some(100), gap), gap);
        assert_eq!(remaining_gap(33_099, Some(100), gap), 1);
        assert_eq!(remaining_gap(33_100, Some(100), gap), 0);
    }

    /// A host copy or resolve recorded while an upload is on its way waits for
    /// the job's copies to run: they then complete before the copy's list is
    /// submitted, and the copy's bytes are the last ones written (no
    /// cross-queue ordering is relied on). A job taken but not yet on the way
    /// list (a claim sets PENDING before it pushes, and may be preempted
    /// between the two) is waited for too.
    #[test]
    fn a_recorded_host_copy_waits_for_an_upload_on_its_way() {
        assert!(waits(PENDING, true), "a job on its way has not copied yet");
        assert!(waits(PENDING, false), "taken, not yet pushed to the way list");
        // Defence for a state the machine cannot reach (`listed` leaves PENDING,
        // DONE or FAILED; a turn-down sets LISTED only when it has given the
        // job up), but a wait there costs nothing and a miss would reorder a
        // copy.
        assert!(waits(LISTED, true), "unreachable; kept as defence");
        assert!(!waits(NONE, false), "nothing was taken");
        assert!(!waits(LISTED, false), "taken and turned down: nothing copies");
        assert!(!waits(DONE, false), "the copies have run");
        assert!(!waits(FAILED, false), "the copies did not run, and no other will");
        // (`finish` sets DONE or FAILED before it removes the job; waiting
        // for the removal is a moment, not a copy.)
        assert!(waits(DONE, true));
        assert!(waits(FAILED, true));
    }

    /// The wait a host copy makes for an upload on its way gives up after
    /// [`WAIT_MOST`], as [`listed`]'s wait does (both read the constant): a
    /// job that never leaves the way list (a dropped `Taken::New`, a callback
    /// that panicked before the removal) delays the copy by a second, not
    /// forever.
    #[test]
    fn a_host_copy_waits_for_an_upload_on_its_way_for_at_most_a_second() {
        assert_eq!(
            WAIT_MOST,
            std::time::Duration::from_secs(1),
            "the deadline `written` waits and `listed` gives a list is this one second; both read WAIT_MOST"
        );
        let due = WAIT_MOST - std::time::Duration::from_millis(1);
        let gone = WAIT_MOST;
        assert!(waits_more(PENDING, false, due), "a job taken, inside the deadline");
        assert!(waits_more(DONE, true, due), "a job `finish` has not removed, inside it");
        assert!(!waits_more(PENDING, false, gone), "the deadline expires PENDING");
        assert!(!waits_more(DONE, true, gone), "the deadline expires with a job stuck on the way list");
        assert!(!waits_more(NONE, false, std::time::Duration::ZERO), "nothing to wait for");
        assert!(!waits_more(LISTED, false, std::time::Duration::ZERO));
    }

    /// [`WAIT_MOST`] ends [`written`]'s wait even when the job never settles:
    /// a job taken and never sent, or left on the way list by a `finish` that
    /// never ran, delays the host copy by a second, not forever. The device
    /// tests that call [`written`] return early without an adapter, so this
    /// drives [`wait_for_upload`] with a state that never settles; the worker
    /// thread and `recv_timeout` make a missing deadline fail this test rather
    /// than hang the suite. The returned flag is the condition on which
    /// [`written`] fires its once-per-process warning.
    #[test]
    fn a_host_copy_stops_waiting_for_a_stuck_upload_at_the_deadline() {
        let started = std::time::Instant::now();
        let (told, heard) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let (_, stuck) = wait_for_upload(
                |_: &()| (PENDING, true),
                (),
                |()| std::thread::sleep(std::time::Duration::from_millis(2)),
            );
            told.send(stuck).unwrap();
        });
        let stuck = heard
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the wait did not end within 10 s: unbounded, or WAIT_MOST far past a second");
        let waited = started.elapsed();
        assert!(stuck, "the deadline expired with the job unsettled: the once-warning case");
        assert!(waited >= WAIT_MOST, "returned after {waited:?}, before the deadline {WAIT_MOST:?}");
        assert!(
            waited < std::time::Duration::from_secs(2),
            "returned after {waited:?}: the wait is bounded by the one-second deadline"
        );
        worker.join().unwrap();
    }

    /// A completion may mark the staging buffer clean only when the buffer it
    /// was recorded from is the one a later list would upload, and no host
    /// copy or resolve of the texture was recorded while it was on its way:
    /// after one, the host texture holds the host's bytes, not the staging's.
    #[test]
    fn a_host_write_while_the_copy_was_on_its_way_keeps_the_staging_unclean() {
        assert!(cleans(true, false), "a plain one-shot completion marks clean");
        assert!(!cleans(true, true), "a host write while on its way: the staging's bytes are not held");
        assert!(!cleans(false, false), "a buffer a list took over is never marked by a completion");
        assert!(!cleans(false, true));
    }

    /// A completion whose copies did not run must mark neither the staging
    /// buffer clean nor the texture as here: the texture was never written,
    /// and a clean mark (`uploaded && !dirty`) makes every later list skip
    /// its upload (`texture.rs`: "The host texture has the staging buffer's
    /// contents"), leaving it wrong for the run. The job still settles
    /// (FAILED, so nothing waits for it), but [`there`]'s predicate is false
    /// and the next list uploads the texture itself.
    #[test]
    fn a_failed_copy_leaves_the_staging_dirty_for_a_later_list() {
        let ahead = AtomicU8::new(PENDING);
        let uploaded = AtomicBool::new(false);
        let dirty = AtomicBool::new(true);
        let holds: Mutex<Option<(u32, Digest)>> = Mutex::new(None);
        let hash = Digest(0x1234_5678_9abc_def0_1122_3344_5566_7788);
        let decide = |copied| {
            completed(Completion {
                copied,
                once: true,
                host_wrote: false,
                ahead: &ahead,
                uploaded: &uploaded,
                dirty: &dirty,
                holds: &holds,
                hash: Some(hash),
                first: 3,
            });
        };
        decide(false);
        assert_eq!(ahead.load(Relaxed), FAILED, "the job is settled even though its copy did not run");
        assert!(
            !copies_ran(ahead.load(Relaxed)),
            "`there` must not claim a texture no copy wrote: the next list uploads it"
        );
        assert!(!uploaded.load(Relaxed), "a copy that did not run must not mark the staging uploaded");
        assert!(dirty.load(Relaxed), "the staging stays dirty: the next list uploads it");
        assert_eq!(
            *holds.lock().unwrap_or_else(|e| e.into_inner()),
            None,
            "the host texture was not given the staging's hash"
        );
        // A copy that ran still marks it clean and the texture as here.
        decide(true);
        assert_eq!(ahead.load(Relaxed), DONE, "a copy that ran settles DONE");
        assert!(copies_ran(ahead.load(Relaxed)), "`there` claims a texture whose copies ran");
        assert!(uploaded.load(Relaxed), "a copy that ran marks the staging uploaded");
        assert!(!dirty.load(Relaxed), "a copy that ran marks the staging clean");
        assert_eq!(*holds.lock().unwrap_or_else(|e| e.into_inner()), Some((3, hash)));
    }

    /// A batch that failed runs none of its jobs' `then` callbacks: they flip
    /// slots to the texture (`HostHeap::texture_slot_show_ahead`), and the
    /// batch wrote none of it, so the slots would show a texture that was
    /// never written. A batch that ran runs every callback queued before it
    /// settled, and one queued afterwards acts on [`copies_ran`]: at once
    /// after a copy that ran, never after one that did not.
    #[test]
    fn a_failed_batch_runs_none_of_its_then_callbacks() {
        let runs = Arc::new(AtomicUsize::new(0));
        let ahead = AtomicU8::new(PENDING);
        let then = Then::pending();
        let (first, second) = (runs.clone(), runs.clone());
        then.queue(move || { first.fetch_add(1, Relaxed); }, &ahead);
        then.queue(move || { second.fetch_add(1, Relaxed); }, &ahead);
        then.settle(false);
        assert_eq!(
            runs.load(Relaxed),
            0,
            "a failed batch ran a `then` callback: its slot would show a texture that was never written"
        );
        // Its queue is settled: a callback arriving now reads the state the
        // worker stored (FAILED) under the lock and does not run either.
        ahead.store(FAILED, Relaxed);
        let late = runs.clone();
        then.queue(move || { late.fetch_add(1, Relaxed); }, &ahead);
        assert_eq!(runs.load(Relaxed), 0, "a callback queued after a failed batch ran");
        // A batch that ran runs every callback queued before it settled.
        let done = Then::pending();
        let counted = runs.clone();
        done.queue(move || { counted.fetch_add(1, Relaxed); }, &ahead);
        done.settle(true);
        assert_eq!(runs.load(Relaxed), 1, "a callback queued before a batch that ran did not run");
        // And a callback arriving after a copy that ran runs at once.
        ahead.store(DONE, Relaxed);
        let now = runs.clone();
        done.queue(move || { now.fetch_add(1, Relaxed); }, &ahead);
        assert_eq!(runs.load(Relaxed), 2, "a callback queued after a copy that ran did not run at once");
    }

    /// The state a callback acts on is read under the queue's lock, in the
    /// settled arm: [`completed`] stores DONE or FAILED and then
    /// [`Then::settle`] takes the (possibly empty) queue and releases the
    /// lock, so a callback queued after `settle` reads the store. A load
    /// made before the lock (as `Job::then` did before round 7) read
    /// PENDING in this window and dropped a callback whose copy had run,
    /// leaving the slot neutral until its next preparation. `queue` takes
    /// the atomic rather than a value, so that load is not expressible now;
    /// this test pins the decision in both arms.
    #[test]
    fn a_callback_queued_after_the_batch_settled_reads_the_stored_state() {
        let runs = Arc::new(AtomicUsize::new(0));
        // The worker's order with an empty queue: store, then settle.
        let ahead = AtomicU8::new(PENDING);
        let then = Then::pending();
        ahead.store(DONE, Relaxed);
        then.settle(true);
        let ran = runs.clone();
        then.queue(move || { ran.fetch_add(1, Relaxed); }, &ahead);
        assert_eq!(
            runs.load(Relaxed),
            1,
            "a callback queued after a copy that ran was dropped: its slot would stay neutral"
        );
        // The failure side of the same window.
        let ahead = AtomicU8::new(PENDING);
        let then = Then::pending();
        ahead.store(FAILED, Relaxed);
        then.settle(false);
        let ran = runs.clone();
        then.queue(move || { ran.fetch_add(1, Relaxed); }, &ahead);
        assert_eq!(
            runs.load(Relaxed),
            1,
            "a callback queued after a failed batch ran: its slot would show a texture that was never written"
        );
    }

    /// The texels of a placed texture arrive by the copy queue, all levels of
    /// them, and what waits for them is called then; a second asking finds the
    /// first on its way, and a later one is the list's.
    #[test]
    fn a_placed_texture_is_filled_ahead_of_the_lists() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        let Some(host) = device("a_placed_texture_is_filled_ahead_of_the_lists") else { return };
        // 256x256 BC7, nine levels.
        let desc = [3u32, 0, 0, 0, 256, 0, 256, 0x9_0001, 98, 1, 0, 0x105, 0, 0];
        let whole = crate::resource::placed_bytes(&desc).unwrap() as usize;
        // SAFETY: memory of our own that stays.
        let at = unsafe { VirtualAlloc(std::ptr::null(), whole, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) }.cast::<u8>();
        // SAFETY: as above.
        unsafe { (0..whole).for_each(|i| at.add(i).write((i * 13 + i / 509) as u8)) };
        let texture = crate::resource::texture_at(at as u64, &desc).unwrap();
        crate::resource::want_level(texture, 0);
        let copy = crate::resource::host_copy(texture).unwrap();
        if !crate::pool::fresh(&copy.texture) {
            eprintln!("texture::ahead: a_placed_texture_is_filled_ahead_of_the_lists early-returns: the host copy is not fresh");
            return;
        }
        assert!(!there(texture));
        let Some(Taken::New(job)) = claim(texture, 0, u64::MAX) else { panic!("not taken") };
        let (told, heard) = std::sync::mpsc::channel();
        let also = told.clone();
        let Some(Taken::Known(same)) = claim(texture, 0, u64::MAX) else { panic!("not known") };
        assert!(Arc::ptr_eq(&job, &same));
        job.then(move || told.send(1).unwrap());
        same.then(move || also.send(2).unwrap());
        send(&job);
        let wait = std::time::Duration::from_secs(20);
        assert_eq!((heard.recv_timeout(wait), heard.recv_timeout(wait)), (Ok(1), Ok(2)));
        assert!(there(texture) && claim(texture, 0, u64::MAX).is_none());
        // Level 0 as the card has it, and as the layout says.
        let layout = crate::resource::texture_memory(texture)
            .and_then(|(_, d)| crate::resource::texture_layout(&d).map(|t| t.planes[0].layout.clone()))
            .unwrap();
        let (pitch, rows) = (1024usize, 64usize);
        let mut expected = vec![0u8; pitch * rows];
        // SAFETY: the memory above.
        let tiled = unsafe { std::slice::from_raw_parts(at, whole) };
        layout.detile(tiled, 0, 0, &mut expected, pitch, pitch * rows).unwrap();
        let back = host.read_back_buffer((pitch * rows) as u64).unwrap();
        let list = host.new_list().unwrap();
        list.close();
        list.reset();
        let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 0,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(98),
                Width: 256,
                Height: 256,
                Depth: 1,
                RowPitch: pitch as u32,
            },
        };
        let to = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(&back) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above.
            pResource: unsafe { std::mem::transmute_copy(&copy.texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        // SAFETY: an open list, live resources; the mapping spans the buffer.
        unsafe {
            list.list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
            list.close();
            host.execute(&[&list]);
            let mut data = std::ptr::null_mut();
            back.Map(0, None, Some(&mut data)).unwrap();
            let seen = std::slice::from_raw_parts(data.cast::<u8>(), pitch * rows);
            assert!(seen == expected.as_slice(), "level 0's blocks");
            back.Unmap(0, None);
        }
    }

    /// A host copy or resolve of a texture recorded while an upload of it is
    /// on its way waits for the job's copies to run ([`written`]): here
    /// `claim` has taken the job and pushed it onto the way list, but it is
    /// not sent yet, so its copies have not run; the host write is recorded on
    /// another thread, and it must not return until the job is sent and its
    /// copy has run. That the staging buffer is left unclean is the other
    /// half: the host texture holds the copy's bytes, not the staging's, so
    /// the completion must not claim them.
    #[test]
    fn a_host_write_waits_for_an_unsent_ahead_job() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        let Some(_host) = device("a_host_write_waits_for_an_unsent_ahead_job") else { return };
        let desc = [3u32, 0, 0, 0, 128, 0, 128, 0x8_0001, 98, 1, 0, 0x105, 0, 0];
        let whole = crate::resource::placed_bytes(&desc).unwrap() as usize;
        // SAFETY: memory of our own that stays for the test.
        let at = unsafe { VirtualAlloc(std::ptr::null(), whole, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) }.cast::<u8>();
        // SAFETY: as above.
        unsafe { std::ptr::write_bytes(at, 0x3c, whole) };
        let texture = crate::resource::texture_at(at as u64, &desc).unwrap();
        crate::resource::want_level(texture, 0);
        let copy = crate::resource::host_copy(texture).unwrap();
        if !crate::pool::fresh(&copy.texture) {
            eprintln!("texture::ahead: a_host_write_waits_for_an_unsent_ahead_job early-returns: the host copy is not fresh");
            return;
        }
        let Some(Taken::New(job)) = claim(texture, 0, u64::MAX) else { panic!("not taken") };
        // A `This` is a raw pointer, so the writer gets its address; the
        // texture lives for the test and the writer returns before the test
        // does.
        let address = texture as usize;
        let (begun, started) = std::sync::mpsc::channel();
        let (done, returned) = std::sync::mpsc::channel();
        let writer = std::thread::spawn(move || {
            begun.send(()).unwrap();
            // SAFETY: the texture above, alive until this thread has joined.
            crate::texture::host_written(address as *const crate::object::Object);
            done.send(()).unwrap();
        });
        started.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        // A wait, not a return: the job was taken and its copies have not run.
        assert_eq!(
            returned.recv_timeout(std::time::Duration::from_millis(250)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout),
            "a host write returned before the upload it must follow"
        );
        send(&job);
        returned.recv_timeout(std::time::Duration::from_secs(20)).expect("the write returns once the copy has run");
        writer.join().unwrap();
        assert!(there(texture), "the copies have run by the time the write returns");
        assert!(!job.staging.uploaded.load(Relaxed), "a completion after a host write does not mark the staging clean");
    }

    #[test]
    fn drain_waits_until_then_callbacks_have_run() {
        use std::sync::atomic::AtomicBool;
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        let Some(_host) = device("drain_waits_until_then_callbacks_have_run") else { return };
        let desc = [3u32, 0, 0, 0, 128, 0, 128, 0x8_0001, 98, 1, 0, 0x105, 0, 0];
        let whole = crate::resource::placed_bytes(&desc).unwrap() as usize;
        // SAFETY: memory of our own that stays for the test.
        let at = unsafe { VirtualAlloc(std::ptr::null(), whole, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) }.cast::<u8>();
        // SAFETY: as above.
        unsafe { std::ptr::write_bytes(at, 0x5a, whole) };
        let texture = crate::resource::texture_at(at as u64, &desc).unwrap();
        crate::resource::want_level(texture, 0);
        let copy = crate::resource::host_copy(texture).unwrap();
        if !crate::pool::fresh(&copy.texture) {
            eprintln!("texture::ahead: drain_waits_until_then_callbacks_have_run early-returns: the host copy is not fresh");
            return;
        }
        let Some(Taken::New(job)) = claim(texture, 0, u64::MAX) else { panic!("not taken") };
        let ran = Arc::new(AtomicBool::new(false));
        let flag = ran.clone();
        job.then(move || flag.store(true, std::sync::atomic::Ordering::Release));
        send(&job);
        assert!(drain() >= 1);
        assert!(ran.load(std::sync::atomic::Ordering::Acquire), "job.then callback must run before drain() returns");
        assert_eq!(drain(), 0);
    }

    /// [`finish`]'s failure path: a batch whose copies did not run settles
    /// every job FAILED (so nothing waits for it and [`there`] does not
    /// claim the texture), marks the staging buffer neither uploaded nor
    /// clean, and runs none of the jobs' `then` callbacks — the slots they
    /// would flip show a texture that was never written. This is the call
    /// site the pure tests cannot reach: `finish(vec![job], false)` is
    /// device glue ([`claim`] makes a host copy), and passing `true` to
    /// [`Then::settle`] there used to keep every test green.
    ///
    /// Needs a D3D12 adapter, so it is ignored on a bare runner; run with
    /// `--ignored` it fails loudly instead of returning early.
    #[test]
    #[ignore = "needs a D3D12 adapter (claim makes a host copy); run on the Proton Experimental + vkd3d-proton rig"]
    fn a_failed_batch_settles_its_jobs_and_drops_their_callbacks() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        let _host = crate::host::host().expect("a D3D12 adapter is required: run on the Proton/vkd3d rig");
        let desc = [3u32, 0, 0, 0, 128, 0, 128, 0x8_0001, 98, 1, 0, 0x105, 0, 0];
        let whole = crate::resource::placed_bytes(&desc).unwrap() as usize;
        // SAFETY: memory of our own that stays for the test.
        let at = unsafe { VirtualAlloc(std::ptr::null(), whole, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) }.cast::<u8>();
        // SAFETY: as above.
        unsafe { std::ptr::write_bytes(at, 0x3c, whole) };
        let texture = crate::resource::texture_at(at as u64, &desc).unwrap();
        crate::resource::want_level(texture, 0);
        let Some(Taken::New(job)) = claim(texture, 0, u64::MAX) else { panic!("not taken") };
        let ran = Arc::new(AtomicBool::new(false));
        let flag = ran.clone();
        job.then(move || flag.store(true, Relaxed));
        assert!(job.staging.dirty.load(Relaxed), "a new staging buffer is dirty until a copy that ran marks it clean");
        // The worker's `copy` failed: its batch's copies did not run.
        finish(vec![job.clone()], false);
        assert_eq!(job.copy.ahead.load(Relaxed), FAILED, "a batch whose copies did not run settles FAILED");
        assert!(!there(texture), "`there` must not claim a texture no copy wrote: the next list uploads it");
        assert!(
            !ran.load(Relaxed),
            "a failed batch ran a `then` callback: its slot would show a texture that was never written"
        );
        assert!(!job.staging.uploaded.load(Relaxed), "a copy that did not run must not mark the staging uploaded");
        assert!(job.staging.dirty.load(Relaxed), "the staging stays dirty: the next list uploads it");
        assert!(
            !ON_THEIR_WAY.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|(serial, _)| *serial == job.copy.serial),
            "the settled job has left the way list, so no list waits for it"
        );
        // A callback queued after the failed batch is dropped too.
        let late = Arc::new(AtomicBool::new(false));
        let flag = late.clone();
        job.then(move || flag.store(true, Relaxed));
        assert!(!late.load(Relaxed), "a callback queued after a failed batch ran");
    }

    /// A list that keeps the staging buffer after `listed` times out refreshes
    /// it before the upload's completion is posted; that completion must not
    /// mark the newer contents clean, or no later list uploads them and the
    /// texture stays as the copy left it. (From darner `ahead.rs`
    /// `late_completion_keeps_a_newer_list_refresh`.)
    #[test]
    #[ignore = "wants LVINUX_PRELUDE_UPLOADS=1 and a process of its own"]
    fn late_completion_keeps_a_newer_list_refresh() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        use crate::texture::upload_from;

        assert!(crate::texture::prelude_uploads());
        let host = crate::host::host().expect("a D3D12 device is required");
        let _watch = crate::watch::one_view_test();
        let desc = [3u32, 0, 0, 0, 256, 0, 256, 0x9_0001, 98, 1, 0, 0x105, 0, 0];
        let size = crate::resource::placed_bytes(&desc).unwrap() as usize;
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        // SAFETY: this test owns the allocation through the end of the readback.
        let ptr = unsafe {
            VirtualAlloc(std::ptr::null(), size, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        }.cast::<u8>();
        assert!(!ptr.is_null());
        // SAFETY: VirtualAlloc committed at least `size` bytes.
        let tiled = unsafe { std::slice::from_raw_parts_mut(ptr, size) };
        tiled.fill(0x1b);
        let resource = crate::resource::texture_at(ptr as u64, &desc).unwrap();
        crate::resource::want_level(resource, 0);

        let Some(Taken::New(job)) = claim(resource, 0, u64::MAX) else { panic!("not taken") };
        let worker = Worker::new(&host.device, workers().unwrap().clone()).unwrap();
        worker.copy(std::slice::from_ref(&job), 1).unwrap();

        let submit = |elapsed: &mut std::time::Duration| {
            let list = host.new_list().unwrap();
            let before = std::time::Instant::now();
            upload_from(&list, resource, 0);
            *elapsed = before.elapsed();
            list.close();
            host.execute(&[&list]);
        };

        // Keep the worker's completion pending after the real fence has
        // signaled. The first draw list takes over the staging buffer after
        // `listed` times out.
        let mut waited = std::time::Duration::ZERO;
        submit(&mut waited);
        assert!(waited >= std::time::Duration::from_secs(1), "{waited:?}");
        assert!(!job.staging.once.load(Relaxed));
        assert!(!job.staging.dirty.load(Relaxed));

        const ROW_PITCH: u32 = 1024;
        const LEVEL_BYTES: usize = ROW_PITCH as usize * 64;
        let updated = vec![0xb7; LEVEL_BYTES];
        // SAFETY: the layout tiles `LEVEL_BYTES` of rows into the allocation's
        // first mip, which every level of the copy covers.
        job.staging.layout.tile(tiled, 0, 0, &updated, ROW_PITCH as usize, LEVEL_BYTES).unwrap();
        job.staging.refresh();
        assert!(job.staging.dirty.load(Relaxed), "the newer contents must be marked dirty");
        let copy = job.copy.clone();
        let staging = job.staging.clone();
        finish(vec![job], true);
        assert!(staging.dirty.load(Relaxed), "a completion after the refresh must not clean it");
        submit(&mut waited);

        let back = host.read_back_buffer(LEVEL_BYTES as u64).unwrap();
        let list = host.new_list().unwrap();
        crate::list::ensure_state(&list, resource, D3D12_RESOURCE_STATE_COPY_SOURCE.0 as u32);
        let to = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: the read-back buffer lives until the copy completes.
            pResource: unsafe { std::mem::transmute_copy(&back) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(98),
                        Width: 256,
                        Height: 256,
                        Depth: 1,
                        RowPitch: ROW_PITCH,
                    },
                },
            },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: the host texture lives until the copy completes.
            pResource: unsafe { std::mem::transmute_copy(&copy.texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        // SAFETY: these are valid locations for one BC7 mip.
        unsafe { list.list.CopyTextureRegion(&to, 0, 0, 0, &from, None) };
        list.close();
        host.execute(&[&list]);
        let mut data = std::ptr::null_mut();
        // SAFETY: the completed command filled the whole read-back buffer.
        let (first, matched) = unsafe {
            back.Map(0, None, Some(&mut data)).unwrap();
            let bytes = std::slice::from_raw_parts(data.cast::<u8>(), LEVEL_BYTES);
            let result = (bytes[0], bytes == updated);
            back.Unmap(0, None);
            result
        };
        drop(list);
        let _ = crate::resource::resource_release(resource);
        crate::watch::title_memory_freed(ptr as usize, size);
        // SAFETY: all commands are complete and neither source reference is used again.
        unsafe { VirtualFree(ptr.cast(), 0, MEM_RELEASE) };
        assert!(matched, "first BC7 byte was {first:#04x}, expected 0xb7");
    }
}
