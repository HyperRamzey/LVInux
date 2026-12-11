//! Stage 1 of the title's graphics heap feed: the model, the check, the
//! counters. No transport, no card buffer, nothing fed.
//!
//! The feed proper (stages 2-4 of `target/heap-feed-plan.md`) makes the
//! title's graphics heap one buffer in the card's memory, fed from title
//! memory at the moments the title states a range of it written. Before a
//! byte is fed, the announcements must be shown complete and in time; that
//! is what this module does, and all it does. It keeps a model in the PC's
//! memory of every byte an announcement carried (the first fill's
//! included), and compares title memory with it at two moments
//! (larp-amd `52b2746`, `crates/larp-gpu/src/heapfeed.rs:633-707`,
//! `:940-986`, `:1276-1469`, ported here without the transport):
//!
//! - at each frame-heap flip ([`flipped`]), over the whole heap but the
//!   transient pool, whose pages of still-recording contexts may rightly
//!   differ. A difference here is a CPU write to the heap that no
//!   announcement carried.
//! - at each list's submission ([`Reads`]), over the ranges of the heap the
//!   list's binds asked for (`Shadow::refresh`'), the transient pool's
//!   included. A difference here is bytes a list is sent to read that had
//!   not gone up as they are: announced after the list, or written after
//!   their announcement.
//!
//! Both are diagnostics-build work behind `LVINUX_HEAP_CHECK=1`, off by
//! default: with the switch off the announcer is not even installed
//! (`apps/lvinux/src/run.rs`) and nothing here runs. The heap's title
//! range is the registered title buffer that covers the parts the hooks
//! name (frame heaps 1 to 5, the gpupool region, the transient pool):
//! `shadow::covering`.
//!
//! The model is deliberately blind to the card: nothing comes back from
//! the card here, and stage 4's invariant that card-only ranges (frame
//! heap 4) are never a copy's destination is a transport property, checked
//! there.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

/// What the title's announcement was (for the counts and the check's
/// lines).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// A cache write-back of cached heap memory.
    WriteBack,
    /// The frame heaps' flip: what was allocated after the write-back job.
    Flip,
    /// A transient page released.
    TransientRelease,
    /// A kept transient page at a kick, up to its cursor.
    TransientKick,
    /// A transient page its context retired and still holds, at the enqueue
    /// of lists that read it.
    TransientRetired,
    /// The material constants pool.
    Material,
    /// The record pool.
    RecordPool,
    /// The instance lists a view's finish job fills (frame heap 5).
    InstanceLists,
    /// A write of the layer's own into title memory.
    Layer,
}

/// Every [`Event`], in the order of the counters.
pub const ALL: [Event; 9] = [
    Event::WriteBack,
    Event::Flip,
    Event::TransientRelease,
    Event::TransientKick,
    Event::TransientRetired,
    Event::Material,
    Event::RecordPool,
    Event::InstanceLists,
    Event::Layer,
];

/// How many [`Event`]s there are.
const EVENTS: usize = ALL.len();

impl Event {
    /// The announcement in words, for the check's lines.
    fn words(self) -> &'static str {
        match self {
            Event::WriteBack => "a cache write-back",
            Event::Flip => "the frame heaps' flip",
            Event::TransientRelease => "a transient release",
            Event::TransientKick => "a transient kick",
            Event::TransientRetired => "a retired transient page at an enqueue",
            Event::Material => "the material constants",
            Event::RecordPool => "the record pool",
            Event::InstanceLists => "a view's instance lists",
            Event::Layer => "a write of ours",
        }
    }
}

/// Whether the title-side hooks are all in ([`hooked`]).
static HOOKED: AtomicBool = AtomicBool::new(false);

/// `LVINUX_HEAP_CHECK=1`: the check is asked for. Diagnostics builds only
/// (the module is compiled there and in tests).
pub fn check_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LVINUX_HEAP_CHECK").is_some_and(|v| v == "1"))
}

/// `LVINUX_HEAP_FEED=1`: the transport is asked for (stage 2,
/// `crate::host::heapfeed`). Diagnostics builds only, like the check; off
/// unless asked for.
#[cfg(all(windows, feature = "diagnostics"))]
pub fn feed_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::asked_for!("LVINUX_HEAP_FEED"))
}

/// The feed has no transport outside a diagnostics build on Windows.
#[cfg(not(all(windows, feature = "diagnostics")))]
pub fn feed_on() -> bool {
    false
}

/// The title-side hooks are all in: announcements will come. Without this
/// nothing here runs; with both switches off they are not installed at all.
pub fn hooked() {
    HOOKED.store(true, Ordering::Relaxed);
}

/// Whether the heap's announcements are live: the hooks are in and either
/// the check or the feed asked for. An announcement then both notes its
/// bytes into the model (the check) and takes them for the card (the feed).
pub fn on() -> bool {
    HOOKED.load(Ordering::Relaxed) && (check_on() || feed_on())
}

/// A named part of the heap's title memory, `[from, to)`, for the check's
/// report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    pub name: &'static str,
    pub from: usize,
    pub to: usize,
}

/// The heap's title range `[start, end)` once the model is made (0, 0
/// before): asked with no lock, set once under the feed's lock.
static RANGE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The transient pool's title range `[from, to)`, set at each flip.
static TRANSIENT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Since the last frame line: per [`Event`], announcements and their bytes;
/// then ranges dropped before the model was made and their bytes; bytes
/// that could not be read into the model; and times the model was made.
const DROPPED: usize = 2 * EVENTS;
const DROPPED_BYTES: usize = 2 * EVENTS + 1;
const UNREAD: usize = 2 * EVENTS + 2;
const BASELINES: usize = 2 * EVENTS + 3;
static COUNTS: [AtomicU64; 2 * EVENTS + 4] = [const { AtomicU64::new(0) }; 2 * EVENTS + 4];

fn count(at: usize, n: u64) {
    COUNTS[at].fetch_add(n, Ordering::Relaxed);
}

/// Since the last frame line: flips checked, bytes that differed, the 4 KiB
/// pages they lay in, and bytes that could not be read at a check.
static CHECKED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Since the last frame line: ranges of lists' reads compared and their
/// bytes, ranges that differed and their differing bytes, and asks left out
/// for their width.
static READS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
const READ_WIDE: usize = 4;

/// The bytes of the widest read compared: a view of a pool, a frame heap
/// or the heap itself that a stage reads a part of by an index has most of
/// it other lists' memory, some still being written.
const WIDEST: u64 = 1 << 20;

/// The chunk title memory is read in, by the model and by a check.
const CHUNK: usize = 1 << 20;

/// Reads title memory `[at, at + dst.len())` into `dst`; false where it is
/// not readable (the model keeps zeros there, and the check says how many
/// bytes it could not read).
#[cfg(windows)]
fn read_title(at: usize, dst: &mut [u8]) -> bool {
    crate::host::read_into(at as *const u8, dst)
}

/// Tests read a model's title memory through a closure (`Model::compare`);
/// without `lvinux-gpu`'s Windows host there is nothing else to read.
#[cfg(not(windows))]
fn read_title(_at: usize, _dst: &mut [u8]) -> bool {
    false
}

/// The registered title buffer that covers `[from, to)`, as (start,
/// length): the graphics heap's one title buffer over the parts the
/// announcer names.
#[cfg(windows)]
fn covering(from: u64, to: u64) -> Option<(u64, u64)> {
    crate::shadow::covering(from, to)
}

#[cfg(not(windows))]
fn covering(_from: u64, _to: u64) -> Option<(u64, u64)> {
    None
}

/// The heap's bytes as the announcements carried them, from the heap's
/// start, and the named parts and transient pool the checks report by.
#[derive(Clone)]
struct Model {
    start: usize,
    end: usize,
    bytes: Vec<u8>,
    regions: Vec<Region>,
    transient: (usize, usize),
}

/// What a check found: the differing bytes, the 4 KiB pages they lie in,
/// the first sixteen (address, the byte the model holds, the byte title
/// memory holds), the differing bytes by named part (the last count is of
/// those in none), and bytes that could not be read.
#[derive(Default)]
struct Diff {
    bytes: u64,
    pages: u64,
    first: Vec<(usize, u8, u8)>,
    by_region: Vec<u64>,
    elsewhere: u64,
    unread: u64,
}

impl Diff {
    fn differing(&self) -> bool {
        self.bytes > 0 || self.unread > 0
    }

    /// The differing bytes by part, for a line.
    fn parts(&self, regions: &[Region]) -> String {
        let mut parts: Vec<String> = self
            .by_region
            .iter()
            .enumerate()
            .filter(|(_, n)| **n > 0)
            .map(|(i, n)| format!("{} {n}", regions[i].name))
            .collect();
        if self.elsewhere > 0 {
            parts.push(format!("elsewhere in the heap {}", self.elsewhere));
        }
        parts.join(", ")
    }

    /// The first differing bytes, for a line.
    fn first_words(&self) -> String {
        self.first
            .iter()
            .map(|(a, went, is)| format!("{a:#x} {went:02x}>{is:02x}"))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

impl Model {
    /// The model of title memory `[start, end)` as it stands now (the first
    /// fill's model): every byte read from title memory. Where a page
    /// cannot be read, zeros stay and the count is returned.
    fn seed(start: usize, end: usize, read: &mut impl FnMut(usize, &mut [u8]) -> bool) -> (Model, u64) {
        let mut model = Model {
            start,
            end,
            bytes: vec![0; end - start],
            regions: Vec::new(),
            transient: (0, 0),
        };
        let mut unread = 0;
        let mut at = start;
        while at < end {
            let n = (end - at).min(CHUNK);
            let dst = &mut model.bytes[at - start..at - start + n];
            if !read(at, dst) {
                dst.fill(0);
                unread += n as u64;
            }
            at += n;
        }
        (model, unread)
    }

    /// `[from, to)`, cut to the model's range and minus `skip`.
    fn pieces(&self, from: usize, to: usize, skip: &[(usize, usize)]) -> Vec<(usize, usize)> {
        outside(from.max(self.start), to.min(self.end), skip)
    }

    /// An announcement: title memory `[address, address + len)` as it stands
    /// now is what the heap holds there. Returns the bytes that could not
    /// be read (zeros kept).
    fn note(&mut self, address: usize, len: usize, read: &mut impl FnMut(usize, &mut [u8]) -> bool) -> u64 {
        let to = address.saturating_add(len).min(self.end);
        let mut at = address.max(self.start);
        let mut unread = 0;
        while at < to {
            let n = (to - at).min(CHUNK);
            let dst = &mut self.bytes[at - self.start..at - self.start + n];
            if !read(at, dst) {
                dst.fill(0);
                unread += n as u64;
            }
            at += n;
        }
        unread
    }

    /// Title memory over `ranges`, minus `skip`, against the model.
    fn compare(
        &self,
        ranges: &[(usize, usize)],
        skip: &[(usize, usize)],
        read: &mut impl FnMut(usize, &mut [u8]) -> bool,
    ) -> Diff {
        let mut diff = Diff {
            by_region: vec![0; self.regions.len()],
            ..Diff::default()
        };
        let mut now = vec![0u8; CHUNK];
        let mut last_page = usize::MAX;
        for &(from, to) in ranges {
            for (a, b) in self.pieces(from, to, skip) {
                let mut at = a;
                while at < b {
                    let n = (b - at).min(CHUNK);
                    let buf = &mut now[..n];
                    if !read(at, buf) {
                        diff.unread += n as u64;
                        at += n;
                        continue;
                    }
                    let was = &self.bytes[at - self.start..at - self.start + n];
                    for i in 0..n {
                        let (is, went) = (buf[i], was[i]);
                        if is == went {
                            continue;
                        }
                        let address = at + i;
                        diff.bytes += 1;
                        if address >> 12 != last_page {
                            last_page = address >> 12;
                            diff.pages += 1;
                        }
                        match self.regions.iter().position(|r| (r.from..r.to).contains(&address)) {
                            Some(part) => diff.by_region[part] += 1,
                            None => diff.elsewhere += 1,
                        }
                        if diff.first.len() < 16 {
                            diff.first.push((address, went, is));
                        }
                    }
                    at += n;
                }
            }
        }
        diff
    }
}

/// `[from, to)` without the ranges in `skip` (sorted and apart), in order.
fn outside(from: usize, to: usize, skip: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut at = from;
    for &(a, b) in skip.iter().filter(|&&(a, b)| a < to && b > from) {
        if a > at {
            out.push((at, a.min(to)));
        }
        at = at.max(b);
    }
    if at < to {
        out.push((at, to));
    }
    out
}

/// What the feed holds, under one lock: the model. An announcement takes
/// its bytes under the lock, so the model is a single order of takes,
/// whatever threads announce.
struct Feed {
    model: Option<Model>,
}

static FEED: Mutex<Feed> = Mutex::new(Feed { model: None });

fn feed() -> std::sync::MutexGuard<'static, Feed> {
    FEED.lock().unwrap_or_else(|e| e.into_inner())
}

/// The heap's named parts and its transient pool, as the hooks read them at
/// a flip. The first call makes the model: the registered title buffer
/// covering the parts is the heap's range, and its whole range is taken from
/// title memory (the first fill's model). Later calls update the parts and
/// the pool the checks report and skip by. False while the covering buffer
/// is not known (said once); the next flip asks again.
pub fn flip_state(regions: &[Region], transient: (usize, usize)) -> bool {
    if !on() {
        return false;
    }
    let check = check_on();
    {
        let mut feed = feed();
        if check && let Some(model) = &mut feed.model {
            model.regions.clear();
            model.regions.extend_from_slice(regions);
            model.transient = transient;
            TRANSIENT[0].store(transient.0 as u64, Ordering::Relaxed);
            TRANSIENT[1].store(transient.1 as u64, Ordering::Relaxed);
            return true;
        }
    }
    let from = regions
        .iter()
        .map(|r| r.from)
        .chain([transient.0])
        .filter(|&a| a != 0)
        .min();
    let to = regions
        .iter()
        .map(|r| r.to)
        .chain([transient.1])
        .max();
    let (Some(from), Some(to)) = (from, to) else { return false };
    let Some((start, len)) = covering(from as u64, to as u64) else {
        static SAID: std::sync::Once = std::sync::Once::new();
        let what = if check { "the heap's check" } else { "the heap's feed" };
        SAID.call_once(|| {
            tracing::warn!(
                "{what}: no registered title buffer covers the graphics heap's parts \
                 {from:#x}..{to:#x}; it waits for it (said once)"
            )
        });
        return false;
    };
    // The heap's one range is known: the transport fills it once
    // (`crate::host::heapfeed`, `LVINUX_HEAP_FEED=1`), and the model is
    // seeded from the same bytes when the check is asked for.
    #[cfg(all(windows, feature = "diagnostics"))]
    if feed_on() {
        crate::host::heapfeed::fill(start, len);
    }
    let (start, end) = (start as usize, (start + len) as usize);
    RANGE[0].store(start as u64, Ordering::Release);
    RANGE[1].store(end as u64, Ordering::Release);
    TRANSIENT[0].store(transient.0 as u64, Ordering::Relaxed);
    TRANSIENT[1].store(transient.1 as u64, Ordering::Relaxed);
    if !check {
        return true;
    }
    let (mut model, unread) = Model::seed(start, end, &mut read_title);
    model.regions.extend_from_slice(regions);
    model.transient = transient;
    // (The model's lock is not held across the seed or the fill: what
    // announces takes the transport's lock before this one.)
    feed().model = Some(model);
    count(BASELINES, 1);
    count(UNREAD, unread);
    tracing::info!(
        "the heap's check (LVINUX_HEAP_CHECK=1): the model of the graphics heap {start:#x}+{len:#x} taken from \
         title memory; {unread} bytes could not be read; title memory is compared with it at each flip over the heap \
         but the transient pool, and at each list's submission over the ranges its binds read"
    );
    true
}

/// These bytes of title memory, `[address, address + len)`, are final now
/// (`event`: what the title's announcement was): the model takes them as
/// they stand. Called from any title thread. Before the model is made they
/// are dropped and counted: its first fill carries them.
pub fn written(address: usize, len: usize, event: Event) {
    if len == 0 || !on() {
        return;
    }
    let i = ALL.iter().position(|&e| e == event).expect("an event of ALL");
    count(2 * i, 1);
    count(2 * i + 1, len as u64);
    // The transport takes the bytes first, at the announcement (stage 2):
    // what a shader may read is what went up, and the model then notes the
    // same bytes as they stand here.
    #[cfg(all(windows, feature = "diagnostics"))]
    if feed_on() {
        crate::host::heapfeed::announce(address, len);
    }
    if !check_on() {
        return;
    }
    let mut feed = feed();
    match &mut feed.model {
        Some(model) => {
            let unread = model.note(address, len, &mut read_title);
            if unread > 0 {
                count(UNREAD, unread);
            }
        }
        None => {
            count(DROPPED, 1);
            count(DROPPED_BYTES, len as u64);
        }
    }
}

/// A layer write of ours into title memory `[at, at + len)` (a value a
/// title list writes when it has run, what a card wrote put back): an
/// announcement as any other, since title memory is the truth of every byte
/// the CPU writes there.
pub fn layer_wrote(at: usize, len: usize) {
    let end = RANGE[1].load(Ordering::Acquire) as usize;
    if end != 0 && at < end && at.saturating_add(len) > RANGE[0].load(Ordering::Acquire) as usize {
        written(at, len, Event::Layer);
    }
}

/// The flip's comparison: the whole heap, less the transient pool when the
/// title has one. A pool that is absent or empty (a pair with no bytes
/// between its ends) is no range to skip, and the whole heap is compared:
/// the module doc's whole-heap check holds at every flip, with or without a
/// transient pool.
fn at_flip(model: &Model, read: &mut impl FnMut(usize, &mut [u8]) -> bool) -> Diff {
    if model.transient.0 < model.transient.1 {
        model.compare(&[(model.start, model.end)], &[model.transient], read)
    } else {
        model.compare(&[(model.start, model.end)], &[], read)
    }
}

/// The title's frame heaps flipped, after the flip's own announcements:
/// title memory is compared with the model over the heap but the transient
/// pool, under the feed's lock. One line when something differs: the bytes,
/// the 4 KiB pages they lie in, by named part, and the first sixteen
/// differing bytes (address, the byte that went up, the byte there now).
pub fn flipped() {
    if !on() {
        return;
    }
    let feed = feed();
    let Some(model) = &feed.model else { return };
    let diff = at_flip(model, &mut read_title);
    let (parts, first) = (diff.parts(&model.regions), diff.first_words());
    drop(feed);
    for (c, v) in CHECKED.iter().zip([1, diff.bytes, diff.pages, diff.unread]) {
        c.fetch_add(v, Ordering::Relaxed);
    }
    if diff.differing() {
        tracing::warn!(
            "the heap's check at the flip: {} bytes of title memory differ from what went up, in {} pages of 4 KiB; by \
             part: {}; the first (address, the byte that went up > the byte there now) {}; {} bytes could not be read",
            diff.bytes,
            diff.pages,
            parts,
            first,
            diff.unread
        );
    }
}

/// The ranges of the heap a list's binds asked for (each ask of a title
/// buffer's copy that lies in the heap, once), compared with the model at
/// the list's submission. Stage 1 has no transport, so an ask is recorded
/// when the list's view of the heap is refreshed (`Shadow::refresh`) and
/// checked before its submission's preparation. Left out: asks of no size,
/// asks outside the heap, and asks of more than [`WIDEST`] bytes, each
/// counted.
#[derive(Default)]
pub struct Reads {
    ranges: Vec<(u64, u64)>,
    seen: std::collections::HashSet<(u64, u64)>,
}

impl Reads {
    /// A bind asks for `len` bytes at title address `address` of the heap.
    /// `live`: the check is on (the caller's [`on`], read once).
    pub fn note(&mut self, live: bool, address: u64, len: u64) {
        if !live {
            return;
        }
        let end = RANGE[1].load(Ordering::Acquire);
        let start = RANGE[0].load(Ordering::Acquire);
        if end == 0 || len == 0 {
            return;
        }
        let (from, to) = (address.max(start), address.saturating_add(len).min(end));
        if from >= to {
            return;
        }
        if to - from > WIDEST {
            READS[READ_WIDE].fetch_add(1, Ordering::Relaxed);
            return;
        }
        if self.seen.insert((from, to - from)) {
            self.ranges.push((from, to - from));
        }
    }

    /// At the list's submission, before its preparation: each range's bytes
    /// in title memory against the model, the transient pool's included.
    pub fn check(&mut self, live: bool) {
        if !live {
            self.ranges.clear();
            self.seen.clear();
            return;
        }
        if self.ranges.is_empty() {
            return;
        }
        let feed = feed();
        if let Some(model) = &feed.model {
            let ranges: Vec<(usize, usize)> = self
                .ranges
                .iter()
                .map(|&(a, n)| (a as usize, (a + n) as usize))
                .collect();
            let diff = model.compare(&ranges, &[], &mut read_title);
            let (parts, first) = (diff.parts(&model.regions), diff.first_words());
            let bytes: u64 = self.ranges.iter().map(|&(_, n)| n).sum();
            drop(feed);
            READS[0].fetch_add(self.ranges.len() as u64, Ordering::Relaxed);
            READS[1].fetch_add(bytes, Ordering::Relaxed);
            READS[2].fetch_add(u64::from(diff.bytes > 0), Ordering::Relaxed);
            READS[3].fetch_add(diff.bytes, Ordering::Relaxed);
            if diff.differing() {
                tracing::warn!(
                    "the heap's check at a submission: {} of {} ranges read ({} bytes) differ from what went up, {} \
                     bytes in all, by part: {}; the first (address, the byte that went up > the byte there now) {}; {} \
                     bytes could not be read",
                    u64::from(diff.bytes > 0),
                    self.ranges.len(),
                    bytes,
                    diff.bytes,
                    parts,
                    first,
                    diff.unread
                );
            }
        }
        self.ranges.clear();
        self.seen.clear();
    }

    /// At the list's reset.
    pub fn reuse(&mut self) {
        self.ranges.clear();
        self.seen.clear();
    }

    /// For tests and the frame line: the ranges recorded.
    pub fn len(&self) -> usize {
        self.ranges.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }
}

/// The frame line: since the last, per frame, the announcements and their
/// bytes by kind, what the flip checks found, and the lists' read checks.
/// Nothing when the check is off or nothing happened.
pub fn line(frames: f64) {
    if !on() || !check_on() || frames <= 0.0 {
        return;
    }
    let counts: Vec<u64> = COUNTS.iter().map(|c| c.swap(0, Ordering::Relaxed)).collect();
    let checked: [u64; 4] = std::array::from_fn(|i| CHECKED[i].swap(0, Ordering::Relaxed));
    let reads: [u64; 5] = std::array::from_fn(|i| READS[i].swap(0, Ordering::Relaxed));
    if counts.iter().all(|&n| n == 0) && checked.iter().all(|&n| n == 0) && reads.iter().all(|&n| n == 0) {
        return;
    }
    let heard: Vec<String> = ALL
        .iter()
        .enumerate()
        .filter(|(i, _)| counts[2 * i] > 0)
        .map(|(i, e)| format!("{}: {:.1} ({:.1} KB)", e.words(), counts[2 * i] as f64 / frames, counts[2 * i + 1] as f64 / 1024.0 / frames))
        .collect();
    tracing::info!(
        "the heap's check (LVINUX_HEAP_CHECK=1), per frame: {} announcements ({:.1} KB){}; {:.1} flips checked, {:.0} \
         bytes differed in {:.0} pages; lists: {:.1} read ranges ({:.1} KB), {:.1} of them differed ({:.0} bytes), {:.1} \
         asks too wide; dropped before the model: {} ({:.1} KB); {:.0} bytes unread",
        counts[..2 * EVENTS].iter().step_by(2).sum::<u64>() as f64 / frames,
        counts[1..2 * EVENTS].iter().step_by(2).sum::<u64>() as f64 / 1024.0 / frames,
        if heard.is_empty() { String::new() } else { format!(" [{}]", heard.join(", ")) },
        checked[0] as f64 / frames,
        checked[1] as f64 / frames,
        checked[2] as f64 / frames,
        reads[0] as f64 / frames,
        reads[1] as f64 / 1024.0 / frames,
        reads[2] as f64 / frames,
        reads[3] as f64 / frames,
        reads[READ_WIDE] as f64 / frames,
        counts[DROPPED] as f64 / frames,
        counts[DROPPED_BYTES] as f64 / 1024.0 / frames,
        counts[UNREAD] as f64 / frames,
    );
}

/// A staging room of the feed's transport (`crate::host::heapfeed`): its
/// size, the bytes taken of it, and the fence value behind the run that
/// last used it (0: free to reuse; [`RESERVED`]: a prepared run not sent
/// yet). The transport keeps one beside every upload buffer it makes; the
/// arithmetic of which room a copy goes in is here, away from the card, so
/// it runs natively in this module's tests.
#[cfg(any(test, all(windows, feature = "diagnostics")))]
pub(crate) struct Room {
    pub size: u64,
    pub used: u64,
    pub after: u64,
}

/// [`Room::after`] between a run's preparation and its send: taken, not
/// yet ordered on a queue, so not free however far the fence has come.
#[cfg(any(test, all(windows, feature = "diagnostics")))]
pub(crate) const RESERVED: u64 = u64::MAX;

/// Where a copy of `len` bytes goes: a room's index and the offset in it,
/// or the size of a room to make (the caller makes it with no lock held and
/// asks again).
#[cfg(any(test, all(windows, feature = "diagnostics")))]
pub(crate) enum Place {
    At(usize, u64),
    Want(u64),
}

/// The biggest room a copy takes: a larger announcement gets a room of its
/// own, and the fill goes up in pieces of this size ([`pieces`]).
#[cfg(any(test, all(windows, feature = "diagnostics")))]
pub(crate) const ROOM: u64 = 8 << 20;

/// Where the next copy of `len` bytes goes among `rooms`, at `done` of the
/// fence behind them: a room whose run has completed is free again from its
/// start; a room a prepared run holds ([`RESERVED`]) is not; else a room to
/// make is asked for, `room` bytes, or the copy's own if it is larger.
#[cfg(any(test, all(windows, feature = "diagnostics")))]
pub(crate) fn room_for(rooms: &mut [Room], len: u64, done: u64, room: u64) -> Place {
    for held in rooms.iter_mut() {
        if held.after != 0 && held.after != RESERVED && held.after <= done {
            held.used = 0;
            held.after = 0;
        }
    }
    for (i, held) in rooms.iter_mut().enumerate() {
        if held.after == 0 && held.size - held.used >= len {
            let at = held.used;
            held.used += len;
            return Place::At(i, at);
        }
    }
    Place::Want(if len > room { len } else { room })
}

/// The room bytes a refused copy had taken go back: [`room_for`] advanced
/// `used` before the copy was tried, and a refused copy queues no run whose
/// completion would reset the room ([`room_for`] frees only a room whose run
/// has completed). Called under the feed's lock, before another copy can
/// take the room.
#[cfg(any(test, all(windows, feature = "diagnostics")))]
pub(crate) fn refused(rooms: &mut [Room], room: usize, offset: u64) {
    let Some(held) = rooms.get_mut(room) else { return };
    // A room a prepared run holds ([`RESERVED`]) is not to be touched: its
    // bytes are reset when that run's fence is reached.
    if held.after == 0 {
        held.used = offset;
    }
}

/// The title range `[address, address + len)` cut to the fed buffer that
/// starts at `start` and is `span` bytes long: the offset in the buffer and
/// the bytes, or None if nothing of it lies in the buffer. A range that
/// begins or ends outside it keeps only the part inside: the rest is not
/// the heap.
#[cfg(any(test, all(windows, feature = "diagnostics")))]
pub(crate) fn clip(address: usize, len: usize, start: u64, span: u64) -> Option<(u64, u64)> {
    let from = (address as u64).max(start);
    let to = (address as u64).saturating_add(len as u64).min(start + span);
    (from < to).then(|| (from - start, to - from))
}

/// The fill's pieces over a heap of `len` bytes, `piece` bytes each: the
/// offset and the bytes of each, covering the whole range once, in order,
/// none empty.
#[cfg(any(test, all(windows, feature = "diagnostics")))]
pub(crate) fn pieces(len: u64, piece: u64) -> impl Iterator<Item = (u64, u64)> {
    (0..len).step_by(piece as usize).map(move |at| (at, (len - at).min(piece)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Title memory of our own making: `bytes` at `base`, which a check
    /// reads through the closure the model is given.
    struct Title {
        base: usize,
        bytes: Vec<u8>,
    }

    impl Title {
        fn new(base: usize, len: usize) -> Title {
            Title { base, bytes: vec![0; len] }
        }

        fn read(&mut self) -> impl FnMut(usize, &mut [u8]) -> bool + '_ {
            move |at, dst| {
                let from = at - self.base;
                if from + dst.len() > self.bytes.len() {
                    return false;
                }
                dst.copy_from_slice(&self.bytes[from..from + dst.len()]);
                true
            }
        }

        fn write(&mut self, at: usize, bytes: &[u8]) {
            let from = at - self.base;
            self.bytes[from..from + bytes.len()].copy_from_slice(bytes);
        }
    }

    const BASE: usize = 0x1_0000_0000;

    /// A write the model was not told of is reported, at its addresses;
    /// the same write announced first is not.
    #[test]
    fn a_write_behind_the_model_is_reported_and_announced_first_is_not() {
        let mut title = Title::new(BASE, 0x4000);
        let (model, unread) = Model::seed(BASE, BASE + 0x4000, &mut title.read());
        assert_eq!(unread, 0);
        let mut model = model;
        model.regions.push(Region { name: "a part", from: BASE + 0x1000, to: BASE + 0x2000 });
        model.transient = (BASE + 0x3000, BASE + 0x4000);
        let ranges = [(BASE, BASE + 0x4000)];
        let skip = [model.transient];

        // Nothing changed: nothing differs.
        let diff = model.compare(&ranges, &skip, &mut title.read());
        assert!(!diff.differing(), "{:?}", diff.first);
        assert_eq!(diff.bytes, 0);

        // A CPU write the model was not told of.
        title.write(BASE + 0x1010, &[0xAA, 0xBB, 0xCC]);
        let diff = model.compare(&ranges, &skip, &mut title.read());
        assert_eq!(diff.bytes, 3);
        assert_eq!(diff.pages, 1);
        assert_eq!(diff.by_region, [3]);
        assert_eq!(diff.first, vec![(BASE + 0x1010, 0, 0xAA), (BASE + 0x1011, 0, 0xBB), (BASE + 0x1012, 0, 0xCC)]);

        // Announced first: the model holds them, nothing differs.
        let unread = model.note(BASE + 0x1010, 3, &mut title.read());
        assert_eq!(unread, 0);
        let diff = model.compare(&ranges, &skip, &mut title.read());
        assert!(!diff.differing());
    }

    /// The transient pool is skipped at a flip and compared at a read.
    #[test]
    fn the_transient_pool_is_skipped_at_a_flip_and_read_at_a_submission() {
        let mut title = Title::new(BASE, 0x4000);
        let (mut model, _) = Model::seed(BASE, BASE + 0x4000, &mut title.read());
        model.transient = (BASE + 0x3000, BASE + 0x4000);
        title.write(BASE + 0x3008, &[7]);
        let diff = model.compare(&[(BASE, BASE + 0x4000)], &[model.transient], &mut title.read());
        assert!(!diff.differing());
        // The list that reads the page is told: its range is compared with
        // the transient pool included.
        let diff = model.compare(&[(BASE + 0x3000, BASE + 0x3010)], &[], &mut title.read());
        assert_eq!(diff.bytes, 1);
        model.note(BASE + 0x3000, 0x10, &mut title.read());
        let diff = model.compare(&[(BASE + 0x3000, BASE + 0x3010)], &[], &mut title.read());
        assert!(!diff.differing());
    }

    /// A flip with no transient pool compares the whole heap: a write no
    /// announcement carried is reported, not skipped. (A pair with no bytes
    /// is not a range to leave out; only a pool that is there is skipped.)
    #[test]
    fn a_flip_without_a_transient_pool_checks_the_whole_heap() {
        let mut title = Title::new(BASE, 0x4000);
        let (mut model, unread) = Model::seed(BASE, BASE + 0x4000, &mut title.read());
        assert_eq!(unread, 0);
        // The seed leaves the transient pool absent.
        assert_eq!(model.transient, (0, 0));
        title.write(BASE + 0x1234, &[0x5A]);
        let diff = at_flip(&model, &mut title.read());
        assert_eq!(diff.bytes, 1);
        assert_eq!(diff.first, vec![(BASE + 0x1234, 0, 0x5A)]);
        // Announced (taken into the model), so only the pool's write is left.
        let unread = model.note(BASE + 0x1234, 1, &mut title.read());
        assert_eq!(unread, 0);
        // A transient pool that is there is still left out of the flip.
        model.transient = (BASE + 0x3000, BASE + 0x4000);
        title.write(BASE + 0x3008, &[7]);
        let diff = at_flip(&model, &mut title.read());
        assert!(!diff.differing());
    }

    /// Every event kind carries a range no other does: a model told of all
    /// of them but one reports that one's bytes, and told of all, none.
    /// This is the unit-level form of dropping one event call from the
    /// announcer: each kind is load-bearing in the model.
    #[test]
    fn every_event_kind_is_load_bearing() {
        // One 0x100-byte range per kind, nothing else in the heap.
        assert_eq!(EVENTS, 9, "every event kind has its counters");
        let span = 0x100 * EVENTS;
        let mut title = Title::new(BASE, span);
        let (model, _) = Model::seed(BASE, BASE + span, &mut title.read());
        for (i, _) in ALL.iter().enumerate() {
            title.write(BASE + 0x100 * i + 8, &[i as u8 + 1]);
        }
        for (missed, event) in ALL.iter().enumerate() {
            let mut model = model.clone();
            for (i, _) in ALL.iter().enumerate() {
                if i != missed {
                    model.note(BASE + 0x100 * i, 0x100, &mut title.read());
                }
            }
            let diff = model.compare(&[(BASE, BASE + span)], &[], &mut title.read());
            assert_eq!(diff.bytes, 1, "dropping {} must be seen", event.words());
            assert_eq!(diff.first[0].0, BASE + 0x100 * missed + 8);
            // Told of the missed kind too: nothing differs.
            model.note(BASE + 0x100 * missed, 0x100, &mut title.read());
            let diff = model.compare(&[(BASE, BASE + span)], &[], &mut title.read());
            assert!(!diff.differing(), "{} announced", event.words());
        }
    }

    /// With the switch off the verifier takes no reads and compares
    /// nothing.
    #[test]
    fn off_takes_no_reads() {
        let mut reads = Reads::default();
        reads.note(false, BASE as u64, 0x100);
        assert!(reads.is_empty());
        reads.check(false);
        assert!(reads.is_empty());
        // And the model path is gated too: no hooks are in for a test
        // binary, so `on` is false and `written` returns before the counters
        // or the lock.
        assert!(!on());
        let before: Vec<u64> = COUNTS.iter().map(|c| c.load(Ordering::Relaxed)).collect();
        written(BASE, 0x100, Event::Material);
        let after: Vec<u64> = COUNTS.iter().map(|c| c.load(Ordering::Relaxed)).collect();
        assert_eq!(before, after);
    }

    /// A read range that runs past the heap's end is compared only inside.
    #[test]
    fn a_read_past_the_heaps_end_is_compared_only_inside() {
        // Without a model's range (`RANGE` is not set in a unit test) every
        // ask is dropped, so this test drives the cutting through the model
        // instead: a range partly outside is compared only inside.
        let mut title = Title::new(BASE, 0x4000);
        let (model, _) = Model::seed(BASE, BASE + 0x4000, &mut title.read());
        title.write(BASE + 0x3FF0, &[1, 2, 3]);
        let diff = model.compare(&[(BASE + 0x3FF0, BASE + 0x5000)], &[], &mut title.read());
        assert_eq!(diff.bytes, 3);
    }

    /// Two announcements queued out of order leave the later bytes: the
    /// model is one order of takes.
    #[test]
    fn the_last_take_of_a_range_wins() {
        let mut title = Title::new(BASE, 0x1000);
        let (mut model, _) = Model::seed(BASE, BASE + 0x1000, &mut title.read());
        title.write(BASE + 0x10, &[1]);
        model.note(BASE + 0x10, 1, &mut title.read());
        title.write(BASE + 0x10, &[2]);
        model.note(BASE + 0x10, 1, &mut title.read());
        title.write(BASE + 0x10, &[2]);
        let diff = model.compare(&[(BASE + 0x10, BASE + 0x11)], &[], &mut title.read());
        assert!(!diff.differing());
    }

    /// A copy the transport queues is cut to the fed buffer: what lies
    /// outside the heap is not fed (a range that begins before it keeps only
    /// the part inside, and one wholly outside is dropped).
    #[test]
    fn the_transports_copies_are_cut_to_the_heaps_range() {
        let (start, span) = (0x1000u64, 0x2000u64);
        assert_eq!(clip(0x1800, 0x100, start, span), Some((0x800, 0x100)));
        // Beginning before the heap: the part before is not the heap.
        assert_eq!(clip(0xf00, 0x200, start, span), Some((0, 0x100)));
        // Ending past it: the part after is not fed.
        assert_eq!(clip(0x2f00, 0x200, start, span), Some((0x1f00, 0x100)));
        // Wholly outside, either side, and no bytes: nothing.
        assert_eq!(clip(0x4000, 0x100, start, span), None);
        assert_eq!(clip(0x100, 0x100, start, span), None);
        assert_eq!(clip(0x1800, 0, start, span), None);
    }

    /// A staging room is reused only once the run that last took it has
    /// completed: a prepared run holds it ([`RESERVED`]) until it is sent,
    /// and a sent run until its fence value is reached. Reusing it sooner
    /// overwrites bytes a queued copy has not read yet.
    #[test]
    fn a_staging_room_is_reused_only_after_its_run_completed() {
        let mut rooms = [Room {
            size: 0x1000,
            used: 0,
            after: 0,
        }];
        // A free room: the copy takes its start, the next one after it.
        assert!(matches!(room_for(&mut rooms, 0x100, 0, 0x1000), Place::At(0, 0)));
        assert!(matches!(room_for(&mut rooms, 0x100, 0, 0x1000), Place::At(0, 0x100)));
        assert_eq!(rooms[0].used, 0x200);
        // A prepared run holds it: not free however far the fence has come.
        rooms[0].after = RESERVED;
        assert!(matches!(room_for(&mut rooms, 0x100, u64::MAX - 1, 0x1000), Place::Want(_)));
        // Sent, its fence value not reached: still not free.
        rooms[0].after = 7;
        assert!(matches!(room_for(&mut rooms, 0x100, 6, 0x1000), Place::Want(_)));
        // Reached: free again, from its start.
        assert!(matches!(room_for(&mut rooms, 0x100, 7, 0x1000), Place::At(0, 0)));
        assert_eq!(rooms[0].used, 0x100);
        // A copy larger than a room asks for one of its own, its own size.
        assert!(matches!(room_for(&mut rooms, 0x2000, 0, 0x1000), Place::Want(size) if size == 0x2000));
    }

    /// A copy the transport refuses gives its room bytes back: `room_for`
    /// took them and no run comes to reset the room, so without `refused`
    /// they stay used for the rest of the session (and a room the copy alone
    /// fills is never taken again).
    ///
    /// Sabotage: make `refused` leave `used` alone and the next copy takes
    /// the bytes after the refused copy's (`0x140`), not its own (`0x100`).
    #[test]
    fn a_refused_copy_gives_its_room_bytes_back() {
        let mut rooms = [Room { size: 0x1000, used: 0x100, after: 0 }];
        let Place::At(room, offset) = room_for(&mut rooms, 0x40, 0, 0x1000) else {
            panic!("a room with room takes the copy");
        };
        assert_eq!((room, offset), (0, 0x100));
        assert_eq!(rooms[0].used, 0x140, "the bytes are taken before the copy is tried");
        refused(&mut rooms, room, offset);
        assert_eq!(rooms[0].used, 0x100, "and go back when it is refused");
        assert!(matches!(room_for(&mut rooms, 0x40, 0, 0x1000), Place::At(0, 0x100)), "the next copy takes the same place");
        // Without a refusal the bytes stay taken: the next copy goes after them.
        assert!(matches!(room_for(&mut rooms, 0x40, 0, 0x1000), Place::At(0, 0x140)));
        // A room a prepared run holds is not given back under it.
        rooms[0].after = RESERVED;
        refused(&mut rooms, 0, 0x100);
        assert_eq!(rooms[0].used, 0x180, "a reserved room keeps its bytes");
    }

    /// The fill's pieces cover the whole heap once, in order, none empty:
    /// a piece skipped or repeated would leave bytes of the heap unfed or
    /// fed twice.
    #[test]
    fn the_fill_covers_the_whole_heap_in_pieces() {
        let all: Vec<(u64, u64)> = pieces(0x1234_5678, ROOM).collect();
        let mut at = 0;
        for (offset, len) in all {
            assert_eq!(offset, at, "pieces are in order and contiguous");
            assert!(len != 0 && len <= ROOM, "every piece carries bytes, no more than a room");
            at += len;
        }
        assert_eq!(at, 0x1234_5678, "the pieces cover the whole heap");
        // A heap smaller than a room is one piece; an empty one, none.
        assert_eq!(pieces(0x100, ROOM).collect::<Vec<_>>(), [(0, 0x100)]);
        assert!(pieces(0, ROOM).next().is_none());
    }
}
