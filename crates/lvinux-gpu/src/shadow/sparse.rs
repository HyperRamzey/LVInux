//! Windows of title memory in the card's memory, tile by tile.
//!
//! A window outside buffers (`shadow.rs` `made_window`) is title memory that
//! draws take vertices, indices and constants from. Its copy was a committed
//! buffer of its whole size: in the card's memory while the room kept for
//! windows lasted ([`super::window_card_most`]), in the PC's memory after
//! that, where every read of a shader crosses the bus. Probe7 (2026-11-30):
//! 718 to 734 windows of 3,020 to 3,100 MB, 499 to 515 of them (2,104 to
//! 2,184 MB) in the PC's memory, and of all their bytes 1,138 to 1,162 MB
//! that an ask can reach at all: the title maps this memory one 64 KiB page
//! at a time, and most of a window's cell is not mapped or lies below every
//! ask.
//!
//! Ported from `0xA110C/VIctory-fork-Reupload`
//! `crates/victory-gpu/src/sparse.rs` @77a41ca (fxceless fork rebased on
//! trustno1 `959dcaf`), whose probe on its own PC's card with the validation
//! layer on found: tier 4; a reserved buffer costs none of the card's
//! memory; tiles hold what is copied into them and tiles without memory read
//! zeros; a draw takes its vertex buffer, index buffer and root constant
//! buffer from a given tile; one mapping call for a window's 64 tiles takes
//! 0.15 ms. This port has not been run against our title (no launch this
//! wave), so the win is expected, not measured.
//!
//! The shape. A window's card side is a reserved buffer
//! (`CreateReservedResource`) of the window's size: the same key, the same
//! address arithmetic, no memory. A 64 KiB tile of it is given a tile of a
//! pooled 64 MiB `D3D12_HEAP_TYPE_DEFAULT` heap (`ALLOW_ONLY_BUFFERS`) when
//! a send first brings it bytes that are not zero, and gives it back when a
//! send brings the whole tile as zeros (the title unmapped the page: a
//! refresh reads memory that is not there as zeros). A tile without memory
//! reads zeros, which is what the committed buffer held there
//! (`D3D12_TILED_RESOURCES_TIER_2`: "Reading from NULL-mapped tiles treat
//! that sampled value as zero. Writes to NULL-mapped tiles are discarded").
//! So every send into a tile this module unmaps must also be dropped from
//! the send, and a tile a shader may write must have memory before the
//! submission that declared it runs: a store into a tile without memory is
//! discarded.
//!
//! Stage 1, and what is deliberately not here. The CPU's side, the
//! refreshes, the dirty lists and the sends are exactly today's: the CPU
//! side ([`super::Card::staging`]) is what the sends copy from, and a tile
//! that gets memory has the bytes beside the sent ranges set to zero on it
//! first (it held zeros until now, and its new memory holds what its last
//! owner left). The reference's `VICTORY_WINDOWS_DIRECT` — no CPU side at
//! all, the send reading title memory into memory of its own — is the
//! follow-up, as is `host::keep_first`'s residency priority for the pool's
//! heaps; neither is in this port.
//!
//! The order on the queue. [`plan_entry`] is called from
//! [`super::card_dirty`], on the thread that prepares a submission, as the
//! ranges that go up are taken and before the list that copies them is
//! recorded: its `UpdateTileMappings` calls are ahead of that list on the
//! queue, and every earlier submission's lists are ahead of them. The tiles
//! shaders may write are noted by [`Tiles::want`] from [`super::Shadow::writing`]
//! (the same prepare, before `card_dirty`), and become `whole` plans there.
//!
//! Not for a window that was placed over title memory
//! (`crate::inplace`/`crate::port`, `native_stretch`) or for one in card
//! memory the CPU maps: those return before [`super::made_window`] reaches
//! this module. Tile mappings into an address-opened heap remove the device
//! (`crate::inplace`'s module doc), so the two paths must not meet; this
//! module only ever maps tiles into the pool's own heaps.
//!
//! `LVINUX_WINDOWS_SPARSE=1` (off by default; on only for exactly "1"),
//! and a card that reads zeros from tiles without memory (tiled resources
//! tier 2 or more). Off, nothing here runs: no reserved buffer is made, no
//! heap is created, and a window's size and accounting are today's.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use windows::Win32::Graphics::Direct3D12::*;

use super::Shadow;
use crate::host::host;

/// The card's tile.
pub(crate) const TILE: usize = 64 << 10;

/// Tiles in one heap of the pool (64 MiB).
const HEAP_TILES: u32 = 1024;

/// Now, or since the start: windows made this way that are alive; the bytes
/// of the tiles they hold; tiles given so far; tiles taken back so far;
/// mapping calls; their microseconds; the bytes of the pool's heaps; tiles
/// that could not be had (their bytes wait for the next submission); the
/// bytes of the windows alive; the tiles of the windows alive that shaders
/// may write (they keep their memory).
pub(crate) static STATS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];

/// Whether a tier and the switch make windows tile by tile. Pure, so the
/// gate can be tested with no device. (`D3D12_FEATURE_DATA_D3D12_OPTIONS::
/// TiledResourcesTier` reports an `i32` in this `windows` crate.)
fn decided(asked: bool, tier: Option<i32>) -> bool {
    asked && tier.is_some_and(|tier| tier >= 2)
}

/// Whether windows are made this way: the switch (`asked_for!`: on only for
/// exactly "1"), and a card that reads zeros from tiles without memory
/// (tiled resources tier 2 or more). The answer is kept for the process, but
/// only once it is the card's: asked before the device is there (a window of
/// title memory may be made that early), it says no without keeping that,
/// so the first window made after the device asks again. One `info!` line
/// with the tier and the decision.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    if let Some(&on) = ON.get() {
        return on;
    }
    let asked = crate::asked_for!("LVINUX_WINDOWS_SPARSE");
    if !asked {
        return *ON.get_or_init(|| false);
    }
    let Some(host) = host() else {
        return false;
    };
    if !host.card_ready() {
        return false;
    }
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    // SAFETY: a plain query into a struct of its own size.
    let queried = unsafe {
        host.device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS,
            (&raw mut options).cast(),
            size_of_val(&options) as u32,
        )
    };
    if queried.is_err() {
        return false;
    }
    let tier = options.TiledResourcesTier.0;
    let on = decided(asked, Some(tier));
    tracing::info!(
        tier,
        on,
        "windows of title memory take the card's memory tile by tile (LVINUX_WINDOWS_SPARSE=1)"
    );
    *ON.get_or_init(|| on)
}

/// A buffer of `size` bytes without memory for a window made tile by tile:
/// the same key and address arithmetic as the committed one, none of the
/// card's memory until [`plan_entry`] gives tiles. `None` (made whole, as
/// before) if the card refuses one.
pub(crate) fn card_for(size: u64) -> Option<ID3D12Resource> {
    let host = host()?;
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation; a buffer has no clear value.
    let asked = unsafe {
        host.device
            .CreateReservedResource(&desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made)
    };
    match (asked, made) {
        (Ok(()), Some(buffer)) => Some(buffer),
        (asked, _) => {
            static SAID: AtomicU64 = AtomicU64::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 4 {
                if let Err(e) = asked {
                    tracing::warn!(error = %e, size, "no buffer without memory for a window of title memory: made whole, as before");
                } else {
                    tracing::warn!(size, "no buffer without memory for a window of title memory: made whole, as before");
                }
            }
            None
        }
    }
}

/// One heap of the pool: which of its tiles are taken.
struct Heap {
    heap: ID3D12Heap,
    taken: [u64; (HEAP_TILES / 64) as usize],
    count: u32,
}

// SAFETY: a heap of the device, named only in queue and device calls, which
// any thread may make; the rest is plain numbers behind `POOL`'s lock.
unsafe impl Send for Heap {}

/// The pool's heaps by place; a place is empty after its heap went back to
/// the card.
static POOL: Mutex<Vec<Option<Heap>>> = Mutex::new(Vec::new());

/// Up to `count` tiles, each (place of its heap, tile in it), from the
/// lowest places first so that the highest heaps empty; fewer if the card
/// gives no more heaps.
fn take(device: &ID3D12Device, count: usize) -> Vec<(u32, u32)> {
    let mut out = Vec::with_capacity(count);
    let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
    while out.len() < count {
        let place = match pool.iter().position(|h| h.as_ref().is_some_and(|h| h.count < HEAP_TILES)) {
            Some(place) => place,
            None => {
                let desc = D3D12_HEAP_DESC {
                    SizeInBytes: u64::from(HEAP_TILES) * TILE as u64,
                    Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                    Alignment: 0,
                    Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
                };
                let mut made: Option<ID3D12Heap> = None;
                // SAFETY: plain creation; the out pointer is ours.
                if let Err(e) = unsafe { device.CreateHeap::<ID3D12Heap>(&raw const desc, &raw mut made) } {
                    static SAID: AtomicU64 = AtomicU64::new(0);
                    if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
                        tracing::warn!(error = %e, "no heap for the tiles of windows of title memory: their bytes wait for the next submission");
                    }
                    break;
                }
                let Some(heap) = made else {
                    break;
                };
                STATS[6].fetch_add(u64::from(HEAP_TILES) * TILE as u64, Ordering::Relaxed);
                let fresh = Heap { heap, taken: [0; (HEAP_TILES / 64) as usize], count: 0 };
                match pool.iter().position(Option::is_none) {
                    Some(place) => {
                        pool[place] = Some(fresh);
                        place
                    }
                    None => {
                        pool.push(Some(fresh));
                        pool.len() - 1
                    }
                }
            }
        };
        let Some(h) = pool[place].as_mut() else {
            break;
        };
        while out.len() < count && h.count < HEAP_TILES {
            let Some(word) = h.taken.iter().position(|&w| w != u64::MAX) else {
                break;
            };
            let bit = h.taken[word].trailing_ones();
            h.taken[word] |= 1 << bit;
            h.count += 1;
            out.push((place as u32, word as u32 * 64 + bit));
        }
    }
    out
}

/// Gives `tiles` (place, tile) back; a heap with no tile taken goes back to
/// the card unless it is the pool's only one. Called when the mapping that
/// showed them is gone from the queue's point of view: after the call that
/// took them from their window, or when the window's copy is dropped
/// (nothing on the card reads through it any more, as for any host buffer
/// that is dropped).
fn give_back(tiles: &[(u32, u32)]) {
    let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
    for &(place, tile) in tiles {
        let Some(Some(h)) = pool.get_mut(place as usize) else {
            continue;
        };
        let (word, bit) = ((tile / 64) as usize, tile % 64);
        if h.taken[word] >> bit & 1 != 0 {
            h.taken[word] &= !(1 << bit);
            h.count -= 1;
        }
        if h.count == 0 && pool.iter().flatten().count() > 1 {
            pool[place as usize] = None;
            STATS[6].fetch_sub(u64::from(HEAP_TILES) * TILE as u64, Ordering::Relaxed);
        }
    }
}

fn heap_at(place: u32) -> Option<ID3D12Heap> {
    let pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
    pool.get(place as usize)?.as_ref().map(|h| h.heap.clone())
}

/// The tiles of one window.
pub(crate) struct Tiles {
    /// Per tile of the buffer: 0 without memory, else 1 + place *
    /// `HEAP_TILES` + tile.
    slots: Mutex<Vec<u32>>,
    /// The bytes of the tiles it holds.
    given: AtomicU64,
    /// Per tile: shaders may write it, so it has memory from the next
    /// submission on and keeps it.
    kept: Mutex<Vec<bool>>,
    /// Whether a tile of `kept` has no memory yet.
    wanting: AtomicBool,
    /// The buffer's bytes.
    bytes: usize,
}

/// The windows with a tile shaders may write that has no memory yet
/// ([`Tiles::want`]), for the next [`plan_entry`].
static WANTING: Mutex<Vec<Weak<Shadow>>> = Mutex::new(Vec::new());

impl Tiles {
    pub(crate) fn new(bytes: u64) -> Tiles {
        STATS[0].fetch_add(1, Ordering::Relaxed);
        STATS[8].fetch_add(bytes, Ordering::Relaxed);
        Tiles {
            slots: Mutex::new(vec![0; (bytes as usize).div_ceil(TILE)]),
            given: AtomicU64::new(0),
            kept: Mutex::new(vec![false; (bytes as usize).div_ceil(TILE)]),
            wanting: AtomicBool::new(false),
            bytes: bytes as usize,
        }
    }

    /// Shaders may write offsets `[from, to)` of the window `shadow` (whose
    /// tiles these are): those tiles get memory before the next submission
    /// runs, and keep it. Called when the range is declared, by the thread
    /// that records ([`Shadow::writing`]).
    pub(crate) fn want(&self, shadow: &Arc<Shadow>, from: usize, to: usize) {
        let to = to.min(self.bytes);
        if from >= to {
            return;
        }
        let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        let mut new = 0u64;
        for tile in from / TILE..to.div_ceil(TILE) {
            if !std::mem::replace(&mut kept[tile], true) {
                new += 1;
            }
        }
        if new > 0 {
            STATS[9].fetch_add(new, Ordering::Relaxed);
            if !self.wanting.swap(true, Ordering::AcqRel) {
                WANTING.lock().unwrap_or_else(|e| e.into_inner()).push(Arc::downgrade(shadow));
            }
        }
    }

    /// The bytes of the card's memory its tiles hold.
    pub(crate) fn given_bytes(&self) -> u64 {
        self.given.load(Ordering::Relaxed)
    }
}

impl Drop for Tiles {
    fn drop(&mut self) {
        let slots = self.slots.get_mut().unwrap_or_else(|e| e.into_inner());
        let held: Vec<(u32, u32)> = slots.iter().filter(|&&s| s != 0).map(|&s| ((s - 1) / HEAP_TILES, (s - 1) % HEAP_TILES)).collect();
        give_back(&held);
        STATS[0].fetch_sub(1, Ordering::Relaxed);
        STATS[1].fetch_sub(held.len() as u64 * TILE as u64, Ordering::Relaxed);
        STATS[8].fetch_sub(self.bytes as u64, Ordering::Relaxed);
        let kept = self.kept.get_mut().unwrap_or_else(|e| e.into_inner());
        STATS[9].fetch_sub(kept.iter().filter(|&&k| k).count() as u64, Ordering::Relaxed);
    }
}

/// What a send does to a window's tiles.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    /// Tiles that get memory, in order.
    pub(crate) give: Vec<u32>,
    /// Tiles whose memory goes back, in order.
    pub(crate) back: Vec<u32>,
    /// Offsets of the CPU's side to fill with zeros first: what lies beside
    /// the sent bytes in a tile that gets memory (it held zeros until now,
    /// and its new memory holds what its last owner left).
    pub(crate) zero: Vec<(usize, usize)>,
    /// The offsets that go up, in order and joined.
    pub(crate) send: Vec<(usize, usize)>,
    /// The same before joining: each a piece of one range, or the whole of
    /// a tile that gets memory.
    pub(crate) parts: Vec<(usize, usize)>,
}

/// The plan for a send of `ranges` (offsets, in order, joined) to a window
/// of `bytes` bytes. `has(tile)`: the tile has memory. `zeros(from, to)`:
/// the CPU's side holds only zeros there. `keep(tile)`: shaders may write
/// the tile, which must have memory and keep it. `whole`: a tile to keep
/// may have none yet, so every tile is looked at, not only those of the
/// ranges.
pub(crate) fn plan(
    ranges: &[(usize, usize)],
    bytes: usize,
    whole: bool,
    has: &dyn Fn(u32) -> bool,
    zeros: &dyn Fn(usize, usize) -> bool,
    keep: &dyn Fn(u32) -> bool,
) -> Plan {
    let mut plan = Plan::default();
    let tiles = bytes.div_ceil(TILE) as u32;
    let span = |tile: u32| (tile as usize * TILE, ((tile as usize + 1) * TILE).min(bytes));
    let mut send: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    let mut next = 0usize;
    // (Tiles no range touches matter only when every tile is to have memory.)
    let mut tile = if whole { 0 } else { ranges.first().map_or(tiles, |r| (r.0 / TILE) as u32) };
    while tile < tiles {
        let (from, to) = span(tile);
        while next < ranges.len() && ranges[next].1 <= from {
            next += 1;
        }
        // The pieces of the ranges in this tile.
        let pieces: Vec<(usize, usize)> =
            ranges[next..].iter().take_while(|r| r.0 < to).map(|r| (r.0.max(from), r.1.min(to))).filter(|p| p.0 < p.1).collect();
        if pieces.is_empty() && !whole {
            // On to the tile of the next range.
            match ranges.get(next) {
                Some(r) => tile = (r.0 / TILE) as u32,
                None => break,
            }
            continue;
        }
        let all = pieces.len() == 1 && pieces[0] == (from, to);
        if has(tile) {
            if all && !keep(tile) && zeros(from, to) {
                plan.back.push(tile);
            } else {
                send.extend(&pieces);
            }
        } else if keep(tile) || !pieces.iter().all(|p| zeros(p.0, p.1)) {
            plan.give.push(tile);
            // Beside the pieces the tile holds zeros.
            let mut at = from;
            for p in &pieces {
                if p.0 > at {
                    plan.zero.push((at, p.0));
                }
                at = p.1;
            }
            if at < to {
                plan.zero.push((at, to));
            }
            send.push((from, to));
        }
        tile += 1;
    }
    plan.parts = send.clone();
    for r in send {
        match plan.send.last_mut() {
            Some(last) if r.0 <= last.1 => last.1 = last.1.max(r.1),
            _ => plan.send.push(r),
        }
    }
    plan
}

/// Whether `len` bytes at `at` are all zero.
///
/// # Safety
/// `len` readable bytes at `at`.
unsafe fn all_zero(at: *const u8, len: usize) -> bool {
    // SAFETY: the caller's.
    let bytes = unsafe { std::slice::from_raw_parts(at, len) };
    // SAFETY: any bytes are valid words; the ends are looked at as bytes.
    let (head, words, tail) = unsafe { bytes.align_to::<u64>() };
    head.iter().all(|&b| b == 0) && words.iter().all(|&w| w == 0) && tail.iter().all(|&b| b == 0)
}

/// Tiles `tiles` of `buffer` are shown the heap tiles `from` (each (place,
/// tile)), one call for each heap; with no `from`, they are left without
/// memory, in one call.
fn map(queue: &ID3D12CommandQueue, buffer: &ID3D12Resource, tiles: &[u32], from: Option<&[(u32, u32)]>) {
    let began = std::time::Instant::now();
    let one = D3D12_TILE_REGION_SIZE { NumTiles: 1, UseBox: false.into(), Width: 0, Height: 0, Depth: 0 };
    let at = |tile: u32| D3D12_TILED_RESOURCE_COORDINATE { X: tile, Y: 0, Z: 0, Subresource: 0 };
    let mut calls = 0u64;
    match from {
        None => {
            let coordinates: Vec<D3D12_TILED_RESOURCE_COORDINATE> = tiles.iter().map(|&t| at(t)).collect();
            let sizes = vec![one; tiles.len()];
            let (flags, count) = (D3D12_TILE_RANGE_FLAG_NULL, tiles.len() as u32);
            // SAFETY: a reserved buffer of the queue's device; as many
            // regions as the two arrays hold, one range for all their tiles,
            // in values that live through the call.
            unsafe {
                queue.UpdateTileMappings(
                    buffer,
                    tiles.len() as u32,
                    Some(coordinates.as_ptr()),
                    Some(sizes.as_ptr()),
                    None::<&ID3D12Heap>,
                    1,
                    Some(&raw const flags),
                    None,
                    Some(&raw const count),
                    D3D12_TILE_MAPPING_FLAG_NONE,
                );
            }
            calls += 1;
        }
        Some(from) => {
            let mut places: Vec<u32> = from.iter().map(|f| f.0).collect();
            places.sort_unstable();
            places.dedup();
            for place in places {
                let Some(heap) = heap_at(place) else {
                    continue;
                };
                let mut coordinates = Vec::new();
                let mut starts = Vec::new();
                for (&tile, &(p, heap_tile)) in tiles.iter().zip(from) {
                    if p == place {
                        coordinates.push(at(tile));
                        starts.push(heap_tile);
                    }
                }
                let n = coordinates.len();
                let sizes = vec![one; n];
                let flags = vec![D3D12_TILE_RANGE_FLAG_NONE; n];
                let counts = vec![1u32; n];
                // SAFETY: a reserved buffer and a heap of the queue's device;
                // `n` regions of one tile and `n` ranges of one tile, in
                // arrays of that length that live through the call.
                unsafe {
                    queue.UpdateTileMappings(
                        buffer,
                        n as u32,
                        Some(coordinates.as_ptr()),
                        Some(sizes.as_ptr()),
                        &heap,
                        n as u32,
                        Some(flags.as_ptr()),
                        Some(starts.as_ptr()),
                        Some(counts.as_ptr()),
                        D3D12_TILE_MAPPING_FLAG_NONE,
                    );
                }
                calls += 1;
            }
        }
    }
    STATS[4].fetch_add(calls, Ordering::Relaxed);
    STATS[5].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
    crate::host::tiles_mapped_on(queue);
}

/// The windows whose tiles shaders may write and have none yet, planned
/// (tiles given, bytes to send) and ready to join the submission's dirty
/// list with empty ranges. Called from [`super::card_dirty`] before its
/// windows are planned, so a window in both is planned there, not twice
/// with ranges.
pub(crate) fn wanting() -> Vec<(Arc<Shadow>, Vec<(usize, usize)>)> {
    let wanting = std::mem::take(&mut *WANTING.lock().unwrap_or_else(|e| e.into_inner()));
    let mut out: Vec<(Arc<Shadow>, Vec<(usize, usize)>)> = Vec::new();
    for shadow in wanting.iter().filter_map(Weak::upgrade) {
        let ranges = plan_entry(&shadow, Vec::new());
        if !ranges.is_empty() {
            out.push((shadow, ranges));
        }
    }
    out
}

/// Of a window made tile by tile, the ranges a send of `ranges` goes up
/// as: tiles its first non-zero bytes bring get memory and the whole tile
/// goes up (zeros beside the bytes on the CPU's side first); tiles sent
/// whole as zeros give theirs back and the ranges are dropped; tiles
/// shaders may write get memory whatever they hold and keep it. The calls
/// on the queue are made here, on the thread that prepares the submission,
/// ahead of the list that copies the sends.
///
/// Ranges of a tile that could not have memory (no heap) are dropped from
/// the send and returned to be marked for the next submission
/// ([`Shadow::resend`]): a copy into a tile without memory is discarded,
/// and the bytes would be lost.
pub(crate) fn plan_entry(shadow: &Arc<Shadow>, ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    let Some(tiles) = shadow.sparse() else {
        // Not made tile by tile (the default): the ranges are today's.
        return ranges;
    };
    let Some(host) = host() else {
        return refuse(shadow, ranges);
    };
    if !host.card_ready() {
        return refuse(shadow, ranges);
    }
    let queue = host.queue();
    let data = shadow.card_data().cast_mut();
    let mut slots = tiles.slots.lock().unwrap_or_else(|e| e.into_inner());
    // (Before the look at `kept`: a range declared from here on asks again.)
    let whole = tiles.wanting.swap(false, Ordering::AcqRel);
    let kept = tiles.kept.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut plan = {
        let has = |tile: u32| slots.get(tile as usize).is_some_and(|&s| s != 0);
        // SAFETY: offsets inside the copy's CPU side, whose mapping holds
        // the buffer's bytes; nothing writes it now (refreshes are this
        // thread's, and none runs).
        let zeros = |from: usize, to: usize| unsafe { all_zero(data.add(from), to - from) };
        let keep = |tile: u32| kept.get(tile as usize).copied().unwrap_or(false);
        plan(&ranges, tiles.bytes, whole, &has, &zeros, &keep)
    };
    let span = |tile: u32| (tile as usize * TILE, ((tile as usize + 1) * TILE).min(tiles.bytes));
    if !plan.give.is_empty() {
        let got = take(&host.device, plan.give.len());
        if got.len() < plan.give.len() {
            // No memory for the rest: their bytes stay the CPU side's and
            // are asked for again by the next submission.
            let refused = plan.give.split_off(got.len());
            STATS[7].fetch_add(refused.len() as u64, Ordering::Relaxed);
            // (And a tile to keep that got none is looked for again.)
            if !tiles.wanting.swap(true, Ordering::AcqRel) {
                WANTING.lock().unwrap_or_else(|e| e.into_inner()).push(Arc::downgrade(shadow));
            }
            let mut waits: Vec<(usize, usize)> = Vec::new();
            for &tile in &refused {
                let (from, to) = span(tile);
                plan.zero.retain(|z| z.1 <= from || z.0 >= to);
                plan.parts.retain(|p| p.1 <= from || p.0 >= to);
                let mut kept = Vec::with_capacity(plan.send.len() + 1);
                for &(a, b) in &plan.send {
                    if a < from.min(b) {
                        kept.push((a, from.min(b)));
                    }
                    if b > to.max(a) {
                        kept.push((to.max(a), b));
                    }
                }
                plan.send = kept;
                // What the ranges held of it, at least: all the tile's
                // pieces lie in it.
                for &(a, b) in ranges.iter() {
                    let (a, b) = (a.max(from), b.min(to));
                    if a < b {
                        waits.push((a, b));
                    }
                }
            }
            // A copy into a tile without memory is discarded: the bytes of
            // these ranges wait for the next submission instead.
            for (a, b) in waits {
                shadow.resend(a, b);
            }
        }
        for &(from, to) in &plan.zero {
            // SAFETY: inside the CPU side's mapping, as above; these bytes
            // are no range of this send, and the tile they lie in held
            // zeros for the card until now.
            unsafe { std::ptr::write_bytes(data.add(from), 0, to - from) };
        }
        if !got.is_empty() {
            map(queue, &shadow.buffer, &plan.give, Some(&got));
            for (&tile, &(place, heap_tile)) in plan.give.iter().zip(&got) {
                slots[tile as usize] = 1 + place * HEAP_TILES + heap_tile;
            }
            let bytes = got.len() as u64 * TILE as u64;
            tiles.given.fetch_add(bytes, Ordering::Relaxed);
            STATS[1].fetch_add(bytes, Ordering::Relaxed);
            STATS[2].fetch_add(got.len() as u64, Ordering::Relaxed);
            super::window_card_moved(bytes, true);
        }
    }
    if !plan.back.is_empty() {
        map(queue, &shadow.buffer, &plan.back, None);
        let held: Vec<(u32, u32)> = plan
            .back
            .iter()
            .map(|&tile| {
                let s = std::mem::take(&mut slots[tile as usize]) - 1;
                (s / HEAP_TILES, s % HEAP_TILES)
            })
            .collect();
        give_back(&held);
        let bytes = held.len() as u64 * TILE as u64;
        tiles.given.fetch_sub(bytes, Ordering::Relaxed);
        STATS[1].fetch_sub(bytes, Ordering::Relaxed);
        STATS[3].fetch_add(held.len() as u64, Ordering::Relaxed);
        super::window_card_moved(bytes, false);
    }
    plan.send
}

/// Every range of a window made tile by tile stays the CPU side's: no
/// memory could be given (no host, no card, no heap for these tiles), and a
/// copy into a tile without memory is discarded. The ranges wait for the
/// next submission.
fn refuse(shadow: &Arc<Shadow>, ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    for &(a, b) in &ranges {
        shadow.resend(a, b);
    }
    Vec::new()
}

/// For the log, with the frame line: what the windows made tile by tile
/// hold. Nothing while there are none; at most one line in five seconds
/// (the frame line asks every frame).
pub(crate) fn line() {
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let s: Vec<u64> = STATS.iter().map(|s| s.load(Ordering::Relaxed)).collect();
    if s[0] == 0 && s[2] == 0 {
        return;
    }
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let now = std::time::Instant::now();
    if last.is_some_and(|then| now.duration_since(then) < std::time::Duration::from_secs(5)) {
        return;
    }
    *last = Some(now);
    tracing::info!(
        "windows of title memory on the card tile by tile (LVINUX_WINDOWS_SPARSE): {} alive, {} MB of windows, {} MB of tiles given to them now; since the start \
         {} tiles given, {} taken back, {} mapping calls in {} ms; the pool's heaps {} MB; {} tiles had to wait for memory; {} MB of tiles shaders may \
         write (they keep their memory)",
        s[0],
        s[8] >> 20,
        s[1] >> 20,
        s[2],
        s[3],
        s[4],
        s[5] / 1000,
        s[6] >> 20,
        s[7],
        (s[9] * TILE as u64) >> 20,
    );
}

#[cfg(test)]
mod tests {
    use super::{Plan, TILE, decided, plan, plan_entry};
    use crate::shadow::{Shadow, WINDOW_CARD_BYTES};
    use std::sync::atomic::Ordering;

    const T: usize = TILE;

    fn run(ranges: &[(usize, usize)], bytes: usize, whole: bool, has: &[u32], zero: &[(usize, usize)]) -> Plan {
        let has = |tile: u32| has.contains(&tile);
        // Zero where a listed range holds all of it.
        let zeros = |from: usize, to: usize| zero.iter().any(|z| z.0 <= from && to <= z.1);
        // (With `whole`, every tile is one shaders may write.)
        plan(ranges, bytes, whole, &has, &zeros, &|_| whole)
    }

    #[test]
    fn the_tiles_shaders_may_write_get_memory_and_keep_it_the_others_do_not() {
        let keep = |tile: u32| tile == 2;
        let has = |tile: u32| tile == 1;
        // Tile 2 is declared written and has no memory; zeros come for tile
        // 1 (whole) and for a part of tile 3.
        let p = plan(&[(T, 2 * T), (3 * T + 8, 3 * T + 16)], 4 * T, true, &has, &|_, _| true, &keep);
        assert_eq!(p.give, [2]);
        assert_eq!(p.back, [1]);
        assert_eq!(p.zero, [(2 * T, 3 * T)]);
        assert_eq!(p.send, [(2 * T, 3 * T)]);
        // Once it has memory, zeros sent to it whole do not take it back.
        let has = |tile: u32| tile == 2;
        let p = plan(&[(2 * T, 3 * T)], 4 * T, false, &has, &|_, _| true, &keep);
        assert!(p.back.is_empty() && p.give.is_empty());
        assert_eq!(p.send, [(2 * T, 3 * T)]);
    }

    #[test]
    fn a_tile_gets_memory_with_its_first_bytes_that_are_not_zero_and_goes_up_whole() {
        // Bytes in the middle of tile 2, nothing there yet.
        let p = run(&[(2 * T + 100, 2 * T + 200)], 4 * T, false, &[], &[]);
        assert_eq!(p.give, [2]);
        assert!(p.back.is_empty());
        assert_eq!(p.zero, [(2 * T, 2 * T + 100), (2 * T + 200, 3 * T)]);
        assert_eq!(p.send, [(2 * T, 3 * T)]);
    }

    #[test]
    fn zeros_for_a_tile_without_memory_are_not_sent() {
        // Unmapped tiles read zero, which is what the committed buffer held:
        // an all-zero send maps nothing and sends nothing.
        let p = run(&[(T, 3 * T)], 4 * T, false, &[], &[(0, 4 * T)]);
        assert_eq!(p, Plan::default());
        // One tile of the range holds bytes, its neighbour zeros.
        let p = run(&[(T, 3 * T)], 4 * T, false, &[], &[(2 * T, 3 * T)]);
        assert_eq!(p.give, [1]);
        assert_eq!(p.send, [(T, 2 * T)]);
        assert!(p.zero.is_empty());
    }

    #[test]
    fn a_tile_with_memory_takes_what_comes_and_goes_back_when_all_of_it_is_zeros() {
        // A part of it, zeros or not: sent as it is.
        let p = run(&[(T + 8, T + 16)], 4 * T, false, &[1], &[(0, 4 * T)]);
        assert_eq!((p.give.len(), p.back.len()), (0, 0));
        assert_eq!(p.send, [(T + 8, T + 16)]);
        // All of it as zeros: its memory goes back and nothing is sent.
        let p = run(&[(T, 2 * T)], 4 * T, false, &[1], &[(T, 2 * T)]);
        assert_eq!(p.back, [1]);
        assert!(p.send.is_empty() && p.give.is_empty());
        // All of it with bytes: sent.
        let p = run(&[(T, 2 * T)], 4 * T, false, &[1], &[]);
        assert_eq!(p.send, [(T, 2 * T)]);
        assert!(p.back.is_empty());
    }

    #[test]
    fn ranges_over_several_tiles_are_cut_by_tile_and_joined_again() {
        // From the middle of tile 0 to the middle of tile 3; tile 1 has
        // memory, tile 2 is all zeros, tiles 0 and 3 are new.
        let ranges = [(T / 2, 3 * T + T / 2), (3 * T + T / 2 + 64, 3 * T + T / 2 + 128)];
        let p = run(&ranges, 4 * T, false, &[1], &[(2 * T, 3 * T)]);
        assert_eq!(p.give, [0, 3]);
        assert_eq!(p.zero, [(0, T / 2), (3 * T + T / 2, 3 * T + T / 2 + 64), (3 * T + T / 2 + 128, 4 * T)]);
        // Tiles 0 and 1 touch and go up as one; tile 2 is left out.
        assert_eq!(p.send, [(0, 2 * T), (3 * T, 4 * T)]);
    }

    #[test]
    fn a_window_shaders_write_gets_every_tile_and_gives_none_back() {
        let p = run(&[(T, 2 * T)], 3 * T + 4096, true, &[1], &[(0, 4 * T)]);
        assert_eq!(p.give, [0, 2, 3]);
        assert!(p.back.is_empty());
        // The new tiles whole (zeros), the last one cut to the buffer; tile
        // 1's range as it came.
        assert_eq!(p.zero, [(0, T), (2 * T, 3 * T), (3 * T, 3 * T + 4096)]);
        assert_eq!(p.send, [(0, 3 * T + 4096)]);
        // With no range at all.
        let p = run(&[], 2 * T, true, &[0], &[]);
        assert_eq!(p.give, [1]);
        assert_eq!(p.send, [(T, 2 * T)]);
    }

    #[test]
    fn far_ranges_do_not_walk_the_tiles_between() {
        let p = run(&[(8, 16), (60 * T + 8, 60 * T + 16)], 64 * T, false, &[], &[]);
        assert_eq!(p.give, [0, 60]);
        assert_eq!(p.send, [(0, T), (60 * T, 61 * T)]);
    }

    #[test]
    fn the_gate_needs_both_the_switch_and_tier_two() {
        assert!(!decided(false, Some(4)));
        assert!(!decided(false, None));
        assert!(!decided(true, None));
        assert!(!decided(true, Some(1)));
        assert!(decided(true, Some(2)));
        assert!(decided(true, Some(4)));
    }

    #[test]
    fn the_off_path_sends_the_ranges_it_was_given_and_keeps_no_tiles() {
        // A window not made tile by tile (the default): `plan_entry` leaves
        // the ranges exactly as they came, and nothing is counted.
        let page = vec![0u8; 4 * T];
        let shadow = Shadow::unbacked(0x1_0000_0000, page.as_ptr() as *mut u8, 4 * T as u64, false);
        assert!(shadow.sparse().is_none(), "no reserved buffer off the sparse path");
        let windows = super::STATS[0].load(Ordering::Relaxed);
        let counted = WINDOW_CARD_BYTES.load(Ordering::Relaxed);
        let ranges = vec![(16, 32), (2 * T + 8, 2 * T + 64)];
        let out = plan_entry(&shadow, ranges.clone());
        assert_eq!(out, ranges);
        assert_eq!(super::STATS[0].load(Ordering::Relaxed), windows);
        assert_eq!(WINDOW_CARD_BYTES.load(Ordering::Relaxed), counted);
    }
}
