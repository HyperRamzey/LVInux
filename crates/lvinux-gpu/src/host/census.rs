//! The denoise census (`LVINUX_DENOISE_CENSUS=1`): report-only.
//!
//! One run names the compute pipelines the title's denoise and filter passes
//! are, so the skip list and the DLSS RR work have the 16-hex shader hashes to
//! work from (`target/nogo-audit.md` N2 and its ranked door 2): the machinery
//! to leave a pipeline out by shader hash already exists
//! (`LVINUX_LEAVE_OUT`, `pipeline/make.rs`); what is missing is the census of
//! the denoise passes and their bindings.
//!
//! Each compute pipeline is logged once, at its first dispatch, with:
//!
//! - `pso`, the pipeline cache's own 32-hex key (`make::Pending::key`, computed
//!   once when the title describes the pipeline; nothing is re-hashed here),
//! - `shaders`, the stage and 16-hex content hash of each shader in it — the
//!   names `LVINUX_LEAVE_OUT` matches,
//! - `dims`, the recorded dispatch dimensions, and whether those counts are
//!   groups or the console's threads (`counts`),
//! - `roots`, the root arguments the title set for the dispatch: parameter
//!   slot, kind (table, constants with their dword count, root view with the
//!   length of the title buffer it addresses), and
//! - `left_out` / `leave_out`, whether the pipeline is already left out on
//!   purpose and whether any of its shaders is named in `LVINUX_LEAVE_OUT`.
//!
//! Then a per-second aggregate of dispatches and newly named pipelines. The
//! candidate is picked offline: every compute pipeline is listed by shape, so
//! no name list or heuristic is guessed at here. Nothing is skipped, rewritten
//! or read — no resource contents, no shader bytes, no asset data — and the
//! capture is bounded (MAX_DISTINCT_PSOS distinct pipelines and
//! MAX_AGGREGATE_LINES aggregate lines) so a long run cannot flood the log.
//!
//! The switch is read once (`crate::asked_for!`), so with it off the dispatch
//! path does no logging, allocation or counter work ([`State::observe`]
//! returns before touching its state). No device run has exercised this
//! module yet (lane `denoise-census`, 2026-12-08): it compiles for the Windows
//! target and its state machine is tested on synthetic pipelines.

use std::collections::HashSet;

/// Distinct compute pipelines named before the census stops naming new ones.
pub(crate) const MAX_DISTINCT_PSOS: usize = 512;
/// Aggregate lines, at most one a second, so a long run keeps a heartbeat
/// without flooding the log.
pub(crate) const MAX_AGGREGATE_LINES: u32 = 64;
/// Shader hashes and root arguments printed on one line; the rest are
/// summarised as `+N`.
const MAX_SHADERS: usize = 8;
const MAX_ROOTS: usize = 32;
/// The wall-clock interval between aggregate lines.
const AGGREGATE_MS: u64 = 1_000;

const _: () = assert!(MAX_DISTINCT_PSOS == 512);
const _: () = assert!(MAX_AGGREGATE_LINES == 64);
const _: () = assert!(MAX_SHADERS == 8);
const _: () = assert!(MAX_ROOTS == 32);

/// Whether the dispatch's `dims` count groups or the console's threads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Counts {
    Groups,
    Threads,
}

impl Counts {
    fn name(self) -> &'static str {
        match self {
            Counts::Groups => "groups",
            Counts::Threads => "threads",
        }
    }
}

/// One root argument the title set for the dispatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Binding {
    /// A descriptor table (its first descriptor, an address in a heap).
    Table { slot: u32 },
    /// Root constants, and how many dwords.
    Constants { slot: u32, dwords: u32 },
    /// A root view (buffer address), and the length of the title buffer it
    /// falls in when one covers it.
    View { slot: u32, len: Option<u64> },
}

/// One compute pipeline's first dispatch, as logged.
pub(crate) struct Shape {
    /// The pipeline cache's 32-hex key.
    pub(crate) pso: String,
    /// (stage, 16-hex shader hash) for each shader in the pipeline.
    pub(crate) shaders: Vec<(String, String)>,
    /// The dispatch dimensions as recorded.
    pub(crate) dims: [u32; 3],
    pub(crate) counts: Counts,
    /// Root arguments set for the dispatch, in slot order.
    pub(crate) bindings: Vec<Binding>,
    /// The pipeline is left out on purpose by some heuristic.
    pub(crate) left_out: bool,
    /// A shader hash is on the `LVINUX_LEAVE_OUT` list.
    pub(crate) leave_out_named: bool,
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

/// The compact census line for one pipeline's first dispatch.
fn line(shape: &Shape) -> String {
    use std::fmt::Write as _;
    let mut text = String::with_capacity(192);
    text.push_str("denoise census: pso=");
    text.push_str(&shape.pso);
    text.push_str(" shaders=");
    for (i, (stage, hash)) in shape.shaders.iter().take(MAX_SHADERS).enumerate() {
        if i != 0 {
            text.push('+');
        }
        text.push_str(stage);
        text.push(':');
        text.push_str(hash);
    }
    if shape.shaders.len() > MAX_SHADERS {
        let _ = write!(text, "+{}", shape.shaders.len() - MAX_SHADERS);
    }
    let [x, y, z] = shape.dims;
    let _ = write!(text, " dims={x}x{y}x{z} counts={}", shape.counts.name());
    text.push_str(" roots=");
    if shape.bindings.is_empty() {
        text.push('-');
    }
    for (i, binding) in shape.bindings.iter().take(MAX_ROOTS).enumerate() {
        if i != 0 {
            text.push(',');
        }
        match binding {
            Binding::Table { slot } => {
                let _ = write!(text, "{slot}:table");
            }
            Binding::Constants { slot, dwords } => {
                let _ = write!(text, "{slot}:constants({dwords})");
            }
            Binding::View { slot, len: Some(len) } => {
                let _ = write!(text, "{slot}:view({len})");
            }
            Binding::View { slot, len: None } => {
                let _ = write!(text, "{slot}:view(?)");
            }
        }
    }
    if shape.bindings.len() > MAX_ROOTS {
        let _ = write!(text, ",+{}", shape.bindings.len() - MAX_ROOTS);
    }
    let _ = write!(
        text,
        " left_out={} leave_out={}",
        yes_no(shape.left_out),
        yes_no(shape.leave_out_named)
    );
    text
}

/// The census's own state: which pipelines were named, the aggregate window,
/// and the caps. Kept here, apart from the device, so it is testable on
/// synthetic pipelines.
#[derive(Default)]
pub(crate) struct State {
    seen: HashSet<String>,
    aggregates: u32,
    capped: bool,
    last_frame: Option<u64>,
    frames: u64,
    dispatches: u64,
    new_psos: u64,
    last_aggregate_ms: Option<u64>,
}

impl State {
    /// Pipelines named so far (the tests' view of the cap).
    #[cfg(test)]
    pub(crate) fn distinct(&self) -> usize {
        self.seen.len()
    }

    /// Dispatches counted so far (the tests' view of the switch-off path).
    #[cfg(test)]
    pub(crate) fn dispatches(&self) -> u64 {
        self.dispatches
    }

    /// Counts one compute dispatch and returns the lines to log. `shape` is
    /// called only for a pipeline not seen before, and only when `enabled`:
    /// with the switch off this touches no state and builds nothing.
    pub(crate) fn observe(
        &mut self,
        enabled: bool,
        now_ms: u64,
        frame: u64,
        key: &str,
        shape: impl FnOnce() -> Shape,
    ) -> Vec<String> {
        if !enabled {
            return Vec::new();
        }
        let mut lines = Vec::new();
        if self.last_frame != Some(frame) {
            self.last_frame = Some(frame);
            self.frames += 1;
        }
        self.dispatches += 1;
        match self.last_aggregate_ms {
            None => self.last_aggregate_ms = Some(now_ms),
            Some(last) if now_ms.saturating_sub(last) >= AGGREGATE_MS => {
                self.last_aggregate_ms = Some(now_ms);
                self.aggregate(&mut lines);
            }
            Some(_) => {}
        }
        if !self.seen.contains(key) {
            if self.seen.len() < MAX_DISTINCT_PSOS {
                self.seen.insert(key.to_owned());
                self.new_psos += 1;
                lines.push(line(&shape()));
            } else if !self.capped {
                // Said once; later pipelines are counted but not named.
                self.capped = true;
                lines.push(format!(
                    "denoise census: full: {MAX_DISTINCT_PSOS} distinct compute pipelines named; further ones are counted only"
                ));
            }
        }
        lines
    }

    fn aggregate(&mut self, lines: &mut Vec<String>) {
        if self.dispatches == 0 || self.aggregates >= MAX_AGGREGATE_LINES {
            return;
        }
        self.aggregates += 1;
        lines.push(format!(
            "denoise census: frames={} dispatches={} new_psos={} distinct={}{}",
            self.frames,
            self.dispatches,
            self.new_psos,
            self.seen.len(),
            if self.capped { " capped" } else { "" }
        ));
        self.frames = 0;
        self.dispatches = 0;
        self.new_psos = 0;
    }
}

#[cfg(windows)]
mod live {
    //! The device side: the switch, the shared state, and the one call the
    //! dispatch path makes.

    use std::sync::{Mutex, OnceLock};

    use super::{Binding, Counts, Shape, State};
    use crate::object::This;

    /// `LVINUX_DENOISE_CENSUS=1`: on. Off unless asked for.
    fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| crate::asked_for!("LVINUX_DENOISE_CENSUS"))
    }

    static STATE: Mutex<Option<State>> = Mutex::new(None);

    /// Counts one dispatch whose pipeline is known, and logs its first
    /// dispatch (or the aggregate due this second). Called from
    /// `draw.rs`'s `CommandList::dispatch` before any skip or drop can hide
    /// the pass. `bindings` is called only for a pipeline not named yet.
    pub(crate) fn note(
        this: This,
        dims: [u32; 3],
        counts: Counts,
        bindings: impl FnOnce() -> Vec<Binding>,
    ) {
        if !on() {
            return;
        }
        let Some(identity) = crate::pipeline::census_identity(this) else {
            return;
        };
        if !identity.compute {
            return;
        }
        let lines = {
            let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
            state.get_or_insert_with(State::default).observe(
                true,
                crate::host::now_ms(),
                crate::frame::current(),
                identity.key,
                || {
                    let details = crate::pipeline::census_details(this);
                    Shape {
                        pso: identity.key.to_owned(),
                        shaders: details.shaders,
                        dims,
                        counts,
                        bindings: bindings(),
                        left_out: details.left_out.is_some(),
                        leave_out_named: details.leave_out_named,
                    }
                },
            )
        };
        for line in lines {
            tracing::info!("{line}");
        }
    }
}

#[cfg(windows)]
pub(crate) use live::note;

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(pso: &str) -> Shape {
        Shape {
            pso: pso.to_owned(),
            shaders: vec![("compute".to_owned(), "5dc3b25986622949".to_owned())],
            dims: [8, 8, 1],
            counts: Counts::Groups,
            bindings: vec![
                Binding::Constants { slot: 0, dwords: 4 },
                Binding::Table { slot: 1 },
                Binding::View { slot: 2, len: Some(4096) },
            ],
            left_out: false,
            leave_out_named: false,
        }
    }

    #[test]
    fn names_the_line_caps() {
        assert_eq!(MAX_DISTINCT_PSOS, 512);
        assert_eq!(MAX_AGGREGATE_LINES, 64);
    }

    #[test]
    fn formats_a_compute_census_line() {
        let mut shape = shape("00112233445566778899aabbccddeeff");
        shape.left_out = true;
        shape.leave_out_named = true;
        assert_eq!(
            line(&shape),
            "denoise census: pso=00112233445566778899aabbccddeeff \
             shaders=compute:5dc3b25986622949 dims=8x8x1 counts=groups \
             roots=0:constants(4),1:table,2:view(4096) left_out=yes leave_out=yes"
        );
    }

    #[test]
    fn trims_shaders_and_roots_to_the_line_caps() {
        let mut shape = shape("00112233445566778899aabbccddeeff");
        shape.shaders = (0..10).map(|i| ("compute".to_owned(), format!("{i:016x}"))).collect();
        shape.bindings = (0..40).map(|i| Binding::Table { slot: i }).collect();
        let text = line(&shape);
        assert!(text.contains("+2 "), "10 shaders print 8 and +2: {text}");
        assert!(text.contains(",+8 "), "40 roots print 32 and +8: {text}");
    }

    #[test]
    fn names_each_pipeline_once() {
        let mut state = State::default();
        let first = state.observe(true, 0, 1, "00112233445566778899aabbccddeeff", || {
            shape("00112233445566778899aabbccddeeff")
        });
        assert_eq!(first.len(), 1, "the first dispatch names the pipeline: {first:?}");
        let again = state.observe(true, 100, 1, "00112233445566778899aabbccddeeff", || {
            panic!("a pipeline already named was described again")
        });
        assert!(again.is_empty());
        assert_eq!(state.distinct(), 1);
        assert_eq!(state.dispatches(), 2);
    }

    #[test]
    fn caps_the_distinct_pipelines_and_says_so_once() {
        let mut state = State::default();
        let (mut pso_lines, mut full_lines) = (0, 0);
        for i in 0..MAX_DISTINCT_PSOS + 8 {
            let key = format!("{i:032x}");
            let lines = state.observe(true, 0, 1, &key, || shape(&key));
            for line in &lines {
                if line.starts_with("denoise census: full: ") {
                    full_lines += 1;
                } else {
                    pso_lines += 1;
                }
            }
        }
        assert_eq!(pso_lines, 512, "the cap is 512 named pipelines");
        assert_eq!(full_lines, 1, "the cap is reported once");
        assert_eq!(state.distinct(), MAX_DISTINCT_PSOS);
    }

    #[test]
    fn off_does_no_work() {
        let mut state = State::default();
        let lines = state.observe(false, 5_000, 7, "00112233445566778899aabbccddeeff", || {
            panic!("a line was described with the switch off")
        });
        assert!(lines.is_empty());
        assert_eq!(state.distinct(), 0);
        assert_eq!(state.dispatches(), 0);
    }

    #[test]
    fn aggregates_one_line_a_second() {
        let mut state = State::default();
        let first = state.observe(true, 0, 1, "00112233445566778899aabbccddeeff", || {
            shape("00112233445566778899aabbccddeeff")
        });
        assert_eq!(first.len(), 1, "the first dispatch starts the window: {first:?}");
        assert!(state.observe(true, 400, 2, "00112233445566778899aabbccddeeff", || {
            panic!("a pipeline already named was described again")
        }).is_empty());
        let lines = state.observe(true, 1_000, 3, "00112233445566778899aabbccddeeff", || {
            panic!("a pipeline already named was described again")
        });
        assert_eq!(
            lines,
            vec!["denoise census: frames=3 dispatches=3 new_psos=1 distinct=1".to_owned()]
        );
    }

    #[test]
    fn stops_aggregating_at_the_line_cap() {
        let mut state = State::default();
        let mut aggregates = 0usize;
        for second in 0..200u64 {
            let lines = state.observe(true, second * AGGREGATE_MS, second, "00112233445566778899aabbccddeeff", || {
                shape("00112233445566778899aabbccddeeff")
            });
            aggregates += lines.iter().filter(|line| line.contains(" dispatches=")).count();
        }
        assert_eq!(aggregates, MAX_AGGREGATE_LINES as usize);
    }
}
