//! Trims the driver's shader-cache views out of the process working set
//! (`LVINUX_DRIVER_CACHE_TRIM=1`; off by default).
//!
//! The NVIDIA driver maps each cached shader it compiles (`\nvidia\dxcache\*.nvph`)
//! into the process and leaves it mapped. The pages count against the process working
//! set, and Windows keeps them resident while RAM is needed elsewhere. `VirtualUnlock`
//! on such a view, which is not locked, fails with `ERROR_NOT_LOCKED` and has taken its
//! pages out of the working set; the driver reads them back through the same view when
//! it needs them. An address-space walk finds the views (`VirtualQuery`, and
//! `K32GetMappedFileNameW` for the mapped file's name), and a look a minute catches
//! what the title compiles as it runs.
//!
//! While the PC is short of memory a look also re-trims what was trimmed before: with
//! available physical RAM under `LVINUX_DRIVER_CACHE_PRESSURE_MB` (default 3072 MiB,
//! `0` never), every mapped view of the cache is taken out again at each look, because
//! the driver has faulted the pages freed earlier back in. [`trim_now`] cuts the minute
//! short, so the pressure path (`residency::refresh`, on the rising edge) has the views
//! re-trimmed at once instead of up to a minute later; under the wait mutex it bumps a
//! generation counter and signals a condvar, holding that mutex only for those two
//! steps and never across I/O or a scan.
//!
//! Where the host will not say how much RAM is free (`GlobalMemoryStatusEx` fails)
//! there is no pressure line to watch: the worker keeps the first port's fixed run of
//! [`LOOKS`] looks and ends.
//!
//! Ported from the vodka fork (`target/fork-review/vodka`, its
//! `crates/larp-gpu/src/drivercache.rs`; GPL-3.0, ours GPL-3.0-or-later), identifiers
//! renamed one for one. The once-a-minute pressure worker, the 3072 MiB default and
//! the immediate wake are from MiniXS (`crates/larp-gpu/src/drivercache.rs:1-25,83-129`;
//! GPL-3.0-or-later; its own header: "Ported from DropItLikeItsHot"). Its measurement,
//! not ours: its 0.3.0 changelog records up to 2,992 MB (~3.0 GB) of working set
//! released in live open-world runs, and makes no frame-time claim; neither does this
//! port. Ours is opt-in until measured on our title: the fork's switch is on by
//! default, this one is exactly `1` and off.
//!
//! What it costs: one thread at `THREAD_PRIORITY_IDLE`, a walk of the address space a
//! minute for the life of the process in O(log N) probes per allocation (the fork cut
//! its walk from ~80,000 ms / 35 % kernel CPU to under 50 ms by skipping an allocation
//! instead of stepping through its regions), and `VirtualUnlock` in 64 MiB pieces with
//! 2 ms between pieces. The walk allocates nothing per region: the mapped name is
//! matched in a stack buffer. The thread stops on [`stop`] (`host::shut_down`); the
//! switch is read once (`crate::asked_for!`) and so is the pressure line (`OnceLock`).
//! `LVINUX_DRIVER_CACHE_PATH` overrides the path fragment matched (default
//! [`DEFAULT_PATTERN`], `\nvidia\dxcache\`), for a driver that keeps its cache
//! elsewhere.
//!
//! `shortcut:` the MiniXS switch takes the scan interval in seconds (`0` disables) and
//! the fork's original also takes `report`, reporting working-set residency through
//! `K32QueryWorkingSetEx` (hundreds of syscalls across gigabytes per look). This port
//! has no reader for either: exact-`1` on, a fixed [`EVERY`], the trim's own lines
//! only.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

/// The path fragment by which a mapped file is the driver's shader cache, in the path
/// as the system gives it (`\Device\HarddiskVolumeN\...\NVIDIA\DXCache\x.nvph`).
const DEFAULT_PATTERN: &str = r"\nvidia\dxcache\";

/// Looks per process in the fixed run, then the thread ends.
const LOOKS: u32 = 5;

/// Wait before each look, and between looks.
const EVERY: Duration = Duration::from_secs(60);

/// Available physical RAM under which every view is trimmed again, in MiB.
const DEFAULT_LOW_MB: u64 = 3072;

/// Bytes taken out of the working set per `VirtualUnlock`.
const PIECE: usize = 64 << 20;

/// The page size the walk aligns its bisection to.
const PAGE: usize = 4096;

/// What one look takes out of the working set.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Trim {
    /// Nothing to take out: no view is new, and none was trimmed before to take
    /// out again (RAM may still be short).
    Nothing,
    /// The views mapped since the last look.
    Fresh,
    /// Every view of the cache: RAM is under the pressure line and views were
    /// trimmed before.
    Again,
}

/// One look's decision: what it trims, and when the next look is (`None`: the
/// host will not say how much RAM is free and the fixed run is over).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Step {
    trim: Trim,
    next: Option<Duration>,
}

/// What the look numbered `look` does: `free` bytes of available physical RAM
/// (`None` where the host will not say), the pressure line `low_mb` in MiB (`0`:
/// never again), `fresh` views mapped since the last look and `done` views trimmed
/// before (both among the views mapped now).
///
/// The line is strict: exactly `low_mb` MiB free is not short. Without a
/// measurement there is no pressure line to watch, so the first port's fixed run
/// applies: [`LOOKS`] looks, then the thread ends.
fn decide(free: Option<u64>, low_mb: u64, fresh: usize, done: usize, look: u32) -> Step {
    let short = free.is_some_and(|available| short_of_memory(available, low_mb));
    let trim = if short && done > 0 {
        Trim::Again
    } else if fresh > 0 {
        Trim::Fresh
    } else {
        Trim::Nothing
    };
    let next = match free {
        None if look >= LOOKS => None,
        _ => Some(EVERY),
    };
    Step { trim, next }
}

/// Whether `available` bytes are under the `low_mb` MiB pressure line; `0` MiB is
/// never short.
fn short_of_memory(available: u64, low_mb: u64) -> bool {
    low_mb != 0 && available < low_mb.saturating_mul(1 << 20)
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

/// Generation counter and condvar: [`trim_now`] bumps the generation and signals the
/// trimmer's wait, which cuts the rest of the minute.
static WAKE: (Mutex<u64>, Condvar) = (Mutex::new(0), Condvar::new());

/// Whether [`start`] spawned the trimmer; [`trim_now`] is a no-op before that.
static STARTED_TRIM: AtomicBool = AtomicBool::new(false);

/// How a wait for the next look ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Cycle {
    /// [`stop`] was called: the trimmer ends.
    Stop,
    /// [`EVERY`] passed: the scheduled look.
    Waited,
    /// [`trim_now`] cut the wait short: look now.
    Woken,
}

/// Waits up to `timeout` for the scheduled look, or until [`trim_now`] bumps the
/// generation, or until [`stop`]. `seen` is the generation the wait starts from and is
/// updated with the one it ended at.
fn wait_for_cycle(seen: &mut u64, timeout: Duration) -> Cycle {
    let guard = WAKE.0.lock().unwrap_or_else(|error| error.into_inner());
    let (guard, timed_out) = WAKE
        .1
        .wait_timeout_while(guard, timeout, |generation| {
            *generation == *seen && !stopping()
        })
        .unwrap_or_else(|error| error.into_inner());
    *seen = *guard;
    if stopping() {
        Cycle::Stop
    } else if timed_out.timed_out() {
        Cycle::Waited
    } else {
        Cycle::Woken
    }
}

/// Whether [`stop`] was called.
#[cfg(windows)]
fn stopping() -> bool {
    STOP.load(Ordering::Relaxed)
}

/// The trimmer never runs where [`stop`] does not exist.
#[cfg(not(windows))]
fn stopping() -> bool {
    false
}

/// Wakes the trimmer so it looks and trims the cache now instead of at the next
/// [`EVERY`]. Called by the pressure path (`residency::refresh`, on the rising edge);
/// a no-op while the trimmer is off. It takes [`WAKE`]'s mutex, so on the title thread
/// it can wait briefly behind [`stop`], another [`trim_now`], or the trimmer copying
/// the generation after a wake; the wait itself releases the mutex, so it never waits
/// across I/O or a scan.
pub(crate) fn trim_now() {
    if !STARTED_TRIM.load(Ordering::Acquire) {
        return;
    }
    let mut generation = WAKE.0.lock().unwrap_or_else(|error| error.into_inner());
    *generation = generation.wrapping_add(1);
    WAKE.1.notify_all();
}

/// Starts the trimmer, once per process, when `LVINUX_DRIVER_CACHE_TRIM=1`. Called at
/// every submission (`host::sweep`); only the first call does anything.
#[cfg(windows)]
pub(crate) fn start() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        if !switch_asked() {
            return;
        }
        STARTED_TRIM.store(true, Ordering::Release);
        if let Err(error) = std::thread::Builder::new()
            .name("lvinux-driver-cache".into())
            .spawn(run)
        {
            STARTED_TRIM.store(false, Ordering::Release);
            tracing::warn!(%error, "could not start the driver cache trimmer");
        }
    });
}

/// Asks the trimmer to stop: its next wait, region or piece is its last. Called at
/// process end (`host::shut_down`); the thread is detached, so nothing waits for it.
#[cfg(windows)]
pub(crate) fn stop() {
    STOP.store(true, Ordering::Relaxed);
    // Cut the minute short so the thread need not sleep it out before ending.
    let _guard = WAKE.0.lock().unwrap_or_else(|error| error.into_inner());
    WAKE.1.notify_all();
}

/// Whether the trimmer was asked for: exactly `LVINUX_DRIVER_CACHE_TRIM=1`, read once.
#[cfg(windows)]
fn switch_asked() -> bool {
    crate::asked_for!("LVINUX_DRIVER_CACHE_TRIM")
}

/// The pressure line in MiB: `LVINUX_DRIVER_CACHE_PRESSURE_MB`, or [`DEFAULT_LOW_MB`];
/// `0` never re-trims. Read once.
#[cfg(windows)]
fn low_mb() -> u64 {
    static LOW_MB: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *LOW_MB.get_or_init(|| {
        std::env::var("LVINUX_DRIVER_CACHE_PRESSURE_MB")
            .ok()
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or(DEFAULT_LOW_MB)
    })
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

/// The trimmer: a look a minute, or when [`trim_now`] asks, taking out the views that
/// appeared since the look before; while RAM is under the pressure line, every view is
/// taken out again. Where the host will not say how much RAM is free, the first port's
/// fixed [`LOOKS`] looks and the thread ends.
#[cfg(windows)]
fn run() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_IDLE,
    };
    // SAFETY: sets the priority of this maintenance thread only, so its walk and its
    // unlocks never preempt a title or D3D12 thread.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_IDLE);
    }
    let pattern = pattern();
    let low_mb = low_mb();
    let mut done: Vec<View> = Vec::new();
    let mut look = 0u32;
    // A wake that came before this read is consumed: there was no look to cut short.
    let mut seen = *WAKE.0.lock().unwrap_or_else(|error| error.into_inner());
    loop {
        let cycle = wait_for_cycle(&mut seen, EVERY);
        if cycle == Cycle::Stop {
            return;
        }
        look = look.saturating_add(1);
        let began = Instant::now();
        let views = find(pattern);
        done.retain(|view| views.contains(view));
        // The candidates are collected first: filtering `views` would borrow `done`
        // for as long as the loop runs, and the loop pushes into it.
        let fresh: Vec<View> = views.iter().copied().filter(|view| !done.contains(view)).collect();
        let free = crate::host::available_physical_ram();
        let step = decide(free, low_mb, fresh.len(), done.len(), look);
        let free_mb = free.map(|bytes| bytes >> 20);
        let mapped_mb: u64 = views.iter().map(|view| view.len as u64).sum::<u64>() >> 20;
        tracing::debug!(
            "driver shader cache (LVINUX_DRIVER_CACHE_TRIM), look {look} ({cycle:?}): {} views of {mapped_mb} MB mapped; {} fresh, {} trimmed before; the PC has {} MB free (pressure line {low_mb} MB); {}; next {}",
            views.len(),
            fresh.len(),
            done.len(),
            free_mb.map_or_else(|| "unknown".to_owned(), |mb| mb.to_string()),
            match step.trim {
                Trim::Nothing => "nothing to trim",
                Trim::Fresh => "trimming the fresh views",
                Trim::Again => "trimming every view again",
            },
            match step.next {
                Some(wait) => format!("in {} s", wait.as_secs()),
                None => "none: the host will not say how much RAM is free, the thread ends"
                    .to_owned(),
            },
        );
        let targets: &[View] = match step.trim {
            Trim::Nothing => &[],
            Trim::Fresh => &fresh,
            Trim::Again => &views,
        };
        if !targets.is_empty() {
            let trimmed_mb: u64 = targets.iter().map(|view| view.len as u64).sum::<u64>() >> 20;
            let mut missed = 0u64;
            let mut stopped = 0u64;
            for &view in targets {
                let left = take_out(view, pattern);
                missed += left.missed;
                stopped += left.stopped;
                if left.stopped == 0 && left.missed == 0 && !done.contains(&view) {
                    done.push(view);
                }
            }
            let ms = began.elapsed().as_millis();
            if step.trim == Trim::Again {
                tracing::info!(
                    "driver shader cache: the PC has {} MB available (under LVINUX_DRIVER_CACHE_PRESSURE_MB {low_mb}): {} views of {trimmed_mb} MB taken out of the working set again; pieces skipped as the range was no longer that view {missed} (must be 0); pieces left as the process was stopping {stopped}; {ms} ms",
                    free_mb.unwrap_or(0),
                    targets.len(),
                );
            } else {
                tracing::info!(
                    "driver shader cache (LVINUX_DRIVER_CACHE_TRIM), look {look}: {} views of {mapped_mb} MB mapped; {} new, trimmed from the working set; the PC has {} MB free; pieces skipped {missed} (must be 0); stopped {stopped}; {ms} ms",
                    views.len(),
                    targets.len(),
                    free_mb.map_or_else(|| "unknown".to_owned(), |mb| mb.to_string()),
                );
            }
        }
        if step.next.is_none() {
            return;
        }
    }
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

    /// `mb` MiB in bytes, the pressure line's unit.
    fn mib(mb: u64) -> u64 {
        mb << 20
    }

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
        // 160 MiB: two whole pieces and the 32 MiB left.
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
        // The piece boundaries: one whole piece, one byte over, one byte under.
        assert_eq!(
            View { base, len: PIECE }.pieces().collect::<Vec<_>>(),
            [(base, PIECE)]
        );
        assert_eq!(
            View { base, len: PIECE + 1 }.pieces().collect::<Vec<_>>(),
            [(base, PIECE), (base + PIECE, 1)]
        );
        assert_eq!(
            View { base, len: PIECE - 1 }.pieces().collect::<Vec<_>>(),
            [(base, PIECE - 1)]
        );
        // Every length is covered exactly, and no piece goes over 64 MiB.
        for len in [0, 1, PIECE - 1, PIECE, PIECE + 1, 128 << 20, (160 << 20) + 7] {
            let pieces: Vec<(usize, usize)> = View { base, len }.pieces().collect();
            assert_eq!(
                pieces.iter().map(|&(_, piece)| piece).sum::<usize>(),
                len,
                "len {len}"
            );
            assert!(
                pieces.iter().all(|&(_, piece)| piece <= PIECE),
                "len {len}"
            );
        }
        // A whole number of pieces has no empty tail.
        assert_eq!(View { base, len: 128 << 20 }.pieces().count(), 2);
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
    fn the_pressure_line_is_strict_and_can_be_switched_off() {
        // The default is the fork's line: 3 GiB.
        assert_eq!(mib(DEFAULT_LOW_MB), 3 << 30);
        // Exactly the line is not under it; one byte less is.
        assert!(short_of_memory(mib(DEFAULT_LOW_MB) - 1, DEFAULT_LOW_MB));
        assert!(!short_of_memory(mib(DEFAULT_LOW_MB), DEFAULT_LOW_MB));
        assert!(!short_of_memory(mib(DEFAULT_LOW_MB) + 1, DEFAULT_LOW_MB));
        // Anything is short of zero RAM...
        assert!(short_of_memory(0, DEFAULT_LOW_MB));
        // ...and `0` MiB disables the line, whatever is free.
        assert!(!short_of_memory(0, 0));
        assert!(!short_of_memory(mib(1), 0));
    }

    #[test]
    fn fresh_views_are_trimmed_and_the_next_look_is_a_minute_away() {
        assert_eq!(EVERY, Duration::from_secs(60));
        let step = decide(Some(mib(4096)), 3072, 2, 0, 1);
        assert_eq!(
            step,
            Step {
                trim: Trim::Fresh,
                next: Some(EVERY),
            }
        );
        // Nothing new, RAM plenty: nothing to do, and still a look a minute later.
        let step = decide(Some(mib(4096)), 3072, 0, 3, 1);
        assert_eq!(
            step,
            Step {
                trim: Trim::Nothing,
                next: Some(EVERY),
            }
        );
    }

    #[test]
    fn views_are_trimmed_again_only_under_the_line_and_after_a_first_trim() {
        // Under the line with views trimmed before: again.
        assert_eq!(
            decide(Some(mib(3072) - 1), 3072, 0, 3, 1).trim,
            Trim::Again
        );
        // Exactly the line: not short.
        assert_eq!(decide(Some(mib(3072)), 3072, 0, 3, 1).trim, Trim::Nothing);
        // Short, but nothing has been trimmed before: the fresh views only.
        assert_eq!(decide(Some(mib(512)), 3072, 2, 0, 1).trim, Trim::Fresh);
        // The line switched off: never again, however little is free.
        assert_eq!(decide(Some(0), 0, 0, 3, 1).trim, Trim::Nothing);
        // A pressure re-trim still schedules the next look.
        assert_eq!(decide(Some(0), 3072, 0, 1, 1).next, Some(EVERY));
    }

    #[test]
    fn without_a_ram_measurement_the_fixed_run_still_ends_after_five_looks() {
        // The first port: five looks a minute apart, new views trimmed each look.
        assert_eq!(LOOKS, 5);
        for look in 1..LOOKS {
            assert_eq!(
                decide(None, 3072, 1, 0, look).next,
                Some(EVERY),
                "look {look}"
            );
        }
        let last = decide(None, 3072, 1, 0, LOOKS);
        assert_eq!(last.trim, Trim::Fresh);
        assert_eq!(last.next, None);
        // A look is a look even with nothing new: the bound is the count, not trims.
        assert_eq!(decide(None, 3072, 0, 0, LOOKS - 1).next, Some(EVERY));
        assert_eq!(decide(None, 3072, 0, 0, LOOKS).next, None);
        // 5 looks 60 s apart: the old run.
        assert_eq!(EVERY * LOOKS, Duration::from_secs(300));
        // A measured host is not bound by it.
        assert_eq!(
            decide(Some(mib(4096)), 3072, 0, 0, LOOKS * 100).next,
            Some(EVERY)
        );
    }

    /// Serialises the tests that drive the process-wide [`WAKE`] and [`STOP`]: each
    /// one sets global state, so they must not overlap.
    static WAKE_TESTS: Mutex<()> = Mutex::new(());

    #[test]
    fn the_wait_ends_on_its_timeout_or_at_a_wake() {
        let _serial = WAKE_TESTS.lock().unwrap_or_else(|error| error.into_inner());
        // No wake owed: the interval runs out.
        let mut seen = *WAKE.0.lock().unwrap_or_else(|error| error.into_inner());
        let began = Instant::now();
        assert_eq!(
            wait_for_cycle(&mut seen, Duration::from_millis(20)),
            Cycle::Waited
        );
        assert!(began.elapsed() < Duration::from_secs(2));
        // A wake already owed: the wait returns at once instead of the full interval.
        // The switch is global: put it back so the tests stay order-independent.
        let was_started = STARTED_TRIM.swap(true, Ordering::AcqRel);
        let mut seen = *WAKE.0.lock().unwrap_or_else(|error| error.into_inner());
        let began = Instant::now();
        trim_now();
        STARTED_TRIM.store(was_started, Ordering::Release);
        assert_eq!(
            wait_for_cycle(&mut seen, Duration::from_secs(10)),
            Cycle::Woken
        );
        assert!(
            began.elapsed() < Duration::from_secs(2),
            "trim_now did not wake the wait"
        );
    }

    /// The stop is what ends the thread at process end; a stop that only set the
    /// flag would leave a waiting look asleep for the rest of its interval.
    #[cfg(windows)]
    #[test]
    fn a_stop_wakes_a_waiting_look_at_once() {
        let _serial = WAKE_TESTS.lock().unwrap_or_else(|error| error.into_inner());
        STOP.store(false, Ordering::Relaxed);
        let (cycle, elapsed) = std::thread::scope(|scope| {
            let waiter = scope.spawn(|| {
                let mut seen = *WAKE.0.lock().unwrap_or_else(|error| error.into_inner());
                let began = Instant::now();
                let cycle = wait_for_cycle(&mut seen, Duration::from_secs(5));
                (cycle, began.elapsed())
            });
            // Let the waiter reach `wait_timeout_while` before the stop.
            std::thread::sleep(Duration::from_millis(100));
            stop();
            waiter.join().expect("the waiting thread does not panic")
        });
        STOP.store(false, Ordering::Relaxed);
        assert_eq!(cycle, Cycle::Stop, "a stop must end the wait as Stop");
        assert!(
            elapsed < Duration::from_secs(2),
            "stop did not wake the wait: {elapsed:?}"
        );
    }
}
