//! The card's time by kind of command, in release builds (`VICTORY_CARD_TIME=1`;
//! off by default). One frame in [`every`] (`VICTORY_CARD_TIME_EVERY`, 60),
//! every direct or compute host list recorded while it is begun puts a
//! timestamp in front of each command of note (a draw, a dispatch, an
//! indirect execution, a copy, a full wait...) and one at its end; once all
//! its submissions have run (`HostList::reset`) the ticks between two
//! timestamps go to the kind of the first. A line every two seconds says
//! how much of a sampled frame each kind took.
//!
//! What it measures, and not: a timestamp is written when the card reaches
//! it in the list, and work in front of it may still be running (the card
//! overlaps draws), so a kind's time is "from its first command to the next
//! command of note", not its work alone; the parts add up to the lists'
//! time on the card, and their ratio is what to read. The diagnostics
//! builds' `VICTORY_GPU_TIMING` names every command, at a cost far higher.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

/// The kinds of command, in the order of [`NAMES`].
/// Our pass that clamps a batch of indirect arguments
/// (`crate::indirect::open_batch_as`), recorded before the executions.
pub(crate) const CLAMPS: u8 = 0;
pub(crate) const DRAW: u8 = 1;
pub(crate) const INDEXED: u8 = 2;
pub(crate) const MESH: u8 = 3;
pub(crate) const INDIRECT_DRAW: u8 = 4;
pub(crate) const INDIRECT_DISPATCH: u8 = 5;
pub(crate) const DISPATCH: u8 = 6;
pub(crate) const COPY: u8 = 7;
pub(crate) const READ_BACK: u8 = 8;
pub(crate) const RESOLVE: u8 = 9;
pub(crate) const ALIAS: u8 = 10;
pub(crate) const UPLOAD: u8 = 11;
pub(crate) const CARD_STEPS: u8 = 12;
pub(crate) const FULL_WAIT: u8 = 13;
pub(crate) const DISPATCH_END: u8 = 14;
const KINDS: usize = 15;
const NAMES: [&str; KINDS] = [
    "our argument clamps", "draws", "indexed draws", "mesh", "indirect draws", "indirect dispatches", "dispatches", "copies", "read-backs",
    "resolves", "alias copies", "texture uploads", "our card steps", "full waits", "end of a dispatch",
];
// The log names a kind by its number, so the numbering is the interface.
// `UPLOAD` and `FULL_WAIT` are named kinds with no command stamped as one
// yet: texture uploads are stamped as the copies they go through
// (`ALIAS`), and the title's waits are counted by `barstat`, not here.
const _: () = assert!(UPLOAD as usize == 11 && CARD_STEPS as usize == 12 && FULL_WAIT as usize == 13);

/// Timestamps a list holds at most (the rest of a longer list goes to the
/// kind of its last one).
const MOST: u32 = 4096;

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let yes = std::env::var_os("VICTORY_CARD_TIME").is_some_and(|v| v == "1");
        tracing::info!("card time: switch read, on={yes} (VICTORY_CARD_TIME={:?})", std::env::var("VICTORY_CARD_TIME").ok());
        yes
    })
}

/// One frame in how many is timed.
fn every() -> u64 {
    static N: OnceLock<u64> = OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("VICTORY_CARD_TIME_EVERY").ok().and_then(|v| v.trim().parse().ok()).filter(|&n| n > 0).unwrap_or(60)
    })
}

/// Ticks by kind, frames timed, and the last frame counted.
static TICKS: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];
static COUNTS: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];
static FRAMES: AtomicU64 = AtomicU64::new(0);
static LAST_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
static LAST_LINE_MS: AtomicU64 = AtomicU64::new(0);
static FREQUENCY: AtomicU64 = AtomicU64::new(0);
/// By title pipeline since the last line: ticks, commands, kind.
static BY_PIPELINE: std::sync::Mutex<Option<std::collections::HashMap<usize, (u64, u64, u8)>>> = std::sync::Mutex::new(None);

/// A list's timestamps: its query heap and read-back buffer (made once, kept
/// across resets), and the kind each timestamp begins.
#[derive(Default)]
pub(crate) struct Stamps {
    made: Option<(ID3D12QueryHeap, ID3D12Resource)>,
    kinds: Vec<u8>,
    /// The title pipeline of each timestamp's command (0: none known).
    keys: Vec<usize>,
    resolved: bool,
}

// SAFETY: free-threaded D3D12 objects.
unsafe impl Send for Stamps {}

impl Stamps {
    /// A timestamp in `list` in front of a command of `kind`: the first one
    /// only in a timed frame, then every one until the list ends.
    pub(crate) fn stamp(&mut self, device: &ID3D12Device, list: &ID3D12GraphicsCommandList, kind: u8, key: usize) {
        if self.resolved {
            return;
        }
        if self.kinds.is_empty() {
            let frame = crate::frame::current();
            if !frame.is_multiple_of(every()) {
                return;
            }
            // SAFETY: a plain query of the list.
            let kind_of_list = unsafe { list.GetType() };
            if kind_of_list != D3D12_COMMAND_LIST_TYPE_DIRECT && kind_of_list != D3D12_COMMAND_LIST_TYPE_COMPUTE {
                return;
            }
            if self.made.is_none() {
                self.made = make(device);
            }
            if self.made.is_none() {
                return;
            }
            if LAST_FRAME.swap(frame, Relaxed) != frame {
                FRAMES.fetch_add(1, Relaxed);
            }
        }
        let at = self.kinds.len() as u32;
        if at >= MOST - 1 {
            return;
        }
        let Some((heap, _)) = &self.made else { return };
        // SAFETY: an open list and our heap; `at` is inside it.
        unsafe { list.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, at) };
        self.kinds.push(kind);
        self.keys.push(key);
    }

    /// The list is closing: a last timestamp, and all of them into the
    /// read-back buffer.
    pub(crate) fn close(&mut self, list: &ID3D12GraphicsCommandList) {
        if self.kinds.is_empty() || self.resolved {
            return;
        }
        let Some((heap, back)) = &self.made else { return };
        let n = self.kinds.len() as u32;
        // SAFETY: an open list, our heap and read-back buffer, `n + 1` inside both.
        unsafe {
            list.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, n);
            list.ResolveQueryData(heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, n + 1, back, 0);
        }
        self.resolved = true;
    }

    /// Every submission of the list has run: its intervals go to the sums.
    pub(crate) fn reset(&mut self, queue: Option<&ID3D12CommandQueue>) {
        if self.resolved
            && let Some((_, back)) = &self.made
        {
            let n = self.kinds.len();
            let mut data = std::ptr::null_mut();
            let range = D3D12_RANGE { Begin: 0, End: (n + 1) * 8 };
            // SAFETY: a read-back buffer the finished list resolved into.
            unsafe {
                if back.Map(0, Some(&range), Some(&mut data)).is_ok() {
                    let ticks = std::slice::from_raw_parts(data.cast::<u64>(), n + 1);
                    for i in 0..n {
                        let t = ticks[i + 1].saturating_sub(ticks[i]);
                        // (A wrapped or unwritten stamp: left out.)
                        if t < 1 << 40 {
                            TICKS[self.kinds[i] as usize].fetch_add(t, Relaxed);
                            COUNTS[self.kinds[i] as usize].fetch_add(1, Relaxed);
                            if let Some(&key) = self.keys.get(i)
                                && key != 0
                            {
                                let mut by = BY_PIPELINE.lock().unwrap_or_else(|e| e.into_inner());
                                let e = by.get_or_insert_with(Default::default).entry(key).or_insert((0, 0, self.kinds[i]));
                                e.0 += t;
                                e.1 += 1;
                            }
                        }
                    }
                    back.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
                }
            }
            if FREQUENCY.load(Relaxed) == 0
                && let Some(q) = queue
            {
                // SAFETY: a plain query.
                if let Ok(f) = unsafe { q.GetTimestampFrequency() } {
                    FREQUENCY.store(f, Relaxed);
                }
            }
            line();
        }
        self.kinds.clear();
        self.keys.clear();
        self.resolved = false;
    }
}

fn make(device: &ID3D12Device) -> Option<(ID3D12QueryHeap, ID3D12Resource)> {
    let mut heap: Option<ID3D12QueryHeap> = None;
    let mut back: Option<ID3D12Resource> = None;
    let readback = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: u64::from(MOST) * 8,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    // SAFETY: plain object creation.
    unsafe {
        if let Err(e) = device
            .CreateQueryHeap(&D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: MOST, NodeMask: 0 }, &mut heap)
        {
            tracing::warn!("card time: no timestamp query heap ({e})");
            return None;
        }
        if let Err(e) = device
            .CreateCommittedResource(&readback, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut back)
        {
            tracing::warn!("card time: no read-back buffer for the stamps ({e})");
            return None;
        }
    }
    tracing::info!("card time: stamps made ({} places)", MOST);
    Some((heap?, back?))
}

/// Every two seconds: the card's time of a timed frame by kind.
fn line() {
    let now = crate::host::now_ms();
    let last = LAST_LINE_MS.load(Relaxed);
    if now < last + 2000 || LAST_LINE_MS.compare_exchange(last, now, Relaxed, Relaxed).is_err() {
        return;
    }
    let frames = FRAMES.swap(0, Relaxed).max(1) as f64;
    let freq = FREQUENCY.load(Relaxed).max(1) as f64;
    let ms: Vec<f64> = TICKS.iter().map(|t| t.swap(0, Relaxed) as f64 * 1e3 / freq / frames).collect();
    let n: Vec<f64> = COUNTS.iter().map(|c| c.swap(0, Relaxed) as f64 / frames).collect();
    let all: f64 = ms.iter().sum();
    let mut order: Vec<usize> = (0..KINDS).collect();
    order.sort_by(|a, b| ms[*b].total_cmp(&ms[*a]));
    let parts: Vec<String> =
        order.iter().filter(|&&i| n[i] > 0.0).map(|&i| format!("{} {:.2} ms ({:.0})", NAMES[i], ms[i], n[i])).collect();
    tracing::info!(
        "card time of a timed frame by kind (VICTORY_CARD_TIME, 1 frame in {}, {frames:.0} timed): {all:.1} ms in lists; {}",
        every(),
        parts.join(", ")
    );
    // The title pipelines that took most of a timed frame, with their host
    // names (`crate::pipeline::host_pipeline`).
    let by = BY_PIPELINE.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
    let mut top: Vec<(usize, (u64, u64, u8))> = by.into_iter().collect();
    top.sort_by_key(|a| std::cmp::Reverse(a.1.0));
    let named: Vec<String> = top
        .iter()
        .take(16)
        .map(|(key, (t, n, kind))| {
            let name = crate::pipeline::host_pipeline(*key as crate::object::This).map_or_else(|| format!("{key:#x}"), |p| p.name.to_string());
            format!("{} {:.2} ms ({:.0} {}) {name}", NAMES[*kind as usize], *t as f64 * 1e3 / freq / frames, *n as f64 / frames, if *n as f64 / frames == 1.0 { "call" } else { "calls" })
        })
        .collect();
    tracing::info!("card time of a timed frame by title pipeline, the most first: {}", named.join(" | "));
}

#[cfg(test)]
mod tests {
    #[test]
    fn names_cover_every_kind() {
        assert_eq!(super::NAMES.len(), super::KINDS);
        assert_eq!(super::DISPATCH_END as usize, super::KINDS - 1);
    }
}
