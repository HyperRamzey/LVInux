//! What a streamed host texture copy takes of the card: the player's texture
//! detail (`LVINUX_TEXTURE_DETAIL`), a mip dimension ceiling
//! (`LVINUX_MAX_TEX_DIM`) and a card-memory governor (`LVINUX_CARD_GOVERNOR`).
//!
//! **Texture detail.** A title's views start at a level its streamer chose,
//! and the host copy holds every level from that one on ([`crate::resource`]
//! `held_only`). The F1 menu's TEXTURE DETAIL item, or `LVINUX_TEXTURE_DETAIL`
//! for the next start, makes the copies begin one or two levels further down:
//! the views that asked for a copy do not read the levels above its first, and
//! the card memory they take goes with them. The title still asks for its own
//! levels and reads its own memory; only what the layer copies is cut. The
//! accounting follows the smaller copy through `levels_from(base)`:
//! `HostTexture.bytes`, `KINDS`, `HELD` and `room()` weigh what was made, and
//! `HELD` counts these copies (base above 0) with the held ones.
//!
//! A texture that cannot begin above its level 0 keeps every level: one the
//! host renders to or writes, not 2D, of more than one slice, of one level,
//! multisampled, of more than one plane, or in an XOR mode — the same gates
//! [`crate::resource`] `base_level` applies. Textures made level by level
//! (`crate::tiles`, `LVINUX_LEVELS_ON_DEMAND`) are given their levels by the
//! host one at a time and are not cut here; one line says so (run 3 had them
//! off, so the drop applied to every filled copy).
//!
//! **The dimension ceiling.** `LVINUX_MAX_TEX_DIM=<px>` (off when unset, `0`,
//! `off`, `none`, `unlimited` or `uncapped`; values below 64 are raised to
//! 64) raises a streamed copy's first level until both sides of that level
//! fit under the cap: a 4096x4096 chain with a cap of 2048 begins at level 1,
//! one of 1024 at level 2 (checked with a `python3 -c` one-liner before the
//! level loop was written). The same gates as the texture detail apply: never
//! a render target, a volume, a multisampled texture, a slice array or a
//! one-level chain, and never a texture made level by level. The cap is a
//! hard ceiling: the governor's stage cap can only tighten it (the smaller of
//! the two non-zero caps holds). It is said once when read, and the first copy
//! the ceiling actually cuts is said once with the MB of title memory that
//! copy did not read (one sample, not a running total).
//!
//! **The governor.** Ported from MiniXS (`larp`),
//! `crates/larp-gpu/src/cardmem.rs` (the stage table and the hysteresis) and
//! `crates/larp-gpu/src/mips.rs` (the streamed mip ceiling), commit
//! `8a58d63b2cd66435ad793b5ccfa008dedda8e1a0`, 2026-12-09; GPL-3.0-or-later,
//! GPL-compatible with this tree. It has four stages, each mapping to a
//! dimension cap and a texture-detail drop: 0 `(0, 0)`, 1 `(2048, 0)`,
//! 2 `(1024, 0)`, 3 `(1024, 1)`, 4 `(512, 2)` ([`stage_policy`]).
//!
//! The figures are the host's DXGI query, which `crate::host` already makes
//! ([`crate::host::Host::video_memory`]): the card's budget (after our own
//! `LVINUX_VRAM_HEADROOM_MB`/`LVINUX_VRAM_BUDGET_MB`) and the process's use of
//! that segment. The target is the budget less a sixteenth of it, at least
//! 256 MiB. A stage steps up after the use stayed over the budget for 2 s
//! (no more than once per 4 s) or stayed over the target for 5 s (no more
//! than once per 6 s); it steps down only after the use plus a sixth of the
//! budget (clamped to 512 MiB..1 GiB) stayed under the budget for 15 s (no
//! more than once per 10 s). The look is taken at the first copy decision of
//! a frame, or again after 50 ms where no frame begins (a load), so the
//! system is asked no more than that. Off by default:
//! `LVINUX_CARD_GOVERNOR=1` enables it, and a run with it off asks the
//! system nothing.
//!
//! **Precedence.** An explicit `LVINUX_TEXTURE_DETAIL` (0 to 2, or a value the
//! F1 menu set) wins over the governor's auto texture-detail drop; unset,
//! empty or `auto` lets the governor choose that drop, and the menu's
//! `AUTO (BY CARD)` entry gives it back ([`ask_texture_detail_auto`]). The
//! governor's auto dimension cap is a separate lever and applies whenever the
//! governor is on; `LVINUX_MAX_TEX_DIM`, when set, and the stage cap compose
//! by keeping the smaller non-zero one.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

use crate::resource::ResourceDesc;

/// The levels below the title's choice host copies begin: 0 to
/// [`MOST_TEXTURE_DROP`], read at every copy the layer makes.
static TEXTURE_DROP: AtomicU32 = AtomicU32::new(0);

/// Whether [`TEXTURE_DROP`] is the player's explicit choice (from
/// `LVINUX_TEXTURE_DETAIL` or the menu) rather than the governor's.
static TEXTURE_DETAIL_EXPLICIT: AtomicBool = AtomicBool::new(false);

/// The most levels [`ask_texture_drop`] takes: two, so that a chain of four
/// levels keeps two.
const MOST_TEXTURE_DROP: u32 = 2;

/// The least `LVINUX_MAX_TEX_DIM` accepts: below it a cap would cut levels a
/// streamer still shows.
const MIN_MAX_TEX_DIM: u32 = 64;

/// `LVINUX_TEXTURE_DETAIL` is read once, at the first look.
static FIRST_LOOK: Once = Once::new();

/// Bytes of title memory kept out of host copies when they were made since
/// the start, cumulative: a copy later replaced by a finer one (the player
/// turning texture detail down again) does not subtract what the coarser one
/// avoided, so the figure is "avoided at copy time", not a current saving.
/// For [`ask_texture_drop`]'s line alone: `levels_from(base)` already makes
/// `host.bytes`, `KINDS`, `HELD` and `room()` weigh the copy that was made,
/// so accounting reads no second counter.
static NOT_COPIED: AtomicU64 = AtomicU64::new(0);

/// Counts bytes of title memory a host copy did not read for the player's
/// texture detail ([`crate::resource`]'s `hosted_with`).
pub(crate) fn note_not_copied(bytes: u64) {
    NOT_COPIED.fetch_add(bytes, Relaxed);
}

/// Bytes of title memory kept out of the host copies made since the start
/// (cumulative, "avoided at copy time": see [`NOT_COPIED`]).
pub(crate) fn not_copied() -> u64 {
    NOT_COPIED.load(Relaxed)
}

/// The player's texture detail: `levels` fewer, from the next host copy on
/// (one being made keeps its levels). [`MOST_TEXTURE_DROP`] is the most; a
/// change is logged once. The value is explicit from here on: the governor's
/// auto drop no longer applies ([`texture_drop`]).
pub fn ask_texture_drop(levels: u32) {
    let levels = levels.min(MOST_TEXTURE_DROP);
    let was_explicit = TEXTURE_DETAIL_EXPLICIT.swap(true, Relaxed);
    let was = TEXTURE_DROP.swap(levels, Relaxed);
    if was_explicit && was == levels {
        return;
    }
    tracing::info!(
        "texture detail: host copies begin {levels} level(s) below the title's choice ({} MB of title memory kept out of copies made so far)",
        not_copied() >> 20
    );
    #[cfg(windows)]
    note_tiles_not_cut();
}

/// Hands the texture-detail drop back to the governor (the F1 menu's
/// `AUTO (BY CARD)`): `LVINUX_TEXTURE_DETAIL` is read first, so a level the
/// previous run saved is consumed here instead of re-pinning the explicit
/// drop when the first copy asks; then the stored drop stops being the
/// player's explicit choice, so [`texture_drop`] follows
/// [`AUTO_TEXTURE_DROP`] again. The stored value is kept but unused while
/// not explicit. A no-op, and silent, when the value was already the
/// governor's.
#[allow(dead_code)] // the settings lane's menu entry point (`AUTO (BY CARD)`)
pub fn ask_texture_detail_auto() {
    read_user_texture_detail();
    if !TEXTURE_DETAIL_EXPLICIT.swap(false, Relaxed) {
        return;
    }
    tracing::info!("texture detail: the governor's choice applies again");
}

/// The levels below the title's choice host copies begin at. An explicit
/// `LVINUX_TEXTURE_DETAIL` (0 to 2) wins; unset, empty or `auto` lets the
/// governor's stage choice stand ([`AUTO_TEXTURE_DROP`]); with the governor
/// off that is 0.
pub(crate) fn texture_drop() -> u32 {
    read_user_texture_detail();
    let explicit = TEXTURE_DETAIL_EXPLICIT.load(Relaxed);
    let user = TEXTURE_DROP.load(Relaxed);
    if explicit {
        return effective_texture_drop(true, user, 0);
    }
    refresh();
    effective_texture_drop(false, user, AUTO_TEXTURE_DROP.load(Relaxed))
}

/// The drop a copy takes: the player's explicit value, or the governor's
/// auto value when no explicit one was given; never more than
/// [`MOST_TEXTURE_DROP`].
fn effective_texture_drop(explicit: bool, user: u32, auto: u32) -> u32 {
    (if explicit { user } else { auto }).min(MOST_TEXTURE_DROP)
}

/// Parses `LVINUX_TEXTURE_DETAIL` once: an explicit level (0..=2), or `auto`,
/// empty or unset (the governor may choose). An unparsable value is said and
/// treated as `auto`.
fn read_user_texture_detail() {
    FIRST_LOOK.call_once(|| {
        // The F1 menu (or a test) may have set the drop before the first
        // copy asks: an explicit value is not replaced by the environment's.
        if TEXTURE_DETAIL_EXPLICIT.load(Relaxed) {
            return;
        }
        let raw = std::env::var("LVINUX_TEXTURE_DETAIL");
        let (explicit, levels) = match raw.as_deref() {
            Err(_) => (false, 0),
            Ok(value)
                if value.trim().is_empty() || value.trim().eq_ignore_ascii_case("auto") =>
            {
                (false, 0)
            }
            Ok(value) => match value.trim().parse::<u32>() {
                Ok(levels) => (true, levels.min(MOST_TEXTURE_DROP)),
                Err(_) => {
                    tracing::warn!(
                        "texture detail: LVINUX_TEXTURE_DETAIL={value:?} is neither 0 to 2 nor auto; the governor's choice is used"
                    );
                    (false, 0)
                }
            },
        };
        TEXTURE_DETAIL_EXPLICIT.store(explicit, Relaxed);
        TEXTURE_DROP.store(levels, Relaxed);
        if explicit && levels > 0 {
            tracing::info!(
                "texture detail: host copies begin {levels} level(s) below the title's choice (LVINUX_TEXTURE_DETAIL)"
            );
        }
    });
}

/// The level a host copy begins at for a view that starts at `first`, with
/// the player's texture detail: `drop` levels below it, but never past the
/// last level a texture has. `first` itself (and `u32::MAX`, a texture no
/// view said) for one [`droppable`] says the layer cannot cut.
pub(crate) fn dropped_first(desc: &ResourceDesc, first: u32) -> u32 {
    let drop = texture_drop();
    if drop == 0 || first == u32::MAX {
        return first;
    }
    let Some((levels, _)) = droppable(desc) else {
        return first;
    };
    first.saturating_add(drop).min(u32::from(levels) - 1)
}

/// The level a streamed host copy begins at: the player's texture detail
/// first ([`dropped_first`]), then the mip dimension ceiling
/// ([`capped_first`]). The two compose; a copy the governor coarsened is not
/// made finer again by a later view (`crate::resource` `want_level`).
pub(crate) fn streamed_first(desc: &ResourceDesc, first: u32) -> u32 {
    capped_first(desc, dropped_first(desc, first))
}

/// The level a streamed copy begins at under the dimension ceiling: raises
/// `first` until both sides of that level fit `max_dim` and the host can
/// begin a copy there (both sides whole blocks, the level not in the shared
/// tail), but never past the texture's last level. `first` itself when no
/// cap is on, for one the layer cannot cut, or for `u32::MAX`.
pub(crate) fn capped_first(desc: &ResourceDesc, first: u32) -> u32 {
    let max_dim = max_tex_dim();
    let (level, satisfied) = capped_scan(desc, first, max_dim);
    if !satisfied {
        note_under_cut(max_dim, first, level);
    }
    level
}

/// [`capped_first`]'s arithmetic. `satisfied` is false when the chain has no
/// level under `max_dim` the host can begin a copy at (both sides whole
/// blocks of the layout, not a tail level `base_level` would read as an
/// earlier one). Then `level` is `first`, clamped to the chain, and the cap
/// cannot be applied without a level the copy cannot begin at: the caller
/// says so once instead of silently keeping the full copy.
fn capped_scan(desc: &ResourceDesc, first: u32, max_dim: u32) -> (u32, bool) {
    if max_dim == 0 || first == u32::MAX {
        return (first, true);
    }
    let Some((levels, block)) = droppable(desc) else {
        return (first, true);
    };
    let Some(t) = crate::resource::texture_layout(desc).filter(|t| t.planes.len() == 1) else {
        return (first, true);
    };
    let layout = &t.planes[0].layout;
    let last = u32::from(levels) - 1;
    let start = first.min(last);
    let mut level = start;
    loop {
        if level_fits(desc, layout, level, max_dim, block) {
            return (level, true);
        }
        if level == last {
            return (start, false);
        }
        level += 1;
    }
}

/// Whether a copy can begin at `level` under `max_dim`: both sides fit and
/// are whole blocks, and `base_level` reads the level as itself (a tail
/// level reads as an earlier one and the walk down would undo the cap).
fn level_fits(
    desc: &ResourceDesc,
    layout: &lvinux_formats::texture::Layout,
    level: u32,
    max_dim: u32,
    block: u64,
) -> bool {
    let width = desc.width.checked_shr(level).unwrap_or(0).max(1);
    let height = u64::from(desc.height).checked_shr(level).unwrap_or(0).max(1);
    width <= u64::from(max_dim)
        && height <= u64::from(max_dim)
        && width.is_multiple_of(block)
        && height.is_multiple_of(block)
        && crate::resource::read_from(layout, level) == level
}

/// [`capped_first`] with the cap given (the tests drive the level arithmetic
/// without the environment or the governor).
#[cfg(test)]
fn capped_first_with(desc: &ResourceDesc, first: u32, max_dim: u32) -> u32 {
    capped_scan(desc, first, max_dim).0
}

/// Counts a streamed copy whose chain has no block-aligned level under the
/// ceiling (the cap cannot be applied to it): the first is said in the log,
/// later ones at debug.
fn note_under_cut(max_dim: u32, first: u32, kept: u32) {
    static UNDER_CUT: AtomicU64 = AtomicU64::new(0);
    static SAID: AtomicBool = AtomicBool::new(false);
    let count = UNDER_CUT.fetch_add(1, Relaxed) + 1;
    if !SAID.swap(true, Relaxed) {
        tracing::info!(
            max_dim,
            first_level = first,
            kept_level = kept,
            "mip cap: no block-aligned streamed level in this chain fits the ceiling, so this copy keeps its first level (LVINUX_MAX_TEX_DIM or the card governor; later copies counted at debug)"
        );
    } else {
        tracing::debug!(
            max_dim,
            count,
            "mip cap: no block-aligned level fits the ceiling"
        );
    }
}

/// The active streamed mip dimension ceiling: the smaller non-zero cap of
/// `LVINUX_MAX_TEX_DIM` and the governor's stage cap ([`AUTO_MAX_TEX_DIM`]).
pub(crate) fn max_tex_dim() -> u32 {
    refresh();
    combine_max_tex_dim(env_max_tex_dim(), AUTO_MAX_TEX_DIM.load(Relaxed))
}

/// The tighter non-zero cap of `env_cap` and `auto_cap`; 0 when neither is
/// set.
fn combine_max_tex_dim(env_cap: u32, auto_cap: u32) -> u32 {
    match (env_cap, auto_cap) {
        (0, 0) => 0,
        (0, auto_cap) => auto_cap,
        (env_cap, 0) => env_cap,
        (env_cap, auto_cap) => env_cap.min(auto_cap),
    }
}

/// Parses `LVINUX_MAX_TEX_DIM`: off for unset, empty, `0`, `off`, `none`,
/// `unlimited` or `uncapped`, else the value raised to
/// [`MIN_MAX_TEX_DIM`]. Said once when a cap is asked for.
fn env_max_tex_dim() -> u32 {
    static MAX: OnceLock<u32> = OnceLock::new();
    *MAX.get_or_init(|| {
        let cap = std::env::var("LVINUX_MAX_TEX_DIM")
            .ok()
            .map_or(0, |raw| parse_max_tex_dim(&raw));
        if cap > 0 {
            tracing::info!(
                "mip cap: streamed host copies begin no higher than {cap} texels (LVINUX_MAX_TEX_DIM; the first copy the ceiling cuts is said with the title memory it did not take)"
            );
        }
        cap
    })
}

fn parse_max_tex_dim(raw: &str) -> u32 {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "0" | "off" | "none" | "unlimited" | "uncapped"
        )
    {
        return 0;
    }
    trimmed
        .parse::<u32>()
        .ok()
        .filter(|&value| value > 0)
        .map_or(0, |value| value.max(MIN_MAX_TEX_DIM))
}

/// The MB a copy the dimension ceiling coarsened did not read: a line once
/// per run, with the first such copy's bytes as the sample.
pub(crate) fn note_capped(bytes: u64) {
    if bytes == 0 {
        return;
    }
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::info!(
            max_tex_dim = max_tex_dim(),
            sample_mb = bytes >> 20,
            "mip cap: the first streamed copy the dimension ceiling cut kept {} MB of title memory out of the host copy (sample)",
            bytes >> 20
        );
    }
}

/// The levels of a texture the layer may begin a copy above level 0 at, and
/// the side of a whole block in its layout: the gates of
/// [`crate::resource`]'s `base_level`, and no others. `None`: every level is
/// the title's.
fn droppable(desc: &ResourceDesc) -> Option<(u16, u64)> {
    const TEXTURE_2D: u32 = 3;
    const TARGET_DEPTH_UNORDERED: u32 = 0x7;
    if desc.dimension != TEXTURE_2D
        || desc.flags & TARGET_DEPTH_UNORDERED != 0
        || desc.depth_or_array_size != 1
        || desc.mip_levels <= 1
        || desc.sample_count > 1
    {
        return None;
    }
    let t = crate::resource::texture_layout(desc)?;
    if t.planes.len() != 1 || t.planes[0].layout.desc.swizzle.xor() {
        return None;
    }
    Some((desc.mip_levels, u64::from(t.planes[0].layout.desc.block.max(1))))
}

/// Textures made level by level (`crate::tiles`) are given their levels by
/// the host one at a time: the drop cannot cut them. Said once, when the
/// player asks for one while they are on.
#[cfg(windows)]
pub(crate) fn note_tiles_not_cut() {
    static SAID: AtomicBool = AtomicBool::new(false);
    if texture_drop() > 0 && crate::tiles::wanted() && !SAID.swap(true, Relaxed) {
        tracing::info!("texture detail: not in effect: the host gives these textures their levels on demand");
    }
}

/// The card's memory as the governor goes by it, in bytes: the system's
/// budget for this process (already through our headroom and cap), and what
/// the process uses of that segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Figures {
    pub(crate) budget: u64,
    pub(crate) used: u64,
}

impl Figures {
    /// What the layer aims to stay under: the budget less a sixteenth of it,
    /// at least [`MARGIN_LEAST`].
    pub(crate) fn target(&self) -> u64 {
        self.budget
            .saturating_sub((self.budget / 16).max(MARGIN_LEAST))
    }

    /// The headroom that must stay below the budget before a stage steps
    /// down: a sixth of the budget, between [`RECOVERY_MARGIN_MIN`] and
    /// [`RECOVERY_MARGIN_MAX`].
    fn recovery_margin(&self) -> u64 {
        (self.budget / 6).clamp(RECOVERY_MARGIN_MIN, RECOVERY_MARGIN_MAX)
    }
}

/// The least margin between the budget and the target.
const MARGIN_LEAST: u64 = 256 << 20;
/// The bounds of [`Figures::recovery_margin`].
const RECOVERY_MARGIN_MIN: u64 = 512 << 20;
const RECOVERY_MARGIN_MAX: u64 = 1 << 30;

/// How long figures are held when no frame begins (a load).
const HELD: Duration = Duration::from_millis(50);

/// The highest stage [`stage_policy`] maps.
const MAX_DYNAMIC_STAGE: u32 = 4;

// The fork's timings, in our units (bytes, `Instant`).
const HARD_OVER_BUDGET_HOLD: Duration = Duration::from_secs(2);
const HARD_OVER_BUDGET_COOLDOWN: Duration = Duration::from_secs(4);
const SOFT_OVER_TARGET_HOLD: Duration = Duration::from_secs(5);
const SOFT_OVER_TARGET_COOLDOWN: Duration = Duration::from_secs(6);
const RECOVERY_HOLD: Duration = Duration::from_secs(15);
const RECOVERY_COOLDOWN: Duration = Duration::from_secs(10);

/// Maps governor `stage` (0..=4) to `(auto_max_tex_dim, auto_texture_drop)`:
/// - `0`: `(0, 0)` (uncapped, the title's detail)
/// - `1`: `(2048, 0)`
/// - `2`: `(1024, 0)`
/// - `3`: `(1024, 1)`
/// - `4`: `(512, 2)`
pub(crate) const fn stage_policy(stage: u32) -> (u32, u32) {
    match stage {
        0 => (0, 0),
        1 => (2048, 0),
        2 => (1024, 0),
        3 => (1024, 1),
        _ => (512, 2),
    }
}

/// A stage move: from, to, and why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StageChange {
    from: u32,
    to: u32,
    reason: &'static str,
}

/// The four-stage graduated hysteresis machine of the fork: no I/O and no
/// atomics, so the tests drive it with synthetic `Instant`s.
#[derive(Debug, Clone, Copy)]
struct DynamicGovernor {
    stage: u32,
    over_budget_since: Option<Instant>,
    over_target_since: Option<Instant>,
    under_recovery_since: Option<Instant>,
    last_change: Option<Instant>,
}

impl DynamicGovernor {
    const fn new() -> Self {
        Self {
            stage: 0,
            over_budget_since: None,
            over_target_since: None,
            under_recovery_since: None,
            last_change: None,
        }
    }

    fn reset_sustained(&mut self) {
        self.over_budget_since = None;
        self.over_target_since = None;
        self.under_recovery_since = None;
    }

    fn cooldown_elapsed(&self, now: Instant, cooldown: Duration) -> bool {
        self.last_change
            .is_none_or(|last| now.saturating_duration_since(last) >= cooldown)
    }

    /// The next stage for these figures at `now`, with the actions it asks
    /// for; `None` keeps the stage. A budget of 0 (no device yet, or no
    /// figures) clears the sustained timers: nothing is decided without a
    /// budget.
    fn step(&mut self, figures: Option<Figures>, now: Instant) -> Option<StageChange> {
        let Some(figures) = figures.filter(|figures| figures.budget > 0) else {
            self.reset_sustained();
            return None;
        };

        let target = figures.target();
        if figures.used > figures.budget {
            self.under_recovery_since = None;
            self.over_target_since.get_or_insert(now);
            let since = *self.over_budget_since.get_or_insert(now);
            if self.stage < MAX_DYNAMIC_STAGE
                && now.saturating_duration_since(since) >= HARD_OVER_BUDGET_HOLD
                && self.cooldown_elapsed(now, HARD_OVER_BUDGET_COOLDOWN)
            {
                return Some(self.change_to(self.stage + 1, "over DXGI budget", now));
            }
            return None;
        }

        if figures.used > target {
            self.over_budget_since = None;
            self.under_recovery_since = None;
            let since = *self.over_target_since.get_or_insert(now);
            if self.stage < MAX_DYNAMIC_STAGE
                && now.saturating_duration_since(since) >= SOFT_OVER_TARGET_HOLD
                && self.cooldown_elapsed(now, SOFT_OVER_TARGET_COOLDOWN)
            {
                return Some(self.change_to(self.stage + 1, "sustained over VRAM target", now));
            }
            return None;
        }

        self.over_budget_since = None;
        self.over_target_since = None;
        if figures.used.saturating_add(figures.recovery_margin()) <= figures.budget {
            if self.stage > 0 {
                let since = *self.under_recovery_since.get_or_insert(now);
                if now.saturating_duration_since(since) >= RECOVERY_HOLD
                    && self.cooldown_elapsed(now, RECOVERY_COOLDOWN)
                {
                    return Some(self.change_to(self.stage - 1, "VRAM headroom recovered", now));
                }
            } else {
                self.under_recovery_since = None;
            }
        } else {
            // Neutral band (at or under the target, headroom below the
            // recovery margin): hold.
            self.under_recovery_since = None;
        }
        None
    }

    fn change_to(&mut self, stage: u32, reason: &'static str, now: Instant) -> StageChange {
        let from = self.stage;
        self.stage = stage;
        self.reset_sustained();
        self.last_change = Some(now);
        StageChange { from, to: stage, reason }
    }
}

/// The stage's texture-detail drop, read by [`texture_drop`].
static AUTO_TEXTURE_DROP: AtomicU32 = AtomicU32::new(0);
/// The stage's mip dimension cap, read by [`max_tex_dim`].
static AUTO_MAX_TEX_DIM: AtomicU32 = AtomicU32::new(0);

/// Records a stage's actions and returns them: the state machine's only
/// wiring to the texture path, so the two levers are written where the tests
/// can see a swap.
fn apply_stage(stage: u32) -> (u32, u32) {
    let (max_tex_dim, texture_drop) = stage_policy(stage);
    AUTO_MAX_TEX_DIM.store(max_tex_dim, Relaxed);
    AUTO_TEXTURE_DROP.store(texture_drop, Relaxed);
    (max_tex_dim, texture_drop)
}

/// The last look at the system: the frame and time of it, what it gave, and
/// the governor's state.
struct Look {
    frame: u64,
    at: Option<Instant>,
    figures: Option<Figures>,
    governor: DynamicGovernor,
}

static LOOK: Mutex<Look> = Mutex::new(Look {
    frame: 0,
    at: None,
    figures: None,
    governor: DynamicGovernor::new(),
});

/// Whether `LVINUX_CARD_GOVERNOR` is on: read per call, as `card_guard_on`
/// reads its switch (the macro caches the environment's answer, but a
/// diagnostics build's `LVINUX_AB` bit is read on every call).
#[cfg(windows)]
fn governor_on() -> bool {
    crate::asked_for!("LVINUX_CARD_GOVERNOR")
}

/// The tests build this module on any host; the governor itself only runs on
/// Windows (its figures come from the host's DXGI adapter).
#[cfg(not(windows))]
fn governor_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LVINUX_CARD_GOVERNOR").is_some_and(|v| v == "1"))
}

/// The system's figures for this process, as the host's DXGI query returns
/// them; `None` when there is no device or the system reports none.
#[cfg(windows)]
fn budget_figures() -> Option<Figures> {
    crate::host::host()
        .and_then(|host| host.video_memory())
        .map(|[budget, used, ..]| Figures { budget, used })
}

#[cfg(not(windows))]
fn budget_figures() -> Option<Figures> {
    None
}

/// Asks the system once a frame (or after [`HELD`] where no frame begins)
/// and steps the governor. A no-op when the governor is off, so a bare run
/// asks the system nothing.
fn refresh() {
    if !governor_on() {
        return;
    }
    let now = Instant::now();
    let frame = crate::frame::current();
    let mut look = LOOK.lock().unwrap_or_else(|error| error.into_inner());
    if look
        .at
        .is_some_and(|at| look.frame == frame && at.elapsed() < HELD)
    {
        return;
    }
    look.figures = budget_figures();
    look.frame = frame;
    look.at = Some(now);
    let figures = look.figures;
    let Some(change) = look.governor.step(figures, now) else {
        return;
    };
    let (max_tex_dim, texture_drop) = apply_stage(change.to);
    tracing::info!(
        from_stage = change.from,
        to_stage = change.to,
        max_tex_dim,
        auto_texture_drop = texture_drop,
        used_mb = figures.map_or(0, |figures| figures.used >> 20),
        target_mb = figures.map_or(0, |figures| figures.target() >> 20),
        budget_mb = figures.map_or(0, |figures| figures.budget >> 20),
        reason = change.reason,
        "card memory: governor stage {} -> {} ({}); streamed host copies: max dimension {}, texture detail drop {}",
        change.from,
        change.to,
        change.reason,
        max_tex_dim,
        texture_drop
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, MutexGuard};

    /// The drop is one per process: the tests that set it take this.
    static DROP: Mutex<()> = Mutex::new(());

    /// The lock, with the drop back at the title's own levels.
    fn drop_lock() -> MutexGuard<'static, ()> {
        let lock = DROP.lock().unwrap_or_else(|e| e.into_inner());
        ask_texture_drop(0);
        lock
    }

    const MB: u64 = 1 << 20;
    const GB: u64 = 1 << 30;

    fn figures(budget: u64, used: u64) -> Option<Figures> {
        Some(Figures { budget, used })
    }

    /// A title description for the tests: `width` x `height` texels of
    /// `format` (71: BC1), one slice, one sample, no flags.
    fn texture(width: u64, height: u32, format: u32, mips: u16) -> ResourceDesc {
        ResourceDesc {
            dimension: 3,
            alignment: 0,
            width,
            height,
            depth_or_array_size: 1,
            mip_levels: mips,
            format,
            sample_count: 1,
            sample_quality: 0,
            layout: 0,
            flags: 0,
        }
    }

    /// The textures run 3 filled: 256x256 BC1, twelve levels, viewed from 0.
    fn bc1_256(mips: u16) -> ResourceDesc {
        texture(256, 256, 71, mips)
    }

    /// Drop 0, 1 and 2 begin the copy at the title's levels 0, 1 and 2 (a
    /// view from level 0, as run 3's filled textures were).
    #[test]
    fn dropped_first_raises_the_base_by_one_and_two() {
        let _drop = drop_lock();
        let desc = bc1_256(12);
        for (levels, base) in [(0, 0), (1, 1), (2, 2)] {
            ask_texture_drop(levels);
            assert_eq!(
                crate::resource::base_level(&desc, dropped_first(&desc, 0)),
                base,
                "drop {levels}"
            );
        }
        ask_texture_drop(0);
    }

    /// No level beyond the last: two down from level 10 of a twelve-level
    /// chain is level 11, and two down from 11 stays 11.
    #[test]
    fn drop_clamps_at_the_last_level() {
        let _drop = drop_lock();
        let desc = bc1_256(12);
        ask_texture_drop(2);
        assert_eq!(dropped_first(&desc, 10), 11);
        assert_eq!(dropped_first(&desc, 11), 11);
        ask_texture_drop(0);
    }

    /// A title view that starts higher keeps its offset: drop 1 from level 5
    /// begins the copy at 6, not at 1. Levels 4..=11 share the tail block, so
    /// the host copy's bytes for level 6 are only readable from the tail's
    /// first level, 4.
    #[test]
    fn drop_keeps_the_titles_finer_view_relative() {
        let _drop = drop_lock();
        let desc = bc1_256(12);
        ask_texture_drop(1);
        assert_eq!(dropped_first(&desc, 5), 6);
        assert_eq!(crate::resource::base_level(&desc, dropped_first(&desc, 5)), 4);
        ask_texture_drop(0);
    }

    /// What the layer cannot cut keeps its levels: a target, a volume, a
    /// multisampled texture, a slice array, a chain of one.
    #[test]
    fn drop_does_not_touch_unfilled_or_3d_or_msaa() {
        let _drop = drop_lock();
        ask_texture_drop(2);
        let target = ResourceDesc { flags: 4, ..bc1_256(12) };
        let volume = ResourceDesc { dimension: 4, ..bc1_256(12) };
        let msaa = ResourceDesc { sample_count: 4, ..bc1_256(12) };
        let slices = ResourceDesc { depth_or_array_size: 6, ..bc1_256(12) };
        let one = bc1_256(1);
        for desc in [target, volume, msaa, slices, one] {
            assert_eq!(dropped_first(&desc, 0), 0, "{desc:?}");
        }
        ask_texture_drop(0);
    }

    /// The most the player may ask: two levels.
    #[test]
    fn ask_texture_drop_clamps_to_two_levels() {
        let _drop = drop_lock();
        ask_texture_drop(3);
        assert_eq!(texture_drop(), 2);
        ask_texture_drop(0);
        assert_eq!(texture_drop(), 0);
    }

    /// The F1 `AUTO (BY CARD)` entry gives the drop back to the governor: the
    /// explicit value stops winning, the auto value applies again, and a
    /// second call changes nothing.
    #[test]
    fn auto_texture_detail_hands_the_drop_back_to_the_governor() {
        let _drop = drop_lock();
        AUTO_TEXTURE_DROP.store(1, Relaxed);
        ask_texture_drop(2);
        assert_eq!(texture_drop(), 2, "the player's explicit value wins");
        ask_texture_detail_auto();
        assert_eq!(texture_drop(), 1, "the governor's auto value applies again");
        ask_texture_detail_auto();
        assert_eq!(texture_drop(), 1, "a second AUTO changes nothing");
        AUTO_TEXTURE_DROP.store(0, Relaxed);
        assert_eq!(texture_drop(), 0);
        ask_texture_drop(0);
    }

    /// The not-copied counter adds what it is given: the line's number alone
    /// (`levels_from` is what the accounting reads).
    #[test]
    fn not_copied_adds_what_the_copies_did_not_read() {
        let before = not_copied();
        note_not_copied(1 << 20);
        assert_eq!(not_copied(), before + (1 << 20));
    }

    /// A view from a level the drop took out is uploaded from the copy's own
    /// first level: `texture.rs` `staging` clamps at `copy.base`.
    #[test]
    fn staging_first_is_never_below_copy_base() {
        let _drop = drop_lock();
        let desc = bc1_256(12);
        let layout = crate::resource::texture_layout(&desc).expect("BC1 256x256 has a console layout");
        let layout = &layout.planes[0].layout;
        ask_texture_drop(1);
        let base = crate::resource::base_level(&desc, dropped_first(&desc, 0));
        assert_eq!(base, 1);
        for first in 0..=15u32 {
            let upload = crate::resource::read_from(layout, first).max(base).min(11);
            assert!(
                upload >= base,
                "a view from {first} uploads from {upload}, below the copy's {base}"
            );
        }
        ask_texture_drop(0);
    }

    /// The cap raises the first level until both sides of it fit: the
    /// arithmetic checked in `python3 -c` before the loop was written.
    #[test]
    fn mip_cap_raises_the_first_level_until_both_sides_fit() {
        let cases: [(u32, u32, u16, u32, u32, u32); 6] = [
            (4096, 4096, 13, 0, 2048, 1),
            (4096, 4096, 13, 0, 1024, 2),
            (4096, 2048, 13, 0, 1024, 2),
            (2048, 2048, 12, 0, 2048, 0),
            (4096, 4096, 13, 3, 2048, 3),
            (8192, 8192, 14, 0, 512, 4),
        ];
        for (width, height, mips, requested, cap, expected) in cases {
            let desc = texture(u64::from(width), height, 71, mips);
            assert_eq!(
                capped_first_with(&desc, requested, cap),
                expected,
                "{width}x{height} mips {mips} from {requested} cap {cap}"
            );
        }
        assert_eq!(capped_first_with(&bc1_256(12), 0, 0), 0, "no cap");
        assert_eq!(capped_first_with(&bc1_256(12), u32::MAX, 64), u32::MAX);
    }

    /// The cap only chooses a level the host can begin the copy at: both
    /// sides whole blocks and not a tail level `base_level` would read as an
    /// earlier one. Without this, a level the host walks back keeps the full
    /// copy and the cap does nothing. A chain with no such level is flagged
    /// instead of silently keeping the full copy.
    #[test]
    fn mip_cap_chooses_block_aligned_levels_and_flags_the_under_cut() {
        // 100x100 BC1, seven levels: everything above level 0 is in the
        // 4 KiB layout's tail (`first_tail_mip` 1), so `read_from` reads
        // level 3 as level 1, and levels 0 (100) and 1 (50) are not whole
        // 4-texel blocks either. No level is a legal base under 64: the copy
        // keeps level 0 and the under-cut is flagged (the copy path says so
        // once and counts it).
        let desc = texture(100, 100, 71, 7);
        assert_eq!(capped_scan(&desc, 0, 64), (0, false));
        assert_eq!(capped_first_with(&desc, 0, 64), 0);

        // A chain whose aligned levels lie outside the tail: 4096x4096 BC1,
        // cap 1024 chooses level 2 (1024x1024, whole blocks), and the host's
        // `base_level` keeps it there instead of walking it back.
        let big = texture(4096, 4096, 71, 13);
        let (level, satisfied) = capped_scan(&big, 0, 1024);
        assert_eq!((level, satisfied), (2, true));
        assert_eq!(
            crate::resource::base_level(&big, level),
            level,
            "the cap is not walked back"
        );
        assert_eq!(capped_first_with(&big, 0, 1024), 2);

        // Two levels: 100x100 then 50x50, which is not a whole block. No
        // level satisfies the cap, so the first stays and the under-cut is
        // flagged.
        let short = texture(100, 100, 71, 2);
        assert_eq!(capped_scan(&short, 0, 64), (0, false));

        // Gated shapes are not scanned at all.
        let slices = ResourceDesc {
            depth_or_array_size: 6,
            ..texture(100, 100, 71, 7)
        };
        assert_eq!(capped_scan(&slices, 0, 64), (0, true));
    }

    /// The cap never cuts a target, a volume, a multisampled texture, a
    /// slice array or a one-level chain: the texture detail's own gate.
    #[test]
    fn mip_cap_does_not_touch_targets_volumes_msaa_slices_or_one_level() {
        let target = ResourceDesc { flags: 4, ..texture(4096, 4096, 71, 13) };
        let volume = ResourceDesc { dimension: 4, ..texture(4096, 4096, 71, 13) };
        let msaa = ResourceDesc { sample_count: 4, ..texture(4096, 4096, 71, 13) };
        let slices = ResourceDesc { depth_or_array_size: 6, ..texture(4096, 4096, 71, 13) };
        let one = texture(4096, 4096, 71, 1);
        for desc in [target, volume, msaa, slices, one] {
            assert_eq!(capped_first_with(&desc, 0, 64), 0, "{desc:?}");
        }
    }

    /// The player's drop composes with the cap: drop 1 from 4096x4096 then a
    /// 1024 cap begins at level 2; and the explicit dimension cap and the
    /// governor's compose by the smaller non-zero one.
    #[test]
    fn cap_composes_with_the_drop_and_with_the_other_cap() {
        let _drop = drop_lock();
        let desc = texture(4096, 4096, 71, 13);
        ask_texture_drop(1);
        assert_eq!(dropped_first(&desc, 0), 1, "the drop alone");
        assert_eq!(
            capped_first_with(&desc, dropped_first(&desc, 0), 1024),
            2,
            "the cap raises past the drop"
        );
        ask_texture_drop(0);

        assert_eq!(combine_max_tex_dim(0, 0), 0);
        assert_eq!(combine_max_tex_dim(0, 2048), 2048);
        assert_eq!(combine_max_tex_dim(2048, 0), 2048);
        assert_eq!(combine_max_tex_dim(1024, 2048), 1024);
        assert_eq!(combine_max_tex_dim(2048, 512), 512);
    }

    /// `LVINUX_MAX_TEX_DIM` accepts the fork's spellings of off and raises
    /// anything below 64 to 64.
    #[test]
    fn parse_max_tex_dim_handles_disabled_clamped_and_valid_values() {
        assert_eq!(parse_max_tex_dim(""), 0);
        assert_eq!(parse_max_tex_dim("0"), 0);
        assert_eq!(parse_max_tex_dim("off"), 0);
        assert_eq!(parse_max_tex_dim("NONE"), 0);
        assert_eq!(parse_max_tex_dim("unlimited"), 0);
        assert_eq!(parse_max_tex_dim("uncapped"), 0);
        assert_eq!(parse_max_tex_dim("abc"), 0);
        assert_eq!(parse_max_tex_dim("1"), MIN_MAX_TEX_DIM);
        assert_eq!(parse_max_tex_dim("32"), MIN_MAX_TEX_DIM);
        assert_eq!(parse_max_tex_dim(" 1024 "), 1024);
        assert_eq!(parse_max_tex_dim("2048"), 2048);
    }

    /// An explicit texture detail wins over the governor's auto drop; unset
    /// or `auto` lets the auto value stand. The merge clamps at two.
    #[test]
    fn explicit_texture_detail_wins_over_the_governors_auto_drop() {
        assert_eq!(effective_texture_drop(true, 0, 2), 0);
        assert_eq!(effective_texture_drop(true, 1, 2), 1);
        assert_eq!(effective_texture_drop(true, 2, 0), 2);
        assert_eq!(effective_texture_drop(false, 0, 2), 2);
        assert_eq!(effective_texture_drop(false, 0, 0), 0);
        assert_eq!(effective_texture_drop(false, 0, 99), MOST_TEXTURE_DROP);
        assert_eq!(effective_texture_drop(true, 99, 0), MOST_TEXTURE_DROP);
    }

    /// The four stages and the actions they select.
    #[test]
    fn stage_policy_maps_the_four_pressure_stages() {
        assert_eq!(stage_policy(0), (0, 0));
        assert_eq!(stage_policy(1), (2048, 0));
        assert_eq!(stage_policy(2), (1024, 0));
        assert_eq!(stage_policy(3), (1024, 1));
        assert_eq!(stage_policy(4), (512, 2));
    }

    /// The stage's two actions are written to their own automatics: the only
    /// wiring from the state machine to the texture path. Swapping the two
    /// stores leaves every other test green; this one turns red.
    #[test]
    fn stage_actions_write_each_lever_to_its_own_auto() {
        let _drop = drop_lock();
        assert_eq!(apply_stage(3), (1024, 1));
        assert_eq!(AUTO_MAX_TEX_DIM.load(Relaxed), 1024);
        assert_eq!(AUTO_TEXTURE_DROP.load(Relaxed), 1);
        assert_eq!(apply_stage(0), (0, 0));
        assert_eq!(AUTO_MAX_TEX_DIM.load(Relaxed), 0);
        assert_eq!(AUTO_TEXTURE_DROP.load(Relaxed), 0);
    }

    /// Two seconds over the budget steps a stage, no more than once per four
    /// seconds, and never past the fourth.
    #[test]
    fn hard_over_budget_steps_after_two_seconds_and_waits_four() {
        let mut governor = DynamicGovernor::new();
        let t0 = Instant::now();
        let budget = 6535 * MB;
        let over_budget = figures(budget, budget + (100 * MB));

        assert_eq!(governor.step(over_budget, t0), None);
        assert_eq!(governor.step(over_budget, t0 + Duration::from_millis(1999)), None);
        assert_eq!(
            governor.step(over_budget, t0 + Duration::from_secs(2)),
            Some(StageChange { from: 0, to: 1, reason: "over DXGI budget" })
        );

        let mut cur = t0 + Duration::from_secs(2);
        assert_eq!(governor.step(over_budget, cur + Duration::from_millis(500)), None);
        assert_eq!(governor.step(over_budget, cur + Duration::from_secs(3)), None);
        assert_eq!(
            governor.step(over_budget, cur + Duration::from_secs(4)),
            Some(StageChange { from: 1, to: 2, reason: "over DXGI budget" })
        );
        cur += Duration::from_secs(4);
        assert_eq!(governor.step(over_budget, cur + Duration::from_secs(1)), None);
        assert_eq!(
            governor.step(over_budget, cur + Duration::from_secs(4)),
            Some(StageChange { from: 2, to: 3, reason: "over DXGI budget" })
        );
        cur += Duration::from_secs(4);
        assert_eq!(governor.step(over_budget, cur + Duration::from_secs(1)), None);
        assert_eq!(
            governor.step(over_budget, cur + Duration::from_secs(4)),
            Some(StageChange { from: 3, to: 4, reason: "over DXGI budget" })
        );
        cur += Duration::from_secs(4);
        assert_eq!(governor.step(over_budget, cur + Duration::from_secs(10)), None);
        assert_eq!(governor.stage, MAX_DYNAMIC_STAGE);
    }

    /// Five seconds over the target steps a stage, no more than once per six
    /// seconds; a transient spike under five seconds resets when the use
    /// returns to the neutral band.
    #[test]
    fn sustained_soft_over_target_steps_after_five_seconds_and_waits_six() {
        let mut governor = DynamicGovernor::new();
        let t0 = Instant::now();
        let budget = 8 * GB;
        let target = figures(budget, 0).unwrap().target();
        let over_target = figures(budget, target + (64 * MB));

        assert_eq!(governor.step(over_target, t0), None);
        assert_eq!(governor.step(over_target, t0 + Duration::from_secs(4)), None);
        assert_eq!(
            governor.step(figures(budget, target), t0 + Duration::from_secs(4) + Duration::from_millis(100)),
            None
        );

        let t1 = t0 + Duration::from_secs(5);
        assert_eq!(governor.step(over_target, t1), None);
        assert_eq!(governor.step(over_target, t1 + Duration::from_secs(4)), None);
        assert_eq!(
            governor.step(over_target, t1 + Duration::from_secs(5)),
            Some(StageChange { from: 0, to: 1, reason: "sustained over VRAM target" })
        );

        let mut cur = t1 + Duration::from_secs(5);
        for (from, to) in [(1, 2), (2, 3), (3, 4)] {
            assert_eq!(governor.step(over_target, cur + Duration::from_secs(1)), None);
            assert_eq!(governor.step(over_target, cur + Duration::from_millis(5999)), None);
            assert_eq!(
                governor.step(over_target, cur + Duration::from_secs(6)),
                Some(StageChange { from, to, reason: "sustained over VRAM target" })
            );
            cur += Duration::from_secs(6);
        }
        assert_eq!(governor.stage, MAX_DYNAMIC_STAGE);
    }

    /// The neutral band holds a stage; recovery needs fifteen seconds of
    /// headroom above the recovery margin, no more than once per ten
    /// seconds, and an interruption by the neutral band resets the timer.
    #[test]
    fn neutral_band_holds_and_recovery_needs_fifteen_seconds() {
        let mut governor = DynamicGovernor::new();
        let t0 = Instant::now();
        let budget = 8 * GB;
        let target = figures(budget, 0).unwrap().target();
        // On 8 GiB: target 7680 MiB, recovery margin 1024 MiB, so recovery
        // holds while the use stays at or under 7168 MiB.
        let neutral = figures(budget, target - (128 * MB));
        let recovered = figures(budget, budget - (1100 * MB));

        let mut t = t0;
        for (from, to) in [(0, 1), (1, 2), (2, 3), (3, 4)] {
            assert_eq!(governor.step(figures(budget, budget + MB), t), None);
            t += Duration::from_secs(4);
            assert_eq!(
                governor.step(figures(budget, budget + MB), t),
                Some(StageChange { from, to, reason: "over DXGI budget" })
            );
        }

        let t1 = t + Duration::from_secs(1);
        assert_eq!(governor.step(neutral, t1), None);
        assert_eq!(governor.step(neutral, t1 + Duration::from_secs(60)), None);
        assert_eq!(governor.stage, 4);

        let t2 = t1 + Duration::from_secs(61);
        assert_eq!(governor.step(recovered, t2), None);
        assert_eq!(governor.step(recovered, t2 + Duration::from_secs(14)), None);
        assert_eq!(
            governor.step(neutral, t2 + Duration::from_secs(14) + Duration::from_millis(500)),
            None
        );

        let mut rec = t2 + Duration::from_secs(15);
        for (from, to) in [(4, 3), (3, 2), (2, 1), (1, 0)] {
            assert_eq!(governor.step(recovered, rec), None);
            assert_eq!(governor.step(recovered, rec + Duration::from_secs(14)), None);
            assert_eq!(
                governor.step(recovered, rec + Duration::from_secs(15)),
                Some(StageChange { from, to, reason: "VRAM headroom recovered" })
            );
            rec += Duration::from_secs(15);
        }
        assert_eq!(governor.stage, 0);

        assert_eq!(governor.step(None, rec + Duration::from_secs(1)), None);
        assert_eq!(governor.step(figures(0, 0), rec + Duration::from_secs(2)), None);
        assert_eq!(governor.stage, 0);
    }

    /// No budget means no decision: a device that reports none clears the
    /// sustained timers rather than letting them fire when figures return.
    #[test]
    fn missing_figures_clear_the_sustained_timers() {
        let mut governor = DynamicGovernor::new();
        let t0 = Instant::now();
        let budget = 6 * GB;
        let over_budget = figures(budget, budget + MB);

        assert_eq!(governor.step(over_budget, t0), None);
        assert_eq!(governor.step(None, t0 + Duration::from_secs(10)), None);
        assert_eq!(governor.step(over_budget, t0 + Duration::from_secs(11)), None);
        assert_eq!(governor.step(over_budget, t0 + Duration::from_secs(12)), None);
        assert_eq!(
            governor.step(over_budget, t0 + Duration::from_secs(13)),
            Some(StageChange { from: 0, to: 1, reason: "over DXGI budget" })
        );
    }
}
