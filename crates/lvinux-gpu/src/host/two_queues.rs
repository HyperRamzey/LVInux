//! Where each host submission goes between the host's two queues, and what
//! it has to wait for there.
//!
//! `LVINUX_ASYNC_QUEUE=plan` only plans: every submission still runs on the
//! one direct queue, as before, and the frame line says how the plan came
//! out. `LVINUX_ASYNC_QUEUE=compute` (and its older spelling `=1`) makes the
//! second queue real: a `D3D12_COMMAND_LIST_TYPE_COMPUTE` queue beside the
//! direct one (`crate::host::Host`), and the title's compute lists are
//! recorded as compute lists (`crate::list`) and sent there.
//!
//! The rules it keeps, in order:
//!
//! - **The type decides the queue.** D3D12 runs a list only on a queue of
//!   its own type: its debug layer's words, from the v0.5.2 async-compute
//!   removal in the fork this is ported from (skuza-oss/vodka #206), are
//!   "Command lists must have matching type to queue", and the removal was
//!   `DXGI_ERROR_INVALID_CALL`. So a host list records its type at creation
//!   (`HostList::compute`, from the title list's kind) and a submission's
//!   lists are sent by type, in the order they were recorded. A submission
//!   whose lists are all of one type is one call on that queue; one that
//!   mixes the layer's own direct lists (a prelude, the card compare) with
//!   the title's compute lists is split at each change of queue, the queue
//!   before signalling a private hand-over fence and the next waiting for
//!   it. Nothing is ever sent to a queue of another type, and there are no
//!   sleeps: every ordering is a D3D12 fence value.
//! - **When in doubt, the direct queue.** A title list is made a compute
//!   list only when the title's own list is a compute list and a compute
//!   queue exists; otherwise it is a direct list and its submission stays
//!   on the direct queue (counted, and warned once). The plan puts a
//!   submission on the compute queue only when its title queue is a compute
//!   queue and its lists hold nothing a compute list cannot hold — no
//!   texture in a drawing state ([`STATE`]), no depth twin copied through a
//!   drawn pass ([`TWINS`]) — and, with the real queue, only when every list
//!   it was given is a compute list.
//! - **A compute list may name only compute-legal commands and states.** A
//!   texture a shader reads is put in both read states (0x40 | 0x80,
//!   `crate::draw`), and the pixel one is a drawing state; a depth texture
//!   with a colour twin is copied through a drawn pass. Both are recording
//!   problems, not scheduling ones: the fork hit exactly this class after
//!   its first async-compute release (v0.5.2 → v0.5.3 removed graphics-only
//!   states from `COMPUTE` lists). The recording side keeps them off a
//!   compute list where it can: a shader read's 0x40 | 0x80 is recorded as
//!   0x40 there ([`compute_state`]), and a state with no compute-legal part,
//!   or the drawn depth-twin pass, marks the list
//!   (`HostList::graphics_recorded`). With the real queue the send then
//!   refuses to put a marked list on the compute queue: it goes direct,
//!   counted and said once ([`Route::downgraded`]).
//! - **One fence, one value per submission.** Both queues signal and wait
//!   the host's one fence; a submission's value is the one
//!   `Host::submit` allocates, signalled behind its last list on whichever
//!   queue ran it. A queue waits, before the lists that need it, for the
//!   value the other queue signalled behind the submission the plan names
//!   ([`Why`]); a split hands over between its own lists on a private fence
//!   (`Host::handoff`), never on the submission fence, so one submission
//!   still completes at one value.
//!
//! What the plan keeps between the queues ([`Plan::place`]), each as a wait of
//! one queue for a value the other signals behind a submission (a wait for a
//! value the queue waits behind already is left out, and so is one for a
//! submission that has finished):
//!
//! - copies in the card's memory: the sends of title bytes and the compares
//!   behind the lists are numbered in the order they are sent (`relay`'s
//!   merge leaves out bytes sent after a compare's number, and each compare
//!   flags what changed since the one before it); so a submission with them
//!   waits for the last one of the other queue that had them;
//! - steps done on the card behind the flights (`card_steps`): they read what
//!   every submission sent before wrote, so they wait for the other queue's
//!   last submission;
//! - textures: their states are moved for a whole texture, in the order of
//!   the submissions, and only one queue may write a resource at a time; a
//!   submission that names a texture the other queue's last one named waits
//!   for that one;
//! - a wait for a memory value passed because a flight in the air will write
//!   it (`late_met_known`): behind that flight, if it is on the other queue;
//! - tile mappings made while a submission is prepared (they go to its
//!   queue): behind the other queue's last submission;
//! - a texture the title's compute queue names that is in a drawing state
//!   now: its state is moved by a list on the direct queue first, and the
//!   compute queue waits for that;
//! - submissions of ours (the present's copy): behind everything.
//!
//! What it does not keep: the title's own waits for fences and for memory
//! values that are in memory already need nothing, because what they wait
//! for has landed before the waiting part is sent at all (`crate::queue`'s
//! line). Two queues writing different bytes of one buffer (the title's heap
//! is one host copy) at the same time is outside D3D12's rules ("only one
//! queue can write to a resource at a time"), as it is on the console's
//! side; the plan does not order that.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

/// The list type of a title queue whose work would go to the compute queue.
pub(crate) const COMPUTE: u32 = 2;

/// A host queue.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Engine {
    Direct = 0,
    Compute = 1,
}

/// What a submission of the title's compute queue holds that a compute list
/// cannot hold, as the layer records it now (bits of [`Ask::holds`]).
/// A texture read in both read states (0x40 | 0x80): on a compute list it
/// is recorded as the first alone ([`compute_state`]). Counted; the plan
/// takes it as done.
pub(crate) const READ: u8 = 1;
/// A list begins or ends with a texture in a drawing state (render target,
/// depth, resolve, index, the pixel shader's read, ...) other than that read.
/// The submission stays on the direct queue.
pub(crate) const STATE: u8 = 2;
/// A depth texture with a colour twin: copied through a drawn pass. The
/// submission stays on the direct queue.
pub(crate) const TWINS: u8 = 4;
/// A texture it names is in a drawing state now: the move out of it is
/// made on the direct queue first ([`Why::Handoff`]).
pub(crate) const NOW: u8 = 8;

/// The resource state bits a compute list may name: vertex and constant
/// buffer, unordered access, non-pixel shader resource, indirect argument,
/// copy destination and source, acceleration structure.
pub(crate) const COMPUTE_STATES: u32 = 0x1 | 0x8 | 0x40 | 0x200 | 0x400 | 0x800 | 0x40_0000;
/// The pixel shader's read state.
const PIXEL_READ: u32 = 0x80;

/// The state a compute list may record for `wanted`: its compute-legal
/// part, or [`None`] when it has none (a drawing state no compute queue can
/// name). A shader read's two read states (0x40 | 0x80) become the
/// non-pixel one alone — the recording fix the fork made in v0.5.3 after its
/// first async-compute release. A list that records any state without a
/// legal part is marked (`HostList::graphics_recorded`) and sent direct.
pub(crate) fn compute_state(wanted: u32) -> Option<u32> {
    if wanted == 0 || (wanted & !COMPUTE_STATES) == 0 {
        return Some(wanted);
    }
    let legal = wanted & COMPUTE_STATES;
    (legal != 0).then_some(legal)
}

/// What [`READ`] and [`STATE`] say of a texture a list begins with `first`
/// and ends with `last`.
pub(crate) fn holds_of(first: u32, last: u32) -> u8 {
    let drawing = (first | last) & !COMPUTE_STATES;
    if drawing == 0 {
        0
    } else if drawing == PIXEL_READ {
        READ
    } else {
        STATE
    }
}

/// Why a submission waits for the other queue.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Why {
    Card = 0,
    Steps,
    Texture,
    Value,
    Tiles,
    Handoff,
    Ours,
}
const WHYS: usize = 7;

/// What is known of a submission when it is sent.
pub(crate) struct Ask<'a> {
    /// Its number among the submissions started.
    pub(crate) number: u64,
    /// The list type of the title queue it was given to (`None`: ours).
    pub(crate) title: Option<u32>,
    /// [`READ`], [`STATE`], [`TWINS`], [`NOW`].
    pub(crate) holds: u8,
    /// It has sends to copies in the card's memory or a compare behind it.
    pub(crate) card: bool,
    /// Steps of it are done on the card behind the flights.
    pub(crate) steps: bool,
    /// Tiles were mapped while it was prepared.
    pub(crate) tiles: bool,
    /// The host textures its lists name.
    pub(crate) textures: &'a [usize],
    /// The number of the submission whose bottom-of-pipe write met a wait
    /// it passed (0: none).
    pub(crate) after: u64,
}

/// Where a submission would go: the queue, the value signalled behind it
/// there, and the wait put before it, if one is needed (the other queue's
/// value, and why).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Placed {
    pub(crate) engine: Engine,
    pub(crate) value: u64,
    pub(crate) wait: Option<(u64, Why)>,
}

impl Placed {
    /// Nothing placed by the plan (`LVINUX_ASYNC_QUEUE` off): the submission
    /// runs on the direct queue as it always did, with no wait.
    pub(crate) fn direct() -> Placed {
        Placed {
            engine: Engine::Direct,
            value: 0,
            wait: None,
        }
    }
}

/// Where a submission's lists are sent: consecutive runs of lists by queue,
/// in the order they were recorded, and the other queue's value the first of
/// them waits for.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Route {
    /// The runs of lists, by queue.
    groups: Vec<(Engine, usize)>,
    /// The other queue's value the submission comes behind, put before its
    /// first list.
    pub(crate) wait: Option<(u64, Why)>,
    /// A compute list had no compute queue to go to. `Host::new_list_for`
    /// makes no such list (it falls back to a direct list at creation), so
    /// this is a bug in the list-typing half; it is counted and said once,
    /// and the run keeps going rather than dropping the device here.
    pub(crate) missing_queue: bool,
    /// Compute lists the title recorded a graphics-only command or a
    /// drawing state into (a depth twin's drawn pass is the layer's own):
    /// they cannot run on the compute queue and are sent on the direct one,
    /// counted and said once.
    pub(crate) downgraded: usize,
}

impl Route {
    /// The runs of lists, by queue, in order (never empty: one Direct run of
    /// 0 when there is nothing to send).
    pub(crate) fn groups(&self) -> &[(Engine, usize)] {
        &self.groups
    }

    /// Whether any list goes to the compute queue.
    pub(crate) fn any_compute(&self) -> bool {
        self.groups
            .iter()
            .any(|&(engine, n)| engine == Engine::Compute && n > 0)
    }

    /// How many lists go to `engine`.
    pub(crate) fn count(&self, engine: Engine) -> usize {
        self.groups
            .iter()
            .filter(|&&(e, _)| e == engine)
            .map(|&(_, n)| n)
            .sum()
    }

    /// The groups of `lists[from..to]`, clipped, as (queue, from, to): the
    /// calls one part of a submission makes.
    pub(crate) fn within(&self, from: usize, to: usize) -> Vec<(Engine, usize, usize)> {
        let mut out = Vec::new();
        let mut at = 0;
        for &(engine, n) in &self.groups {
            let (a, b) = (at, at + n);
            at = b;
            let (a, b) = (a.max(from), b.min(to));
            if a < b {
                out.push((engine, a, b));
            }
        }
        out
    }
}

/// The engine of the first group `calls` runs, `None` when they run nothing:
/// the group a submission's first list is in, which the deferred fills must
/// be waited for on when it is the compute queue (`Host::send_routed`).
pub(crate) fn first_engine(route: &Route, calls: &[(usize, usize)]) -> Option<Engine> {
    calls
        .iter()
        .find_map(|&(from, to)| route.within(from, to).first().map(|&(engine, _, _)| engine))
}

/// Whether a submission's deferred fills (made beside it, put off to the
/// card's turn, the heap's feed) need a wait of their own on the compute
/// queue: they do when the first group the send runs is a compute list,
/// since the waits the caller puts on the direct queue have no direct list
/// ahead of it to order it ([`Host::send_routed`]).
pub(crate) fn fills_wait_compute(route: &Route, calls: &[(usize, usize)]) -> bool {
    first_engine(route, calls) == Some(Engine::Compute)
}

/// Where a submission's lists go: `types[i]` is whether list `i` is a
/// compute list (`HostList::compute`) and `graphics[i]` whether it recorded
/// something a compute list cannot hold (`HostList::graphics_recorded`);
/// `compute_queue`: the host made its compute queue; `apply_waits`: the real
/// queue is on (`plan` alone must not put a wait it does not need). The
/// plan's [`Placed::wait`] is the value the first list comes behind
/// ([`Plan::place`]).
pub(crate) fn route(placed: Placed, types: &[bool], graphics: &[bool], compute_queue: bool, apply_waits: bool) -> Route {
    let mut groups: Vec<(Engine, usize)> = Vec::new();
    let mut missing_queue = false;
    let mut downgraded = 0;
    for (i, &compute) in types.iter().enumerate() {
        let drawing = graphics.get(i).copied().unwrap_or(false);
        let engine = if compute && compute_queue && !drawing {
            Engine::Compute
        } else {
            if compute && compute_queue && drawing {
                downgraded += 1;
            }
            missing_queue |= compute && !compute_queue;
            Engine::Direct
        };
        match groups.last_mut() {
            Some((e, n)) if *e == engine => *n += 1,
            _ => groups.push((engine, 1)),
        }
    }
    if groups.is_empty() {
        groups.push((Engine::Direct, 0));
    }
    if downgraded > 0 {
        downgraded_once();
    }
    Route {
        groups,
        wait: if apply_waits { placed.wait } else { None },
        missing_queue,
        downgraded,
    }
}

/// A compute list of the title's recorded something a compute list cannot
/// hold: said once, on the thread that routes the submission.
fn downgraded_once() {
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::warn!(
            "a compute list of the title's recorded a graphics-only command or a drawing state; it and its submission are \
             sent on the direct queue (LVINUX_ASYNC_QUEUE=compute)"
        );
    });
}

/// A submission as the plan remembers it: number, queue, value.
type Sent = (u64, Engine, u64);

/// How many submissions are remembered for the waits for memory values
/// (a frame has about thirty).
const REMEMBERED: usize = 4096;

/// The two queues' order ([`Plan::place`]).
#[derive(Default)]
pub(crate) struct Plan {
    /// The value signalled behind the last submission on each queue.
    sent: [u64; 2],
    /// The other queue's value each queue waits behind already.
    waited: [u64; 2],
    /// Each queue's last submission, and its last with copies in the
    /// card's memory.
    last: [Option<Sent>; 2],
    card: [Option<Sent>; 2],
    /// The last submission that named each texture.
    textures: HashMap<usize, Sent>,
    /// The submissions lately, in order.
    recent: VecDeque<Sent>,
}

impl Plan {
    /// Places the submission `ask` sent now, as the plan alone sees it (every
    /// list is a direct list, and the plan imagines the title's compute lists
    /// on the compute queue); `finished`: the submissions up to this number
    /// have finished (nothing waits for them).
    pub(crate) fn place(&mut self, ask: &Ask, finished: u64) -> Placed {
        let engine = match ask.title {
            Some(COMPUTE) if ask.holds & (STATE | TWINS) == 0 => Engine::Compute,
            _ => Engine::Direct,
        };
        self.place_on(ask, finished, engine, engine, None)
    }

    /// Places a submission the send is about to route: `first` is the queue
    /// its first list goes to (the one a wait put before the submission
    /// lands on), `last` the queue of its last list (where the submission's
    /// value is signalled from, after every list of it has been handed
    /// over), `value` the host fence value it signals. A dependency is
    /// ordered by the queues themselves only when it ran last on `first`
    /// ([`Why`]).
    pub(crate) fn place_routed(&mut self, ask: &Ask, finished: u64, first: Engine, last: Engine, value: u64) -> Placed {
        self.place_on(ask, finished, first, last, Some(value))
    }

    /// [`Plan::place`] and [`Plan::place_routed`]: `first` the queue a wait
    /// lands on, `last` the queue the submission is counted on, `value` its
    /// host fence value (None: the plan alone, and the value is the plan's
    /// own count on that queue).
    fn place_on(&mut self, ask: &Ask, finished: u64, first: Engine, last: Engine, value: Option<u64>) -> Placed {
        let o = 1 - first as usize;
        // What it has to come behind, on a queue the first list is not
        // ordered by: the highest value.
        let mut need: Option<(u64, Why)> = None;
        let mut behind = |dep: Option<Sent>, why: Why| {
            if let Some((number, on, value)) = dep
                && on != first
                && number > finished
                && need.is_none_or(|(v, _)| value > v)
            {
                need = Some((value, why));
            }
        };
        if ask.title.is_none() {
            behind(self.last[o], Why::Ours);
        }
        if ask.steps {
            behind(self.last[o], Why::Steps);
        }
        if ask.tiles {
            behind(self.last[o], Why::Tiles);
        }
        if ask.card {
            behind(self.card[o], Why::Card);
        }
        for t in ask.textures {
            behind(self.textures.get(t).copied(), Why::Texture);
        }
        if ask.after > finished {
            let at = self.recent.partition_point(|s| s.0 < ask.after);
            behind(self.recent.get(at).copied().filter(|s| s.0 == ask.after), Why::Value);
        }
        if last == Engine::Compute && value.is_none() && ask.holds & NOW != 0 {
            // The plan alone: a list of the direct queue's, after everything
            // sent there, with a signal of its own. With the real queue the
            // move is in the submission's own direct prelude, which the
            // hand-over to its compute lists orders (`crate::host`), so no
            // separate value is invented.
            self.sent[Engine::Direct as usize] += 1;
            let handoff = (u64::MAX, Engine::Direct, self.sent[Engine::Direct as usize]);
            self.last[Engine::Direct as usize] = Some(handoff);
            behind(Some(handoff), Why::Handoff);
        }
        let wait = need.filter(|&(value, _)| value > self.waited[first as usize]);
        if let Some((value, _)) = wait {
            self.waited[first as usize] = value;
        }
        let value = match value {
            Some(value) => value,
            None => {
                self.sent[last as usize] += 1;
                self.sent[last as usize]
            }
        };
        let sent = (ask.number, last, value);
        self.last[last as usize] = Some(sent);
        if ask.card {
            self.card[last as usize] = Some(sent);
        }
        for &t in ask.textures {
            self.textures.insert(t, sent);
        }
        if self.textures.len() > 4 * REMEMBERED {
            self.textures.retain(|_, s| s.0 > finished);
        }
        self.recent.push_back(sent);
        if self.recent.len() > REMEMBERED {
            self.recent.pop_front();
        }
        Placed {
            engine: last,
            value,
            wait,
        }
    }
}

/// What `LVINUX_ASYNC_QUEUE` asks for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    /// Off (the default): one direct queue, every list a direct list.
    Off,
    /// The plan only: every submission still runs on the direct queue, and
    /// the frame line says how it would have gone.
    Plan,
    /// The real queue: the title's compute lists run on a host compute
    /// queue, fenced against the direct one.
    Compute,
}

/// The mode a value of `LVINUX_ASYNC_QUEUE` asks for. `1` is the older
/// spelling of the real queue ("the queue itself" in the plan's first
/// wording); `plan`, and anything else, is not the real queue.
pub(crate) fn mode_of(value: Option<&str>) -> Mode {
    match value.map(str::trim) {
        Some("plan") => Mode::Plan,
        Some("compute") | Some("1") => Mode::Compute,
        _ => Mode::Off,
    }
}

/// [`mode_of`] the environment, read once.
pub(crate) fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = mode_of(std::env::var("LVINUX_ASYNC_QUEUE").ok().as_deref());
        match mode {
            Mode::Off => {}
            Mode::Plan => tracing::info!(
                "submissions are planned for a compute queue beside the direct queue (LVINUX_ASYNC_QUEUE=plan); everything \
                 runs as before"
            ),
            Mode::Compute => tracing::info!(
                "the title's compute lists run on a host compute queue beside the direct queue (LVINUX_ASYNC_QUEUE=compute); \
                 one host fence orders them, and a submission whose lists are of both types is split at the change"
            ),
        }
        mode
    })
}

/// Whether submissions are planned for two queues (`plan` or `compute`).
///
/// The gameplay frame is about 45 ms, and the card is busy for most of it
/// running about 11,000 small commands at 130-140 W of its 220: it waits on
/// itself more than it works. A frame timeline (tl.190) had the submission
/// the title waited for stand 7.2 ms sent and not begun, behind other work
/// on the one queue. The title runs part of its work on compute queues of
/// its own, beside its drawing, and on the console that work overlaps.
pub(crate) fn on() -> bool {
    mode() != Mode::Off
}

/// Whether the second queue is real (`LVINUX_ASYNC_QUEUE=compute`): its
/// lists are made compute lists and sent there. False for `plan`, which
/// only says how it would have gone.
pub(crate) fn real() -> bool {
    mode() == Mode::Compute
}

thread_local! {
    /// The title queue whose submission this thread sends now: its list
    /// type, and the submission a wait it passed relies on ([`for_title`]).
    static TITLE: std::cell::Cell<Option<(u32, u64)>> = const { std::cell::Cell::new(None) };
}

/// Runs `send`, which sends a submission of a title queue whose lists are of
/// type `kind`; `after` as in [`Ask::after`].
pub(crate) fn for_title<R>(kind: Option<u32>, after: u64, send: impl FnOnce() -> R) -> R {
    let was = TITLE.replace(kind.map(|k| (k, after)));
    let sent = send();
    TITLE.set(was);
    sent
}

/// The list type of the title queue whose submission this thread sends.
#[cfg(feature = "diagnostics")]
pub(crate) fn title_kind() -> Option<u32> {
    TITLE.get().map(|t| t.0)
}

/// Waits for memory values passed because a flight will write them, by the
/// title queue that passed them (its address) and the flight's number.
static AFTER: Mutex<Vec<(usize, u64)>> = Mutex::new(Vec::new());

/// Queue `queue` passed `wait`: if a flight in the air meets it, its next
/// submission comes behind that flight.
pub(crate) fn value_passed(queue: usize, wait: &crate::list::ValueWait) {
    if !on() {
        return;
    }
    let Some(by) = super::late_met_by(wait) else {
        return;
    };
    let mut after = AFTER.lock().unwrap_or_else(|e| e.into_inner());
    match after.iter_mut().find(|a| a.0 == queue) {
        Some(a) => a.1 = a.1.max(by),
        None => after.push((queue, by)),
    }
}

/// What queue `queue`'s next submission comes behind ([`value_passed`]; 0:
/// nothing), taken.
pub(crate) fn take_after(queue: usize) -> u64 {
    if !on() {
        return 0;
    }
    let mut after = AFTER.lock().unwrap_or_else(|e| e.into_inner());
    match after.iter().position(|a| a.0 == queue) {
        Some(i) => after.swap_remove(i).1,
        None => 0,
    }
}

/// Tile mappings put on the direct queue so far ([`Ask::tiles`]).
static TILES: AtomicU64 = AtomicU64::new(0);

/// Tiles were mapped on the direct queue.
pub(crate) fn tiles_mapped() {
    TILES.fetch_add(1, Relaxed);
}

/// What [`Host::submit`](super::Host) finds out about a submission before
/// its lists' preludes move the textures' states.
pub(crate) struct Probe {
    title: Option<(u32, u64)>,
    holds: u8,
    textures: Vec<usize>,
    tiles: u64,
}

/// Looks at the lists of a submission about to be prepared.
pub(crate) fn probe(runs: &[&super::HostList]) -> Probe {
    let mut holds = 0;
    let mut textures = Vec::new();
    for list in runs {
        let states = list.states.lock().unwrap_or_else(|e| e.into_inner());
        for (key, (first, last, copy)) in states.iter() {
            textures.push(*key);
            holds |= holds_of(*first, *last);
            if copy.state.load(Relaxed) & !COMPUTE_STATES != 0 {
                holds |= NOW;
            }
        }
        drop(states);
        if !list.twins.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
            holds |= TWINS;
        }
    }
    textures.sort_unstable();
    textures.dedup();
    Probe {
        title: TITLE.get(),
        holds,
        textures,
        tiles: TILES.load(Relaxed),
    }
}

static PLAN: Mutex<Option<Plan>> = Mutex::new(None);

/// Since the last frame line: submissions by the title queue's type (direct,
/// compute, copy, ours or not known); lists of the compute queues'; of
/// those submissions, the ones with [`READ`], [`STATE`], [`TWINS`], [`NOW`],
/// the ones placed on the compute queue, and those of them without a wait;
/// waits by [`Why`]; waits of the compute queue for the direct one.
static STATS: [AtomicU64; 12 + WHYS] = [const { AtomicU64::new(0) }; 12 + WHYS];
const LISTS: usize = 4;
const HELD: usize = 5;
const PLACED: usize = 9;
const FREE: usize = 10;
const COMPUTE_WAITS: usize = 11;
const WAITS: usize = 12;

/// Places a submission ([`Plan::place`], or [`Plan::place_routed`] when the
/// send knows the queues): `number` as in [`Ask::number`], `card` and
/// `steps` as there, `lists` its host lists, `finished` as there, `routed`
/// the queue of its first list, the queue of its last, and the host fence
/// value it will signal (Some only with the real queue). Returns where the
/// plan put it, for the send to put the waiting value where the plan says
/// and to count what actually went where.
pub(crate) fn place(
    probe: Probe,
    number: u64,
    card: bool,
    steps: bool,
    lists: usize,
    finished: u64,
    routed: Option<(Engine, Engine, u64)>,
) -> Placed {
    let title = probe.title.map(|t| t.0);
    let ask = Ask {
        number,
        title,
        holds: probe.holds,
        card,
        steps,
        tiles: TILES.load(Relaxed) != probe.tiles,
        textures: &probe.textures,
        after: probe.title.map_or(0, |t| t.1),
    };
    let placed = {
        let mut plan = PLAN.lock().unwrap_or_else(|e| e.into_inner());
        let plan = plan.get_or_insert_with(Plan::default);
        match routed {
            Some((first, last, value)) => plan.place_routed(&ask, finished, first, last, value),
            None => plan.place(&ask, finished),
        }
    };
    let by = match title {
        Some(0) => 0,
        Some(COMPUTE) => 1,
        Some(3) => 2,
        _ => 3,
    };
    STATS[by].fetch_add(1, Relaxed);
    if title == Some(COMPUTE) {
        STATS[LISTS].fetch_add(lists as u64, Relaxed);
        for (i, bit) in [READ, STATE, TWINS, NOW].into_iter().enumerate() {
            if ask.holds & bit != 0 {
                STATS[HELD + i].fetch_add(1, Relaxed);
            }
        }
    }
    if placed.engine == Engine::Compute {
        STATS[PLACED].fetch_add(1, Relaxed);
        if placed.wait.is_none() {
            STATS[FREE].fetch_add(1, Relaxed);
        }
    }
    if let Some((_, why)) = placed.wait {
        STATS[WAITS + why as usize].fetch_add(1, Relaxed);
        if placed.engine == Engine::Compute {
            STATS[COMPUTE_WAITS].fetch_add(1, Relaxed);
        }
    }
    placed
}

/// For the frame-rate line.
pub(crate) fn line(frames: f64) {
    if !on() {
        return;
    }
    let s: Vec<f64> = STATS.iter().map(|s| s.swap(0, Relaxed) as f64 / frames).collect();
    let waits: f64 = s[WAITS..].iter().sum();
    tracing::info!(
        "two host queues, planned per frame (LVINUX_ASYNC_QUEUE; everything runs on the direct queue): submissions of the \
         title's direct queue {:.1}, of its compute queues {:.1} ({:.1} lists), of its copy queues {:.1}, ours or not known {:.1}; \
         of the compute queues' submissions, {:.1} read a texture in both read states (a compute list would name the first \
         alone), {:.1} begin or end a texture in a drawing state and {:.1} copy depth twins (both stay on the direct queue), \
         {:.1} name a texture in a drawing state now (moved on the direct queue first); {:.1} would go to a compute queue, \
         {:.1} of them without a wait; waits between the queues {waits:.1}, {:.1} of them by the compute queue: for copies in \
         the card's memory {:.1}, steps on the card {:.1}, textures {:.1}, memory values a flight of the other queue writes \
         {:.1}, tile mappings {:.1}, a texture's state moved first {:.1}, ours {:.1}",
        s[0],
        s[1],
        s[LISTS],
        s[2],
        s[3],
        s[HELD],
        s[HELD + 1],
        s[HELD + 2],
        s[HELD + 3],
        s[PLACED],
        s[FREE],
        s[COMPUTE_WAITS],
        s[WAITS + Why::Card as usize],
        s[WAITS + Why::Steps as usize],
        s[WAITS + Why::Texture as usize],
        s[WAITS + Why::Value as usize],
        s[WAITS + Why::Tiles as usize],
        s[WAITS + Why::Handoff as usize],
        s[WAITS + Why::Ours as usize],
    );
    if real() {
        real_line(frames);
    }
}

/// Since the last frame line, of the real queue: submissions sent with a
/// list on the compute queue, lists sent there, of those submissions the
/// ones split across both queues, waits put before a submission for the
/// other queue's value, hand-overs between the queues, compute lists made
/// direct for want of a compute queue, and compute lists sent direct
/// because they recorded graphics work.
static REAL: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
const R_SENT: usize = 0;
const R_LISTS: usize = 1;
const R_SPLITS: usize = 2;
const R_WAITS: usize = 3;
const R_HANDOFFS: usize = 4;
const R_FALLBACKS: usize = 5;
const R_DOWNGRADED: usize = 6;

/// A submission went to the queues [`route`] names.
pub(crate) fn sent(route: &Route) {
    if !real() {
        return;
    }
    if route.any_compute() {
        REAL[R_SENT].fetch_add(1, Relaxed);
        REAL[R_LISTS].fetch_add(route.count(Engine::Compute) as u64, Relaxed);
        if route.groups().len() > 1 {
            REAL[R_SPLITS].fetch_add(1, Relaxed);
        }
    }
    if route.wait.is_some() {
        REAL[R_WAITS].fetch_add(1, Relaxed);
    }
    if route.missing_queue {
        REAL[R_FALLBACKS].fetch_add(1, Relaxed);
    }
    if route.downgraded > 0 {
        REAL[R_DOWNGRADED].fetch_add(route.downgraded as u64, Relaxed);
    }
}

/// A submission's lists handed over from one queue to the other.
pub(crate) fn handed_over() {
    if real() {
        REAL[R_HANDOFFS].fetch_add(1, Relaxed);
    }
}

/// A list that was asked for as a compute list and made a direct one: no
/// compute queue is there for it.
pub(crate) fn lacking_queue() {
    if real() {
        REAL[R_FALLBACKS].fetch_add(1, Relaxed);
    }
}

/// The real queue's line, per frame.
fn real_line(frames: f64) {
    let s: Vec<f64> = REAL.iter().map(|s| s.swap(0, Relaxed) as f64 / frames).collect();
    tracing::info!(
        "two host queues, sent per frame (LVINUX_ASYNC_QUEUE=compute): submissions with a list on the compute queue {:.1}, \
         lists sent there {:.1}, of those submissions {:.1} split across both queues; waits for the other queue's value \
         {:.1}, hand-overs between the queues {:.1}; compute lists made direct for want of a compute queue {:.1}, sent \
         direct for graphics work they recorded {:.1}",
        s[R_SENT],
        s[R_LISTS],
        s[R_SPLITS],
        s[R_WAITS],
        s[R_HANDOFFS],
        s[R_FALLBACKS],
        s[R_DOWNGRADED],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(number: u64, title: Option<u32>) -> Ask<'static> {
        Ask {
            number,
            title,
            holds: 0,
            card: false,
            steps: false,
            tiles: false,
            textures: &[],
            after: 0,
        }
    }

    const DIRECT: Option<u32> = Some(0);
    const COMPUTE_QUEUE: Option<u32> = Some(COMPUTE);

    /// The title's direct and copy queues stay on the direct queue, its
    /// compute queues go to the compute queue; each queue counts its own
    /// values, and nothing waits where nothing is shared.
    #[test]
    fn queues_are_kept_apart_and_count_their_own_values() {
        let mut plan = Plan::default();
        let a = plan.place(&ask(1, DIRECT), 0);
        let b = plan.place(&ask(2, COMPUTE_QUEUE), 0);
        let c = plan.place(&ask(3, Some(3)), 0);
        let d = plan.place(&ask(4, COMPUTE_QUEUE), 0);
        assert_eq!((a.engine, a.value, a.wait), (Engine::Direct, 1, None));
        assert_eq!((b.engine, b.value, b.wait), (Engine::Compute, 1, None));
        assert_eq!((c.engine, c.value), (Engine::Direct, 2));
        assert_eq!((d.engine, d.value, d.wait), (Engine::Compute, 2, None));
    }

    /// A texture named on both queues: the second comes behind the first,
    /// on the other queue; on the same queue the order is the queue's.
    #[test]
    fn a_texture_shared_between_the_queues_is_waited_for() {
        let mut plan = Plan::default();
        let t = [0x1000usize];
        plan.place(&Ask { textures: &t, ..ask(1, DIRECT) }, 0);
        plan.place(&Ask { textures: &t, ..ask(2, DIRECT) }, 0);
        let c = plan.place(&Ask { textures: &t, ..ask(3, COMPUTE_QUEUE) }, 0);
        assert_eq!(c.wait, Some((2, Why::Texture)));
        let d = plan.place(&Ask { textures: &t, ..ask(4, DIRECT) }, 0);
        assert_eq!((d.engine, d.wait), (Engine::Direct, Some((1, Why::Texture))));
        let e = plan.place(&Ask { textures: &t, ..ask(5, DIRECT) }, 0);
        assert_eq!(e.wait, None, "named last on the same queue");
    }

    /// A wait for a value the queue waits behind already is left out, and so
    /// is one for a submission that has finished.
    #[test]
    fn waits_are_only_put_where_they_are_new() {
        let mut plan = Plan::default();
        let (t, u) = ([1usize], [2usize]);
        plan.place(&Ask { textures: &t, ..ask(1, DIRECT) }, 0);
        plan.place(&Ask { textures: &u, ..ask(2, DIRECT) }, 0);
        let c = plan.place(&Ask { textures: &u, ..ask(3, COMPUTE_QUEUE) }, 0);
        assert_eq!(c.wait, Some((2, Why::Texture)));
        // Texture 1 was last named by the direct queue's 1: behind it already.
        let d = plan.place(&Ask { textures: &t, ..ask(4, COMPUTE_QUEUE) }, 0);
        assert_eq!(d.wait, None);
        plan.place(&Ask { textures: &t, ..ask(5, DIRECT) }, 0);
        // Submission 5 has finished: nothing to wait for.
        let f = plan.place(&Ask { textures: &t, ..ask(6, COMPUTE_QUEUE) }, 5);
        assert_eq!(f.wait, None);
    }

    /// Copies in the card's memory chain the queues: a submission with them
    /// comes behind the other queue's last one with them, not behind the rest.
    #[test]
    fn copies_in_the_cards_memory_are_sent_in_one_order() {
        let mut plan = Plan::default();
        plan.place(&Ask { card: true, ..ask(1, DIRECT) }, 0);
        plan.place(&ask(2, DIRECT), 0);
        let c = plan.place(&Ask { card: true, ..ask(3, COMPUTE_QUEUE) }, 0);
        assert_eq!(c.wait, Some((1, Why::Card)));
        let d = plan.place(&ask(4, COMPUTE_QUEUE), 0);
        assert_eq!(d.wait, None);
        let e = plan.place(&Ask { card: true, ..ask(5, DIRECT) }, 0);
        assert_eq!(e.wait, Some((1, Why::Card)), "behind the compute queue's first, its only one with copies");
    }

    /// Steps on the card, tile mappings and submissions of ours come behind
    /// everything the other queue was given.
    #[test]
    fn steps_tiles_and_ours_wait_for_everything_before() {
        let mut plan = Plan::default();
        plan.place(&ask(1, COMPUTE_QUEUE), 0);
        plan.place(&ask(2, COMPUTE_QUEUE), 0);
        let s = plan.place(&Ask { steps: true, ..ask(3, DIRECT) }, 0);
        assert_eq!(s.wait, Some((2, Why::Steps)));
        plan.place(&ask(4, COMPUTE_QUEUE), 0);
        let o = plan.place(&ask(5, None), 0);
        assert_eq!((o.engine, o.wait), (Engine::Direct, Some((3, Why::Ours))));
        plan.place(&ask(6, DIRECT), 0);
        let t = plan.place(&Ask { tiles: true, ..ask(7, COMPUTE_QUEUE) }, 0);
        assert_eq!(t.wait, Some((3, Why::Tiles)));
    }

    /// A wait for a memory value passed because a flight will write it: behind
    /// that flight if it is on the other queue, nothing if it is on the same
    /// one or has finished.
    #[test]
    fn a_value_a_flight_writes_is_waited_for_on_the_other_queue() {
        let mut plan = Plan::default();
        plan.place(&ask(1, DIRECT), 0);
        plan.place(&ask(2, COMPUTE_QUEUE), 0);
        plan.place(&ask(3, DIRECT), 0);
        let a = plan.place(&Ask { after: 1, ..ask(4, COMPUTE_QUEUE) }, 0);
        assert_eq!(a.wait, Some((1, Why::Value)));
        let b = plan.place(&Ask { after: 2, ..ask(5, COMPUTE_QUEUE) }, 0);
        assert_eq!(b.wait, None, "the same queue");
        let c = plan.place(&Ask { after: 4, ..ask(6, DIRECT) }, 4);
        assert_eq!(c.wait, None, "finished");
        let d = plan.place(&Ask { after: 5, ..ask(7, DIRECT) }, 4);
        assert_eq!(d.wait, Some((3, Why::Value)));
    }

    /// A compute submission whose lists hold what a compute list cannot stays
    /// on the direct queue; one that names a texture in a drawing state has
    /// that state moved on the direct queue first, behind everything there.
    #[test]
    fn what_a_compute_list_cannot_hold_keeps_it_on_the_direct_queue() {
        let mut plan = Plan::default();
        plan.place(&ask(1, DIRECT), 0);
        for holds in [STATE, TWINS, STATE | READ] {
            let p = plan.place(&Ask { holds, ..ask(2, COMPUTE_QUEUE) }, 0);
            assert_eq!(p.engine, Engine::Direct);
        }
        let r = plan.place(&Ask { holds: READ, ..ask(3, COMPUTE_QUEUE) }, 0);
        assert_eq!((r.engine, r.wait), (Engine::Compute, None));
        let n = plan.place(&Ask { holds: NOW, ..ask(4, COMPUTE_QUEUE) }, 0);
        // Direct: 1, then the three kept, then the handoff's own signal.
        assert_eq!((n.engine, n.wait), (Engine::Compute, Some((5, Why::Handoff))));
        let after = plan.place(&ask(5, DIRECT), 0);
        assert_eq!(after.value, 6);
    }

    /// The states a list begins and ends a texture with: the compute ones
    /// pass, the pixel shader's read alone is a read, anything else drawing.
    #[test]
    fn states_are_sorted_into_what_a_compute_list_may_name() {
        assert_eq!(holds_of(0x8, 0x40), 0);
        assert_eq!(holds_of(0x40 | 0x80, 0x8), READ);
        assert_eq!(holds_of(0x4, 0x40), STATE);
        assert_eq!(holds_of(0x20 | 0x40 | 0x80, 0x40), STATE);
        assert_eq!(holds_of(0x0, 0x800), 0);
    }

    /// The switch: `plan` plans, `compute` and its older spelling `1` make
    /// the queue real, anything else is off.
    #[test]
    fn the_switch_spells_the_plan_and_the_real_queue() {
        assert_eq!(mode_of(None), Mode::Off);
        assert_eq!(mode_of(Some("")), Mode::Off);
        assert_eq!(mode_of(Some("0")), Mode::Off);
        assert_eq!(mode_of(Some("plan")), Mode::Plan);
        assert_eq!(mode_of(Some("compute")), Mode::Compute);
        assert_eq!(mode_of(Some("1")), Mode::Compute);
        assert_eq!(mode_of(Some(" compute ")), Mode::Compute);
    }

    /// A submission's lists are sent in runs of one queue, in the order they
    /// were recorded; the plan's wait is put before the first only with the
    /// real queue on.
    #[test]
    fn a_submission_is_grouped_by_the_types_of_its_lists() {
        let placed = Placed {
            engine: Engine::Compute,
            value: 9,
            wait: Some((7, Why::Texture)),
        };
        let types = [false, true, true, false, true];
        let planned = route(placed, &types, &[false; 5], true, false);
        assert_eq!(planned.groups(), [(Engine::Direct, 1), (Engine::Compute, 2), (Engine::Direct, 1), (Engine::Compute, 1)]);
        assert_eq!(planned.wait, None, "the plan alone puts no wait");
        assert_eq!((planned.count(Engine::Compute), planned.any_compute()), (3, true));
        assert_eq!(planned.within(1, 4), [(Engine::Compute, 1, 3), (Engine::Direct, 3, 4)]);
        assert_eq!(planned.within(3, 4), [(Engine::Direct, 3, 4)]);
        assert!(!planned.missing_queue);
        assert_eq!(planned.downgraded, 0);
        let sent = route(placed, &types, &[false; 5], true, true);
        assert_eq!(sent.wait, Some((7, Why::Texture)));
        assert_eq!(route(placed, &[], &[], true, true).groups(), [(Engine::Direct, 0)]);
    }

    /// A compute list with no compute queue to go to is made direct at
    /// creation (`Host::new_list_for`); should one reach the send, it is
    /// counted and sent on the direct queue rather than anywhere illegal.
    #[test]
    fn without_a_compute_queue_every_list_goes_direct() {
        let r = route(Placed::direct(), &[true, false, true], &[false; 3], false, true);
        assert_eq!(r.groups(), [(Engine::Direct, 3)]);
        assert!(r.missing_queue);
        assert!(!r.any_compute());
    }

    /// A compute list that recorded a graphics-only command or a drawing
    /// state (the depth twin's drawn pass is the layer's own) cannot run on
    /// the compute queue: it is sent on the direct queue, counted, and never
    /// among the compute queue's lists.
    #[test]
    fn a_compute_list_that_recorded_graphics_is_sent_direct() {
        let types = [true, true, false];
        let graphics = [false, true, false];
        let r = route(Placed::direct(), &types, &graphics, true, true);
        assert_eq!(r.groups(), [(Engine::Compute, 1), (Engine::Direct, 2)]);
        assert_eq!(r.count(Engine::Compute), 1);
        assert_eq!(r.downgraded, 1);
        assert!(!r.missing_queue);
        // Without a compute queue everything is direct already, and no
        // downgrade is counted (the queue is missing, not the list bad).
        let r = route(Placed::direct(), &types, &graphics, false, true);
        assert_eq!(r.groups(), [(Engine::Direct, 3)]);
        assert_eq!(r.downgraded, 0);
        assert!(r.missing_queue);
        // A marked direct list changes nothing.
        let r = route(Placed::direct(), &[false, false], &[false, true], true, true);
        assert_eq!(r.groups(), [(Engine::Direct, 2)]);
        assert_eq!(r.downgraded, 0);
    }

    /// The deferred fills (beside, put off to the card's turn, the heap's
    /// feed) are waited for on the direct queue by their makers; a
    /// submission whose first group is a compute list has no direct list
    /// ahead of it, so the send must wait for them there too. This is that
    /// plan: the queue the first group runs on, and whether it is compute.
    #[test]
    fn deferred_fills_wait_on_the_compute_queue_only_when_it_runs_first() {
        let compute_first = route(Placed::direct(), &[true, false, false], &[false; 3], true, true);
        assert_eq!(first_engine(&compute_first, &[(0, 3)]), Some(Engine::Compute));
        assert!(fills_wait_compute(&compute_first, &[(0, 3)]));
        // A part whose lists were all left out runs nothing; the group after
        // it is the first that runs.
        assert!(fills_wait_compute(&compute_first, &[(0, 0), (0, 3)]));
        // A direct list first: the direct queue's waits are ahead of
        // everything after it.
        let direct_first = route(Placed::direct(), &[false, true], &[false; 2], true, true);
        assert_eq!(first_engine(&direct_first, &[(0, 2)]), Some(Engine::Direct));
        assert!(!fills_wait_compute(&direct_first, &[(0, 2)]));
        // Nothing runs, and no compute queue at all.
        assert_eq!(first_engine(&direct_first, &[]), None);
        assert!(!fills_wait_compute(&direct_first, &[]));
        let no_queue = route(Placed::direct(), &[true], &[false], false, true);
        assert!(!fills_wait_compute(&no_queue, &[(0, 1)]));
    }

    /// The state a compute list may record: its compute-legal part alone;
    /// a shader read's 0x40 | 0x80 loses the pixel state (the fork's v0.5.3
    /// fix), and a drawing state with no legal part is refused so the list
    /// goes direct.
    #[test]
    fn compute_states_keep_drawing_states_off_a_compute_list() {
        assert_eq!(compute_state(0), Some(0));
        assert_eq!(compute_state(0x8), Some(0x8));
        assert_eq!(compute_state(0x40 | 0x80), Some(0x40));
        assert_eq!(compute_state(0x40 | 0x80 | 0x8), Some(0x48));
        assert_eq!(compute_state(0x10 | 0x40), Some(0x40));
        assert_eq!(compute_state(0x10), None, "DEPTH_WRITE");
        assert_eq!(compute_state(0x4), None, "RENDER_TARGET");
        assert_eq!(compute_state(0x4 | 0x10), None);
    }

    /// A routed submission waits for a value only where the queue its first
    /// list is on does not order it; its value and its place in the plan's
    /// maps are on the queue of its last list.
    #[test]
    fn a_routed_submission_waits_only_for_the_other_queue() {
        let mut plan = Plan::default();
        let t = [7usize];
        // An earlier compute submission wrote the texture.
        plan.place(&Ask { textures: &t, ..ask(1, COMPUTE_QUEUE) }, 0);
        // Starts on the direct queue (a prelude) and ends on the compute
        // queue: not ordered by its first queue, so it waits.
        let a = plan.place_routed(&Ask { textures: &t, ..ask(2, COMPUTE_QUEUE) }, 0, Engine::Direct, Engine::Compute, 11);
        assert_eq!((a.engine, a.value, a.wait), (Engine::Compute, 11, Some((1, Why::Texture))));
        // Starts and ends on the compute queue: the queue orders it after 1.
        let b = plan.place_routed(&Ask { textures: &t, ..ask(3, COMPUTE_QUEUE) }, 0, Engine::Compute, Engine::Compute, 12);
        assert_eq!(b.wait, None);
        // A direct submission on the texture 3 wrote waits for 3's value:
        // the direct queue is not ordered behind the compute queue by itself.
        let c = plan.place_routed(&Ask { textures: &t, ..ask(4, DIRECT) }, 0, Engine::Direct, Engine::Direct, 13);
        assert_eq!(c.wait, Some((12, Why::Texture)));
        // A compute submission after 4 waits for it.
        let d = plan.place_routed(&Ask { textures: &t, ..ask(5, COMPUTE_QUEUE) }, 0, Engine::Compute, Engine::Compute, 14);
        assert_eq!(d.wait, Some((13, Why::Texture)));
        // A routed submission's value is the send's own; only the plan-alone
        // submissions count on the queue.
        assert_eq!(plan.sent[Engine::Compute as usize], 1);
    }
}
