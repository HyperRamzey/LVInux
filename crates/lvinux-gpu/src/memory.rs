//! Title memory by address, for translated shaders that read and write
//! through raw 40-bit addresses (`lvinux_shader::emit::SLOT_MEMORY`: the
//! console's ray-tracing structure builder and the programs that walk its
//! structures; the structures themselves lie in plain title memory, in no
//! buffer object).
//!
//! A 64 KiB page in a title buffer that holds all of it is in that buffer's
//! copy ([`crate::shadow`]), which every other access uses. A page outside
//! buffers has a page of its own in an **arena**: memory of ours with a copy
//! on the card ([`crate::shadow::by_address`]). The streamed structures lie
//! anywhere between other data (6.6 GB of title memory in 4 MiB windows, run
//! light-1; 8 GB in windows of 256 KiB, light-2), so a page is what is kept.
//!
//! This module keeps what a shader needs to find the pages:
//!
//! - the **directory**: per 64 KiB page of title address space the number
//!   of the copy that holds the page (0: none) and the page's byte offset
//!   in it; one for all lists, entries only ever go from empty to filled.
//!   The CPU writes it in memory of its own and shaders read a copy of that
//!   on the card, brought up to date as title memory is (over the bus, every
//!   step of every ray waited for it);
//! - per view heap a run of slots with a raw unordered access view of each
//!   numbered copy (slot 0 of the run: a null view, for pages without a
//!   copy);
//! - the **faults**: the page numbers shaders found empty, read back here
//!   once a frame, so the pages are there from the next frame on. A pointer a
//!   shader takes out of memory cannot be known before it runs.
//!
//! **A page that is not there when a shader touches it is a lost access**:
//! the read gives 0, the store is dropped, and the fault note only helps
//! the next frame. For the structure builder that is the same as a dropped
//! stage, so before one of its dispatches the host makes ready what it can
//! see the dispatch name:
//!
//! - 256 KiB from each root view outside buffers, and where title memory has a
//!   packed ("dehydrated") structure there, all of it: the title ships its
//!   structures packed, and the builder's rehydration stages unpack each in
//!   place once it is streamed in;
//! - 4 MiB from each unordered access view outside buffers (structures built);
//! - the page of each pair of root constants that is a title address and of
//!   each root constant that is one in 256-byte units;
//! - the first page of every structure a list's upload memory names
//!   (a top-level build's instances).
//!
//! **What comes back to title memory**: what the builder stores in title
//! buffers of at most [`BACK`] bytes it names (the sizes the title reads to
//! make a structure smaller). Structures and scratch memory stay on the card
//! (the first whole run of the builder wrote garbage over the title's
//! objects). So an arena's page is the only place a structure is whole, and
//! title memory must not go over it: of a page the title wrote only the
//! dwords that changed since they were last taken go up. A packed structure
//! goes up whole when the builder comes to it, whatever is known of it: the
//! same bytes streamed in again do not differ from those last taken, and the
//! card holds them unpacked (run light-3: a quarter of the structures
//! unpacked a second time, into garbage all over their neighbours).
//!
//! **Stores are bounded**: a structure the builder misreads makes it store
//! anywhere. Pages of title buffers take its stores only once one of its
//! dispatches was given that buffer as an unordered access view (its scratch
//! memory, its results); what else a store reaches is an arena's.
//!
//! A packed structure is gone when title memory has no header of it any more
//! (looked at over [`SWEEP`] frames); the pages it alone has are given back.
//!
//! Pages taken by a fault are kept under a byte budget
//! (`LVINUX_RT_FAULT_MB`): the oldest that no structure owns and no shader
//! has looked at lately go back first, so later faults can still be mapped.
//! `LVINUX_RT_FAULT_KEEP=0` keeps the old, once-only budget.
//!
//! shortcut: a page held for anything else is kept for the rest of the run.
//! shortcut: pages a list does not name are looked at again in turn, over
//! [`SWEEP`] frames.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use lvinux_shader::emit::{MEMORY_FAULTS, MEMORY_PAGES, MEMORY_READ_ONLY};
use windows::Win32::Graphics::Direct3D12::*;

use crate::descriptor::host::HostHeap;
use crate::host::{HostList, host};
use crate::shadow::Shadow;

/// Copies that can be numbered (the run of heap slots is one longer).
const COPIES: u32 = (1 << 12) - 1;
/// A directory page.
const PAGE: u64 = 1 << 16;
/// The most a directory entry's byte offset can name: shaders read the
/// entry's second dword as a signed 32-bit number
/// (`emit::lower::memory_entry`), so an offset from 2 GiB up would reach
/// before the copy. A copy longer than this is windowed: its pages from here
/// on read zeros and fault.
const OFFSET_MOST: u64 = 1 << 31;
/// An arena's bytes.
const ARENA: u64 = 64 << 20;
/// What is compared at a time.
const PIECE: usize = 4096;
/// Pages held, at most (3 GiB).
const MOST: usize = 3 << 14;
/// Pages of title memory with small title buffers in them, at most.
const WINDOWS: usize = 512;
/// The biggest packed structure taken for one.
const PACKED: u64 = 64 << 20;
/// For so many frames what a page holds may still be on its way.
const YOUNG: u64 = 4;
/// Free pages there are, at least, when a list is recorded.
const SPARE: usize = 1024;
/// A packed structure not named for so many frames has its pages taken again
/// at a submission ([`Memory::land`]): the title may have written them since.
const AGAIN: u64 = 8;
/// From a root view; from one that is written (a structure being built).
const VIEW: u64 = 256 << 10;
const BUILT: u64 = 4 << 20;
/// The biggest title buffer whose builder results come back.
const BACK: u64 = 256 << 10;
/// Pages taken from the faults in one frame, at most: a ray in a structure
/// that is not right goes anywhere.
const FAULTS: usize = 128;
/// The once-only budget, when recycling is switched off.
const FAULTS_ALL: usize = 2048;
/// Frames over which every page is looked at once.
const SWEEP: usize = 128;
/// The faulted pages' budget in MiB when none is given.
const FAULT_MB: u64 = 1024;

/// The number of pages `LVINUX_RT_FAULT_MB` asks for (1024 MiB by default).
fn fault_pages(value: Option<&str>) -> usize {
    let mb = value
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(FAULT_MB);
    (mb.saturating_mul(1 << 20) / PAGE) as usize
}

fn fault_limit() -> usize {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(|| fault_pages(std::env::var("LVINUX_RT_FAULT_MB").ok().as_deref()))
}

/// Whether faulted pages are recycled under a budget. `=0` keeps the old,
/// once-only budget ([`FAULTS_ALL`]).
fn recycle_faults(value: Option<&str>) -> bool {
    value.is_none_or(|v| v.trim() != "0")
}

fn fault_recycle() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| recycle_faults(std::env::var("LVINUX_RT_FAULT_KEEP").ok().as_deref()))
}

/// What a draw or dispatch does with title memory by address.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Use {
    Reads,
    /// Stores by address, as the structure builder; `back`: its results in
    /// small title buffers come back.
    Builds { back: bool },
}

/// A page of title memory in an arena.
struct Held {
    /// Where in the arena's memory, and the arena's place in `copies`.
    at: usize,
    copy: usize,
    /// The write-watch asking after which it was last taken (0: never).
    taken: u64,
    /// The frame it was last looked at in, and the one it came in.
    looked: u64,
    born: u64,
    /// Packed structures that have bytes in it, and whether it is held for
    /// them alone.
    owners: u32,
    theirs: bool,
    /// Claims ([`Claim`]) of pending submissions that map it, and have not
    /// been given up: a page one maps stays in the book, even with no owner,
    /// until its claim is given up — the submission it was mapped for reads
    /// it.
    claims: u32,
}

/// A packed structure the builder came to.
struct Packed {
    /// The frame it last did.
    frame: u64,
    len: u64,
    /// Its first two dwords in title memory.
    header: u64,
    /// The pages it is an owner of: those of its range `land` gave a place or
    /// found held already, in page order. A page of its range that was not
    /// there at submission (`place` failed) is not its own: [`let_go`] must
    /// not count an owner off it when the structure leaves, or a page
    /// another structure holds would be given back under it.
    owned: Vec<u64>,
}

struct Memory {
    /// The CPU's entries (number, offset), and the copy shaders read.
    directory: (*mut u32, Arc<Shadow>),
    faults: (ID3D12Resource, *mut u32, u64),
    /// Copy `n` is `copies[n - 1]`.
    copies: Vec<Arc<Shadow>>,
    /// Places of title buffers' copies among `copies`.
    numbers: HashMap<usize, usize>,
    /// Arenas: place in `copies`, address.
    arenas: Vec<(usize, usize)>,
    /// By title page.
    pages: HashMap<u64, Held>,
    /// Their numbers in the order they came, and where the sweep is.
    order: Vec<u64>,
    sweep: usize,
    /// Windows of title memory itself ([`Memory::map`]).
    windows: usize,
    /// Packed structures the builder came to: the frame it last did.
    packed: HashMap<u64, Packed>,
    /// Their addresses in the order they came, and where the sweep is.
    packed_order: Vec<u64>,
    /// The addresses listed in `packed_order`: one entry each, however often
    /// a structure at an address is replaced.
    packed_listed: std::collections::HashSet<u64>,
    packed_sweep: usize,
    /// Places of pages that are free: the copy, the address in the arena.
    free: Vec<(usize, usize)>,
    /// Copies of title buffers the builder may store in.
    open: std::collections::HashSet<usize>,
    /// Pages still held after a fault.
    fault_held: Faults,
    /// Per host view heap (by address): the first slot of its run, and how
    /// many copies have their view there.
    heaps: HashMap<usize, (u32, u32)>,
    /// The frame the faults were last read in.
    frame: u64,
    /// Pages asked for this frame that are not the title's memory.
    refused: std::collections::HashSet<u64>,
    stats: Stats,
    #[cfg(feature = "diagnostics")]
    dump: dump::Dump,
    #[cfg(feature = "diagnostics")]
    trace: trace::Trace,
}

/// Since the last report.
#[derive(Default)]
struct Stats {
    from: Option<(std::time::Instant, u64)>,
    uses: [u64; 2],
    faults: u64,
    unknown: u64,
    back: u64,
    /// Pages looked at, bytes that changed, packed structures sent.
    looked: u64,
    changed: u64,
    packed: u64,
    packed_bytes: u64,
    gone: u64,
    /// Pages that came for an address in constants, a written view, another
    /// view, a structure named in upload memory.
    came: [u64; 4],
    micros: u64,
    /// Looks put off while another asking held the range (LVINUX_MEMORY_NO_WAIT).
    put_off: u64,
    /// Of `micros`, in the write watch's answer.
    asked: u64,
}

/// Pages taken from faults and still held. The order is only a hint: a page
/// given back with its packed structure leaves a stale entry, and one that is
/// protected goes to the back for the next pass.
#[derive(Default)]
struct Faults {
    live: HashSet<u64>,
    order: VecDeque<u64>,
}

impl Faults {
    fn add(&mut self, page: u64) {
        if self.live.insert(page) {
            self.order.push_back(page);
        }
    }

    fn forgot(&mut self, page: u64) {
        self.live.remove(&page);
    }

    fn len(&self) -> usize {
        self.live.len()
    }

    /// The oldest pages to let go while over `limit`, leaving the protected
    /// ones in the ring. Each page is looked at at most once per call.
    fn retire(&mut self, limit: usize, mut protected: impl FnMut(u64) -> bool) -> Vec<u64> {
        let mut gone = Vec::new();
        for _ in 0..self.order.len() {
            if self.live.len() <= limit {
                break;
            }
            let Some(page) = self.order.pop_front() else { break };
            if !self.live.contains(&page) {
                continue;
            }
            if protected(page) {
                self.order.push_back(page);
                continue;
            }
            self.live.remove(&page);
            gone.push(page);
        }
        gone
    }
}

// SAFETY: the mappings are of memory the struct owns; all access is under
// the mutex.
unsafe impl Send for Memory {}

static MEMORY: Mutex<Option<Memory>> = Mutex::new(None);

/// Nanoseconds threads waited for [`MEMORY`] and held it, summed, since the
/// last report.
static WAITED: AtomicU64 = AtomicU64::new(0);
static HELD: AtomicU64 = AtomicU64::new(0);

/// [`MEMORY`] taken, timed.
struct Taken(std::sync::MutexGuard<'static, Option<Memory>>, std::time::Instant);

fn take() -> Taken {
    let asked = std::time::Instant::now();
    let guard = lock_memory();
    WAITED.fetch_add(asked.elapsed().as_nanos() as u64, Relaxed);
    Taken(guard, std::time::Instant::now())
}

impl Drop for Taken {
    fn drop(&mut self) {
        HELD.fetch_add(self.1.elapsed().as_nanos() as u64, Relaxed);
    }
}

impl std::ops::Deref for Taken {
    type Target = Option<Memory>;
    fn deref(&self) -> &Option<Memory> {
        &self.0
    }
}

impl std::ops::DerefMut for Taken {
    fn deref_mut(&mut self) -> &mut Option<Memory> {
        &mut self.0
    }
}

/// Timings for the "title memory by address" line, taken (swapped to 0) when
/// it is written: calls of [`ready`] and the nanoseconds in them; the calls
/// that found [`MEMORY`] locked and the nanoseconds they waited for it (the
/// clock is read for the wait only when the lock is not free at once); the
/// arenas tried ([`Memory::another`] past its once-a-frame refusal) and their
/// nanoseconds; the deferred [`Memory::land`] calls at submissions, with
/// their own wait for the lock, and their nanoseconds; the
/// [`Memory::bring_up`] calls (refreshes of every copy recorded into a list)
/// and their nanoseconds.
mod timing {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    pub(super) static READY: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    pub(super) static WAIT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    pub(super) static ANOTHER: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    pub(super) static LAND: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    pub(super) static BRING_UP: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

    /// Counts a call into `what` and its nanoseconds when it is dropped.
    pub(super) struct Timed(&'static [AtomicU64; 2], std::time::Instant);

    impl Timed {
        pub(super) fn new(what: &'static [AtomicU64; 2]) -> Timed {
            Timed(what, std::time::Instant::now())
        }
    }

    impl Drop for Timed {
        fn drop(&mut self) {
            self.0[0].fetch_add(1, Relaxed);
            self.0[1].fetch_add(self.1.elapsed().as_nanos() as u64, Relaxed);
        }
    }

    /// `(calls, nanoseconds)` of `what` since it was last taken.
    pub(super) fn take(what: &[AtomicU64; 2]) -> (u64, u64) {
        (what[0].swap(0, Relaxed), what[1].swap(0, Relaxed))
    }
}

/// [`MEMORY`], locked; the wait counted in [`timing::WAIT`] when it was not
/// free at once.
fn lock_memory() -> std::sync::MutexGuard<'static, Option<Memory>> {
    match MEMORY.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            let _waited = timing::Timed::new(&timing::WAIT);
            MEMORY.lock().unwrap_or_else(|e| e.into_inner())
        }
    }
}

/// What a draw binds.
pub(crate) struct Ready {
    pub(crate) directory: u64,
    pub(crate) faults: u64,
    /// The view heap slot of the null view; copy `n`'s view is `n` further.
    pub(crate) base: u32,
}

/// `page` leaves the book: its place in its arena goes back to `free`. False
/// if it was not held. The directory entry is the caller's to clear.
fn give_back(pages: &mut HashMap<u64, Held>, free: &mut Vec<(usize, usize)>, page: u64) -> bool {
    let Some(held) = pages.remove(&page) else { return false };
    free.push((held.copy, held.at));
    true
}

/// One owner fewer on each page of the packed structure `[address, address +
/// len)` that is the structure's own (`owned`, the pages `land` registered
/// for it, in page order; a page of its range it could not place, and that
/// another structure holds, is not). A page whose last owner it was, that is
/// held for structures alone (`theirs`), that no claim of a pending
/// submission maps (`claims`, a later list may still read it), and that the
/// structure taking its place does not cover (`kept`; `None`: nothing does)
/// leaves the book, and its place goes back to `free`. The pages given back,
/// in order; the caller clears their directory entries.
fn let_go(
    pages: &mut HashMap<u64, Held>,
    free: &mut Vec<(usize, usize)>,
    address: u64,
    len: u64,
    owned: &[u64],
    kept: Option<u64>,
) -> Vec<u64> {
    let mut gone = Vec::new();
    for page in address / PAGE..=(address + len - 1) / PAGE {
        // A page `land` could not give a place (its free list empty, or the
        // page not there at submission) counted no owner for this structure,
        // so this structure's departure must not count one off it: another
        // structure's page would be given back under it.
        if owned.binary_search(&page).is_err() {
            continue;
        }
        let unowned = {
            let Some(held) = pages.get_mut(&page) else { continue };
            held.owners = held.owners.saturating_sub(1);
            held.owners == 0 && held.theirs && held.claims == 0 && kept.is_none_or(|kept| page > kept)
        };
        if unowned && give_back(pages, free, page) {
            gone.push(page);
        }
    }
    gone
}

/// One claim fewer on each page a dead claim ([`Claim`]) mapped, and a page
/// no claim maps any more, that no structure owns and that is held for
/// structures alone leaves the book; its place goes back to `free`. A page
/// another list's claim still maps stays — that submission reads it, and
/// giving it back would clear the directory entry it reads (one list's reset
/// must not take what another live list claimed for its pending submission).
/// The pages given back, in order.
fn release_claims(pages: &mut HashMap<u64, Held>, free: &mut Vec<(usize, usize)>, claimed: &[u64]) -> Vec<u64> {
    let mut gone = Vec::new();
    for &page in claimed {
        let unowned = {
            let Some(held) = pages.get_mut(&page) else { continue };
            held.claims = held.claims.saturating_sub(1);
            held.claims == 0 && held.owners == 0 && held.theirs
        };
        if unowned && give_back(pages, free, page) {
            gone.push(page);
        }
    }
    gone
}

/// The held pages of the packed structure's range that it does not own yet
/// get one owner more and their place in its `owned` (which stays in page
/// order): a page `land` could not place when the structure landed, that
/// `ready` mapped since, is one. The pages adopted. Pure, for testing.
fn adopt_pages(pages: &mut HashMap<u64, Held>, packed: &mut Packed, address: u64) -> usize {
    let len = packed.len;
    if len == 0 {
        return 0;
    }
    let mut adopted = 0;
    for page in address / PAGE..=(address + len - 1) / PAGE {
        let Err(at) = packed.owned.binary_search(&page) else { continue };
        if let Some(held) = pages.get_mut(&page) {
            held.owners += 1;
            packed.owned.insert(at, page);
            adopted += 1;
        }
    }
    adopted
}

/// What a `land` finds at the address it was given, among the structures it
/// knows ([`known_again`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Known {
    /// The structure it knew, named within [`AGAIN`] frames: `ready` brought
    /// its pages, and none needs taking again.
    Just,
    /// The structure it knew, named after a longer gap: its pages are taken
    /// again at the submission, as they were before the quick path existed.
    Again,
    /// A different structure at the address: the caller replaces the old one.
    Other,
    /// Nothing known there: the caller adds the structure.
    None,
}

/// What `land` does about a structure it already knows at `address`, by the
/// header title memory has there now: the structure is marked named this
/// frame, and one whose header is unchanged adopts any page of its range
/// `ready` mapped since it landed — one `place` had no room for when it did,
/// or a page that was not there then — however long the gap since it was
/// last named. A structure named again after many frames is still the
/// structure that owns what it placed; without the adoption the hole stays
/// held for nothing and `gone` never gives it back. Pure, for testing.
fn known_again(
    packed: &mut HashMap<u64, Packed>,
    pages: &mut HashMap<u64, Held>,
    address: u64,
    header: u64,
    frame: u64,
) -> Known {
    let Some(known) = packed.get_mut(&address) else { return Known::None };
    let same = known.header == header;
    let soon = known.frame.saturating_add(AGAIN) >= frame;
    known.frame = frame;
    if !same {
        return Known::Other;
    }
    adopt_pages(pages, known, address);
    if soon { Known::Just } else { Known::Again }
}

/// The claims given up: the structure's address, and the pages each mapped.
/// A leaf lock: a claim is dropped under its list's deferred lock (`HostList::
/// reset`), and nothing takes that lock while holding this one.
static ABANDONED: Mutex<Vec<(u64, Vec<u64>)>> = Mutex::new(Vec::new());

/// A claim is given up: its counts are dropped, and the pages no claim and no
/// structure holds go back, when the queue is next drained
/// ([`Memory::drain_abandoned`]).
fn abandoned(address: u64, pages: Vec<u64>) {
    if !pages.is_empty() {
        ABANDONED.lock().unwrap_or_else(|e| e.into_inner()).push((address, pages));
    }
}

/// The pages [`Memory::ready`] claimed for a packed structure's deferred
/// `land`: one claim on each of its range it mapped or found held. Dropped —
/// by the list's reset or drop before its submission, or by the submission's
/// `land` having run — it gives the claim up ([`release_claims`]): a page a
/// structure owns stays for it, and one no claim maps any more is not left
/// held for nothing.
struct Claim {
    at: u64,
    pages: Vec<u64>,
}

impl Drop for Claim {
    fn drop(&mut self) {
        abandoned(self.at, std::mem::take(&mut self.pages));
    }
}

impl Memory {
    fn new() -> Option<Memory> {
        let host = host()?;
        let bytes = u64::from(MEMORY_PAGES) * 8;
        // Zeroed, and watched for writes as the title's memory is.
        let entries = crate::upload::reserve(bytes as usize)?;
        let directory = crate::shadow::by_address(entries as u64, bytes)?;
        // Ours alone to write ([`fill`]): its writes are told, not asked for.
        crate::watch::own(entries, bytes as usize);
        crate::host::name(&directory.buffer, || "title memory by address: directory".into());
        let (faults, data) = host.shared_buffer(u64::from(MEMORY_FAULTS) * 4)?;
        crate::host::name(&faults, || "title memory by address: faults".into());
        // SAFETY: a fresh mapping of at least that many bytes.
        unsafe { std::ptr::write_bytes(data, 0, MEMORY_FAULTS as usize * 4) };
        // SAFETY: a live buffer.
        let gpu = unsafe { faults.GetGPUVirtualAddress() };
        tracing::info!("title memory by address: a shader reads or writes through raw addresses");
        Some(Memory {
            directory: (entries as *mut u32, directory),
            faults: (faults, data.cast::<u32>(), gpu),
            copies: Vec::new(),
            numbers: HashMap::new(),
            arenas: Vec::new(),
            pages: HashMap::new(),
            order: Vec::new(),
            sweep: 0,
            windows: 0,
            packed: HashMap::new(),
            packed_order: Vec::new(),
            packed_listed: std::collections::HashSet::new(),
            packed_sweep: 0,
            free: Vec::new(),
            open: Default::default(),
            fault_held: Faults::default(),
            heaps: HashMap::new(),
            frame: u64::MAX,
            refused: Default::default(),
            stats: Stats::default(),
            #[cfg(feature = "diagnostics")]
            dump: Default::default(),
            #[cfg(feature = "diagnostics")]
            trace: Default::default(),
        })
    }

    /// The directory's entry of `page`.
    fn entry(&self, page: u64) -> *mut u32 {
        debug_assert!(page < u64::from(MEMORY_PAGES));
        // SAFETY: inside the directory.
        unsafe { self.directory.0.add(page as usize * 2) }
    }

    /// The place in `copies` of the copy that holds `page`, if one does.
    fn copy_of(&self, page: u64) -> Option<usize> {
        if page >= u64::from(MEMORY_PAGES) {
            return None;
        }
        // SAFETY: an entry of the directory.
        ((unsafe { self.entry(page).read() } & !MEMORY_READ_ONLY) as usize).checked_sub(1)
    }

    /// Whether `page` can be given a place: in the directory, not turned down
    /// this frame, and the title's GPU memory. (A shader's pointer, or a
    /// constant taken for an address, may be anything.)
    fn possible(&mut self, page: u64) -> bool {
        // Not the last entry: addresses past the directory read it, and it
        // stays empty.
        if page < 0x1_0000 || page >= u64::from(MEMORY_PAGES) - 1 || self.refused.contains(&page) {
            return false;
        }
        let at = (page * PAGE) as usize;
        let ours = crate::texture::committed(at as *const u8, PAGE as usize)
            && crate::watch::writes(at, at + PAGE as usize, true).is_some();
        if !ours {
            self.refused.insert(page);
            self.stats.unknown += 1;
        }
        ours
    }

    /// Gives a copy a number, if one is left.
    fn number(&mut self, shadow: Arc<Shadow>) -> Option<usize> {
        let key = Arc::as_ptr(&shadow) as usize;
        if let Some(&n) = self.numbers.get(&key) {
            return Some(n);
        }
        if self.copies.len() >= COPIES as usize {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!(COPIES, "title memory by address: no number left for another copy; its pages read zeros"));
            return None;
        }
        // SAFETY: a live buffer.
        let flags = unsafe { shadow.buffer.GetDesc() }.Flags;
        if flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 == 0 {
            return None;
        }
        self.copies.push(shadow);
        let n = self.copies.len() - 1;
        self.numbers.insert(key, n);
        Some(n)
    }

    /// Gives `page` a place, if it has none and the memory is the title's;
    /// whether it has one then.
    fn map(&mut self, page: u64) -> bool {
        if self.copy_of(page).is_some() {
            return true;
        }
        if !self.possible(page) {
            return false;
        }
        let start = page * PAGE;
        if crate::shadow::in_buffer(start, PAGE).is_some() {
            let Some(shadow) = crate::shadow::find(start, PAGE) else {
                return false;
            };
            let fresh = !self.numbers.contains_key(&(Arc::as_ptr(&shadow) as usize));
            let Some(n) = self.number(shadow.clone()) else {
                return false;
            };
            // Every page the copy holds whole, not only the one asked for.
            // shortcut: a page of a title buffer inside this one that has a
            // copy of its own is given this copy too.
            if fresh {
                let (first, len) = shadow.span();
                let mut at = first.next_multiple_of(PAGE);
                while at + PAGE <= first + len && at / PAGE < u64::from(MEMORY_PAGES) - 1 {
                    if at - first >= OFFSET_MOST {
                        over_offset(len);
                        break;
                    }
                    let entry = self.entry(at / PAGE);
                    // SAFETY: an entry of the directory.
                    if unsafe { entry.read() } == 0 {
                        close(entry, n, at - first);
                    }
                    at += PAGE;
                }
            }
            let offset = start - shadow.span().0;
            if offset >= OFFSET_MOST {
                over_offset(shadow.span().1);
                return false;
            }
            // SAFETY: as above.
            if unsafe { self.entry(page).read() } == 0 {
                close(self.entry(page), n, offset);
            }
            return true;
        }
        // Small title buffers in it: what the builder stores in them comes
        // back, so title memory itself.
        if self.windows < WINDOWS && crate::shadow::small_buffer_in(start, PAGE, BACK) {
            if let Some(shadow) = crate::shadow::by_address(start, PAGE)
                && let Some(n) = self.number(shadow)
            {
                self.windows += 1;
                fill(self.entry(page), n, 0);
                return true;
            }
            return false;
        }
        if self.pages.len() >= MOST {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!(MOST, "title memory by address: no more pages are taken; others read zeros"));
            return false;
        }
        if let Some((copy, at)) = self.free.pop() {
            self.hold(page, at, copy);
            return true;
        }
        if !self.another() {
            return false;
        }
        let Some((copy, at)) = self.free.pop() else {
            return false;
        };
        self.hold(page, at, copy);
        true
    }

    /// Another arena's pages.
    ///
    /// After one that could not be made, no other is tried before
    /// the next frame. `ready` asks for one at every dispatch of the builder
    /// while the spares are low (thousands a frame); once the reservation
    /// failed every ask searched the address range again under this lock,
    /// and frames took 30 s until the title's watchdog ended the run (RTX
    /// 4090, 11-27: 19 arenas for minutes, the recording threads 70 % in
    /// the kernel under `upload::reserve`). A reservation whose copy could
    /// not be made is given back, not left behind.
    fn another(&mut self) -> bool {
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
        static FAILED: AtomicU64 = AtomicU64::new(u64::MAX);
        static WHY: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
        let frame = crate::frame::current();
        if FAILED.load(Relaxed) == frame {
            return false;
        }
        let _timed = timing::Timed::new(&timing::ANOTHER);
        let arenas = self.arenas.len();
        let failed = |why: usize| {
            FAILED.store(frame, Relaxed);
            let n = WHY[why].fetch_add(1, Relaxed) + 1;
            if n.is_power_of_two() {
                tracing::warn!(
                    arenas,
                    times = n,
                    "title memory by address: no other arena ({}); none tried again this frame",
                    ["the address range has no room for one", "its copy could not be made"][why]
                );
            }
        };
        let Some(at) = crate::upload::reserve(ARENA as usize) else {
            failed(0);
            return false;
        };
        // Written here alone ([`Memory::bring`], [`Memory::take`]), and every
        // write told: the kernel is not asked about 64 MiB for each list
        // that brings the arenas up to date.
        crate::watch::own(at, ARENA as usize);
        let Some(n) = crate::shadow::by_address(at as u64, ARENA).and_then(|s| self.number(s)) else {
            failed(1);
            crate::watch::disown(at);
            // SAFETY: the reservation just made, which nothing else knows of.
            unsafe {
                windows_sys::Win32::System::Memory::VirtualFree(at as *mut _, 0, windows_sys::Win32::System::Memory::MEM_RELEASE)
            };
            return false;
        };
        self.arenas.push((n, at));
        // The lowest first.
        self.free.extend((0..(ARENA / PAGE) as usize).rev().map(|i| (n, at + i * PAGE as usize)));
        true
    }

    /// `page` is held at `at` in the arena that is `copy`.
    fn hold(&mut self, page: u64, at: usize, copy: usize) {
        self.pages.insert(page, Held { at, copy, taken: 0, looked: u64::MAX, born: self.frame, owners: 0, theirs: false, claims: 0 });
        self.order.push(page);
        fill(self.entry(page), copy, at as u64 - self.copies[copy].span().0);
    }

    /// Give `page`'s arena place back and clear its directory entry.
    fn release(&mut self, page: u64) {
        self.fault_held.forgot(page);
        if give_back(&mut self.pages, &mut self.free, page) {
            self.clear(page);
        }
    }

    /// A page given back reads empty in the directory, and the write is
    /// told.
    fn clear(&mut self, page: u64) {
        self.fault_held.forgot(page);
        // SAFETY: an entry of the directory, under the mutex.
        unsafe { self.entry(page).write_volatile(0) };
        // The directory is owned memory ([`Memory::new`]): every write of it
        // is told, and `retire_faults` reaches here too ([`Memory::gone`]
        // used to compensate for it alone).
        crate::watch::owner_wrote(self.entry(page) as usize, 8);
    }

    /// A claim's pages are given up ([`Claim`]): one claim fewer on each. A
    /// structure still there (only the list was reset, or the structure was
    /// named again since) first takes the pages of its range as its own, as
    /// [`Memory::adopt`] gives them to it: its `gone` gives them back. A page
    /// another claim still maps stays, and one no claim and no structure
    /// holds leaves the book ([`release_claims`]).
    fn abandon(&mut self, address: u64, claimed: &[u64]) {
        if self.packed.contains_key(&address) {
            self.adopt(address);
        }
        for page in release_claims(&mut self.pages, &mut self.free, claimed) {
            self.clear(page);
        }
    }

    /// Claims given up ([`Claim`]) are counted off now. Once a frame, and at
    /// each `land`.
    fn drain_abandoned(&mut self) {
        let gone = {
            let mut queue = ABANDONED.lock().unwrap_or_else(|e| e.into_inner());
            if queue.is_empty() {
                return;
            }
            std::mem::take(&mut *queue)
        };
        for (address, pages) in gone {
            self.abandon(address, &pages);
        }
    }

    /// [`adopt_pages`] for the packed structure at `address`: its `gone` or
    /// `replaced` gives the pages back, as it does the rest of its own.
    fn adopt(&mut self, address: u64) {
        let Some(packed) = self.packed.get_mut(&address) else { return };
        adopt_pages(&mut self.pages, packed, address);
    }

    /// The packed structure at `address` is gone: the pages it alone had are
    /// given back.
    fn gone(&mut self, address: u64) {
        let Some(packed) = self.packed.remove(&address) else { return };
        for page in let_go(&mut self.pages, &mut self.free, address, packed.len, &packed.owned, None) {
            self.clear(page);
        }
        self.stats.gone += 1;
    }

    /// Faulted pages the builder may still store to stay: those of a packed
    /// structure, those a claim of a pending submission maps, and ones taken
    /// or looked at in the last [`YOUNG`] frames. The rest go back oldest
    /// first until the budget is met.
    fn retire_faults(&mut self) {
        let frame = self.frame;
        let pages = &self.pages;
        let gone = self.fault_held.retire(fault_limit(), |page| {
            pages.get(&page).is_some_and(|held| {
                held.owners != 0
                    || held.theirs
                    || held.claims != 0
                    || held.born.saturating_add(YOUNG) >= frame
                    || held.looked.saturating_add(YOUNG) >= frame
            })
        });
        for page in gone {
            self.release(page);
        }
    }

    /// The packed structure at `address` gave way to another one at the same
    /// address ([`Memory::land`]): as [`Memory::gone`], but the pages the
    /// new structure covers (`len` bytes from `address`) stay where they
    /// are, and it takes them as they are.
    ///
    /// Given back and placed again, they would go to other places in the
    /// arenas (the free list hands them out last-in first), while the
    /// submission that lands the new structure has asked the write watch
    /// already: the card's directory would still name the old places when
    /// the builder unpacks the new structure there, and its packed bytes
    /// would go up to the new places, where nothing unpacks them again. Rays
    /// then walk packed bytes as nodes until their iteration limit: frames
    /// of seconds, for as long as such a structure stays in the scene (seen
    /// when streaming in fast, where new structures often reuse the
    /// addresses of ones streamed out). The pages past the new structure's
    /// last one are not covered by it: they are given back as [`Memory::gone`]
    /// gives its own back, so a structure that shrank in place does not keep
    /// arena places and the page budget for pages nothing reads.
    fn replaced(&mut self, address: u64, len: u64) {
        let Some(packed) = self.packed.remove(&address) else { return };
        // The new structure's last page: `land` re-owns every page up to it.
        let kept = (address + len - 1) / PAGE;
        for page in let_go(&mut self.pages, &mut self.free, address, packed.len, &packed.owned, Some(kept)) {
            self.clear(page);
        }
        self.stats.gone += 1;
    }

    /// Whether the packed structure at `address` is still in title memory.
    fn there(&self, address: u64) -> bool {
        let mut header = [0u8; 8];
        crate::texture::committed(address as *const u8, 8) && {
            crate::host::copy_mapped(header.as_mut_ptr(), address as *const u8, 8, false);
            self.packed.get(&address).is_some_and(|p| p.header == u64::from_le_bytes(header))
        }
    }

    /// Looks at some of the pages and packed structures again.
    fn look_again(&mut self) {
        for _ in 0..self.order.len().div_ceil(SWEEP) {
            self.sweep = (self.sweep + 1) % self.order.len();
            let page = self.order[self.sweep];
            if self.pages.contains_key(&page) {
                self.bring(page, page + 1);
            } else {
                self.order.swap_remove(self.sweep);
                if self.order.is_empty() {
                    break;
                }
            }
        }
        for _ in 0..self.packed_order.len().div_ceil(SWEEP) {
            self.packed_sweep = (self.packed_sweep + 1) % self.packed_order.len();
            let address = self.packed_order[self.packed_sweep];
            if !self.packed.contains_key(&address) {
                self.packed_listed.remove(&address);
                self.packed_order.swap_remove(self.packed_sweep);
                if self.packed_order.is_empty() {
                    break;
                }
            } else if !self.there(address) {
                self.gone(address);
            }
        }
    }

    /// A dispatch of the builder was given `address` to write: if it is in a
    /// title buffer's copy, stores by address reach that from here on.
    fn opens(&mut self, address: u64) {
        let Some(n) = self.map(address / PAGE).then(|| self.copy_of(address / PAGE)).flatten() else {
            return;
        };
        if self.pages.contains_key(&(address / PAGE)) || !self.open.insert(n) {
            return;
        }
        // (Its pages hold what the CPU writes beside the builder's scratch.)
        self.copies[n].keep_stores();
        let (first, len) = self.copies[n].span();
        tracing::info!(
            start = format_args!("{first:#x}"),
            len,
            "title memory by address: the structure builder may store in a title buffer"
        );
        for page in first.div_ceil(PAGE)..(first + len) / PAGE {
            if page * PAGE - first >= OFFSET_MOST {
                over_offset(len);
                break;
            }
            if self.copy_of(page) == Some(n) {
                fill(self.entry(page), n, page * PAGE - first);
            }
        }
    }

    /// [`Memory::map`] of the pages of `[address, address + len)`, up to the
    /// first that is not the title's, and what the title wrote there since
    /// they were taken goes into the arenas.
    fn ready(&mut self, address: u64, len: u64) {
        let first = address / PAGE;
        let mut end = first;
        while end * PAGE < address + len && self.map(end) {
            end += 1;
        }
        self.bring(first, end);
    }

    /// Takes the pages `[first, end)` that are in arenas from title memory
    /// where it wrote them.
    fn bring(&mut self, first: u64, end: u64) {
        // Once a frame: the builder names the same pages list after list.
        let frame = self.frame;
        if !(first..end).any(|page| self.pages.get(&page).is_some_and(|h| h.looked != frame)) {
            return;
        }
        // Not while a submission asks the write watch (seconds a frame in
        // longer play runs): every recording thread waits on the mutex. The
        // pages keep what they last took and a later draw looks again. A page
        // never taken waits.
        let never = (first..end).any(|page| self.pages.get(&page).is_some_and(|h| h.looked != frame && h.taken == 0));
        if !never && no_wait() && crate::watch::would_wait((first * PAGE) as usize, (end * PAGE) as usize, true) {
            self.stats.put_off += 1;
            return;
        }
        let started = std::time::Instant::now();
        let answer = crate::watch::writes((first * PAGE) as usize, (end * PAGE) as usize, true);
        self.stats.asked += started.elapsed().as_micros() as u64;
        for page in first..end {
            let Some(held) = self.pages.get_mut(&page) else {
                continue;
            };
            if held.looked == frame {
                continue;
            }
            held.looked = frame;
            self.stats.looked += 1;
            let wrote = answer
                .as_ref()
                .map(|(_, w)| w.binary_search_by_key(&(page as usize), |w| w.0).map_or(0, |i| w[i].1));
            let now = answer.as_ref().map_or(1, |a| a.0);
            let stale = held.taken == 0 || wrote.is_none_or(|w| w > held.taken);
            if !stale {
                continue;
            }
            let never = std::mem::replace(&mut held.taken, now.max(1)) == 0;
            let shadow = &self.copies[held.copy];
            let base = held.at - shadow.span().0 as usize;
            let mut title = [0u8; PIECE];
            // The pieces that took something: from the first to past the last.
            let mut wrote = (usize::MAX, 0);
            for piece in (0..PAGE as usize).step_by(PIECE) {
                let from = (page * PAGE) as usize + piece;
                // (Pages that are not there read as zeros.)
                crate::host::copy_mapped(title.as_mut_ptr(), from as *const u8, PIECE, false);
                // SAFETY: a page of an arena of ours, under the mutex.
                let ours = unsafe { std::slice::from_raw_parts_mut((held.at + piece) as *mut u8, PIECE) };
                let changed = merge(&title, ours, never);
                if changed != 0 {
                    wrote = (wrote.0.min(piece), piece + PIECE);
                }
                self.stats.changed += changed as u64 * 4;
            }
            if wrote.0 < wrote.1 {
                crate::watch::owner_wrote(held.at + wrote.0, wrote.1 - wrote.0);
            }
            if never {
                shadow.resend(base, base + PAGE as usize);
            }
        }
        self.stats.micros += started.elapsed().as_micros() as u64;
    }

    /// The bytes of a packed structure title memory has at `address` by now,
    /// and its first two dwords.
    fn packed_at(&self, address: u64) -> Option<(u64, u64)> {
        if address & 0xFF != 0 {
            return None;
        }
        let mut header = [0u8; 8];
        crate::host::copy_mapped(header.as_mut_ptr(), address as *const u8, 8, false);
        let header = u64::from_le_bytes(header);
        Some((packed_len(header)?, header))
    }

    /// At the submission of a list whose builder dispatch was given `address`
    /// outside buffers, in the order of its copies: what title memory has
    /// there now goes up. When the dispatch is recorded it may not be there
    /// yet: the title's queue waits for its streaming. (Nothing is asked of
    /// the write watch here: the submission's asking stands.) The pages
    /// [`Memory::ready`] claimed of it are given up by the claim's drop
    /// ([`Memory::abandon`]); a page another pending claim maps is not
    /// touched.
    fn land(&mut self, address: u64) {
        // Claims given up since the last land are counted off first: they
        // may be this structure's.
        self.drain_abandoned();
        let page = address / PAGE;
        if !page_there(page) {
            // The page is gone: what `ready` claimed of it belongs to no
            // structure. The claim's drop gives its pages up (another live
            // claim's pages stay for its submission).
            return;
        }
        let Some((len, header)) = self.packed_at(address) else {
            // Anything else: what came since its page was first taken. (The
            // claimed pages stay mapped: this submission reads that address,
            // and giving them back would clear what it reads.)
            for page in page..=(address + VIEW - 1) / PAGE {
                if self.pages.get(&page).is_some_and(|h| h.born + YOUNG >= self.frame) {
                    self.take(page, 0, PAGE as usize, false);
                }
            }
            return;
        };
        match known_again(&mut self.packed, &mut self.pages, address, header, self.frame) {
            // The quick path: `ready` brought every page, and a page mapped
            // since the structure landed (one `place` had no room for) was
            // adopted — it is the structure's now, however many frames
            // passed since it was last named.
            Known::Just => return,
            // Named after a longer gap: its pages are taken again below, as
            // they were before the quick path existed.
            Known::Again => {}
            Known::Other => self.replaced(address, len),
            Known::None => {}
        }
        let last = (address + len - 1) / PAGE;
        if !self.packed.contains_key(&address) {
            // `replaced` took the structure out of `packed` but left its
            // address listed ([`Memory::look_again`] is what drops a listed
            // address): a structure replaced in place must not be listed
            // again, or `packed_order` grows without bound while the title
            // streams.
            if self.packed_listed.insert(address) {
                self.packed_order.push(address);
            }
            // The pages it is an owner of: those given a place now, and those
            // already held. A page `place` cannot take (no free place, or not
            // there at submission) is not its own: [`let_go`] must not count
            // an owner off it, or a page another structure holds would be
            // given back under it.
            let mut owned = Vec::new();
            for page in page..=last {
                let new = self.copy_of(page).is_none();
                if new && !self.place(page) {
                    continue;
                }
                if let Some(held) = self.pages.get_mut(&page) {
                    held.owners += 1;
                    held.theirs |= new;
                    owned.push(page);
                }
            }
            self.packed.insert(address, Packed { frame: self.frame, len, header, owned });
            self.stats.packed_bytes += len;
        }
        for page in page..=last {
            let from = address.max(page * PAGE) - page * PAGE;
            let to = (address + len).min((page + 1) * PAGE) - page * PAGE;
            self.take(page, from as usize, to as usize, true);
        }
        self.stats.packed += 1;
    }

    /// A place in an arena for a page of committed title memory, at a
    /// submission: only one there is already (the list brings up the arenas
    /// it knew when it was recorded).
    fn place(&mut self, page: u64) -> bool {
        if page < 0x1_0000
            || page >= u64::from(MEMORY_PAGES) - 1
            || !crate::texture::committed((page * PAGE) as *const u8, PAGE as usize)
            || crate::shadow::in_buffer(page * PAGE, PAGE).is_some()
        {
            return false;
        }
        let Some((copy, at)) = self.free.pop() else {
            return false;
        };
        self.hold(page, at, copy);
        self.take(page, 0, PAGE as usize, true);
        true
    }

    /// Bytes `from..to` of `page` from title memory into its arena's page, at
    /// a submission; `whole`: sent whether they differ from those last taken
    /// or not.
    fn take(&mut self, page: u64, from: usize, to: usize, whole: bool) {
        let Some(held) = self.pages.get(&page) else { return };
        let shadow = &self.copies[held.copy];
        let base = held.at - shadow.span().0 as usize;
        let mut title = [0u8; PIECE];
        let mut at = from;
        while at < to {
            let n = (PIECE - at % PIECE).min(to - at);
            crate::host::copy_mapped(title.as_mut_ptr(), (page as usize * PAGE as usize + at) as *const u8, n, false);
            // SAFETY: a page of an arena of ours, under the mutex.
            let ours = unsafe { std::slice::from_raw_parts_mut((held.at + at) as *mut u8, n) };
            if *ours != title[..n] {
                ours.copy_from_slice(&title[..n]);
                crate::watch::owner_wrote(held.at + at, n);
            }
            at += n;
        }
        if whole {
            shadow.resend(base + from, base + to);
        }
    }

    /// The pages shaders found empty since the last frame.
    fn take_faults(&mut self) {
        let mut pages = Vec::new();
        for i in 1..MEMORY_FAULTS as usize {
            // SAFETY: inside the faults' mapping; the GPU may be writing,
            // a number missed now is written again next frame.
            let at = unsafe { self.faults.1.add(i) };
            // SAFETY: as above.
            let page = unsafe { at.read_volatile() };
            if page != 0 {
                pages.push(u64::from(page));
                // SAFETY: as above.
                unsafe { at.write_volatile(0) };
            }
        }
        if pages.is_empty() {
            return;
        }
        pages.sort_unstable();
        let mut made = 0;
        let limit = if fault_recycle() { fault_limit() } else { FAULTS_ALL };
        for &page in &pages {
            if made < FAULTS
                && self.fault_held.len() < limit
                && self.copy_of(page).is_none()
                && self.map(page)
            {
                made += 1;
                if self.pages.contains_key(&page) {
                    self.fault_held.add(page);
                }
            }
            // A page may be faulted again before what it holds is on the
            // card. What the title wrote since it was taken goes up here.
            if self.pages.contains_key(&page) {
                self.bring(page, page + 1);
            }
        }
        if fault_recycle() {
            self.retire_faults();
        }
        self.stats.faults += pages.len() as u64;
        // Each is an access that read 0 or was dropped.
        static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let said = SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if said < 40 || said.is_multiple_of(100) {
            let some: Vec<String> = pages
                .iter()
                .step_by(pages.len().div_ceil(12))
                .map(|&p| format!("{:#x}", p * PAGE))
                .collect();
            tracing::warn!(
                frame = self.frame,
                pages = pages.len(),
                made,
                held = self.pages.len(),
                ?some,
                "title memory by address: shaders touched pages that had no copy (those accesses read 0 or were dropped); those that are the title's are there now"
            );
        }
    }

    /// The structures named in a list's upload memory around `address`
    /// (instances of a top-level build: a structure's address is their last
    /// 8 bytes): the first page of each.
    fn named_in_upload(&mut self, address: u64) {
        let Some((from, len)) = crate::upload::block(address as usize) else {
            return;
        };
        // SAFETY: the block is handed out and stays mapped; the title wrote
        // it before it recorded the dispatch.
        let words = unsafe { std::slice::from_raw_parts(from as *const u64, len / 8) };
        let mut seen = std::collections::HashSet::new();
        for &word in words {
            if word & 0xFF == 0 && (1 << 32..1 << 37).contains(&word) && seen.insert(word / PAGE) && self.map(word / PAGE) {
                let page = word / PAGE;
                self.bring(page, page + 1);
            }
        }
    }

    /// A small title buffer whose results come back, if its pages are
    /// windows of title memory itself (or a copy of the buffer's own).
    fn small(&mut self, list: &HostList, start: u64, len: u64) {
        let mut at = start;
        while at < start + len {
            let page = at / PAGE;
            let n = ((page + 1) * PAGE).min(start + len) - at;
            self.map(page);
            if let Some(k) = self.copy_of(page)
                && !self.pages.contains_key(&page)
            {
                self.copies[k].refresh(list, at, n);
                self.copies[k].shader_writes(list, at, n, 1);
                self.stats.back += 1;
            }
            at += n;
        }
    }

    /// Every copy is brought up to date when `list` is submitted, after what
    /// it deferred so far (once until a copy of the title's intervenes).
    fn bring_up(&self, list: &HostList) {
        let _timed = timing::Timed::new(&timing::BRING_UP);
        let (start, len) = self.directory.1.span();
        self.directory.1.refresh(list, start, len);
        for shadow in &self.copies {
            let (start, len) = shadow.span();
            shadow.refresh(list, start, len);
        }
    }

    /// Every ten seconds or so, what was used.
    fn report(&mut self) {
        let now = std::time::Instant::now();
        let (since, frame) = *self.stats.from.get_or_insert((now, self.frame));
        if now.duration_since(since).as_secs_f64() < 10.0 {
            return;
        }
        let frames = self.frame.wrapping_sub(frame).max(1) as f64;
        let s = std::mem::take(&mut self.stats);
        let (on_card, spilled, most) = crate::shadow::arena_bytes();
        let ms = |(_, nanos): (u64, u64)| nanos as f64 / 1e6 / frames;
        let calls = |(calls, _): (u64, u64)| calls as f64 / frames;
        let (ready, wait, another, land, bring_up) = (
            timing::take(&timing::READY),
            timing::take(&timing::WAIT),
            timing::take(&timing::ANOTHER),
            timing::take(&timing::LAND),
            timing::take(&timing::BRING_UP),
        );
        tracing::info!(
            "title memory by address: {} pages ({} MB) in {} arenas ({} MB on the card of at most {}, {} MB in shared memory), {} copies in all; per frame {:.0} dispatches that read, {:.0} that build, \
             {:.1} pages that had no copy, {:.1} pages turned down, {:.1} results brought back; {:.0} pages looked at, {:.1} KB changed, \
             {:.1} packed structures ({} there), {:.2} ms ({:.2} ms asking the write watch), {:.1} looks put off; the mutex held {:.2} ms and waited for {:.2} ms over all threads; {} windows; since the last line {} KB of packed structures came and {} of them went, \
             and pages for constants {}, views written {}, others {}, upload memory {}, faults in all {}; \
             timings per frame: {:.3} ms in ready over {:.0} calls, of it {:.3} ms waiting for the lock ({:.1} waits), \
             {:.3} ms making arenas ({:.2} tried), {:.3} ms in bring-ups ({:.1}), {:.3} ms landing at submissions ({:.0})",
            self.pages.len(),
            (self.pages.len() as u64 * PAGE) >> 20,
            self.arenas.len(),
            on_card >> 20,
            most >> 20,
            spilled >> 20,
            self.copies.len(),
            s.uses[0] as f64 / frames,
            s.uses[1] as f64 / frames,
            s.faults as f64 / frames,
            s.unknown as f64 / frames,
            s.back as f64 / frames,
            s.looked as f64 / frames,
            s.changed as f64 / 1024.0 / frames,
            s.packed as f64 / frames,
            self.packed.len(),
            s.micros as f64 / 1000.0 / frames,
            s.asked as f64 / 1000.0 / frames,
            s.put_off as f64 / frames,
            HELD.swap(0, Relaxed) as f64 / 1e6 / frames,
            WAITED.swap(0, Relaxed) as f64 / 1e6 / frames,
            self.windows,
            s.packed_bytes >> 10,
            s.gone,
            s.came[0],
            s.came[1],
            s.came[2],
            s.came[3],
            self.fault_held.len(),
            ms(ready),
            calls(ready),
            ms(wait),
            calls(wait),
            ms(another),
            calls(another),
            ms(bring_up),
            calls(bring_up),
            ms(land),
            calls(land)
        );
        self.stats.from = Some((now, self.frame));
    }
}

/// A kernel page, for the working-set answer below.
const KERNEL_PAGE: usize = 4096;
/// The kernel pages of one 64 KiB title page.
const KERNEL_PAGES: usize = PAGE as usize / KERNEL_PAGE;

/// Whether the runtime's views of physical pages are believed without asking
/// Windows (`LVINUX_MAPPED_BY_VIEWS=0`: not), which `crate::texture` reads
/// before its own view-based answers; read once, as there.
fn by_views() -> bool {
    static BY_VIEWS: OnceLock<bool> = OnceLock::new();
    *BY_VIEWS.get_or_init(|| std::env::var_os("LVINUX_MAPPED_BY_VIEWS").is_none_or(|v| v != "0"))
}

/// What the runtime's view table answers of a 64 KiB page: `shown` is how
/// many of its bytes lie in views of physical pages (`None`: no view). A
/// section's pages are reserved and the runtime commits each before it shows
/// it (`crate::inplace`), so a page shown whole is committed as far as the
/// title goes.
fn shown_commits(shown: Option<u64>, len: usize) -> bool {
    len != 0 && shown == Some(len as u64)
}

/// What one working-set answer proves of the kernel pages asked about:
/// `true` only when the query succeeded and every page is physically present
/// (bit 0 of its flags), which no reserved page is. Nothing else is proved: a
/// page that is committed may be trimmed, and then it is reported as a
/// reserved one is (`QueryWorkingSetEx`: "reports only those pages that are
/// physically present at the exact moment it is called").
fn working_set_proves(asked: bool, flags: &[usize]) -> bool {
    asked && !flags.is_empty() && flags.iter().all(|flags| flags & 1 != 0)
}

/// One question to the kernel for the pages in `entries`: whether it
/// answered (a failed batch proves nothing).
fn ask_working_set(entries: &mut [windows_sys::Win32::System::ProcessStatus::PSAPI_WORKING_SET_EX_INFORMATION]) -> bool {
    use windows_sys::Win32::System::ProcessStatus::K32QueryWorkingSetEx;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: a valid nonempty slice of the structures the query fills, in our own process.
    unsafe { K32QueryWorkingSetEx(GetCurrentProcess(), entries.as_mut_ptr().cast(), std::mem::size_of_val(entries) as u32) != 0 }
}

/// Whether the kernel's working set proves the 64 KiB page at `at`
/// committed: one question for its 16 kernel pages.
fn working_set_whole(at: usize) -> bool {
    use windows_sys::Win32::System::ProcessStatus::PSAPI_WORKING_SET_EX_INFORMATION;
    let first = at / KERNEL_PAGE;
    // SAFETY: plain data.
    let mut entries: [PSAPI_WORKING_SET_EX_INFORMATION; KERNEL_PAGES] = unsafe { std::mem::zeroed() };
    for (i, entry) in entries.iter_mut().enumerate() {
        entry.VirtualAddress = ((first + i) * KERNEL_PAGE) as *mut _;
    }
    let asked = ask_working_set(&mut entries);
    // SAFETY: plain data the query filled in (or left zeroed when it failed).
    let flags = entries.map(|entry| unsafe { entry.VirtualAttributes.Flags });
    working_set_proves(asked, &flags)
}

/// Whether the 64 KiB page at `page` is committed. Two tables that answer
/// without touching the page are asked first, and Windows only for the rest:
///
/// - the runtime's views of physical pages ([`shown_commits`]): the pages it
///   shows are committed before it shows them, and a view's pages may have
///   been trimmed since (the runtime's page table is the authority, as
///   `um::resident` is upstream);
/// - the kernel's working set ([`working_set_whole`]): a page whose 16 kernel
///   pages are all physically present is committed, and no byte of it is read
///   to find out.
///
/// [`crate::texture::committed`] is what is left: it reads one byte of each
/// kernel page the working set cannot vouch for. `Memory::land` asks this
/// question for every address the structure builder is given, 133 times a
/// frame on the submitting thread and under the memory lock, so the cost of
/// that read is paid where the page is not in the working set. The upstream
/// tree fixed the same probe the same way (`xmem` commit `76eddb8`, "landing
/// a structure asks our table whether its page is on the card": 56 us a call,
/// `copies run_ms 8.3-8.7 -> 0.45-0.48` with ray tracing).
fn page_there(page: u64) -> bool {
    let at = (page * PAGE) as usize;
    let len = PAGE as usize;
    if by_views() && shown_commits(crate::inplace::shown_bytes(at, len), len) {
        return true;
    }
    working_set_whole(at) || crate::texture::committed(at as *const u8, len)
}

/// A list with this key ([`HostList::used`]) asks the builder for sizes.
const SIZES: usize = usize::MAX - (9 << 33);

/// Whether a submission that asks for the sizes of structures is waited for,
/// and landed, before the title goes on (`LVINUX_BVH_SIZES_WAIT=1`; off).
///
/// Off: it does not help. In run light-15, with it, 33 of 154 copies had the
/// slot's old size still (all of them recorded one frame after the size was
/// asked for) against 53 of 230 in light-11, 48 of 275 dynamic structures
/// were good, and the title asks in every frame, so every frame waits (109 ms
/// against 90). The title reads the slot before our submission of the asking
/// list is through, or reads it for another purpose; not known.
///
/// The title asks for a new structure's compacted size (a program of one
/// thread stores it into a small buffer), reads it a frame or two later
/// without looking whether it is there, takes memory of that size and copies
/// the structure into it. With submissions that land up to two frames late it
/// read what the slot held before, some other structure's size, and the copy
/// wrote over its neighbours: of 230 such copies of run light-11, 99 were
/// asked for two frames earlier and landed in that frame, none of those with
/// the right size.
fn no_wait() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LVINUX_MEMORY_NO_WAIT").is_some_and(|v| v == "1"))
}

fn sizes_wait() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LVINUX_BVH_SIZES_WAIT").is_some_and(|v| v == "1"))
}

/// Whether a dispatch of the builder is its program of a structure's size:
/// one thread, the structure's address and what to store (1: the compacted
/// size) as constants, a small title buffer to store into.
fn asks_size(written: &[u64], constants: &[u32], threads: Option<[u32; 3]>) -> bool {
    threads == Some([1, 1, 1])
        && matches!(*constants, [_, hi, 1..=3, ..] if (1..0x20).contains(&hi))
        && written.first().is_some_and(|&at| crate::shadow::in_buffer(at, 1).is_some_and(|b| b.1 <= BACK))
}

/// The 4 KiB pages the builder's programs of a size store in
/// (`LVINUX_BVH_SIZE_COPY=1`, `crate::host::place::late_size_copy`).
static SIZE_PAGES: Mutex<std::collections::BTreeSet<u64>> = Mutex::new(std::collections::BTreeSet::new());

fn size_page(at: u64) {
    SIZE_PAGES.lock().unwrap_or_else(|e| e.into_inner()).insert(at / 4096);
}

/// Whether `[at, at + len)` lies in pages the builder's programs of a size
/// store in.
pub(crate) fn in_size_pages(at: u64, len: u64) -> bool {
    let pages = SIZE_PAGES.lock().unwrap_or_else(|e| e.into_inner());
    len > 0 && (at / 4096..=(at + len - 1) / 4096).all(|p| pages.contains(&p))
}

/// Whether one of `lists` asks for sizes.
pub(crate) fn asked_sizes<'a>(lists: impl Iterator<Item = &'a HostList>) -> bool {
    let mut lists = lists;
    let asked = sizes_wait() && lists.any(|l| l.used(SIZES));
    if asked {
        static TIMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = TIMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if n.is_power_of_two() || n.is_multiple_of(100) {
            tracing::info!(n, frame = crate::frame::current(), "submissions that ask for structures' sizes, waited for");
        }
    }
    asked
}

/// [`fill`] of a page stores by address do not reach.
fn close(entry: *mut u32, n: usize, offset: u64) {
    fill(entry, n | MEMORY_READ_ONLY as usize, offset);
}

/// A copy's offset no longer fits the directory entry's second dword (a
/// shader reads it as a signed 32-bit number): [`Memory::map`] windows the
/// copy at [`OFFSET_MOST`] and its pages from there on read zeros.
fn over_offset(len: u64) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        tracing::warn!(
            len,
            "title memory by address: a buffer's copy passes 2 GiB; pages past it read zeros"
        );
    });
}

/// The offset first: a shader that sees the number sees it too.
fn fill(entry: *mut u32, n: usize, offset: u64) {
    debug_assert!(offset < OFFSET_MOST, "a directory offset a shader reads as negative");
    // SAFETY: an entry of the directory, under the mutex.
    unsafe {
        entry.add(1).write_volatile(offset as u32);
        entry.write_volatile(n as u32 + 1);
    }
    crate::watch::owner_wrote(entry as usize, 8);
}

/// The bytes of a packed structure whose first two dwords these are: the
/// version (6) with the marks of a bottom level and of one that is packed,
/// and its size unpacked in 64-byte nodes.
fn packed_len(header: u64) -> Option<u64> {
    let (version, nodes) = (header as u32, header >> 32);
    let marks = version >> 16;
    // The header counts its nodes of 64 bytes without the last one: the
    // builder's own program of a structure's size stores one more.
    let len = (nodes + 1) * 64;
    (version & 0xFFFF == 6 && marks & 0x8100 == 0x8100 && nodes > 0 && len <= PACKED).then_some(len)
}

/// Puts what `title` holds into `ours` (what was last taken): the dwords that
/// differ. How many.
fn merge(title: &[u8; PIECE], ours: &mut [u8], never: bool) -> usize {
    if never {
        ours.copy_from_slice(title);
        return PIECE / 4;
    }
    if ours == title {
        return 0;
    }
    let mut changed = 0;
    for (t, o) in title.chunks_exact(4).zip(ours.chunks_exact_mut(4)) {
        if t != o {
            o.copy_from_slice(t);
            changed += 1;
        }
    }
    changed
}

/// Before a draw whose shader reads title memory by address: what its
/// root arguments name is made ready (`addresses`: its root views, of them
/// `written` those it writes; `constants`: its root constants, see the
/// module), every numbered copy
/// has its view in `heap`'s run and is brought up to date when `list` is
/// submitted. None if the host cannot hold it; the draw is then dropped.
pub(crate) fn ready(
    list: &HostList,
    heap: &HostHeap,
    addresses: &[u64],
    written: &[u64],
    constants: &[u32],
    use_: Use,
    threads: Option<[u32; 3]>,
) -> Option<Ready> {
    let _timed = timing::Timed::new(&timing::READY);
    let mut guard = take();
    if guard.is_none() {
        *guard = Memory::new();
    }
    let m = guard.as_mut()?;
    let frame = crate::frame::current();
    if m.frame != frame {
        m.frame = frame;
        m.refused.clear();
        // Claims a reset list dropped ([`Claim`]) give their pages back
        // before the fault budget is spent or the structures are looked at.
        m.drain_abandoned();
        m.take_faults();
        m.look_again();
        m.report();
        #[cfg(feature = "diagnostics")]
        m.trace.look(frame);
    }
    #[cfg(feature = "diagnostics")]
    if use_ != Use::Reads {
        m.trace.dispatch(frame, list, addresses, written, constants, threads);
    }
    let builds = use_ != Use::Reads;
    if builds && sizes_wait() && asks_size(written, constants, threads) {
        list.first_use(SIZES);
    }
    if builds && crate::host::place::by_address_sources() && asks_size(written, constants, threads) {
        size_page(written[0]);
    }
    while builds && m.free.len() < SPARE && m.pages.len() + m.free.len() < MOST && m.another() {}
    m.stats.uses[usize::from(builds)] += 1;
    // Once per list and page named: the builder dispatches hundreds of times
    // a frame with the same arguments.
    const READ: usize = usize::MAX - 0x6d;
    let named = |kind: usize, at: u64| list.first_use(usize::MAX - (kind << 26) - (at / PAGE) as usize);
    // A title address in two constants (low dword, then bits 32 to 39), or
    // in one in 256-byte units (the builder's alone). A constant that only
    // looks like one names memory nothing reads; one that is not the title's
    // memory is refused.
    let held = |m: &Memory| m.pages.len() as u64;
    let before = held(m);
    for (i, &c) in constants.iter().enumerate() {
        if let Some(&high) = constants.get(i + 1)
            && (1..=0x1F).contains(&high)
            && c >= 0x1_0000
        {
            let at = u64::from(c) | u64::from(high) << 32;
            if named(1, at) {
                m.ready(at, 1);
            }
        }
        if builds && (0x0100_0000..0x2000_0000).contains(&c) {
            let at = u64::from(c) << 8;
            if named(1, at) {
                m.ready(at, 1);
            }
        }
    }
    let mut came = [held(m) - before, 0, 0, 0];
    for &at in addresses.iter().filter(|&&a| a >= 1 << 32) {
        // (Several structures to a page.)
        let mut packed = false;
        // The pages claimed for the structure at `at` below: what its claim
        // gives up if its `land` never runs.
        let mut claimed = Vec::new();
        if builds
            && list.first_use(usize::MAX - (3 << 33) - (at >> 8) as usize)
            && crate::shadow::in_buffer(at, 1).is_none()
            && m.possible(at / PAGE)
        {
            // What it needs, as far as it is known now; the rest when the
            // list is submitted ([`Memory::land`]).
            if let Some((len, _)) = m.packed_at(at) {
                packed = true;
                for page in at / PAGE..=(at + len - 1) / PAGE {
                    let new = m.copy_of(page).is_none();
                    if m.map(page)
                        && let Some(held) = m.pages.get_mut(&page)
                    {
                        held.theirs |= new;
                        held.claims += 1;
                        claimed.push(page);
                    }
                }
                m.bring(at / PAGE, (at + len - 1) / PAGE + 1);
            }
            // The pages claimed above are the structure's until its `land`
            // adopts them. A list reset (or dropped) before its submission
            // drops this work, and with it the claim: one claim fewer on each
            // page, and those no other claim maps and no structure owns go
            // back when the dropped claim is drained
            // ([`Memory::drain_abandoned`]). A page another live list's
            // claim maps stays: that list's submission reads it.
            let claim = Claim { at, pages: claimed };
            list.defer_host(move || {
                let _timed = timing::Timed::new(&timing::LAND);
                if let Some(m) = take().as_mut() {
                    m.land(claim.at);
                }
            });
            m.bring_up(list);
        }
        if builds && written.contains(&at) && list.first_use(usize::MAX - (4 << 33) - (at >> 2 & 0x7FFF_FFFF) as usize) {
            if let Some((start, len)) = crate::shadow::in_buffer(at, 1)
                && len <= BACK
                && use_ == (Use::Builds { back: true })
                && list.first_use(usize::MAX - (5 << 33) - (start >> 2 & 0x7FFF_FFFF) as usize)
            {
                m.small(list, start, len);
            }
            m.opens(at);
            if !packed && crate::shadow::in_buffer(at, 1).is_none() {
                #[cfg(feature = "diagnostics")]
                {
                    let built = m.dump.built.entry(at).or_insert((frame, frame, 0));
                    (built.1, built.2) = (frame, built.2 + 1);
                }
                let before = held(m);
                m.ready(at, BUILT);
                came[1] += held(m).saturating_sub(before);
            }
        }
        if packed || !named(2, at) {
            continue;
        }
        let before = held(m);
        match crate::shadow::in_buffer(at, 1) {
            Some(_) => {
                m.ready(at, 1);
                m.named_in_upload(at);
                came[3] += held(m).saturating_sub(before);
            }
            None => {
                m.ready(at, if builds { VIEW } else { PAGE });
                came[2] += held(m).saturating_sub(before);
            }
        }
    }
    for (sum, n) in m.stats.came.iter_mut().zip(came) {
        *sum += n;
    }
    let key = std::ptr::from_ref(heap) as usize;
    let (base, made) = match m.heaps.get(&key) {
        Some(&run) => run,
        None => {
            // Held for the heap's life: not given back with a list's slots.
            let base = heap.dynamic(COPIES + 1)?;
            // Every slot of the run: a number shows no view of another kind.
            for n in 0..=COPIES {
                heap.null_raw_uav_at(base + n);
            }
            (base, 0)
        }
    };
    for (n, shadow) in m.copies.iter().enumerate().skip(made as usize) {
        let (_, len) = shadow.span();
        heap.raw_uav_at(base + 1 + n as u32, &shadow.buffer, 0, len);
    }
    m.heaps.insert(key, (base, m.copies.len() as u32));
    // Every copy by every list that has come to by-address memory, whoever
    // numbered it: an arena another list made while this one was being
    // recorded was brought up to date by that list's submission alone, which
    // may run after this one's (structures unpacked from zeros, and then
    // written over by the arena's first upload: in frames that stream much in
    // half of them, run light-8).
    let first_read = list.first_use(READ);
    if list.first_use(usize::MAX - (6 << 33) - m.copies.len()) {
        m.bring_up(list);
    }
    if first_read {
        list.keep(&m.faults.0);
        #[cfg(feature = "diagnostics")]
        m.dump(list, addresses);
    }
    #[cfg(feature = "diagnostics")]
    if use_ == Use::Reads {
        m.dump.walked(addresses);
    }
    let directory = &m.directory.1;
    Some(Ready {
        directory: directory.gpu(directory.span().0),
        faults: m.faults.2,
        base,
    })
}

/// Drops the per-heap slot record when its host view heap is released.
pub(crate) fn release_heap(key: usize) {
    let mut guard = MEMORY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(m) = guard.as_mut() {
        m.heaps.remove(&key);
    }
}

#[cfg(test)]
pub(crate) fn has_heap(key: usize) -> bool {
    let guard = MEMORY.lock().unwrap_or_else(|e| e.into_inner());
    guard.as_ref().is_some_and(|m| m.heaps.contains_key(&key))
}

/// `LVINUX_BVH_TRACE=1`: the sizes the builder is asked for (its program of
/// one thread that stores a structure's compacted size) and when title memory
/// has them, and the copies to a place of that size.
#[cfg(feature = "diagnostics")]
mod trace {
    use super::*;

    #[derive(Default)]
    pub(super) struct Trace {
        /// Frame, where the size goes, the structure, what title memory had.
        asked: Vec<(u64, u64, u64, u64)>,
        /// By structure, what its size was when last seen to change.
        sizes: HashMap<u64, (u64, u64)>,
        said: u32,
        /// By structure, where its compacted size was last asked to go.
        slots: HashMap<u64, u64>,
        /// The copies of the last frames to a place of a size seen: frame,
        /// where, how big (to find copies that land on each other).
        recent: std::collections::VecDeque<(u64, u64, u64)>,
        /// Since the last summary ([`Tally`]).
        tally: Tally,
    }

    /// What the copies to a place of the compacted size came to, summed
    /// over [`SUMMARY`] frames: the line "bvh trace summary" (not bounded by
    /// the per-event lines' count, so the whole run is seen).
    #[derive(Default)]
    struct Tally {
        since: u64,
        copies: u64,
        /// Copies of a structure whose size never came to title memory.
        unseen: u64,
        /// Copies made while the size's place held another value than the
        /// one that came: what the title read there was not the size.
        stale: u64,
        /// Copies that land on another copy of the same frame, or of the
        /// [`NEAR`] frames before, and the bytes written over.
        same: u64,
        near: u64,
        over: u64,
    }

    const SUMMARY: u64 = 600;
    const NEAR: u64 = 10;

    fn on() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("LVINUX_BVH_TRACE").is_some_and(|v| v == "1"))
    }

    fn value(at: u64) -> u64 {
        let mut b = [0u8; 8];
        crate::host::copy_mapped(b.as_mut_ptr(), at as *const u8, 8, false);
        u64::from_le_bytes(b)
    }

    impl Trace {
        fn say(&mut self, text: String) {
            self.said += 1;
            if self.said < 6000 {
                tracing::info!("bvh trace: {text}");
            }
        }

        pub(super) fn look(&mut self, frame: u64) {
            if !on() {
                return;
            }
            let mut gone = Vec::new();
            for i in 0..self.asked.len() {
                let (then, at, structure, was) = self.asked[i];
                let now = value(at);
                if now != was {
                    self.sizes.insert(structure, (now, frame));
                    gone.push(i);
                    self.say(format!("frame {frame}: size of {structure:#x} at {at:#x} asked in {then}: {was:#x} -> {now:#x}"));
                } else if frame > then + 60 {
                    gone.push(i);
                    self.say(format!("frame {frame}: size of {structure:#x} at {at:#x} asked in {then}: still {was:#x}"));
                }
            }
            for i in gone.into_iter().rev() {
                self.asked.swap_remove(i);
            }
            while self.recent.front().is_some_and(|r| r.0 + NEAR < frame) {
                self.recent.pop_front();
            }
            let t = &mut self.tally;
            if t.since == 0 {
                t.since = frame;
            } else if frame >= t.since + SUMMARY {
                tracing::info!(
                    "bvh trace summary: frames {}-{frame}: {} copies to a place of the compacted size, {} of a structure whose size never came, \
                     {} made while the size's place held another value (read stale), {} landing on a copy of the same frame and {} on one of the {NEAR} before \
                     ({} KB written over)",
                    t.since,
                    t.copies,
                    t.unseen,
                    t.stale,
                    t.same,
                    t.near,
                    t.over >> 10
                );
                self.tally = Tally { since: frame, ..Tally::default() };
            }
        }

        pub(super) fn dispatch(
            &mut self,
            frame: u64,
            list: &HostList,
            addresses: &[u64],
            written: &[u64],
            constants: &[u32],
            threads: Option<[u32; 3]>,
        ) {
            if !on() {
                return;
            }
            let _ = addresses;
            let list = std::ptr::from_ref(list) as usize & 0xFFFF_FFFF;
            if threads == Some([1, 1, 1])
                && let [lo, hi, mode, ..] = *constants
                && (1..=3).contains(&mode)
                && hi < 0x20
                && let Some(&at) = written.first()
                && crate::shadow::in_buffer(at, 1).is_some_and(|b| b.1 <= BACK)
            {
                let structure = u64::from(lo) | u64::from(hi) << 32;
                let was = value(at);
                self.say(format!("frame {frame} list {list:x}: asks mode {mode} of {structure:#x} to {at:#x}, there {was:#x}"));
                if mode == 1 {
                    self.asked.push((frame, at, structure, was));
                    self.slots.insert(structure, at);
                }
            } else if threads == Some([32, 1, 1])
                && let [from, to] = *written
                && [from, to].iter().all(|&a| a >= 1 << 32 && crate::shadow::in_buffer(a, 1).is_none())
            {
                let known = self.sizes.get(&from).copied();
                // The copies to a place of the compacted size (the third
                // constant 0xc in every run looked at).
                if constants.get(2) == Some(&0xc) {
                    let t = &mut self.tally;
                    t.copies += 1;
                    match known {
                        None => t.unseen += 1,
                        Some((size, _)) => {
                            if self.slots.get(&from).is_some_and(|&at| value(at) != size) {
                                t.stale += 1;
                            }
                            for &(then, there, len) in &self.recent {
                                // (The same place again is a structure made
                                // anew where it was: not one on another.)
                                let over = (to + size).min(there + len).saturating_sub(to.max(there));
                                if over > 0 && there != to {
                                    if then == frame {
                                        t.same += 1;
                                    } else {
                                        t.near += 1;
                                    }
                                    t.over += over;
                                }
                            }
                            self.recent.push_back((frame, to, size));
                        }
                    }
                }
                self.say(format!("frame {frame} list {list:x}: copies {from:#x} to {to:#x} constants {:x?}, its size was {known:x?}", &constants[..constants.len().min(4)]));
            }
        }
    }
}

/// `LVINUX_MEMORY_DUMP=<folder>`: when a file `go` appears there, the arenas
/// as the card holds them are copied out and written (`arena-<n>.bin`), with
/// `pages.txt` (title page, arena, offset) and the structures the walking
/// programs were given: to look at the structures offline.
#[cfg(feature = "diagnostics")]
mod dump {
    use super::*;

    #[derive(Default)]
    pub(super) struct Dump {
        walked: std::collections::BTreeSet<u64>,
        /// Views the builder was given to write outside buffers: the first
        /// and the last frame, how often.
        pub(super) built: std::collections::BTreeMap<u64, (u64, u64, u64)>,
        /// The frame it is written at, and the copies.
        due: Option<(u64, Vec<(ID3D12Resource, usize)>)>,
        done: bool,
    }

    impl Dump {
        pub(super) fn walked(&mut self, addresses: &[u64]) {
            if !self.done && self.walked.len() < 64 {
                self.walked.extend(addresses);
            }
        }
    }

    fn folder() -> Option<&'static std::path::PathBuf> {
        static FOLDER: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
        FOLDER.get_or_init(|| std::env::var_os("LVINUX_MEMORY_DUMP").map(Into::into)).as_ref()
    }

    fn turn(buffer: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
        D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    // SAFETY: the same pointer, not counted; the barrier is
                    // used while the buffer lives.
                    pResource: unsafe { std::mem::transmute_copy(buffer) },
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: before,
                    StateAfter: after,
                }),
            },
        }
    }

    impl Memory {
        /// At a list's first use: the copies are recorded into it.
        pub(super) fn dump(&mut self, list: &HostList, _: &[u64]) {
            let Some(folder) = folder() else { return };
            if let Some((due, _)) = &self.dump.due {
                if self.frame < *due {
                    return;
                }
                let copies = self.dump.due.take().map(|d| d.1).unwrap_or_default();
                let mut text = String::new();
                for a in &self.dump.walked {
                    text += &format!("walked {a:#x}\n");
                }
                for (a, (first, last, n)) in &self.dump.built {
                    text += &format!("built {a:#x} {first} {last} {n}\n");
                }
                for (a, p) in &self.packed {
                    text += &format!("packed {a:#x} {} {}\n", p.len, p.frame);
                }
                text += &format!("frame {}\n", self.frame);
                for (page, held) in &self.pages {
                    let arena = self.arenas.iter().position(|a| a.0 == held.copy).unwrap_or(usize::MAX);
                    let at = held.at - self.arenas[arena].1;
                    text += &format!("{:#x} {arena} {at:#x}\n", page * PAGE);
                }
                let _ = std::fs::write(folder.join("pages.txt"), text);
                for (n, (_, data)) in copies.iter().enumerate() {
                    // SAFETY: a mapping of an arena's bytes; the copies ran
                    // frames ago.
                    let bytes = unsafe { std::slice::from_raw_parts(*data as *const u8, ARENA as usize) };
                    let _ = std::fs::write(folder.join(format!("arena-{n}.bin")), bytes);
                }
                tracing::info!(arenas = copies.len(), "title memory by address: the arenas are written out");
                return;
            }
            if self.dump.done || !folder.join("go").exists() {
                return;
            }
            self.dump.done = true;
            let Some(host) = host() else { return };
            let mut copies = Vec::new();
            for &(n, _) in &self.arenas {
                let buffer = &self.copies[n].buffer;
                let Some((to, data)) = host.shared_buffer(ARENA) else { break };
                // SAFETY: an open list; live buffers of those sizes. The list
                // has not used the arena yet.
                unsafe {
                    crate::barstat::rb(&list.list, &[turn(buffer, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                    list.list.CopyBufferRegion(&to, 0, buffer, 0, ARENA);
                    crate::barstat::rb(&list.list, &[turn(buffer, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
                }
                list.keep(&to);
                copies.push((to, data as usize));
            }
            self.dump.due = Some((self.frame + 12, copies));
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn size_pages_are_recorded_and_found_by_the_page() {
        // (Addresses of their own: the pages are kept for the process.)
        assert!(!super::in_size_pages(0x7777_1000, 8));
        super::size_page(0x7777_1234);
        assert!(super::in_size_pages(0x7777_1230, 8));
        assert!(super::in_size_pages(0x7777_1000, 4096));
        assert!(!super::in_size_pages(0x7777_1ffc, 8));
        assert!(!super::in_size_pages(0x7777_1230, 0));
        super::size_page(0x7777_2000);
        assert!(super::in_size_pages(0x7777_1ffc, 8));
        assert!(!super::in_size_pages(0x7777_2ffc, 8));
    }

    use super::*;

    /// A timed call is counted once with its time, and taking the numbers
    /// leaves them at zero for the next line.
    #[test]
    fn timings_are_taken_once() {
        use std::sync::atomic::AtomicU64;
        static WHAT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
        drop(timing::Timed::new(&WHAT));
        {
            let _timed = timing::Timed::new(&WHAT);
            std::hint::black_box(0);
        }
        let (calls, _nanos) = timing::take(&WHAT);
        assert_eq!(calls, 2);
        assert_eq!(timing::take(&WHAT), (0, 0));
    }

    #[test]
    fn a_piece_takes_what_changed() {
        let mut title = [7u8; PIECE];
        let mut ours = vec![0u8; PIECE];
        assert_eq!(merge(&title, &mut ours, true), PIECE / 4);
        assert_eq!(ours, title);
        assert_eq!(merge(&title, &mut ours, false), 0);
        // A dword of it.
        title[41] = 8;
        assert_eq!(merge(&title, &mut ours, false), 1);
        assert_eq!(ours, title);
    }

    #[test]
    fn a_packed_structure_is_known_by_its_header() {
        let header = |version: u32, nodes: u32| u64::from(version) | u64::from(nodes) << 32;
        assert_eq!(packed_len(header(0x8102_0006, 0x9a1a)), Some(0x9a1b * 64));
        // Unpacked, a top level, another version, no size, too big.
        assert_eq!(packed_len(header(0x8002_0006, 0x9a1a)), None);
        assert_eq!(packed_len(header(0x0000_0006, 5)), None);
        assert_eq!(packed_len(header(0x8102_0007, 5)), None);
        assert_eq!(packed_len(header(0x8102_0006, 0)), None);
        assert_eq!(packed_len(header(0x8102_0006, 1 << 21)), None);
    }

    /// A packed structure replaced in place by a shorter one gives back the
    /// pages only the old one had: they leave `pages` and their places return
    /// to `free`, so the page budget and the arena places are recovered. The
    /// pages the new structure covers stay where they are (and no longer
    /// count an owner until `land` re-owns them), the pages given back are
    /// not in the book for a later `gone` to count again, and a structure
    /// that grows again at the address takes them from the free list.
    #[test]
    fn a_shorter_structure_gives_back_the_pages_it_alone_had() {
        let address = 1 << 32;
        let first = address / PAGE;
        let held = |n: u64| Held {
            at: 0x1000 * n as usize,
            copy: 0,
            taken: 0,
            looked: u64::MAX,
            born: 0,
            owners: 1,
            theirs: true,
            claims: 0,
        };
        // Four pages, all of them the old structure's alone, each with a
        // place in its arena.
        let mut pages: HashMap<u64, Held> = (0..4).map(|n| (first + n, held(n))).collect();
        let owned = [first, first + 1, first + 2, first + 3];
        let mut free = Vec::new();
        // `land` replaces it with a structure two pages long: the two pages
        // past the new structure's last one are only the old one's.
        let gone = let_go(&mut pages, &mut free, address, 4 * PAGE, &owned, Some(first + 1));
        assert_eq!(gone, [first + 2, first + 3]);
        assert_eq!(free, [(0, 0x2000), (0, 0x3000)]);
        assert!(!pages.contains_key(&(first + 2)) && !pages.contains_key(&(first + 3)));
        // The pages the new structure covers are still held (with no owner
        // until `land` re-owns them), as it takes them where they are.
        for page in first..=first + 1 {
            let held = pages.get(&page).expect("the new structure's page stays");
            assert_eq!((held.owners, held.theirs), (0, true));
            pages.get_mut(&page).expect("kept").owners += 1;
        }
        // A structure that grows again at the address takes the two pages it
        // no longer has from the free list (`land`'s `place`) and owns them.
        for page in first + 2..=first + 3 {
            let (copy, at) = free.pop().expect("the page's place came back");
            pages.insert(page, Held { at, copy, taken: 0, looked: u64::MAX, born: 0, owners: 1, theirs: true, claims: 0 });
        }
        assert!(free.is_empty());
        // A later `gone` of the structure gives back exactly its four pages:
        // the pages given back before are not in the book to be counted or
        // underflowed again.
        let gone = let_go(&mut pages, &mut free, address, 4 * PAGE, &owned, None);
        assert_eq!(gone, [first, first + 1, first + 2, first + 3]);
        assert!(pages.is_empty());
        assert_eq!(free.len(), 4);
    }

    /// A page of a structure's range that `land` could not give a place (its
    /// free list was empty, or the page was not there at submission) is not
    /// its own: it counted no owner on it, so its departure must not count
    /// one off, and another structure holding the page keeps it. The old
    /// range walk gave that page back while the other structure was live,
    /// and an in-place replacement left one owner where there were two.
    #[test]
    fn a_page_a_structure_could_not_place_is_not_its_own() {
        let address = 1 << 32;
        let first = address / PAGE;
        let held = |n: u64| Held {
            at: 0x1000 * n as usize,
            copy: 0,
            taken: 0,
            looked: u64::MAX,
            born: 0,
            owners: 1,
            theirs: true,
            claims: 0,
        };
        // Structure A landed over first..=first+2; first+1 had no place then,
        // so only the other two are its own. B later took first+1 and holds
        // it alone.
        let owned = [first, first + 2];
        let three = || {
            let mut pages = HashMap::new();
            for n in 0..3 {
                pages.insert(first + n, held(n));
            }
            pages
        };
        let mut pages = three();
        let mut free = Vec::new();
        // A streams out: its two pages go back, B's page is not touched.
        let gone = let_go(&mut pages, &mut free, address, 3 * PAGE, &owned, None);
        assert_eq!(gone, [first, first + 2]);
        assert_eq!(free.len(), 2);
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[&(first + 1)].owners, 1, "B's page keeps its owner");

        // A′ replaces A in place over the same pages: A's own two are given
        // up but stay for A′, and B's page takes A′'s owner beside B's (the
        // old walk left the true two at one).
        let mut pages = three();
        let mut free = Vec::new();
        let gone = let_go(&mut pages, &mut free, address, 3 * PAGE, &owned, Some(first + 2));
        assert_eq!(gone, [], "the pages A′ covers stay where they are");
        // `land` re-owns what the new structure covers; B's page is already
        // held, so it takes an owner without a place.
        for page in first..=first + 2 {
            pages.get_mut(&page).expect("covered").owners += 1;
        }
        assert_eq!(pages[&(first + 1)].owners, 2, "A′ and B each own B's page");
        // A′ leaves first: one owner remains, and the page stays for B.
        let both = [first, first + 1, first + 2];
        let gone = let_go(&mut pages, &mut free, address, 3 * PAGE, &both, None);
        assert_eq!(gone, [first, first + 2]);
        assert_eq!(pages.get(&(first + 1)).expect("B's page").owners, 1);
        // B leaves: only now does the page go back.
        let gone = let_go(&mut pages, &mut free, address, 3 * PAGE, &[first + 1], None);
        assert_eq!(gone, [first + 1]);
        assert!(pages.is_empty());
        assert_eq!(free.len(), 3);
    }

    /// A claim given up gives back the pages it alone mapped: the one held
    /// for structures alone (`theirs`), owned by none, and mapped by no other
    /// claim leaves the book and its place returns to `free`; a page a
    /// structure owns, one another use holds (`theirs` clear, as a fault's
    /// page), and one past the claim stay. (Sabotage: drop `held.claims == 0`
    /// from [`release_claims`] and a page another live claim maps is given
    /// back; drop `owners == 0 && theirs` and "the claimed page leaves the
    /// book" fails.)
    #[test]
    fn a_claim_given_up_gives_its_pages_back() {
        let address = 1 << 32;
        let first = address / PAGE;
        let held = |n: u64, owners: u32, theirs: bool, claims: u32| Held {
            at: 0x1000 * n as usize,
            copy: 0,
            taken: 0,
            looked: u64::MAX,
            born: 0,
            owners,
            theirs,
            claims,
        };
        let mut pages = HashMap::new();
        pages.insert(first, held(0, 0, true, 1)); // claimed, never adopted
        pages.insert(first + 1, held(1, 1, true, 1)); // a structure's own
        pages.insert(first + 2, held(2, 0, false, 1)); // a fault's page
        pages.insert(first + 3, held(3, 0, true, 0)); // past the claim
        let mut free = Vec::new();
        let gone = release_claims(&mut pages, &mut free, &[first, first + 1, first + 2]);
        assert_eq!(gone, [first], "the claimed page leaves the book");
        assert!(!pages.contains_key(&first), "and is not in it");
        assert_eq!(free, [(0, 0)], "and its place goes back");
        for page in first + 1..=first + 3 {
            assert!(pages.contains_key(&page), "another use keeps its page");
        }
        // A structure whose length was never known claims nothing: no pages,
        // nothing given back.
        assert!(release_claims(&mut pages, &mut free, &[]).is_empty());
    }

    /// Two lists claim the same address; the first is reset before its
    /// submission, the second is submitted. The dead claim's drain must not
    /// give back the pages the live claim still maps: its submission reads
    /// them — when the header no longer decodes as packed, `land` takes the
    /// title's current bytes into them, and a release would clear the
    /// directory entries it reads (it would read zeros). Only the second
    /// claim's death gives them back. (Sabotage: drop `held.claims == 0` from
    /// [`release_claims`] and the live claim's page is given back under it:
    /// "the live claim keeps its page" fails.)
    #[test]
    fn a_dead_claims_pages_survive_while_another_claim_maps_them() {
        let first = (1u64 << 32) / PAGE;
        let mut pages = HashMap::new();
        pages.insert(first, Held {
            at: 0,
            copy: 0,
            taken: 0,
            looked: u64::MAX,
            born: 0,
            owners: 0,
            theirs: true,
            claims: 2, // both lists claimed it
        });
        let mut free = Vec::new();
        // The reset list's claim is drained first: the page stays, its place
        // is not free, and the submission still reads it.
        let gone = release_claims(&mut pages, &mut free, &[first]);
        assert!(gone.is_empty(), "the live claim's page is not given back");
        assert_eq!(pages[&first].claims, 1, "one claim is left on it");
        assert!(free.is_empty(), "its place is not free");
        assert!(pages.contains_key(&first), "the live claim keeps its page");
        // The submitted list's claim is given up after its `land`: only then
        // does the page no claim maps go back.
        assert_eq!(release_claims(&mut pages, &mut free, &[first]), [first]);
        assert!(pages.is_empty());
        assert_eq!(free, [(0, 0)]);
    }

    /// A structure's `gone` keeps a page another claim still maps: the list
    /// that recorded the dispatch may land after the title stopped naming the
    /// structure, and its submission reads the page. The page leaves when
    /// that claim is given up. (Sabotage: drop `held.claims == 0` from
    /// [`let_go`] and the page is given back while the claim is live.)
    #[test]
    fn a_structures_gone_keeps_a_page_another_claim_maps() {
        let address = 1u64 << 32;
        let first = address / PAGE;
        let mut pages = HashMap::new();
        pages.insert(first, Held {
            at: 0,
            copy: 0,
            taken: 0,
            looked: u64::MAX,
            born: 0,
            owners: 1,
            theirs: true,
            claims: 1,
        });
        let mut free = Vec::new();
        let gone = let_go(&mut pages, &mut free, address, PAGE, &[first], None);
        assert!(gone.is_empty(), "the claim's page stays for its submission");
        assert_eq!(pages[&first].owners, 0, "the structure's owner is counted off");
        assert!(free.is_empty());
        // The claim is given up: only now does the page go back.
        assert_eq!(release_claims(&mut pages, &mut free, &[first]), [first]);
        assert!(pages.is_empty());
        assert_eq!(free, [(0, 0)]);
    }

    /// A page `ready` mapped after a structure landed — one `land` found no
    /// place for when it did — is the structure's: one owner more and its
    /// place in `owned`, kept in page order around the pages it already has.
    /// A page it owns already is not counted twice, a page past its range is
    /// not touched, and one no use holds gives no owner. (Sabotage: drop the
    /// `packed.owned.insert(at, page)` from `adopt_pages` and "the page is
    /// adopted" fails.)
    #[test]
    fn a_page_mapped_after_a_structure_landed_is_adopted_by_it() {
        let address = 1 << 32;
        let first = address / PAGE;
        let held = |n: u64, owners: u32, theirs: bool| Held {
            at: 0x1000 * n as usize,
            copy: 0,
            taken: 0,
            looked: u64::MAX,
            born: 0,
            owners,
            theirs,
            claims: 0,
        };
        let mut pages = HashMap::new();
        pages.insert(first, held(0, 1, true)); // its own already
        pages.insert(first + 1, held(1, 0, true)); // the hole, mapped since
        pages.insert(first + 2, held(2, 1, true)); // its own already
        pages.insert(first + 3, held(3, 0, true)); // past the structure
        let mut packed = Packed { frame: 0, len: 3 * PAGE, header: 0, owned: vec![first, first + 2] };
        assert_eq!(adopt_pages(&mut pages, &mut packed, address), 1);
        assert_eq!(packed.owned, [first, first + 1, first + 2], "in page order");
        assert_eq!(pages[&(first + 1)].owners, 1, "the page is adopted");
        assert_eq!(pages[&first].owners, 1, "a page it owns is not counted twice");
        assert_eq!(pages[&(first + 3)].owners, 0, "a page past it is not its");
        // A hole nothing holds gives no owner (there is none to count on).
        let mut packed = Packed { frame: 0, len: 2 * PAGE, header: 0, owned: vec![first] };
        pages.remove(&(first + 1));
        assert_eq!(adopt_pages(&mut pages, &mut packed, address), 0);
        assert_eq!(packed.owned, [first]);
    }

    /// A structure named again after many frames is still the structure that
    /// owns what it placed: a page `ready` mapped since it landed (one
    /// `place` had no room for when it did) is adopted on the later re-land
    /// too, and `gone` gives it back. The old quick-adopt path only adopted
    /// within an eight-frame window (`known.frame + 8 >= frame`); a re-land
    /// nine frames later left the hole held, and `gone` never gave it back.
    /// (Sabotage: put the eight-frame condition back around
    /// `adopt_pages` in [`known_again`] and "the hole is adopted" fails, and
    /// "gone gives every page back" with it.)
    ///
    /// `Memory::new` needs the D3D12 host (`host()`, `upload::reserve`,
    /// `shadow::by_address`), so a test cannot build one; this drives
    /// [`known_again`], which `land` calls, and [`let_go`], which `gone`
    /// calls — the real decision and release code.
    #[test]
    fn a_reland_after_a_gap_adopts_a_page_mapped_since_and_gone_gives_it_back() {
        let address = 1 << 32;
        let first = address / PAGE;
        let header = 0x8102_0006_0000_9a1a;
        let held = |n: u64, owners: u32| Held {
            at: 0x1000 * n as usize,
            copy: 0,
            taken: 0,
            looked: u64::MAX,
            born: 0,
            owners,
            theirs: true,
            claims: 0,
        };
        // The structure landed at frame 0 with first+1 unplaceable (`owned`
        // does not name it); `ready` mapped the hole since, and the title
        // named the structure again at frame 9.
        let mut pages = HashMap::new();
        pages.insert(first, held(0, 1));
        pages.insert(first + 1, held(1, 0));
        pages.insert(first + 2, held(2, 1));
        let mut packed = HashMap::new();
        packed.insert(address, Packed { frame: 0, len: 3 * PAGE, header, owned: vec![first, first + 2] });
        assert_eq!(known_again(&mut packed, &mut pages, address, header, 9), Known::Again);
        assert_eq!(packed[&address].frame, 9, "the structure is marked named this frame");
        assert_eq!(packed[&address].owned, [first, first + 1, first + 2], "the hole is adopted, in page order");
        assert_eq!(pages[&(first + 1)].owners, 1, "and counted");
        // Streamed out: `gone` gives back every page its `owned` names, the
        // adopted one included — nothing stays held for nothing.
        let packed = packed.remove(&address).expect("known");
        let mut free = Vec::new();
        let gone = let_go(&mut pages, &mut free, address, packed.len, &packed.owned, None);
        assert_eq!(gone, [first, first + 1, first + 2], "gone gives every page back");
        assert!(pages.is_empty());
        assert_eq!(free.len(), 3);
        // A header that differs is another structure; an address nothing
        // knows is new.
        let mut packed = HashMap::new();
        packed.insert(address, Packed { frame: 0, len: 3 * PAGE, header, owned: Vec::new() });
        assert_eq!(known_again(&mut packed, &mut pages, address, header ^ 1, 10), Known::Other);
        assert_eq!(known_again(&mut packed, &mut pages, address + PAGE, header, 10), Known::None);
    }

    #[test]
    fn fault_budget_and_switch_have_sane_defaults() {
        assert_eq!(fault_pages(None), 16 << 10);
        assert_eq!(fault_pages(Some(" 2 ")), 32);
        assert_eq!(fault_pages(Some("0")), 16 << 10);
        assert_eq!(fault_pages(Some("nope")), 16 << 10);
        assert!(recycle_faults(None));
        assert!(recycle_faults(Some("1")));
        assert!(!recycle_faults(Some(" 0 ")));
    }

    #[test]
    fn the_oldest_idle_fault_pages_go_back_first() {
        let mut held = Faults::default();
        for page in 1..=4 {
            held.add(page);
        }
        let gone = held.retire(2, |page| page == 2);
        assert_eq!(gone, [1, 3]);
        assert_eq!(held.len(), 2);
        assert!(held.live.contains(&2) && held.live.contains(&4));

        // A page given back with its packed structure is not counted twice.
        held.forgot(4);
        held.add(5);
        let gone = held.retire(1, |page| page == 5);
        assert_eq!(gone, [2]);
        assert_eq!(held.len(), 1);
        assert!(held.live.contains(&5));
    }

    /// The decision table of the two tables `land` asks before `committed`
    /// (page states -> probe result). What they cannot prove falls through to
    /// Windows; what they prove is answered without reading the page.
    #[test]
    fn the_page_tables_answer_only_what_they_prove() {
        // Working set: all 16 kernel pages physically present -> committed
        // (only bit 0 is looked at).
        assert!(working_set_proves(true, &[1, 1, 1, 1]));
        assert!(working_set_proves(true, &[0b1, 0b11, 0b101, 0b1]));
        // One trimmed: a committed page may be trimmed, and a reserved one
        // looks the same, so nothing is proved and `committed` is asked.
        assert!(!working_set_proves(true, &[0b1, 0b10]));
        // The query failed: the buffer is not evidence.
        assert!(!working_set_proves(false, &[0b1, 0b1]));
        // No pages: nothing proved.
        assert!(!working_set_proves(true, &[]));
        // Views: a page shown whole by views of physical pages is committed
        // there; a hole, no view, or no bytes proves nothing.
        assert!(shown_commits(Some(PAGE), PAGE as usize));
        assert!(!shown_commits(Some(PAGE - KERNEL_PAGE as u64), PAGE as usize));
        assert!(!shown_commits(None, PAGE as usize));
        assert!(!shown_commits(Some(PAGE), 0));
    }

    /// Real page states: a committed page whose kernel pages were touched is
    /// there without a byte being read to find out; a reserved one is not,
    /// and neither is a decommitted one. The decommitted page stays inside
    /// the test's reservation: a released address could be allocated by a
    /// parallel test between the free and the assert (the allocator is
    /// process-wide and the tests run in parallel), and a range still
    /// reserved cannot.
    #[test]
    fn a_committed_page_is_there_and_a_reserved_one_is_not() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_DECOMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        // One reservation of two 64 KiB pages (VirtualAlloc's granularity):
        // the first committed and made resident, the second left reserved.
        // SAFETY: our own reservation of two pages.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 2 * PAGE as usize, MEM_RESERVE, PAGE_READWRITE) } as *mut u8;
        assert!(!base.is_null());
        // SAFETY: committing the first page of our reservation.
        assert_eq!(unsafe { VirtualAlloc(base.cast(), PAGE as usize, MEM_COMMIT, PAGE_READWRITE) } as *mut u8, base);
        let committed = base;
        // SAFETY: the second page of our reservation, still reserved.
        let reserved = unsafe { base.add(PAGE as usize) };
        for i in 0..KERNEL_PAGES {
            // SAFETY: inside our committed page.
            unsafe { committed.add(i * KERNEL_PAGE).write_volatile(1) };
        }
        let there = |at: *mut u8| page_there(at as usize as u64 / PAGE);
        assert!(there(committed));
        assert!(!there(reserved));
        // Decommitted inside the reservation: not there, and no parallel
        // allocation can take its address while the reservation lives.
        // SAFETY: our own committed page, whole.
        assert_ne!(unsafe { VirtualFree(committed.cast(), PAGE as usize, MEM_DECOMMIT) }, 0);
        assert!(!there(committed));
        // SAFETY: our own reservation, released whole.
        assert_ne!(unsafe { VirtualFree(base.cast(), 0, MEM_RELEASE) }, 0);
    }
}
