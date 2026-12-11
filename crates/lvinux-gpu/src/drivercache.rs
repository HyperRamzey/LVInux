//! Trims the driver's shader-cache views out of the process working set
//! (`LVINUX_DRIVER_CACHE_TRIM=1`; off by default).
//!
//! The NVIDIA driver maps each cached shader it compiles (`\nvidia\dxcache\*.nvph`)
//! into the process and leaves it mapped. The pages count against the process working
//! set, and Windows keeps them resident while RAM is needed elsewhere. `VirtualUnlock`
//! on such a view, which is not locked, fails with `ERROR_NOT_LOCKED` and has taken its
//! pages out of the working set; the driver reads them back through the same view when
//! it needs them. An address-space walk finds the views (`VirtualQuery`, and
//! `K32GetMappedFileNameW` for the mapped file's name), and five looks a minute apart
//! catch what the title compiles as it runs.
//!
//! Ported from the vodka fork (`target/fork-review/vodka`, its
//! `crates/larp-gpu/src/drivercache.rs`; GPL-3.0, ours GPL-3.0-or-later), identifiers
//! renamed one for one. Its measurement, not ours: its 0.3.0 changelog records up to
//! 2,992 MB (~3.0 GB) of working set released in live open-world runs, and makes no
//! frame-time claim; neither does this port. Ours is opt-in until measured on our
//! title: the fork's switch is on by default, this one is exactly `1` and off.
//!
//! What it costs: one thread at `THREAD_PRIORITY_IDLE`, five walks of the address space
//! in O(log N) probes per allocation (the fork cut its walk from ~80,000 ms / 35 %
//! kernel CPU to under 50 ms by skipping an allocation instead of stepping through its
//! regions), and `VirtualUnlock` in 64 MiB pieces with 2 ms between pieces. The walk
//! allocates nothing per region: the mapped name is matched in a stack buffer. The
//! thread stops on [`stop`] (`host::shut_down`); the switch is read once
//! (`crate::asked_for!`). `LVINUX_DRIVER_CACHE_PATH` overrides the path fragment
//! matched (default [`DEFAULT_PATTERN`], `\nvidia\dxcache\`), for a driver that keeps
//! its cache elsewhere.
//!
//! `shortcut:` the fork's switch also takes `report` and an interval in seconds, and
//! reports working-set residency through `K32QueryWorkingSetEx` (hundreds of syscalls
//! across gigabytes per look). This port has no reader for either: exact-`1` on, and
//! the trim's own line only.

use std::time::Duration;

/// The path fragment by which a mapped file is the driver's shader cache, in the path
/// as the system gives it (`\Device\HarddiskVolumeN\...\NVIDIA\DXCache\x.nvph`).
const DEFAULT_PATTERN: &str = r"\nvidia\dxcache\";

/// Looks per process, then the thread ends.
const LOOKS: u32 = 5;

/// Pause before each look.
const EVERY: Duration = Duration::from_secs(60);

/// Bytes taken out of the working set per `VirtualUnlock`.
const PIECE: usize = 64 << 20;

/// The page size the walk aligns its bisection to.
const PAGE: usize = 4096;

/// What one run does: [`LOOKS`] looks, [`EVERY`] apart.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Plan {
    looks: u32,
    every: Duration,
}

impl Plan {
    /// The run the switch asks for; `None` when it is off.
    fn asked(asked: bool) -> Option<Self> {
        asked.then_some(Self {
            looks: LOOKS,
            every: EVERY,
        })
    }
}

/// One view of a mapped file: where it starts and how long it is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct View {
    base: usize,
    len: usize,
}

impl View {
    /// The view's [`PIECE`]-byte pieces, the last what is left of it.
    fn pieces(self) -> Pieces {
        Pieces {
            at: self.base,
            end: self.base.saturating_add(self.len),
        }
    }
}

/// [`View::pieces`]' walk.
struct Pieces {
    at: usize,
    end: usize,
}

impl Iterator for Pieces {
    type Item = (usize, usize);

    fn next(&mut self) -> Option<(usize, usize)> {
        if self.at >= self.end {
            return None;
        }
        let len = PIECE.min(self.end - self.at);
        let at = self.at;
        self.at += len;
        Some((at, len))
    }
}

/// Whether the mapped file name `name` names the driver's shader cache: `pattern` is in
/// it, ASCII case-insensitively. An empty pattern matches nothing (nothing would be
/// trimmed otherwise).
fn names_cache(name: &[u16], pattern: &str) -> bool {
    !pattern.is_empty() && contains_ascii_ci(name, pattern.as_bytes())
}

/// Whether `hay` holds `needle`, comparing ASCII letters without case. Words above
/// ASCII match nothing.
fn contains_ascii_ci(hay: &[u16], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if hay.len() < needle.len() {
        return false;
    }
    hay.windows(needle.len()).any(|window| {
        window
            .iter()
            .zip(needle)
            .all(|(&h, &n)| h < 0x80 && (h as u8).eq_ignore_ascii_case(&n))
    })
}

/// Set by [`stop`]; checked between looks, regions and pieces.
#[cfg(windows)]
static STOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Starts the trimmer, once per process, when `LVINUX_DRIVER_CACHE_TRIM=1`. Called at
/// every submission (`host::sweep`); only the first call does anything.
#[cfg(windows)]
pub(crate) fn start() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let Some(plan) = Plan::asked(switch_asked()) else {
            return;
        };
        if let Err(error) = std::thread::Builder::new()
            .name("lvinux-driver-cache".into())
            .spawn(move || run(plan))
        {
            tracing::warn!(%error, "could not start the driver cache trimmer");
        }
    });
}

/// Asks the trimmer to stop: its next pause or piece is its last. Called at process
/// end (`host::shut_down`); the thread is detached, so nothing waits for it.
#[cfg(windows)]
pub(crate) fn stop() {
    STOP.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Whether the trimmer was asked for: exactly `LVINUX_DRIVER_CACHE_TRIM=1`, read once.
#[cfg(windows)]
fn switch_asked() -> bool {
    crate::asked_for!("LVINUX_DRIVER_CACHE_TRIM")
}

/// The path fragment matched: `LVINUX_DRIVER_CACHE_PATH`, or [`DEFAULT_PATTERN`].
#[cfg(windows)]
fn pattern() -> &'static str {
    static PATTERN: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    PATTERN.get_or_init(|| {
        std::env::var("LVINUX_DRIVER_CACHE_PATH")
            .ok()
            .map(|pattern| pattern.trim().to_owned())
            .filter(|pattern| !pattern.is_empty())
            .unwrap_or_else(|| DEFAULT_PATTERN.to_owned())
    })
}

/// The trimmer: [`LOOKS`] looks, [`EVERY`] apart, each trimming the views that
/// appeared since the look before.
#[cfg(windows)]
fn run(plan: Plan) {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_IDLE,
    };
    // SAFETY: sets the priority of this maintenance thread only, so its walk and its
    // unlocks never preempt a title or D3D12 thread.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_IDLE);
    }
    let pattern = pattern();
    let mut done: Vec<View> = Vec::new();
    for look in 1..=plan.looks {
        if !pause(plan.every) {
            return;
        }
        let began = std::time::Instant::now();
        let views = find(pattern);
        done.retain(|view| views.contains(view));
        let mapped: u64 = views.iter().map(|view| view.len as u64).sum();
        // The candidates are collected first: filtering `views` would borrow
        // `done` for as long as the loop runs, and the loop pushes into it.
        let fresh: Vec<View> = views.iter().copied().filter(|view| !done.contains(view)).collect();
        let new = fresh.len();
        let mut skipped = 0u64;
        let mut stopped = 0u64;
        if !STOP.load(std::sync::atomic::Ordering::Relaxed) {
            for view in fresh {
                let left = take_out(view, pattern);
                skipped += left.missed;
                stopped += left.stopped;
                if left.stopped == 0 && left.missed == 0 {
                    done.push(view);
                }
            }
        }
        let mb = |bytes: u64| bytes >> 20;
        tracing::info!(
            "driver shader cache (LVINUX_DRIVER_CACHE_TRIM), look {look} of {}: {} views of {} MB mapped; {} new, {}; pieces skipped as the range was no longer that view {} (must be 0); pieces left as the process was stopping {}; {} ms",
            plan.looks,
            views.len(),
            mb(mapped),
            new,
            if new == 0 {
                "already trimmed"
            } else {
                "trimmed from the working set"
            },
            skipped,
            stopped,
            began.elapsed().as_millis(),
        );
    }
}

/// Waits `d` in 100 ms steps; `false` when [`stop`] was called meanwhile.
#[cfg(windows)]
fn pause(d: Duration) -> bool {
    /// The step the wait is cut into, so a stop is seen promptly.
    const STEP: Duration = Duration::from_millis(100);
    let mut left = d;
    while !left.is_zero() {
        if STOP.load(std::sync::atomic::Ordering::Relaxed) {
            return false;
        }
        let step = left.min(STEP);
        std::thread::sleep(step);
        left -= step;
    }
    !STOP.load(std::sync::atomic::Ordering::Relaxed)
}

/// The views of the driver's shader cache mapped into this process.
///
/// The walk goes over the address space one `VirtualQuery` region at a time; the rest
/// of an allocation is skipped in O(log N) probes ([`skip_allocation`]), and a mapped
/// file's name is looked up only for a mapping's first region once its whole span is
/// at least [`MIN_CACHE_REGION`]. Nothing is allocated per region or per step: the
/// name is matched in a stack buffer.
#[cfg(windows)]
fn find(pattern: &str) -> Vec<View> {
    use windows_sys::Win32::System::Memory::MEM_MAPPED;
    /// A view below this is not worth the path lookup.
    const MIN_CACHE_REGION: usize = 4 << 20;
    let mut views = Vec::new();
    let mut at = 0usize;
    let mut steps = 0u32;
    while let Some(m) = region(at) {
        if STOP.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        let base = m.BaseAddress as usize;
        let mut next = base.checked_add(m.RegionSize);
        if m.Type == MEM_MAPPED {
            // One entry per view: its regions share its allocation base. The span is
            // computed before the path lookup, so a first region with a protection of
            // its own (under 4 MiB) does not hide the multi-GB view behind it.
            let alloc = m.AllocationBase as usize;
            if alloc == base {
                let len = view_len(base);
                if len >= MIN_CACHE_REGION && is_cache_mapping(base, pattern) {
                    views.push(View { base, len });
                }
                if len > 0 {
                    next = base.checked_add(len);
                }
            } else if alloc != 0 {
                let end = skip_allocation(alloc, base.saturating_add(m.RegionSize));
                if end > base {
                    next = Some(end);
                }
            }
        } else if !m.AllocationBase.is_null() {
            // A private or image allocation: skip it whole rather than step through
            // every guarded 4 KiB/64 KiB region of game memory.
            let end = skip_allocation(m.AllocationBase as usize, base.saturating_add(m.RegionSize));
            if end > base {
                next = Some(end);
            }
        }
        steps = steps.wrapping_add(1);
        if steps.is_multiple_of(128) {
            std::thread::sleep(Duration::from_millis(1));
        }
        match next {
            Some(n) if n > at => at = n,
            _ => break,
        }
    }
    views
}

/// Jumps to the end of the contiguous allocation sharing `alloc_base`, starting at
/// `from`, in O(log N) `VirtualQuery` calls: gallop forward in doubling steps while the
/// allocation continues, then bisect between the last probe inside it and the first
/// that left it. Without this the walk steps through every 4 KiB/64 KiB region of a
/// fragmented `MEM_PRIVATE` arena or a 16 GB `MEM_MAPPED` view.
#[cfg(windows)]
fn skip_allocation(alloc_base: usize, from: usize) -> usize {
    let mut lo = from;
    let mut step = 64usize << 10;
    let mut hi: Option<usize> = None;
    while let Some(probe) = lo.checked_add(step) {
        if let Some(m) = region(probe)
            && m.AllocationBase as usize == alloc_base
        {
            lo = (m.BaseAddress as usize).saturating_add(m.RegionSize);
            step = step.saturating_mul(2).min(1usize << 30);
        } else {
            hi = Some(probe);
            break;
        }
    }
    let Some(mut hi) = hi else {
        return lo;
    };
    while lo < hi {
        let mid = lo + ((hi - lo) / 2);
        let aligned = mid & !(PAGE - 1);
        if aligned <= lo {
            if let Some(m) = region(lo)
                && m.AllocationBase as usize == alloc_base
            {
                lo = (m.BaseAddress as usize).saturating_add(m.RegionSize);
            }
            break;
        }
        if let Some(m) = region(aligned)
            && m.AllocationBase as usize == alloc_base
        {
            lo = (m.BaseAddress as usize).saturating_add(m.RegionSize);
        } else {
            hi = aligned;
        }
    }
    lo
}

/// The length of the view at `base`: its regions while they share it as their
/// allocation base (O(log N), [`skip_allocation`]).
#[cfg(windows)]
fn view_len(base: usize) -> usize {
    let Some(m) = region(base) else {
        return 0;
    };
    if m.AllocationBase as usize != base {
        return 0;
    }
    let end = skip_allocation(base, (m.BaseAddress as usize).saturating_add(m.RegionSize));
    end.saturating_sub(base)
}

/// Whether `at` still lies in a mapped view whose allocation base is `base`.
#[cfg(windows)]
fn still_view(base: usize, at: usize) -> bool {
    use windows_sys::Win32::System::Memory::MEM_MAPPED;
    region(at).is_some_and(|m| m.Type == MEM_MAPPED && m.AllocationBase as usize == base)
}

/// Whether the file mapped at `at` is the driver's shader cache, by its path as the
/// system gives it.
#[cfg(windows)]
fn is_cache_mapping(at: usize, pattern: &str) -> bool {
    let mut name = [0u16; 1024];
    let Some(len) = mapped_name(at, &mut name) else {
        return false;
    };
    names_cache(&name[..len], pattern)
}

/// The mapped file's path at `at`, written into `out`: its word count, or `None` where
/// `at` is not a mapped file or the path does not fit.
#[cfg(windows)]
fn mapped_name(at: usize, out: &mut [u16]) -> Option<usize> {
    use windows_sys::Win32::System::ProcessStatus::K32GetMappedFileNameW;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: queries a mapping of this process and writes at most `out.len()` words.
    let written = unsafe {
        K32GetMappedFileNameW(
            GetCurrentProcess(),
            at as *const _,
            out.as_mut_ptr(),
            out.len() as u32,
        )
    };
    (written > 0 && (written as usize) < out.len()).then_some(written as usize)
}

/// What one piece's checks say about taking it out.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Verdict {
    /// Still the view: take the piece out.
    Take,
    /// [`stop`] was called: the process is ending, the rest are not wanted.
    Stopped,
    /// The range is no longer this view, or no longer the cache: unexpected.
    Gone,
}

/// The pieces of a walk's view left untaken, and why.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct Untaken {
    /// Left because [`stop`] was called (expected at process end).
    stopped: u64,
    /// Left because the range was no longer that view (must be 0).
    missed: u64,
}

impl Untaken {
    /// The pieces from `i` of `total` left untaken for `verdict`; [`Verdict::Take`]
    /// leaves none, and the walk carries on.
    fn at(total: u64, i: usize, verdict: Verdict) -> Self {
        let left = total - i as u64;
        match verdict {
            Verdict::Take => Self::default(),
            Verdict::Stopped => Self { stopped: left, missed: 0 },
            Verdict::Gone => Self { stopped: 0, missed: left },
        }
    }
}

/// Takes `view` out of the working set, [`PIECE`] bytes at a time, each piece only
/// while the range is still that view; 2 ms between pieces. Returns the pieces left
/// untaken and why: because [`stop`] was called (expected at process end), or because
/// the range was no longer this view (must be 0).
#[cfg(windows)]
fn take_out(view: View, pattern: &str) -> Untaken {
    use windows_sys::Win32::System::Memory::VirtualUnlock;
    let total = view.len.div_ceil(PIECE) as u64;
    let mut untaken = Untaken::default();
    for (i, (at, len)) in view.pieces().enumerate() {
        let verdict = if STOP.load(std::sync::atomic::Ordering::Relaxed) {
            Verdict::Stopped
        } else if !still_view(view.base, at)
            || !still_view(view.base, at + len - 1)
            || !is_cache_mapping(at, pattern)
        {
            Verdict::Gone
        } else {
            Verdict::Take
        };
        if verdict != Verdict::Take {
            untaken = Untaken::at(total, i, verdict);
            break;
        }
        // SAFETY: a view of this process, checked just above with `VirtualQuery`; on
        // memory that is not locked the call fails with `ERROR_NOT_LOCKED` and has
        // taken the pages out of the working set.
        let _ = unsafe { VirtualUnlock(at as *const _, len) };
        std::thread::sleep(Duration::from_millis(2));
    }
    untaken
}

/// `VirtualQuery` at `at`: the region there, or `None` at the end of the address space.
#[cfg(windows)]
fn region(at: usize) -> Option<windows_sys::Win32::System::Memory::MEMORY_BASIC_INFORMATION> {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    // SAFETY: a plain data structure, all fields plain numbers and pointers.
    let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the size the call expects.
    (unsafe { VirtualQuery(at as *const _, &mut m, std::mem::size_of_val(&m)) } != 0).then_some(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A mapped path as the system gives it, wide, for [`names_cache`].
    fn wide(path: &str) -> Vec<u16> {
        path.encode_utf16().collect()
    }

    #[test]
    fn names_the_driver_cache() {
        let dxcache =
            wide(r"\Device\HarddiskVolume3\Users\x\AppData\Local\NVIDIA\DXCache\408da91c99a368bd.nvph");
        assert!(names_cache(&dxcache, DEFAULT_PATTERN));
        // The spelling of the folder's case is the driver's, not ours.
        assert!(names_cache(
            &wide(r"\Device\HarddiskVolume3\Users\x\AppData\Local\NVIDIA\DxCache\0002a91c.nvph"),
            DEFAULT_PATTERN
        ));
        // Other shader caches are not it.
        assert!(!names_cache(
            &wide(r"\Device\HarddiskVolume3\Users\x\AppData\Local\D3DSCache\31ef\a.dxcache-shm"),
            DEFAULT_PATTERN
        ));
        // What is matched is the configured fragment, nothing else.
        assert!(names_cache(
            &wide(r"\Device\HarddiskVolume9\games\cache\gpu\a.nvph"),
            r"\cache\gpu\"
        ));
        assert!(!names_cache(
            &wide(r"\Device\HarddiskVolume9\games\cache\gpu\a.nvph"),
            DEFAULT_PATTERN
        ));
        // An empty pattern matches nothing: nothing would be trimmed otherwise.
        assert!(!names_cache(&dxcache, ""));
    }

    #[test]
    fn a_view_is_taken_out_in_64_mib_pieces() {
        let base = 0x7f00_0000_0000usize;
        let view = View {
            base,
            len: 160 << 20,
        };
        assert_eq!(
            view.pieces().collect::<Vec<_>>(),
            [
                (base, 64 << 20),
                (base + (64 << 20), 64 << 20),
                (base + (128 << 20), 32 << 20),
            ]
        );
        assert!(view.pieces().all(|(_, len)| len <= PIECE));
        // A whole number of pieces has no empty tail.
        assert_eq!(View { base, len: 128 << 20 }.pieces().count(), 2);
        // The last piece is what is left, down to one byte.
        assert_eq!(
            View { base, len: PIECE + 1 }.pieces().last(),
            Some((base + PIECE, 1))
        );
        assert_eq!(View { base, len: 0 }.pieces().count(), 0);
    }

    #[test]
    fn a_stop_mid_view_is_not_an_unexpected_skip() {
        // A 160 MiB view is three pieces; a stop seen before the second leaves two,
        // and that is the process ending, not the invariant the log line says must
        // be 0. Counted in the old single field, this run's last look lied.
        let stopped = Untaken::at(3, 1, Verdict::Stopped);
        assert_eq!((stopped.stopped, stopped.missed), (2, 0));
        assert_eq!(stopped.missed, 0, "a stop is not a skipped piece");
        // A stop before the first piece leaves all three; before the last, one.
        assert_eq!(Untaken::at(3, 0, Verdict::Stopped).stopped, 3);
        assert_eq!(Untaken::at(3, 2, Verdict::Stopped).stopped, 1);
        // A range that stopped being the view is the unexpected case, and keeps the
        // invariant's meaning.
        let gone = Untaken::at(3, 1, Verdict::Gone);
        assert_eq!((gone.stopped, gone.missed), (0, 2));
        assert_ne!(gone.missed, 0);
        // A walk that carries on leaves nothing, so the view counts as trimmed.
        assert_eq!(Untaken::at(3, 3, Verdict::Take), Untaken::default());
    }

    #[test]
    fn the_run_is_five_looks_a_minute_apart() {
        assert_eq!(Plan::asked(false), None);
        let plan = Plan::asked(true).expect("asked for");
        assert_eq!(plan.looks, LOOKS);
        assert_eq!(plan.every, EVERY);
        assert_eq!(plan.every * plan.looks, Duration::from_secs(300));
    }
}
