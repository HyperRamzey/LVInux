//! Host descriptor slots that still show a texture the title released are
//! made null, a few seconds later.
//!
//! A host slot holds the resource it shows until the title writes the slot
//! again (`HostHeap::keep`; a freed resource read through a stale slot is a
//! GPU page fault). At a frame reset — a respawn, an upscaler change in F10 —
//! the title makes its render targets anew in other slots and never writes
//! the old ones again, so a frame's render targets of the old size stayed on
//! the card for the rest of the session (0.4 to 0.9 GB, about 100 of them on
//! an RX 7800 XT at 4K); near the card's budget the driver then moved hot
//! resources to the PC's memory (2 to 8 fps until a restart).
//!
//! When the title releases a texture its host copy is noted here
//! ([`released`], from `Resource::drop`). Once a second the sweep
//! (`crate::host::sweep_pass`) takes the ones noted two seconds ago
//! ([`let_go_released`]) and makes null the title slots that still show them
//! (`HostHeap::unmake_released`), under the lock every making of a slot
//! holds. A slot the title uses again is made again by the existing make
//! path; a slot made since shows another resource and is kept. The two
//! seconds are what makes a list the title has not reset safe: by then the
//! commands that named the texture have run or been reset (the delay of
//! larp-amd 88c323f, unchanged).
//!
//! Carried over from larp-amd 88c323f, "Descriptors: host slots that showed
//! textures the title released are made null" (GPL-3.0, by larp-amd-fix).
//! Measured there on an RX 7800 XT at 4K: about 7,500 slots of 1,200
//! textures made null per reset, none held after it; Quality to Native in F10
//! ran at 12.1 fps instead of 2.5. At 1080p with two resets no change was
//! measured (34.6 / 35.1 fps: a 16 GB card had room either way).
//!
//! `LVINUX_SLOT_NULL_RELEASED=0` turns it off. On by default: this is a leak
//! fix, not a quality trade. Its costs are one COM reference held for two
//! seconds per released host texture, a hash-set insert per release (the
//! registry is bounded by [`MOST`], so looking for a note by scanning would
//! compare a release against all of it with [`PENDING`]'s lock held), and a
//! pass over the heaps' occupancy words once a second while a release waits.
//! With `LVINUX_SWEEP=0` the sweep does not run and neither does this:
//! nothing is noted then, so no host texture is held for a pass that never
//! comes. A switch turned off while the title runs (`LVINUX_AB`) stops the
//! noting and the next pass lets go of what was noted already (at most
//! [`MOST`]), so an off run holds nothing either.
//!
//! Locks: the pass holds `SHADER_HEAPS` shared, then one slot's `Made` lock,
//! then that slot's `kept` lock (through `unmake`), the order every making
//! of a slot already takes (`mirror`, `unmake_stale`,
//! `texture_slot_evicted`). It takes no other lock a making thread waits
//! for — in particular not the table of textures
//! (`crate::resource::textures`), for `TARGETS_AT` and `SHADER_HEAPS` never
//! nest under `TEXTURES` (`resource.rs:4189`; the artefact of getting that
//! wrong is at `resource.rs:3867`) — and the registry's own lock is a leaf,
//! let go before a heap is looked at.

#[cfg(windows)]
use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

/// How long after its release a host texture's slots are made null. Long
/// enough that a list the title has not reset yet has run or been reset, and
/// short enough that a frame reset does not strand its old targets for the
/// session (larp-amd 88c323f: 2 s).
const DUE_MS: u64 = 2_000;

/// Most host textures the registry holds between two passes. A frame reset
/// notes its 1,200 textures at 4K (larp-amd 88c323f) and the pass takes them
/// two seconds later; the bound is what keeps a title that releases faster
/// than the pass runs from growing the registry without end.
const MOST: usize = 16_384;

/// What [`note`] did with a released host texture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Noted {
    /// A new entry.
    Kept,
    /// The texture is noted already.
    Duplicate,
    /// The registry holds [`MOST`] entries: this one is left out.
    OverCap,
}

/// A pending entry: the raw `ID3D12Resource` pointer, the texture held so
/// that no new resource takes its address before the pass looks, the bytes
/// of the host copy, and when the entry is due (`crate::host::now_ms`).
type Entry<T> = (usize, T, u64, u64);

/// The registry: the pending entries, and the raws among them, so that a
/// release is recognised as noted already without a scan — at [`MOST`]
/// entries the scan is every release's cost, with [`PENDING`]'s lock held
/// and every other releasing title thread waiting on it.
struct Pending<T> {
    entries: Vec<Entry<T>>,
    raws: std::collections::HashSet<usize>,
}

impl<T> Pending<T> {
    fn new() -> Self {
        Self { entries: Vec::new(), raws: std::collections::HashSet::new() }
    }

    /// Lets go of every note (dropping the holds on the resources).
    fn clear(&mut self) {
        self.entries.clear();
        self.raws.clear();
    }
}

/// Notes the host texture at `raw` (holding `held` until the pass takes it)
/// as released, due at `due`; whether it is new, already noted, or left out
/// over the cap.
fn note<T>(pending: &mut Pending<T>, raw: usize, held: T, bytes: u64, due: u64) -> Noted {
    if pending.raws.contains(&raw) {
        return Noted::Duplicate;
    }
    if pending.entries.len() >= MOST {
        return Noted::OverCap;
    }
    pending.raws.insert(raw);
    pending.entries.push((raw, held, bytes, due));
    Noted::Kept
}

/// Takes the entries due at `now`, letting go of the pass's hold on the
/// resource each entry kept; the rest stay and so do their raws in the
/// registry, while the taken ones are no longer noted (a later release of
/// the same resource is a new entry).
fn due<T: Clone>(pending: &mut Pending<T>, now: u64) -> Vec<(usize, T, u64)> {
    let (gone, keep): (Vec<_>, Vec<_>) = pending.entries.drain(..).partition(|entry| entry.3 <= now);
    pending.entries = keep;
    for (raw, _, _, _) in &gone {
        pending.raws.remove(raw);
    }
    gone.into_iter().map(|(raw, held, bytes, _)| (raw, held, bytes)).collect()
}

/// Host textures the title released, and their host copies, until the slots
/// that still show them are made null.
static PENDING: std::sync::LazyLock<std::sync::Mutex<Pending<ID3D12Resource>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(Pending::new()));

/// Counts of [`released`] and [`let_go_released`] since the start: host
/// textures noted, of them noted again (not held twice), left out over the
/// cap, passes that had entries due, textures whose slots were made null,
/// slots made null, and the bytes of the host copies those slots kept.
static SLOT_NULL: [std::sync::atomic::AtomicU64; 7] = [const { std::sync::atomic::AtomicU64::new(0) }; 7];

/// Whether a release is noted at all: the registry's switch, and the
/// sweep's. With `LVINUX_SWEEP=0` no pass runs (`crate::host::sweep_on`),
/// so a note would hold its host texture — up to [`MOST`] of them — until
/// the process ends; [`released`] is the only caller of [`note`] on the
/// registry.
fn noting(registry_on: bool, sweep_on: bool) -> bool {
    registry_on && sweep_on
}

/// The title released a texture whose host copy is `texture` (`bytes`):
/// note it so that the host slots that still show it are made null two
/// seconds from now ([`let_go_released`]). A texture already noted is held
/// once. Nothing is noted while the sweep is off ([`noting`]).
pub(crate) fn released(texture: &ID3D12Resource, bytes: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    use windows::core::Interface;
    if !noting(crate::toggled!("LVINUX_SLOT_NULL_RELEASED"), crate::host::sweep_on()) {
        return;
    }
    let due = crate::host::now_ms().saturating_add(DUE_MS);
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    match note(&mut pending, texture.as_raw() as usize, texture.clone(), bytes, due) {
        Noted::Kept => {
            SLOT_NULL[0].fetch_add(1, Relaxed);
        }
        Noted::Duplicate => {
            SLOT_NULL[1].fetch_add(1, Relaxed);
        }
        Noted::OverCap => {
            if SLOT_NULL[2].fetch_add(1, Relaxed) == 0 {
                tracing::info!(
                    most = MOST,
                    "descriptors: the registry of released textures is full; releases are left as they were \
                     (LVINUX_SLOT_NULL_RELEASED)"
                );
            }
        }
    }
}

/// The pass the sweep runs once a second: takes the textures the title
/// released two seconds ago and makes null every title slot of every shader
/// heap that still shows one of them. What it did is counted in [`SLOT_NULL`]
/// and said in [`slot_null_line`].
pub(crate) fn let_go_released() {
    use std::sync::atomic::Ordering::Relaxed;
    if !crate::toggled!("LVINUX_SLOT_NULL_RELEASED") {
        // Turned off while the title runs (`LVINUX_AB`): let go of what was
        // noted rather than hold up to MOST host textures for the session
        // with no pass coming to take them. Their slots stay as they are,
        // which is what the switch asks.
        PENDING.lock().unwrap_or_else(|e| e.into_inner()).clear();
        return;
    }
    let now = crate::host::now_ms();
    let due = {
        let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
        if pending.entries.is_empty() {
            return;
        }
        due(&mut pending, now)
    };
    if due.is_empty() {
        return;
    }
    let gone: std::collections::HashSet<usize> = due.iter().map(|entry| entry.0).collect();
    let (slots, nulled) = {
        // (The heaps stay while the lock is held: `mirror`.)
        let heaps = super::SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
        let mut slots = 0u64;
        let mut nulled = std::collections::HashSet::new();
        for &(_, _, at) in heaps.iter() {
            // SAFETY: a registered heap, live while the lock is held.
            let Some(Some(host)) = (unsafe { &*(at as *const super::Heap) }).host.get() else {
                continue;
            };
            slots += host.unmake_released(&gone, &mut nulled);
        }
        (slots, nulled)
    };
    let textures = nulled.len() as u64;
    let bytes: u64 = due.iter().filter(|entry| nulled.contains(&entry.0)).map(|entry| entry.2).sum();
    SLOT_NULL[3].fetch_add(1, Relaxed);
    SLOT_NULL[4].fetch_add(textures, Relaxed);
    SLOT_NULL[5].fetch_add(slots, Relaxed);
    SLOT_NULL[6].fetch_add(bytes, Relaxed);
}

/// For the frame-rate line, as `crate::resource::slot_evict_line` is: what
/// [`released`] and [`let_go_released`] did since the last line, when they
/// did anything — note, pass, slots and their bytes.
pub(crate) fn slot_null_line() {
    use std::sync::atomic::Ordering::Relaxed;
    static LAST: std::sync::Mutex<[u64; 7]> = std::sync::Mutex::new([0; 7]);
    let totals = SLOT_NULL.each_ref().map(|count| count.load(Relaxed));
    let counts = {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let before = std::mem::replace(&mut *last, totals);
        std::array::from_fn(|i| totals[i].wrapping_sub(before[i]))
    };
    let [noted, duplicate, over, passes, textures, slots, bytes] = counts;
    if noted + over + passes == 0 {
        return;
    }
    tracing::info!(
        "released textures' slots since the last line (LVINUX_SLOT_NULL_RELEASED): {noted} host textures noted, \
         {duplicate} noted again, {over} left out over the cap; {textures} textures and {slots} slots ({} MB) made \
         null in {passes} passes",
        bytes as f64 / 1e6
    );
}

#[cfg(test)]
mod tests {
    use super::{MOST, Noted, Pending, due, note, noting};

    /// A texture is let go only once its two seconds have passed, and once
    /// taken it is not due again.
    #[test]
    fn a_texture_is_let_go_only_two_seconds_after_its_release() {
        let mut pending = Pending::new();
        assert_eq!(note(&mut pending, 0x1000, (), 1 << 20, 3_000), Noted::Kept);
        assert!(due(&mut pending, 2_999).is_empty(), "not before its due moment");
        assert_eq!(pending.entries.len(), 1, "and not taken either");
        let gone = due(&mut pending, 3_000);
        assert_eq!(gone.len(), 1);
        assert_eq!(gone[0].0, 0x1000);
        assert!(pending.entries.is_empty(), "taken, not left to be taken again");
    }

    /// A texture noted twice (a host copy and its colour twin are two
    /// resources, but a release is noted once each) is held once.
    ///
    /// Sabotage: do not put a kept note's raw in the registry's set and the
    /// second note is a new entry, `"the second note adds nothing"` failing.
    #[test]
    fn a_texture_noted_twice_is_held_once() {
        let mut pending = Pending::new();
        assert_eq!(note(&mut pending, 0x2000, (), 1, 10), Noted::Kept);
        assert_eq!(note(&mut pending, 0x2000, (), 1, 10), Noted::Duplicate);
        assert_eq!(pending.entries.len(), 1, "the second note adds nothing");
    }

    /// An entry the pass took is no longer noted: the same resource released
    /// again is a new entry, held for its own two seconds.
    ///
    /// Sabotage: leave the raw in the set when `due` takes its entry and the
    /// new release is taken for a duplicate, `"a new release after the pass
    /// is a new entry"` failing.
    #[test]
    fn a_texture_taken_by_the_pass_can_be_noted_again() {
        let mut pending = Pending::new();
        assert_eq!(note(&mut pending, 0x4000, (), 1, 5), Noted::Kept);
        assert_eq!(due(&mut pending, 5).len(), 1);
        assert_eq!(note(&mut pending, 0x4000, (), 1, 9), Noted::Kept, "a new release after the pass is a new entry");
    }

    /// The registry is bounded: entries over the cap are left out and said
    /// so, and the entries it has stay.
    #[test]
    fn the_registry_is_bounded() {
        let mut pending = Pending::new();
        pending.entries = (1..=MOST).map(|raw| (raw, (), 0, 0)).collect();
        pending.raws = (1..=MOST).collect();
        assert_eq!(note(&mut pending, MOST + 1, (), 0, 0), Noted::OverCap);
        assert_eq!(pending.entries.len(), MOST, "no more than the cap");
        assert!(pending.entries.last().is_some_and(|entry| entry.0 == MOST), "the entries held stay");
    }

    /// `clear` lets go of every note it holds: the entries and their raws,
    /// so a texture released after a clear is a new entry whose slots the
    /// pass will make null. (The switch-off path clears; an AB flip on then
    /// notes afresh. A raw left behind would make every later release of
    /// that texture a `Duplicate` and its slots would never be nulled.)
    ///
    /// Sabotage: clear only `entries` and `"a release after a clear is a new
    /// entry"` fails — the raw stays and the note is `Duplicate`.
    #[test]
    fn clearing_the_registry_lets_go_of_every_note() {
        let mut pending = Pending::new();
        assert_eq!(note(&mut pending, 0x5000, (), 1, 10), Noted::Kept);
        assert_eq!(note(&mut pending, 0x6000, (), 1, 10), Noted::Kept);
        pending.clear();
        assert!(pending.entries.is_empty(), "no note is held after a clear");
        assert!(pending.raws.is_empty(), "nor is any raw: a release after the clear is a new entry");
        assert_eq!(note(&mut pending, 0x5000, (), 1, 20), Noted::Kept, "a release after a clear is a new entry");
    }

    /// The pass's hold on a released resource is let go when it takes the
    /// entry — the resource is freed then, not at the release — and not
    /// before.
    #[test]
    fn the_pass_lets_go_of_its_hold_on_the_resource() {
        let held = std::sync::Arc::new(());
        let mut pending = Pending::new();
        note(&mut pending, 0x3000, held.clone(), 1, 5);
        assert_eq!(std::sync::Arc::strong_count(&held), 2, "noted, so held");
        assert!(due(&mut pending, 4).is_empty());
        assert_eq!(std::sync::Arc::strong_count(&held), 2, "held until due");
        let taken = due(&mut pending, 5);
        assert_eq!(taken.len(), 1);
        assert_eq!(std::sync::Arc::strong_count(&held), 2, "the pass holds it until it lets go");
        drop(taken);
        assert_eq!(std::sync::Arc::strong_count(&held), 1, "let go when the pass lets go");
    }

    /// Nothing is noted — so no host texture is held — when the sweep is
    /// off: no pass would ever come to take the note. [`released`] is the
    /// only caller of [`note`] on the registry, and it asks this first.
    ///
    /// Sabotage: answer the registry's switch alone (ignore `sweep_on`) and
    /// `"LVINUX_SWEEP=0 notes nothing"` fails.
    #[test]
    fn nothing_is_noted_when_the_sweep_is_off() {
        assert!(noting(true, true), "both on: noted as before");
        assert!(!noting(true, false), "LVINUX_SWEEP=0 notes nothing");
        assert!(!noting(false, true), "LVINUX_SLOT_NULL_RELEASED=0 notes nothing");
        assert!(!noting(false, false));
    }
}
