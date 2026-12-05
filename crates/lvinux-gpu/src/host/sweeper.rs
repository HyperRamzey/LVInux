//! The once-a-second sweep ([`super::sweep`]) on a thread of its own, at a
//! priority below normal, in place of the submitting thread
//! (`LVINUX_SWEEP_OFF_THREAD=1`; off by default).
//!
//! Ported from the Darner fork's `SWEEP_OFF_THREAD` (that tree's
//! `crates/darner-gpu/src/host/sweeper.rs`; identifiers renamed one for
//! one). Its measurements, not ours, on a Ryzen 5 5600X with an RTX 3060
//! 12 GB and a Series S (2026-11-30): a sweep made inline cost a median of
//! 56-67 ms while walking (130-242 ms at worst), frames with one were busy
//! 115-141 ms against 49-57, and a present pause of ~200 ms followed within
//! three frames after 40-78 % of them. There the slot eviction was ~85 % of
//! the sweep's samples and already moved aside; here the whole pass moves,
//! as nothing in it needs the submitting thread.
//!
//! What moves: all of the sweep's once-a-second work — the pressure trims
//! (idle lists, spare uploads and chunks, read-back buffers, send buffers,
//! spare linear textures), the UAV spares, the blocks' room and the
//! `memory now:` line, `crate::pipeline::trim_library`, the three
//! `let_go_idle`s (windows, staging buffers, host copies of textures), and,
//! in diagnostics builds, `crate::book::check`.
//!
//! What stays on the submitting thread, and why:
//! - The word that a sweep is due ([`ask`]): an atomic swap and an unpark,
//!   never a wait. The once-a-second gate in front of it stays there too,
//!   so the thread is not woken at every submission.
//! - `crate::inplace::tick`: it is called at every submission, not once a
//!   second, and its probe reads the title's memory through the card at a
//!   moment of the submitting thread's choosing.
//! - With `LVINUX_UPCOPY_CHECK=1` the sweep stays inline, settle and all:
//!   its look (`upcheck::at_rest`) needs the card at rest, which only the
//!   submitting thread can make ([`super::sweep_off_thread`]).
//! - The idle reclaim a draw asks for: with the switch on it goes to the
//!   thread as a whole pass (its `let_go_idle` is the one asked for); with
//!   no thread to take the word it is done inline, as before.
//!
//! Why it holds on another thread, at another moment than "before a
//! submission starts" (the argument of the fork's `sweep ahead`, which
//! already sweeps with flights in the air):
//! - Each part lets go only of what nothing names: no list (a list holds
//!   what it names until it is settled and reset, so nothing the submission
//!   being prepared names can go), no descriptor slot, no pass, and nothing
//!   used for seconds. Each look decides under the lock of what it takes,
//!   the lock every other thread hands objects out under: the title's
//!   threads and the list threads already run beside the sweep, and the
//!   submitting thread is now one more such. A thread that took a host
//!   texture and has not yet recorded it is protected by the idle time alone,
//!   the shortcut noted at `crate::resource::let_go_idle`.
//! - What goes, goes by `crate::host::retire`, which keeps it until every
//!   submission begun, and those queued, has finished: the same rule from
//!   any thread.
//! - The spare pools it trims hold only what has finished on the card; they
//!   are taken under their own locks, held for a few pointer moves, and what
//!   goes is dropped after the lock.
//! - Passes are one at a time (one thread), and a sweep asked for while one
//!   is still going replaces any not yet begun: the newest wins, and passes
//!   never pile up ([`Line`]).
//!
//! Locks: the textures' own look is bounded by its time budget, and the
//! blocks' pools are tried and passed by when busy. The windows' look takes
//! its table's write lock for the one look, as it does inline. A pass that
//! works more than [`SLICE`] yields between its steps ([`slice`]): on a
//! 6-core CPU the list threads have the cores first. (`slice` is never
//! called with a lock held.)
//!
//! `shortcut:` the fork measures and logs the longest holds of the table of
//! textures, the heaps and the windows (`Held` there). This tree has no
//! hooks in those looks to report a hold, so only the submitting thread's
//! time on sweep duties, the pass's work, its yields and the words replaced
//! are kept (`Stats`). The census word of [`Line`] is kept and tested as
//! the fork has it, but no caller in this tree asks for it: our memory
//! census is `crate::copystat::log_memory`, reached from `copystat::log` on
//! its own schedule rather than from the sweep.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Whether the whole sweep goes to its thread (`LVINUX_SWEEP_OFF_THREAD=1`).
pub(crate) fn on() -> bool {
    #[cfg(test)]
    if let Some(forced) = forced_switch() {
        return forced;
    }
    crate::asked_for!("LVINUX_SWEEP_OFF_THREAD")
}

/// What a pass is to do, taken at once ([`Line::take`]).
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Due {
    /// A whole sweep, asked for at this moment (`now_ms`).
    pub(crate) whole: Option<u64>,
    /// The memory census (diagnostics).
    pub(crate) census: bool,
}

/// The work due, newest of each kind: a word given never waits on the thread
/// (both are atomics), and one given while another of its kind waits
/// replaces it.
pub(crate) struct Line {
    whole: AtomicU64,
    census: AtomicBool,
    worker: OnceLock<std::thread::Thread>,
    /// Words that replaced one not yet begun.
    replaced: AtomicU64,
}

impl Line {
    pub(crate) const fn new() -> Self {
        Self { whole: AtomicU64::new(0), census: AtomicBool::new(false), worker: OnceLock::new(), replaced: AtomicU64::new(0) }
    }

    /// The thread that takes the work: woken by every word.
    pub(crate) fn serve_here(&self) {
        let _ = self.worker.set(std::thread::current());
    }

    /// A whole sweep, asked for at `now` (in ms). True if it replaced one
    /// not yet begun.
    pub(crate) fn ask_whole(&self, now: u64) -> bool {
        let replaced = self.whole.swap(now.max(1), Ordering::AcqRel) != 0;
        if replaced {
            self.replaced.fetch_add(1, Ordering::Relaxed);
        }
        self.wake();
        replaced
    }

    /// The census word is kept for the fork's line semantics and its tests;
    /// no caller in this tree asks (see the module's `shortcut:` note).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn ask_census(&self) {
        self.census.store(true, Ordering::Release);
        self.wake();
    }

    fn wake(&self) {
        if let Some(worker) = self.worker.get() {
            worker.unpark();
        }
    }

    /// What is due, taken; `None` if nothing is.
    pub(crate) fn take(&self) -> Option<Due> {
        let whole = self.whole.swap(0, Ordering::AcqRel);
        let census = self.census.swap(false, Ordering::AcqRel);
        (whole != 0 || census).then_some(Due { whole: (whole != 0).then_some(whole), census })
    }

    /// What is due next, waited for: called by the thread of
    /// [`Self::serve_here`]. (An unpark before the park lets it through.)
    pub(crate) fn next(&self) -> Due {
        loop {
            if let Some(due) = self.take() {
                return due;
            }
            std::thread::park();
        }
    }
}

static LINE: Line = Line::new();

/// Whether the sweep's thread is there, made at the first call.
fn thread() -> bool {
    #[cfg(test)]
    if let Some(made) = forced_thread() {
        return made;
    }
    static MADE: OnceLock<bool> = OnceLock::new();
    *MADE.get_or_init(|| {
        let made = std::thread::Builder::new().name("lvinux-sweep".into()).spawn(run).is_ok();
        if made {
            tracing::info!("the sweep's thread is made: the whole sweep runs there (LVINUX_SWEEP_OFF_THREAD)");
        } else {
            tracing::warn!("the sweep's thread was not made; the sweep stays on the submitting thread");
        }
        made
    })
}

fn run() {
    crate::cores::keep_off_the_frames_cores("lvinux-sweep");
    {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
        };
        // SAFETY: this thread's own priority.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
    }
    HERE.set(true);
    LINE.serve_here();
    loop {
        let due = LINE.next();
        SLICES.with_borrow_mut(|s| *s = Slices::begin("the pass's start"));
        if due.whole.is_some() {
            super::sweep_pass(false);
        }
        if due.census {
            // (`copystat::log_memory` in the fork; ours runs from
            // `copystat::log`'s own schedule, so only the slice is marked)
            slice("the memory census");
        }
        let done = SLICES.with_borrow_mut(Slices::end);
        STATS.pass(&done);
        line();
    }
}

/// Asks for a whole sweep at `now`; false if there is no thread for it (the
/// caller sweeps itself). Never waits.
pub(crate) fn ask(now: u64) -> bool {
    #[cfg(test)]
    ASKED.fetch_add(1, Ordering::Relaxed);
    if !thread() {
        return false;
    }
    LINE.ask_whole(now);
    true
}

thread_local! {
    static HERE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static SLICES: RefCell<Slices> = RefCell::new(Slices::begin(""));
}

/// Whether this is the sweep's thread.
pub(crate) fn here() -> bool {
    HERE.get()
}

/// Work between yields, at most.
pub(crate) const SLICE: Duration = Duration::from_millis(5);
/// The yield.
const YIELD: Duration = Duration::from_millis(1);

/// A pass's time: work (yields left out), its steps, and its yields.
#[derive(Debug)]
pub(crate) struct Slices {
    step: &'static str,
    step_work: Duration,
    /// Since the last yield or step's end.
    mark: Instant,
    since_yield: Duration,
    work: Duration,
    longest_step: (Duration, &'static str),
    yields: u64,
}

impl Slices {
    pub(crate) fn begin(step: &'static str) -> Self {
        Self {
            step,
            step_work: Duration::ZERO,
            mark: Instant::now(),
            since_yield: Duration::ZERO,
            work: Duration::ZERO,
            longest_step: (Duration::ZERO, ""),
            yields: 0,
        }
    }

    fn run(&mut self) {
        let now = Instant::now();
        let ran = now - self.mark;
        self.step_work += ran;
        self.since_yield += ran;
        self.mark = now;
    }

    fn close_step(&mut self) {
        if self.step_work > self.longest_step.0 {
            self.longest_step = (self.step_work, self.step);
        }
        self.step_work = Duration::ZERO;
    }

    /// Between two pieces of work: the step is `step` from here on; past
    /// `most` of work since the last yield, `pause` is called (the yield).
    pub(crate) fn between(&mut self, step: &'static str, most: Duration, pause: impl FnOnce()) {
        self.run();
        if step != self.step {
            self.close_step();
            self.step = step;
        }
        if self.since_yield >= most {
            self.work += std::mem::take(&mut self.since_yield);
            pause();
            self.yields += 1;
            self.mark = Instant::now();
        }
    }

    pub(crate) fn end(&mut self) -> Self {
        self.run();
        self.close_step();
        self.work += std::mem::take(&mut self.since_yield);
        std::mem::replace(self, Self::begin(""))
    }
}

/// On the sweep's thread, between two pieces of a pass (never with a lock
/// held): the step is `step` from here on, and past [`SLICE`] of work the
/// thread yields. Elsewhere nothing.
pub(crate) fn slice(step: &'static str) {
    if here() {
        SLICES.with_borrow_mut(|s| s.between(step, SLICE, || std::thread::sleep(YIELD)));
    }
}

/// The submitting thread's time on the sweep's duties (with [`on`]: the
/// gate and the word).
pub(crate) fn submit_side(took: Duration) {
    STATS.asks.fetch_add(1, Ordering::Relaxed);
    STATS.submit_us.fetch_add(took.as_micros() as u64, Ordering::Relaxed);
}

/// Since the last `sweep aside:` line.
struct Stats {
    passes: AtomicU64,
    work_us: AtomicU64,
    longest_pass_us: AtomicU64,
    longest_step: Mutex<(Duration, &'static str)>,
    yields: AtomicU64,
    asks: AtomicU64,
    submit_us: AtomicU64,
    line_at: AtomicU64,
}

static STATS: Stats = Stats {
    passes: AtomicU64::new(0),
    work_us: AtomicU64::new(0),
    longest_pass_us: AtomicU64::new(0),
    longest_step: Mutex::new((Duration::ZERO, "")),
    yields: AtomicU64::new(0),
    asks: AtomicU64::new(0),
    submit_us: AtomicU64::new(0),
    line_at: AtomicU64::new(0),
};

impl Stats {
    fn pass(&self, done: &Slices) {
        let us = done.work.as_micros() as u64;
        self.passes.fetch_add(1, Ordering::Relaxed);
        self.work_us.fetch_add(us, Ordering::Relaxed);
        self.longest_pass_us.fetch_max(us, Ordering::Relaxed);
        self.yields.fetch_add(done.yields, Ordering::Relaxed);
        let mut longest = self.longest_step.lock().unwrap_or_else(|e| e.into_inner());
        if done.longest_step.0 > longest.0 {
            *longest = done.longest_step;
        }
    }
}

/// The `sweep aside:` line, at most once a second, from the sweep's thread.
fn line() {
    let now = super::now_ms();
    let at = STATS.line_at.load(Ordering::Relaxed);
    if now < at + 1000 {
        return;
    }
    STATS.line_at.store(now, Ordering::Relaxed);
    let take = |a: &AtomicU64| a.swap(0, Ordering::Relaxed);
    let ms = |us: u64| us as f64 / 1e3;
    let (step_took, step) = std::mem::take(&mut *STATS.longest_step.lock().unwrap_or_else(|e| e.into_inner()));
    tracing::info!(
        "sweep aside: {} passes, {:.1} ms of work (longest pass {:.1} ms, longest step {:.1} ms: {step}), {} yields, {} replaced \
         before they began; the submitting thread {:.2} ms on sweep duties in {} words",
        take(&STATS.passes),
        ms(take(&STATS.work_us)),
        ms(take(&STATS.longest_pass_us)),
        step_took.as_secs_f64() * 1e3,
        take(&STATS.yields),
        take(&LINE.replaced),
        ms(take(&STATS.submit_us)),
        take(&STATS.asks),
    );
}

/// Tests drive the switch and the thread's presence, so the gate can be
/// exercised without a title, a card or a spawned thread.
#[cfg(test)]
static FORCED_SWITCH: std::sync::atomic::AtomicI8 = std::sync::atomic::AtomicI8::new(-1);
#[cfg(test)]
static FORCED_THREAD: std::sync::atomic::AtomicI8 = std::sync::atomic::AtomicI8::new(-1);
/// [`ask`] calls, for the tests of [`super::sweep_with`].
#[cfg(test)]
static ASKED: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
fn forced_switch() -> Option<bool> {
    match FORCED_SWITCH.load(Ordering::Relaxed) {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

#[cfg(test)]
fn forced_thread() -> Option<bool> {
    match FORCED_THREAD.load(Ordering::Relaxed) {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

#[cfg(test)]
fn force_switch(value: Option<bool>) {
    FORCED_SWITCH.store(value.map_or(-1, i8::from), Ordering::Relaxed);
}

#[cfg(test)]
fn force_thread(value: Option<bool>) {
    FORCED_THREAD.store(value.map_or(-1, i8::from), Ordering::Relaxed);
}

#[cfg(test)]
fn asked() -> u64 {
    ASKED.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::{Due, Line, Slices};
    use std::sync::atomic::Ordering::Relaxed;
    use std::sync::{Arc, Barrier, mpsc};
    use std::time::Duration;

    fn leaked() -> &'static Line {
        Box::leak(Box::new(Line::new()))
    }

    /// A whole sweep asked for runs on the thread that serves the line, not
    /// on the one that asked.
    #[test]
    fn a_sweep_asked_for_is_taken_by_the_serving_thread() {
        let line = leaked();
        let me = std::thread::current().id();
        let (ready, is_ready) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            line.serve_here();
            ready.send(()).unwrap();
            let due = line.next();
            (std::thread::current().id(), due)
        });
        is_ready.recv().unwrap();
        assert!(!line.ask_whole(1234));
        let (them, due) = worker.join().unwrap();
        assert_ne!(them, me);
        assert_eq!(due, Due { whole: Some(1234), census: false });
    }

    /// Sweeps asked for while a pass runs do not pile up: the newest
    /// replaces any not yet begun, and the asker never waits for the pass.
    #[test]
    fn sweeps_asked_while_a_pass_runs_never_wait_and_the_newest_wins() {
        let line = leaked();
        let gate = Arc::new(Barrier::new(2));
        let (began, has_begun) = mpsc::channel();
        let worker = {
            let gate = gate.clone();
            std::thread::spawn(move || {
                line.serve_here();
                let mut seen = Vec::new();
                for _ in 0..2 {
                    let due = line.next();
                    seen.push(due.whole.unwrap());
                    began.send(()).unwrap();
                    // The pass stands here until the test lets it go.
                    gate.wait();
                }
                seen
            })
        };
        line.ask_whole(1);
        has_begun.recv().unwrap();
        // The first pass is running and stands; three words come meanwhile,
        // each at once (were any to wait for the pass, this would hang).
        let (said, all_said) = mpsc::channel();
        std::thread::spawn(move || {
            assert!(!line.ask_whole(2));
            assert!(line.ask_whole(3));
            assert!(line.ask_whole(4));
            said.send(()).unwrap();
        });
        all_said.recv_timeout(Duration::from_secs(5)).expect("asking waited for the pass");
        gate.wait();
        has_begun.recv().unwrap();
        gate.wait();
        assert_eq!(worker.join().unwrap(), vec![1, 4]);
        assert_eq!(line.replaced.load(Relaxed), 2);
        assert!(line.take().is_none());
    }

    /// The census goes with whatever pass comes, once.
    #[test]
    fn the_census_goes_with_the_next_pass_once() {
        let line = leaked();
        line.ask_census();
        line.ask_census();
        line.ask_whole(5);
        assert_eq!(line.take(), Some(Due { whole: Some(5), census: true }));
        assert!(line.take().is_none());
    }

    /// Nothing asked: the thread finds nothing and would park; a word given
    /// before it parks is not lost.
    #[test]
    fn a_word_given_before_the_thread_parks_is_not_lost() {
        let line = leaked();
        assert!(line.take().is_none());
        line.ask_census();
        let worker = std::thread::spawn(move || {
            line.serve_here();
            line.next()
        });
        assert_eq!(worker.join().unwrap(), Due { whole: None, census: true });
    }

    /// A pass yields once its work since the last yield passes the slice,
    /// between steps; the yields' own time is not counted as work.
    #[test]
    fn a_long_pass_yields_between_slices_and_counts_only_its_work() {
        // Work is a spin (a sleep is 15.6 ms on Windows at its default
        // resolution); the slice is wide, for a loaded runner.
        let work = |ms: u64| {
            let began = std::time::Instant::now();
            while began.elapsed() < Duration::from_millis(ms) {
                std::hint::spin_loop();
            }
        };
        const MOST: Duration = Duration::from_millis(20);
        let mut s = Slices::begin("first");
        let mut paused = 0;
        work(2);
        s.between("second", MOST, || paused += 1);
        assert_eq!(paused, 0, "2 ms of work is under the slice");
        work(25);
        s.between("second", MOST, || {
            paused += 1;
            std::thread::sleep(Duration::from_millis(300));
        });
        assert_eq!(paused, 1, "27 ms of work is over it");
        work(1);
        let done = s.end();
        assert_eq!(done.yields, 1);
        assert!(done.work >= Duration::from_millis(28), "{:?}", done.work);
        assert!(done.work < Duration::from_millis(300), "the yield counted as work: {:?}", done.work);
        assert_eq!(done.longest_step.1, "second");
    }

    /// The gate and the word [`super::super::sweep_with`] gives: forced
    /// switch and thread, one test at a time, restored by [`Forced`].
    struct Forced;

    impl Forced {
        fn new(switch: bool, thread: bool) -> Self {
            super::force_switch(Some(switch));
            super::force_thread(Some(thread));
            Self
        }
    }

    impl Drop for Forced {
        fn drop(&mut self) {
            super::force_switch(None);
            super::force_thread(None);
            // A word left for a thread that does not exist.
            let _ = super::LINE.take();
        }
    }

    /// The switch and the thread's presence are process-wide.
    static GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// With the switch off the pass runs where it always did: on the
    /// submitting thread, at the once-a-second gate, and the sweep's thread
    /// is not even asked.
    #[test]
    fn the_switch_off_path_still_sweeps_inline() {
        let _one = GATE.lock().unwrap_or_else(|e| e.into_inner());
        let _forced = Forced::new(false, false);
        let before = super::asked();
        let last = std::sync::atomic::AtomicU64::new(0);
        let mut passes = 0;
        // 10 s in: past the gate's second.
        super::super::sweep_with(&last, || 10_000, |_| passes += 1);
        assert_eq!(passes, 1, "the pass ran inline");
        assert_eq!(super::asked(), before, "the sweep's thread was not asked");
        // And a second submission inside the second changes nothing.
        super::super::sweep_with(&last, || 10_500, |_| passes += 1);
        assert_eq!(passes, 1, "the gate held the pass back");
    }

    /// With the switch on the pass is only asked for: the word is left and
    /// taken by the thread, and the submitting thread does not sweep.
    #[test]
    fn the_switch_on_path_hands_the_pass_to_the_thread() {
        let _one = GATE.lock().unwrap_or_else(|e| e.into_inner());
        let _forced = Forced::new(true, true);
        let before = super::asked();
        let last = std::sync::atomic::AtomicU64::new(0);
        let mut passes = 0;
        super::super::sweep_with(&last, || 10_000, |_| passes += 1);
        assert_eq!(passes, 0, "the submitting thread did not sweep");
        assert_eq!(super::asked(), before + 1, "the word was given once");
        assert_eq!(super::LINE.take(), Some(Due { whole: Some(10_000), census: false }), "the thread would find the work");
    }

    /// Sabotage: with the switch on but no thread to take the word ([`ask`]
    /// false), the work is not lost: the pass falls back inline, as the
    /// fork's fallback does.
    #[test]
    fn with_the_switch_on_but_no_thread_the_pass_falls_back_inline() {
        let _one = GATE.lock().unwrap_or_else(|e| e.into_inner());
        let _forced = Forced::new(true, false);
        let before = super::asked();
        let last = std::sync::atomic::AtomicU64::new(0);
        let mut passes = 0;
        super::super::sweep_with(&last, || 10_000, |_| passes += 1);
        assert_eq!(super::asked(), before + 1, "the word was tried first");
        assert_eq!(passes, 1, "the pass fell back to the submitting thread");
    }
}
