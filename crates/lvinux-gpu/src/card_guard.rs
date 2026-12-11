//! The card guard's arithmetic, ported from Darner D1 (phase 1): pure
//! functions, no thread and no parked pool.
//!
//! What it is for. [`crate::resource::room`] weighs DXGI's figure against a
//! line once a pass, but a pass may upload hundreds of megabytes and the
//! figure lags the blocks made (run 193: some 400 MB past the line while the
//! world loaded). The guard keeps the card's use at or under a target a
//! margin below the budget, and this module is the fork's arithmetic for it:
//! [`card_guard_target`], the target; [`card_headroom`], what a pass may
//! still take; [`take_headroom`], which spends that a block at a time;
//! [`card_may_grow`], [`card_over`] and [`guard_over`], the decisions;
//! [`cap_line`] and [`copy_ceiling_with`], what phase 1 wires where; and
//! the park target the moves aim at ([`park_target_with`],
//! [`park_target_less_kept`], [`park_target_less_on`],
//! [`park_target_after_reserves`]) with the settle rule
//! ([`park_less_settled`]), the look's target ([`look_target`]) and its move
//! plan ([`plan`]).
//!
//! Source. Live upstream `tyr0nsur/Darner` (GPL-3.0-or-later),
//! `crates/darner-gpu/src/pool.rs` and `crates/darner-gpu/src/resource/park.rs`,
//! fetched 2026-12-10. The tree fetched into this repository as
//! `refs/darner/main` is `e3dc83a1` (2026-12-04): it carries the headroom and
//! park arithmetic below but predates `card_guard_target` and `guard_over`,
//! which the live file adds after its 2026-12-09 run comment (RTX 5070
//! 12 GB: the card climbed from 10.0 to 10.9 GB against a budget that fell
//! from 10.74 to 10.41 GB, and its time a frame from 30 to 266 ms). The
//! functions keep the fork's names; its line numbers move, so they are not
//! cited here.
//!
//! Our budget is not the fork's. [`crate::host::budget_after_headroom`]
//! already takes `LVINUX_VRAM_HEADROOM_MB` (2,048 by default; `0` = the
//! system's whole budget) off the system's figure, floors the result at
//! 4,096 MiB, then caps it with `LVINUX_VRAM_BUDGET_MB` (floor 2,048 MiB).
//! The fork's `planned_budget` instead lets the cap replace
//! `system.min(cap)`, or takes `DARNER_SMALL_CARD_HEADROOM_MB` (512) off
//! cards under 7,680 MiB; that shape is not ported. The guard is applied
//! after our floor, to the budget the pools already use: it is a per-pass
//! lag guard, not a second static driver reserve.
//!
//! Where phase 1 binds. [`crate::resource::room`] weighs the use against
//! `room_line(budget) − LVINUX_FACE_HEADROOM_MB` (256 MiB by default);
//! [`cap_line`] lowers that line to [`card_guard_target`] only when the
//! line is above it. At `LVINUX_TEXTURE_ROOM_PERCENT=P` the room cap binds
//! only while `budget·P/100 − face` exceeds the target. At 97 % with the
//! default face that needs a budget from 12,801 MiB (12.5 GiB): 8,229 MB
//! gives 7,726 MB against a target of 7,817 MB (no bind), 10,408 MB gives
//! 9,839 against 9,887, 12,288 MB gives 11,663 against 11,673, and
//! 14,600 MB gives 13,906 against 13,870 (binds, by 36 MB). The boundary is
//! inclusive: at 12,800 MiB the line and the target are both 12,750,684,160
//! bytes and nothing is lowered; at 12,801 MiB the cap lowers the line by
//! 20,897 bytes. With `LVINUX_FACE_HEADROOM_MB=0` the room cap binds at
//! 97 % from 1,056 MiB. The shadow card-copy ceiling ([`copy_ceiling`],
//! 97 % of the budget on the kept path) sits above the target for every
//! budget from 1,056 MiB — by 335,490 bytes there and about 164.6 MiB at
//! 8,229 MB — so on the 12 GB rig the copy ceiling is the phase-1 site that
//! binds, unless the budget is above 12,800 MiB or the face headroom is
//! zeroed. Phase 2's park moves are what give the guard its full effect.
//!
//! Phase 1 is arithmetic only, and `LVINUX_CARD_GUARD` (off by default) wires
//! the target as a ceiling on the room line and on the card copies'
//! admission. The park thread, the parked pools and the moves that take
//! copies off the card are phase 2; spending [`take_headroom`] needs the
//! pool's block path (`pool.rs`), and is wired there then, not here.
//!
//! Units are bytes throughout; every subtraction saturates at zero.

/// Bytes of a texture block: the fork's `BLOCK`, and ours (`pool.rs`).
#[allow(dead_code)] // phase 2: the pool's block path spends it (and the tests)
pub(crate) const BLOCK: u64 = 64 << 20;

/// The card guard's margin under the budget at least: the fork's
/// `GUARD_MARGIN_LEAST`.
pub(crate) const GUARD_MARGIN_LEAST: u64 = 256 << 20;

/// The least the guard's target may come to: the fork's floor, unconditional
/// in [`card_guard_target`] (a zero budget gives 1,024 MiB there too).
pub(crate) const GUARD_FLOOR: u64 = 1024 << 20;

/// Bytes a look moves each way at most: `resource/park.rs`'s `MOVE_MOST`.
#[allow(dead_code)] // phase 2: the park thread's plan spends it (and the tests)
pub(crate) const MOVE_MOST: u64 = 256 << 20;

/// Promotion stops this far under the target, so the same copies do not move
/// back and forth: `resource/park.rs`'s `BAND`.
#[allow(dead_code)] // phase 2: the park thread's plan spends it (and the tests)
pub(crate) const BAND: u64 = 384 << 20;

#[cfg(test)]
thread_local! {
    /// Tests force the switch on the test's own thread (`-1`: the
    /// environment; `0`/`1`: off/on), so the call-site tests here can
    /// exercise the wiring on a bare runner without setting
    /// `LVINUX_CARD_GUARD`, and no other test thread sees it. Restored on
    /// drop by the tests' seam guard.
    static TEST_GUARD: std::cell::Cell<i8> = const { std::cell::Cell::new(-1) };
}

/// Whether the card guard is on: `LVINUX_CARD_GUARD=1` (off by default until
/// the 12 GB RTX 5070 A/B). The fork asks the park and its ReBAR pool too
/// (`card_guard_wanted(asked, park, rebar)`); phase 1 has neither, and the
/// brief asks for a switch that is off, so this is the `asked_for!` helper
/// (on only for exactly `1`), not `toggled!` (on unless `0`).
#[cfg(windows)]
pub(crate) fn card_guard_on() -> bool {
    #[cfg(test)]
    {
        let forced = TEST_GUARD.with(std::cell::Cell::get);
        if forced >= 0 {
            return forced != 0;
        }
    }
    crate::asked_for!("LVINUX_CARD_GUARD")
}

/// The card's use (DXGI's figure) the guard keeps it at or under for a
/// budget of `budget`: a twentieth of the budget under it,
/// [`GUARD_MARGIN_LEAST`] at least, never under [`GUARD_FLOOR`]. The fork's
/// doc: 9,888 MB of a budget of 10,408 MB; its test pins
/// `card_guard_target(0) == 1024 MB` as well.
///
/// Our adaptation: the budget passed here is the one the pools already use
/// (`host::budget_after_headroom`), so the margin is a lag guard on top of
/// the static headroom; see the module doc.
pub(crate) fn card_guard_target(budget: u64) -> u64 {
    budget.saturating_sub(GUARD_MARGIN_LEAST.max(budget / 20)).max(GUARD_FLOOR)
}

/// The room the guard leaves a card of `budget` bytes at `used`:
/// [`card_guard_target`] less the use, saturated. `0` while no budget is
/// known (`budget == 0`), because the fork's target's unconditional floor
/// would otherwise report 1,024 MiB of room on an unknown card. The fork has
/// no such helper; phase 2's per-pass cap is where it belongs.
#[allow(dead_code)] // phase 2: the per-pass cap weighs a line against it (and the tests)
pub(crate) fn card_guard_headroom(budget: u64, used: u64) -> u64 {
    if budget == 0 {
        return 0;
    }
    card_guard_target(budget).saturating_sub(used)
}

/// The ceiling a card copy of a title buffer, or a window's card side, is
/// made under, with the switch made explicit so the arithmetic is tested
/// without the environment: `guard` off is exactly `budget / 100 *
/// hundredths`; on, the smaller of that and [`card_guard_target`].
pub(crate) fn copy_ceiling_with(guard: bool, budget: u64, hundredths: u32) -> u64 {
    let ceiling = budget / 100 * u64::from(hundredths);
    if guard {
        ceiling.min(card_guard_target(budget))
    } else {
        ceiling
    }
}

/// [`copy_ceiling_with`] with `LVINUX_CARD_GUARD` read through
/// [`card_guard_on`]: the callers' entry point.
#[cfg(windows)]
pub(crate) fn copy_ceiling(budget: u64, hundredths: u32) -> u64 {
    copy_ceiling_with(card_guard_on(), budget, hundredths)
}

/// The line a room decision weighs ([`crate::resource::room`],
/// [`crate::resource::card_copy_fits`], [`crate::resource::room_terms`]):
/// `guard` off is `line` exactly; on, the smaller of `line` and
/// [`card_guard_target`] of `budget`.
pub(crate) fn cap_line(guard: bool, line: u64, budget: u64) -> u64 {
    if guard {
        line.min(card_guard_target(budget))
    } else {
        line
    }
}

/// Whether the guard holds the card's holes shut for `memory`: on, and the
/// card's use past its budget (not past the guard's target: between the two,
/// new copies still fill the holes, as with the park's holes).
#[allow(dead_code)] // phase 2: the pool's hole rule consumes it
pub(crate) fn guard_over(guard: bool, memory: Option<[u64; 4]>) -> bool {
    guard && memory.is_some_and(|[budget, used, ..]| budget != 0 && used > budget)
}

/// The bytes texture blocks may take now for a pass that found `room` with
/// the card at `memory`: what a block more leaves under `target`; none
/// without room, unbounded without a card.
#[allow(dead_code)] // phase 2: the pool's block path spends it
pub(crate) fn card_headroom(room: bool, memory: Option<[u64; 4]>, target: u64) -> u64 {
    match memory {
        _ if !room => 0,
        None => u64::MAX,
        Some([_, used, ..]) => target.saturating_sub(used),
    }
}

/// Takes a block's bytes from `left` if it has them: the arithmetic of the
/// fork's `take_headroom`, whose atomic the pool holds. `u64::MAX` stays
/// `u64::MAX` (an unbounded pass); `None` when less than [`BLOCK`] is left.
#[allow(dead_code)] // phase 2: the pool's block path spends it
pub(crate) fn take_headroom(left: u64) -> Option<u64> {
    match left {
        u64::MAX => Some(u64::MAX),
        left if left >= BLOCK => Some(left - BLOCK),
        _ => None,
    }
}

/// Whether the card's use is over `target`: the fork's `card_over`.
#[allow(dead_code)] // phase 2: the pool's hole and spare rules consume it
pub(crate) fn card_over(memory: Option<[u64; 4]>, target: u64) -> bool {
    memory.is_some_and(|[_, used, ..]| used > target)
}

/// Whether a texture pass that found `room` with the card at `memory` lets
/// texture blocks be made on the card: room, and a block more keeps the
/// card's use at or under `target`.
#[allow(dead_code)] // phase 2: the pool's block path consumes it
pub(crate) fn card_may_grow(room: bool, memory: Option<[u64; 4]>, target: u64) -> bool {
    room && memory.is_none_or(|[_, used, ..]| used.saturating_add(BLOCK) <= target)
}

/// The park's target for a card of `budget` bytes (`0`: not known yet) with
/// the player's limit `limit_mb` and `DARNER_TEX_PARK_CARD_MB`'s counterpart
/// as `given_mb`: what is given; else nine tenths of the budget, and of the
/// limit where that is lower; 9,600 MB while the budget is not known.
#[allow(dead_code)] // phase 2: the parked pools and the park thread consume it
pub(crate) fn park_target_of(budget: u64, limit_mb: Option<u64>, given_mb: Option<u64>) -> u64 {
    park_target_with(budget, limit_mb, given_mb, 90)
}

/// [`park_target_of`] with `percent` of the budget (and of the limit) for
/// textures and all else of ours, at most nine tenths: the play settings ask
/// for less with frame generation loaded (`DARNER_TEXTURE_ROOM_PERCENT`, 80
/// on, 86 ready), which takes 1.5 to 2 GB of the card for itself.
#[allow(dead_code)] // phase 2: the parked pools and the park thread consume it
pub(crate) fn park_target_with(budget: u64, limit_mb: Option<u64>, given_mb: Option<u64>, percent: u64) -> u64 {
    if let Some(mb) = given_mb {
        return mb.max(1024) << 20;
    }
    let percent = percent.clamp(50, 90);
    let of_limit = limit_mb.map(|mb| (mb * percent / 100) << 20);
    let of_budget = (budget != 0).then_some(budget / 100 * percent);
    match (of_budget, of_limit) {
        (Some(b), Some(l)) => b.min(l),
        (Some(b), None) => b,
        (None, Some(l)) => l.min(9600 << 20),
        (None, None) => 9600 << 20,
    }
    .max(GUARD_FLOOR)
}

/// The park's target with the room kept for buffer copies taken off, and
/// never under 1 GiB.
#[allow(dead_code)] // phase 2: the parked pools and the park thread consume it
pub(crate) fn park_target_less_kept(target: u64, kept: u64) -> u64 {
    target.saturating_sub(kept).max(GUARD_FLOOR)
}

/// Cards of this budget and more: 16 GB ones (about 14.6 to 15.2 GB), not
/// 12 GB ones (about 11.2 GB), where the loading reserve was measured.
#[allow(dead_code)] // phase 2: `park_target_less_on` spends it (and the tests)
const PARK_LESS_BIG: u64 = 13 << 30;

/// What frame generation takes of the card for itself, at most (1.5 to 2 GB).
#[allow(dead_code)] // phase 2: `park_target_less_on` spends it
const FRAMEGEN_ROOM: u64 = 2 << 30;

/// The park's `target` (a share of `budget`) less `less`, the room for what
/// comes onto the card after the world loads. The share leaves room for frame
/// generation, and `less` was measured on 12 GB cards; on bigger ones the two
/// counted the same room twice (an RTX 5070 Ti with a 15.2 GB budget stopped
/// placing textures at 9.9 GB, parked 44,166 of them with 6.2 GB in the PC's
/// memory, and drew white trees, 2026-12-03). From [`PARK_LESS_BIG`] up, the
/// target is at least the budget less `less` and frame generation's room,
/// never more than the share.
#[allow(dead_code)] // phase 2: the parked pools consume it
pub(crate) fn park_target_less_on(budget: u64, target: u64, less: u64) -> u64 {
    let lower = park_target_less_kept(target, less);
    if less == 0 || budget < PARK_LESS_BIG {
        return lower;
    }
    lower.max(budget.saturating_sub(less + FRAMEGEN_ROOM)).min(target.max(lower))
}

/// The park's target once both reserves are taken off, sharing the original
/// target: the loading reserve (the room for what comes after the world
/// loads) and the buffer reserve (the room kept for card copies of title
/// buffers). `explicit`: the target was given outright, so the loading
/// reserve is subtracted plainly rather than by [`park_target_less_on`].
#[allow(dead_code)] // phase 2: the parked pools and the park thread consume it
pub(crate) fn park_target_after_reserves(
    budget: u64,
    target: u64,
    loading_room: u64,
    buffer_room: u64,
    explicit: bool,
) -> u64 {
    let loading_target = if explicit {
        park_target_less_kept(target, loading_room)
    } else {
        park_target_less_on(budget, target, loading_room)
    };
    loading_target.min(park_target_less_kept(target, buffer_room))
}

/// Whether the room taken off has come: the card's other use grew by `less`
/// since `base` was first weighed.
#[allow(dead_code)] // phase 2: the park thread consumes it
pub(crate) fn park_less_settled(base: u64, other: u64, less: u64) -> bool {
    less != 0 && base != u64::MAX && other >= base.saturating_add(less)
}

/// The card's use a look parks down to, for a card of `budget` bytes (`0`:
/// not known yet): with the moves, the park's target `park_target` and the
/// guard's where that is lower; with the guard alone, its target. `None`:
/// neither, or the guard alone with no budget yet.
#[allow(dead_code)] // phase 2: the park thread consumes it
pub(crate) fn look_target(moves: bool, guard: bool, budget: u64, park_target: u64) -> Option<u64> {
    let guard = (guard && budget != 0).then(|| card_guard_target(budget));
    match (moves, guard) {
        (true, Some(g)) => Some(park_target.min(g)),
        (true, None) => Some(park_target),
        (false, g) => g,
    }
}

/// What a look does with the card at `used`: bytes to park (over the
/// `target`, less `pending` parked lately and not off the card yet) and
/// bytes it may promote (under the target less [`BAND`], nothing while
/// parked bytes are pending), each at most [`MOVE_MOST`].
#[allow(dead_code)] // phase 2: the park thread consumes it
pub(crate) fn plan(used: u64, target: u64, pending: u64) -> (u64, u64) {
    let park = used.saturating_sub(target).saturating_sub(pending).min(MOVE_MOST);
    let promote = if pending > 0 { 0 } else { target.saturating_sub(BAND).saturating_sub(used).min(MOVE_MOST) };
    (park, promote)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::Ordering::Relaxed;

    const MB: u64 = 1 << 20;
    const GIB: u64 = 1 << 30;

    #[test]
    fn the_guard_target_is_a_margin_under_the_budget() {
        // A twentieth of the budget.
        assert_eq!(card_guard_target(10_408 * MB), 10_408 * MB - 10_408 * MB / 20);
        assert_eq!(card_guard_target(14_600 * MB), 14_600 * MB - 730 * MB);
        // 256 MB at least on small budgets, never under 1 GiB.
        assert_eq!(card_guard_target(4_000 * MB), 3_744 * MB);
        assert_eq!(card_guard_target(1_100 * MB), 1_024 * MB);
        assert_eq!(card_guard_target(0), 1_024 * MB);
        // Saturating, and never falling as the budget rises.
        assert_eq!(card_guard_target(u64::MAX), u64::MAX - u64::MAX / 20);
        let mut last = 0;
        for mb in [0, 512, 1_024, 1_100, 4_000, 8_229, 10_408, 14_600, 16_384, 32_768] {
            let target = card_guard_target(mb * MB);
            assert!(target >= last, "{mb} MB: {target} < {last}");
            last = target;
        }
    }

    #[test]
    fn the_guard_headroom_is_zero_until_a_budget_is_known() {
        // An unknown budget gives no room at all, even under the 1 GiB floor:
        // without the early return the floor itself would become headroom
        // whenever the use is below it.
        assert_eq!(card_guard_headroom(0, 0), 0);
        assert_eq!(card_guard_headroom(0, 512 * MB), 0);
        assert_eq!(card_guard_headroom(0, 5_000 * MB), 0);
        let target = card_guard_target(8_229 * MB);
        assert_eq!(card_guard_headroom(8_229 * MB, 0), target);
        assert_eq!(card_guard_headroom(8_229 * MB, target), 0);
        assert_eq!(card_guard_headroom(8_229 * MB, target + 1), 0);
        assert_eq!(card_guard_headroom(8_229 * MB, u64::MAX), 0);
        assert_eq!(card_guard_headroom(u64::MAX, 0), card_guard_target(u64::MAX));
        // Falling use, never falling room.
        let mut last = u64::MAX;
        for used in [0, 1_000, 4_000, 7_000, 8_229, 9_000] {
            let room = card_guard_headroom(8_229 * MB, used * MB);
            assert!(room <= last, "{used} MB: {room} rose past {last}");
            last = room;
        }
    }

    #[test]
    fn a_headroom_without_room_or_without_a_card_is_none_or_unbounded() {
        let target = 9_000 * MB;
        let at = |used: u64| Some([10_000 * MB, used, 0, 0]);
        assert_eq!(card_headroom(false, at(1_000 * MB), target), 0);
        assert_eq!(card_headroom(true, None, target), u64::MAX);
        assert_eq!(card_headroom(true, at(1_000 * MB), target), 8_000 * MB);
        assert_eq!(card_headroom(true, at(target), target), 0);
        assert_eq!(card_headroom(true, at(target + 1), target), 0);
    }

    #[test]
    fn a_block_is_taken_from_the_headroom_until_it_no_longer_fits() {
        assert_eq!(take_headroom(u64::MAX), Some(u64::MAX));
        assert_eq!(take_headroom(3 * BLOCK / 2), Some(BLOCK / 2));
        assert_eq!(take_headroom(BLOCK), Some(0));
        assert_eq!(take_headroom(BLOCK - 1), None);
        assert_eq!(take_headroom(0), None);
        // Two blocks and a half take two blocks, then stop.
        let mut left = 5 * BLOCK / 2;
        let mut taken = 0;
        while let Some(next) = take_headroom(left) {
            left = next;
            taken += 1;
        }
        assert_eq!((taken, left), (2, BLOCK / 2));
    }

    #[test]
    fn growth_stops_a_block_short_of_the_target() {
        let target = 9_000 * MB;
        let at = |used: u64| Some([10_000 * MB, used, 0, 0]);
        assert!(card_may_grow(true, at(target - BLOCK), target));
        assert!(!card_may_grow(true, at(target - BLOCK + 1), target));
        assert!(card_may_grow(true, None, target));
        assert!(!card_may_grow(false, at(0), target));
        assert!(!card_may_grow(false, None, target));
    }

    #[test]
    fn the_card_is_over_only_past_the_target() {
        let target = 9_000 * MB;
        let at = |used: u64| Some([10_000 * MB, used, 0, 0]);
        assert!(!card_over(None, target));
        assert!(!card_over(at(target), target));
        assert!(card_over(at(target + 1), target));
        assert!(card_over(at(u64::MAX), target));
    }

    #[test]
    fn the_guard_shuts_the_holes_only_past_the_budget() {
        let card = |budget: u64, used: u64| Some([budget, used, 0, 0]);
        assert!(guard_over(true, card(10 * GIB, 10 * GIB + 1)));
        assert!(!guard_over(true, card(10 * GIB, 10 * GIB)));
        assert!(!guard_over(false, card(10 * GIB, 10 * GIB + 1)));
        assert!(!guard_over(true, card(0, GIB)));
        assert!(!guard_over(true, None));
    }

    #[test]
    fn the_park_target_is_a_share_with_a_floor_and_9600_until_known() {
        assert_eq!(park_target_of(10_408 * MB, None, None), 10_408 * MB / 100 * 90);
        assert_eq!(park_target_of(10_000 * MB, None, None), 9_000 * MB);
        assert_eq!(park_target_of(0, None, None), 9_600 * MB);
        assert_eq!(park_target_of(0, Some(8_192), None), 7_372 * MB);
        assert_eq!(park_target_of(10_000 * MB, Some(8_192), None), 7_372 * MB);
        assert_eq!(park_target_of(10_000 * MB, Some(8_192), Some(512)), 1_024 * MB);
        assert_eq!(park_target_of(10_000 * MB, None, Some(2_048)), 2_048 * MB);
        // The share is clamped to 50..=90.
        assert_eq!(park_target_with(10_000 * MB, None, None, 49), park_target_with(10_000 * MB, None, None, 50));
        assert_eq!(park_target_with(10_000 * MB, None, None, 91), park_target_with(10_000 * MB, None, None, 90));
        assert_eq!(park_target_with(10_000 * MB, None, None, 50), 5_000 * MB);
        assert_eq!(park_target_with(10_000 * MB, None, None, 90), 9_000 * MB);
        // A share of the limit is taken in whole megabytes, then in bytes.
        assert_eq!(park_target_with(10_000 * MB, Some(8_192), None, 50), 4_096 * MB);
    }

    #[test]
    fn the_park_keeps_a_gib_whatever_is_taken_off() {
        assert_eq!(park_target_less_kept(9_000 * MB, 1_000 * MB), 8_000 * MB);
        assert_eq!(park_target_less_kept(9_000 * MB, 8_500 * MB), 1_024 * MB);
        assert_eq!(park_target_less_kept(1_024 * MB, u64::MAX), 1_024 * MB);
    }

    #[test]
    fn a_big_card_gives_the_loading_reserve_back() {
        let t24 = park_target_of(24 * GIB, None, None);
        // From 13 GiB up, at least the budget less the reserve and frame
        // generation's room, never more than the share.
        assert_eq!(park_target_less_on(24 * GIB, t24, 512 * MB), 24 * GIB - 2_560 * MB);
        // A 16 GB card's share already leaves frame generation its room, so
        // the big-card rule changes nothing there.
        let t16 = park_target_of(16 * GIB, None, None);
        assert_eq!(park_target_less_on(16 * GIB, t16, 512 * MB), park_target_less_kept(t16, 512 * MB));
        // Under 13 GiB, and with nothing taken off, the plain subtraction.
        let t12 = park_target_of(12 * GIB, None, None);
        assert_eq!(park_target_less_on(12 * GIB, t12, 512 * MB), park_target_less_kept(t12, 512 * MB));
        assert_eq!(park_target_less_on(24 * GIB, t24, 0), t24);
    }

    #[test]
    fn the_loading_reserve_settles_when_the_other_use_grows() {
        assert!(!park_less_settled(u64::MAX, 10 * GIB, 512 * MB));
        assert!(!park_less_settled(0, 10 * GIB, 0));
        assert!(park_less_settled(10 * GIB, 10 * GIB + 512 * MB, 512 * MB));
        assert!(!park_less_settled(10 * GIB, 10 * GIB + 512 * MB - 1, 512 * MB));
        assert!(!park_less_settled(10 * GIB, 10 * GIB, 512 * MB));
        assert!(park_less_settled(u64::MAX - 1, u64::MAX, 1));
    }

    #[test]
    fn the_look_targets_the_lower_of_the_park_and_the_guard() {
        let budget = 10_408 * MB;
        let park = 9_367 * MB;
        let guard = card_guard_target(budget);
        assert_eq!(look_target(false, true, budget, park), Some(guard));
        assert_eq!(look_target(true, true, budget, 10_300 * MB), Some(guard));
        assert_eq!(look_target(true, true, budget, park), Some(park));
        assert_eq!(look_target(true, false, budget, park), Some(park));
        assert_eq!(look_target(false, false, budget, park), None);
        assert_eq!(look_target(false, true, 0, park), None);
        assert_eq!(look_target(true, true, 0, park), Some(park));
    }

    #[test]
    fn a_look_parks_the_excess_and_promotes_under_the_band() {
        let target = 9_600 * MB;
        assert_eq!(plan(9_700 * MB, target, 0), (100 * MB, 0));
        assert_eq!(plan(12_000 * MB, target, 0), (MOVE_MOST, 0));
        assert_eq!(plan(target, target, 0), (0, 0));
        assert_eq!(plan(target - BAND, target, 0), (0, 0));
        assert_eq!(plan(target - BAND - 10 * MB, target, 0), (0, 10 * MB));
        assert_eq!(plan(1_000 * MB, target, 0), (0, MOVE_MOST));
        // Parked bytes not yet off the card are not parked again.
        assert_eq!(plan(9_800 * MB, target, 200 * MB), (0, 0));
        assert_eq!(plan(9_800 * MB, target, 150 * MB), (50 * MB, 0));
        assert_eq!(plan(1_000 * MB, target, MB), (0, 0));
    }

    /// A fixed-seed sweep (64-bit LCG, the same inputs every run) over
    /// budgets to 64 GiB, uses past them, every percent and every reserve:
    /// the invariants the callers rely on, checked against the pieces
    /// independently of the functions' own arithmetic.
    #[test]
    fn a_fixed_seed_sweep_holds_the_guard_and_park_invariants() {
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = || {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            state >> 11
        };
        for _ in 0..2_000 {
            let budget = next() % (64 << 30);
            let used = next() % budget.saturating_add(GIB).max(1);
            let target = card_guard_target(budget);
            if budget >= GUARD_FLOOR {
                assert!(target <= budget, "target {target} over budget {budget}");
                assert!(target >= GUARD_FLOOR);
            }
            // The room left is the target less the use, and a pass that may
            // grow a block has at least a block of it.
            let headroom = card_guard_headroom(budget, used);
            if budget != 0 {
                assert!(used.saturating_add(headroom) >= target);
                let room = next() & 1 == 0;
                let grow = card_may_grow(room, Some([budget, used, 0, 0]), target);
                assert_eq!(grow, room && take_headroom(headroom).is_some());
            }
            // The park's share: a floor, the budget's share at most, and the
            // clamp idempotent.
            let percent = next() % 101;
            let park = park_target_with(budget, None, None, percent);
            assert!(park >= GUARD_FLOOR);
            let share = if budget == 0 { 9600 * MB } else { budget / 100 * 90 };
            assert!(park <= share.max(GUARD_FLOOR), "park {park} over {share}");
            assert_eq!(park, park_target_with(budget, None, None, percent.clamp(50, 90)));
            // Keeping room off it never raises the target, and the floor holds.
            let kept = next() % park.saturating_add(GUARD_FLOOR);
            let less = park_target_less_kept(park, kept);
            assert!((GUARD_FLOOR..=park).contains(&less));
            assert!(park_target_less_kept(park, kept.saturating_add(next() % GIB)) <= less);
            // The look: the guard alone with no budget has no target; with
            // the moves it takes the lower of the two.
            let moves = next() & 1 == 1;
            let guard = next() & 1 == 1;
            let look = look_target(moves, guard, budget, park);
            if guard && budget != 0 {
                let wanted = if moves { park.min(target) } else { target };
                assert_eq!(look, Some(wanted));
            } else {
                assert_eq!(look, moves.then_some(park));
            }
            // A look moves at most its most, never promotes while parked
            // bytes are pending, and promotes only under the band.
            let pending = next() % (MOVE_MOST + 1);
            let (to_park, promote) = plan(used, target, pending);
            assert!(to_park <= MOVE_MOST && promote <= MOVE_MOST);
            if pending > 0 {
                assert_eq!(promote, 0);
            }
            if used <= target {
                assert_eq!(to_park, 0);
            }
            if promote > 0 {
                assert!(used.saturating_add(promote) <= target.saturating_sub(BAND));
            }
        }
    }

    #[test]
    fn the_reserves_share_the_original_target() {
        let budget = 16 * GIB;
        let target = park_target_of(budget, None, None);
        let (loading, buffer) = (512 * MB, 941 * MB);
        assert_eq!(
            park_target_after_reserves(budget, target, loading, buffer, false),
            park_target_less_on(budget, target, loading).min(park_target_less_kept(target, buffer))
        );
        assert_eq!(
            park_target_after_reserves(budget, target, loading, buffer, true),
            park_target_less_kept(target, loading).min(park_target_less_kept(target, buffer))
        );
        // Once the loading reserve settles, the buffer limit still holds.
        assert_eq!(
            park_target_after_reserves(budget, target, 0, buffer, false),
            park_target_less_kept(target, buffer)
        );
        // On a card the big-card rule helps, an explicit target subtracts
        // the loading reserve plainly instead of giving it back.
        let t24 = park_target_of(24 * GIB, None, None);
        assert_eq!(
            park_target_after_reserves(24 * GIB, t24, 512 * MB, 0, false),
            24 * GIB - 2_560 * MB
        );
        assert_eq!(
            park_target_after_reserves(24 * GIB, t24, 512 * MB, 0, true),
            park_target_less_kept(t24, 512 * MB)
        );
    }

    #[test]
    fn the_wiring_is_the_open_expression_when_the_switch_is_off() {
        for mb in [0u64, 1_100, 8_229, 10_408, 14_600] {
            let budget = mb * MB;
            for hundredths in [0u32, 50, 80, 97, 100] {
                assert_eq!(
                    copy_ceiling_with(false, budget, hundredths),
                    budget / 100 * u64::from(hundredths),
                    "{mb} MB at {hundredths} hundredths"
                );
            }
            for line in [0, budget / 2, budget, budget.saturating_add(1), u64::MAX] {
                assert_eq!(cap_line(false, line, budget), line, "{mb} MB");
            }
        }
    }

    #[test]
    fn the_wiring_caps_the_line_and_the_ceiling_at_the_target_when_on() {
        let budget = 8_229 * MB;
        let target = card_guard_target(budget);
        // 97 % of the budget is above the target, 80 % below it.
        assert_eq!(copy_ceiling_with(true, budget, 97), target);
        assert_eq!(copy_ceiling_with(true, budget, 80), budget / 100 * 80);
        // A line over the target is capped; under it, left alone; equal, the
        // target itself.
        assert_eq!(
            cap_line(true, target.saturating_sub(1), budget),
            target.saturating_sub(1)
        );
        assert_eq!(cap_line(true, target, budget), target);
        assert_eq!(cap_line(true, target + 1, budget), target);
        // The 1,024 MiB floor: an unknown budget's target is the floor, and a
        // zero open ceiling stays zero.
        assert_eq!(cap_line(true, 2 * GIB, 0), GUARD_FLOOR);
        assert_eq!(copy_ceiling_with(true, 0, 97), 0);
        // A hundred per cent of u64::MAX is over the target by its twentieth.
        assert_eq!(
            copy_ceiling_with(true, u64::MAX, 100),
            card_guard_target(u64::MAX)
        );
    }

    /// One test at a time on the switch, line and texture-budget seams,
    /// restored on drop so a failing assertion cannot leave the process
    /// forced.
    static SEAMS: Mutex<()> = Mutex::new(());

    #[derive(Default)]
    struct Seams {
        filled: u64,
    }

    impl Seams {
        fn switch(on: bool) {
            TEST_GUARD.with(|guard| guard.set(i8::from(on)));
        }

        /// Raise `room`'s filled count over `texture_floor_bytes`, put back on
        /// drop: at 0 `room` answers true before it weighs the line.
        fn over_the_floor(&mut self, bytes: u64) {
            crate::resource::KINDS[1].fetch_add(bytes, Relaxed);
            self.filled = bytes;
        }
    }

    impl Drop for Seams {
        fn drop(&mut self) {
            TEST_GUARD.with(|guard| guard.set(-1));
            crate::resource::TEST_ROOM_LINE.with(|line| line.set(0));
            crate::resource::TEST_TEXTURE_BUDGET_OFF.with(|off| off.set(false));
            if self.filled != 0 {
                crate::resource::KINDS[1].fetch_sub(self.filled, Relaxed);
            }
        }
    }

    /// Hold the seam lock and force the room line (`0`: the switches) and the
    /// texture budget limit off, whatever `LVINUX_TEXTURE_BUDGET_MB` the
    /// runner has.
    fn seams(line: u64) -> (std::sync::MutexGuard<'static, ()>, Seams) {
        let held = SEAMS.lock().unwrap_or_else(|e| e.into_inner());
        crate::resource::TEST_ROOM_LINE.with(|forced| forced.set(line));
        crate::resource::TEST_TEXTURE_BUDGET_OFF.with(|off| off.set(true));
        (held, Seams::default())
    }

    /// `room()`'s own call site, not the pure `cap_line` under it: the forced
    /// line (8,500 MiB) less the face headroom (at most 512 MiB) stays above
    /// the use with the guard off, and the target caps it with the guard on.
    /// A dropped cap (`line` left raw) or a `false` passed instead of
    /// `card_guard_on()` leaves both answers true.
    #[test]
    fn the_rooms_call_site_is_capped_at_the_guard_target_when_on() {
        let (_seams, mut seams) = seams(8_500 * MB);
        let budget = 8_229 * MB;
        seams.over_the_floor(2 * GIB + MB);
        let kept = crate::shadow::card_room_kept()
            + crate::resource::targets_room_kept(Some([budget, 0, 0, 0]));
        let used = (card_guard_target(budget) + MB).saturating_sub(kept);
        let memory = Some([budget, used, 0, 0]);
        assert_eq!(crate::pool::texture_room(), 0, "no texture blocks here");
        // The weighed use is `used` plus what is kept: a byte over the target
        // whenever the kept bytes fit under it.
        Seams::switch(false);
        assert!(crate::resource::room(memory), "off: under the forced line");
        Seams::switch(true);
        assert!(!crate::resource::room(memory), "on: over the guard target");
    }

    /// `room_terms()`'s call site: the effective term is the capped line the
    /// decision uses, and the raw line beside it is unchanged, so the log and
    /// `room()` agree. Dropping the cap or passing `false` leaves the
    /// effective term equal to the raw line less the face headroom.
    #[test]
    fn the_room_terms_call_site_reports_the_capped_line_when_on() {
        let (_seams, _seams_guard) = seams(8_500 * MB);
        let budget = 8_229 * MB;
        let memory = Some([budget, 7_050 * MB, 0, 0]);
        Seams::switch(false);
        let off = crate::resource::room_terms(memory).expect("no LVINUX_TEXTURE_BUDGET_MB");
        assert_eq!(off[5], (8_500 * MB) >> 20, "the forced raw line");
        Seams::switch(true);
        let on = crate::resource::room_terms(memory).expect("no LVINUX_TEXTURE_BUDGET_MB");
        assert_eq!(on[5], off[5], "the raw line is unchanged");
        assert_eq!(on[6], card_guard_target(budget) >> 20, "the effective line");
        assert!(on[6] < off[6], "the guard lowered the effective line");
    }

    /// `card_copy_fits()`'s call site: a window's card side or a ray-tracing
    /// arena is admitted under the guard's target when on, and under the
    /// forced line when off. Dropping the cap or passing `false` admits both.
    #[test]
    fn the_card_copy_call_site_is_capped_at_the_guard_target_when_on() {
        let (_seams, _seams_guard) = seams(1_800 * MB);
        let budget = 2_000 * MB;
        let used = 1_750 * MB;
        // The target is 1,744 MiB: used + 1 MiB is 7 MiB over it, and 49 MiB
        // under the forced line.
        Seams::switch(false);
        assert!(crate::resource::card_copy_fits(budget, used, MB), "off: under the line");
        Seams::switch(true);
        assert!(!crate::resource::card_copy_fits(budget, used, MB), "on: over the target");
    }
}
