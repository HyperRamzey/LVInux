//! The title's own temporal anti-aliasing beside an external upscaler
//! (`LVINUX_TAA_BYPASS=1`, off by default: a picture change until an A/B run).
//!
//! With DLSS or the PC FidelityFX provider answering the title's upscale
//! dispatches, the title still runs its own TAA pass every frame: two
//! temporal filters in series (the upscaler's and the title's), which is a
//! softer, ghostier picture than either alone. larp's fix for this build
//! (`cnf` b76c36c, `crates/larp-hle/src/settings.rs`) writes the title's
//! `graphics.taa` field to 0 in the settings block `frame_settings_mgr_apply`
//! is about to make current, whenever its external upscaler (DLSS/FSR/
//! DittoSR) is active, unless `LARP_KEEP_GAME_TAA=1`.
//!
//! This is that mechanism for this tree, without a settings-file layer: the
//! same `frame_settings_mgr_apply` is detoured at its entry
//! (`game_scarlett_master.exe` 1.0.2.1, image offset `+0x1d70c40`; the first
//! [`ENTRY_LEN`] bytes are pinned by BLAKE3 before the jump is written, and
//! the [`PROLOGUE_LEN`] bytes the jump displaces are replayed from memory, so
//! no bytes of the title are kept here). The detour
//! sees (rcx manager, rdx settings block, r8 flag); the block is the title's
//! [`BLOCK_LEN`]-byte settings block the function is about to copy over its
//! current one. larp's table for the same build puts `graphics.taa` (`i32`)
//! at `+0x4cc`, stock 1.
//!
//! The block is the player's saved settings, not a stock constant: any
//! documented field may legitimately differ from its default (a changed
//! gamma or quality level), so the composite check is a *domain* check over
//! fields of larp's table spread across the block (every one lies in its
//! documented enum or range), which a random buffer does not satisfy while a
//! customized profile does. The field actually written is then compared
//! against its stock value: only `taa == 1` becomes 0. The write happens
//! only when `LVINUX_TAA_BYPASS=1`, an external upscaler is active (the
//! tree's own state: `lvinux_gpu::streamline::upscaling()` for DLSS, or the
//! PC FidelityFX provider chosen by `LVINUX_PC_FSR`), `LVINUX_KEEP_GAME_TAA`
//! is not set, and both block checks hold. Otherwise the block is left
//! byte-identical to what the title passed.
//!
//! The same detour carries the ray-traced sun-shadow floor
//! (`LVINUX_RT_SHADOWS=1`, off by default: it costs frame rate). With
//! hardware ray tracing on (`LVINUX_HW_RT=1`), the title's
//! `rt_directional_shadows` field is raised to Medium when it is below it:
//! at Low the title leaves 16 x 16 tile staircases on people and surfaces
//! that grow over a run (gimmzy's floor, `crates/larp-hle/src/settings.rs`
//! 933-950; players' report LA2..SB2, 2026-12-05). larp's table for this
//! build and block puts the field (`i32`: 0 Low, 1 Medium, 2 High, 3 Ultra)
//! at `+0x588` (`crates/larp-game/src/settings.rs`, same `BLOCK_SIZE`
//! 0x6f8) — the table the TAA field and the signature fields come from; its
//! `scalingMode` at `+0x594` is already in `SIGNATURE`. The write happens
//! only when the switch and hardware ray tracing are on; otherwise the block
//! is left byte-identical.
//!
//! The same detour carries the ray-tracing quality mode
//! (`LVINUX_RAY_TRACING=off|reduced|full`, default `full`: no writes).
//! Gimmzy's F10 `ray_tracing` (`crates/larp-hle/src/settings.rs:914-950`):
//! `off` writes every `rt_*` field of the block to 0, `reduced` writes
//! every `rt_*_shadows` field to 0, and `full` leaves the block as the
//! title has it. The complete `rt_*` table for this build and block
//! (`crates/larp-game/src/settings.rs:946-949`) is four fields:
//! `rt_directional_shadows` (`i32`, `+0x588`), `rt_local_shadows` (`i32`,
//! `+0x58c`), `rt_lod_light_shadows` (`bool`, one byte, `+0x590`) and
//! `rt_dynamic_shadows` (`bool`, one byte, `+0x591`). The table's two other
//! `rt_*` keys, `rt_fast_trace` and `rt_struct_cache` (`:763`, `:773`), are
//! `Target::Switch` environment switches, not fields of the block (gimmzy's
//! `get` answers `None` for them, so its `applying` skips them before
//! `floor` is reached), so this tree's mode cannot write them. Every `rt_*`
//! block field of this build ends in `_shadows`, which makes `off` and
//! `reduced` the same write here. A block is written only when it passes
//! the same documented-field check as the other writes, and each field is
//! compared first: a field already 0 is not rewritten, and a block whose
//! fields are outside their documented domains is refused whole and left
//! byte-identical.
//!
//! The mode and the sun-shadow floor conflict on `rt_directional_shadows`
//! when both are on: gimmzy's `floor` checks the mode before the floor
//! (`crates/larp-hle/src/settings.rs:937-943`), so the mode wins and the
//! floor is not applied while `LVINUX_RAY_TRACING` is `off` or `reduced`.
//!
//! The offsets are build-specific, so the field is read back and logged
//! before it is trusted: the first settings apply after the hook reports
//! `rt_directional_shadows` read through the same documented-field check the
//! write makes, before and after it. A slice that is not one recognized
//! settings block is reported as an absent value, never interpreted at a
//! guessed offset.
//!
//! The same detour carries two more floors behind their own switch,
//! `LVINUX_RT_LOW_FLOORS=1` (off by default: a fidelity trade for frame
//! rate). Gimmzy's `floor` writes `shadow_soft_shadows` and `bvh_quality` to
//! Low whenever its own config leaves them unset and the title's value is
//! above Low (`crates/larp-hle/src/settings.rs:945-948`, DILIH 1.2.3: soft
//! shadows and the ray-tracing structures left at "default" run at Low).
//! This tree has no settings-file layer, so the switch is the opt-in: on a
//! block that passes the documented-field checks, a value above Low is
//! written to Low (0), while a zero stays Low and a negative sentinel ("not
//! set", which the domain check accepts) is left alone. The fields (`i32`:
//! 0 Low, 1 Medium, 2 High, 3 Ultra) are at `+0x4f8` and `+0x5ac`
//! (`crates/larp-game/src/settings.rs:915` and `:955`, the same table and
//! `BLOCK_SIZE` 0x6f8 as the fields above). The ray-traced sun-shadow Medium
//! floor is separate and unchanged. The trade is fidelity: less soft shadow
//! filtering and coarser ray-tracing structures for the frame rate they
//! cost, which is why this is not on by default.

#[cfg(windows)]
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

/// Image offset of `frame_settings_mgr_apply` in the retail build
/// (`larp-game/src/hooks.rs`, `settings.apply`; the same BLAKE3 build).
pub const APPLY_AT: usize = 0x1d7_0c40;
/// Bytes of the entry covered by the signature: the function's opening 64
/// bytes, none of them relocated (checked against the retail image, so the
/// mapped bytes are the file's).
pub const ENTRY_LEN: usize = 64;
/// Bytes replaced by the detour at the entry: the first eight pushes, whole
/// instructions, position independent, replayed from memory.
pub const PROLOGUE_LEN: usize = 12;
/// BLAKE3 (lowercase hex) of the [`ENTRY_LEN`] entry bytes in the retail
/// build. The twelve-byte prologue alone is a common push sequence, so the
/// signature covers the function's opening, not just the jump's room.
pub const ENTRY_HASH: &str = "644f73b39ed5fab19800845fa5742f7bbbc82830a2e09888373c56390b75bf91";
/// The settings block's size (`larp-game/src/settings.rs`, `BLOCK_SIZE`).
pub const BLOCK_LEN: usize = 0x6f8;
/// `graphics.taa` (`i32`) in the block; 0 off, 1 the title's default.
pub const TAA_AT: usize = 0x4cc;
/// The title's stock value of that field.
pub const TAA_STOCK: i32 = 1;
/// The value the bypass writes.
pub const TAA_OFF: i32 = 0;
/// `rt_directional_shadows` (`i32`) in the block: 0 Low, 1 Medium, 2 High,
/// 3 Ultra (larp's table for this build; Medium is the first without the
/// 16 x 16 tile staircase, gimmzy's floor).
pub const RT_SHADOWS_AT: usize = 0x588;
/// The lowest ray-traced sun-shadow value without the staircase: Medium.
pub const RT_SHADOWS_MIN: i32 = 1;
/// `rt_local_shadows` (`i32`) in the block: 0 Low .. 3 Ultra
/// (`crates/larp-game/src/settings.rs:947`, the same table).
pub const RT_LOCAL_SHADOWS_AT: usize = 0x58c;
/// `rt_lod_light_shadows` (`bool`, one byte) at `+0x590` (same table,
/// `:948`).
pub const RT_LOD_LIGHT_SHADOWS_AT: usize = 0x590;
/// `rt_dynamic_shadows` (`bool`, one byte) at `+0x591` (same table,
/// `:949`).
pub const RT_DYNAMIC_SHADOWS_AT: usize = 0x591;
/// `bvh_quality` (`i32`) in the block: 0 Low, 1 Medium, 2 High, 3 Ultra
/// (larp's table for this build, `crates/larp-game/src/settings.rs:915`).
pub const BVH_QUALITY_AT: usize = 0x4f8;
/// `shadow_soft_shadows` (`i32`) in the block: 0 Low, 1 Medium, 2 High,
/// 3 Ultra (same table, `crates/larp-game/src/settings.rs:955`).
pub const SOFT_SHADOWS_AT: usize = 0x5ac;
/// The low floors' value: Low (0 in the quality enums).
pub const RT_LOW: i32 = 0;

/// A documented field's domain: the values its kind and enum allow. The
/// ranges are deliberately wider than the menu's choices (sentinel values
/// such as "not set" stay accepted): the check tells a settings block from
/// arbitrary memory, it does not validate a profile.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Domain {
    U32(u32, u32),
    I32(i32, i32),
    F32(f32, f32),
    Bool,
}

impl Domain {
    /// Whether the field at `at` holds a value in this domain.
    fn holds(self, block: &[u8], at: usize) -> bool {
        match self {
            Domain::U32(lo, hi) => (lo..=hi).contains(&u32_at(block, at)),
            Domain::I32(lo, hi) => (lo..=hi).contains(&i32_at(block, at)),
            Domain::F32(lo, hi) => {
                let v = f32_at(block, at);
                v.is_finite() && (lo..=hi).contains(&v)
            }
            Domain::Bool => block[at] <= 1,
        }
    }
}

/// The block's documented fields of larp's table, by offset, kind and
/// domain. Every offset is a field start from `larp-game/src/settings.rs`
/// (the same build and block size), never a value of ours.
///
/// One list serves every write ([`mutate`], [`mutate_rt`] and
/// [`raise_rt_shadows`]): the four `rt_*` fields and the two low-floor
/// fields are needed by those writes alone, but a second list would let them
/// disagree about what a settings block is, and each is a documented member
/// of the same table -- in its domain on any real block -- so their
/// presence cannot reject one. Deliberate coupling, not an oversight: it
/// does mean a build whose `+0x4f8`, `+0x588`, `+0x58c`, `+0x590`, `+0x591`
/// or `+0x5ac` is not that field would make a TAA-only run refuse the block
/// too (`NotTheBlock`, one `debug!` line from `entered`).
const SIGNATURE: &[(usize, Domain)] = &[
    (0x490, Domain::U32(0, 100)),   // graphics.gamma, default 15 of 0..=30
    (0x4a0, Domain::I32(-1, 8)),    // directional shadow quality, enum 0..=5
    (0x4a8, Domain::I32(-1, 8)),    // global illumination quality, enum 0..=5
    (0x4ac, Domain::F32(-1.0, 8.0)), // graphics quality preset
    (TAA_AT, Domain::I32(-1, 8)),   // graphics.taa, stock 1 of 0..=2
    (BVH_QUALITY_AT, Domain::I32(-1, 8)), // bvh_quality, enum 0..=5 (Low 0 .. Ultra 3)
    (0x56c, Domain::Bool),          // advancedGraphics.motionBlur
    (SOFT_SHADOWS_AT, Domain::I32(-1, 8)), // shadow_soft_shadows, enum 0..=5
    (RT_SHADOWS_AT, Domain::I32(-1, 8)), // rt_directional_shadows, 0 Low .. 3 Ultra
    (RT_LOCAL_SHADOWS_AT, Domain::I32(-1, 8)), // rt_local_shadows, 0 Low .. 3 Ultra
    (RT_LOD_LIGHT_SHADOWS_AT, Domain::Bool), // rt_lod_light_shadows
    (RT_DYNAMIC_SHADOWS_AT, Domain::Bool), // rt_dynamic_shadows
    (0x594, Domain::I32(-1, 16)),   // advancedGraphics.scalingMode, enum 0..=10
    (0x654, Domain::U32(160, 16384)), // video.resolutionFullscreen width
    (0x658, Domain::U32(120, 8640)), // video.resolutionFullscreen height
    (0x660, Domain::U32(0, 1000)),  // video.frameRateLimit, 0 = no limit
    (0x664, Domain::U32(0, 8)),     // video.vSync
];

/// The conditions the bypass must see, each from its own source: the
/// switch and `LVINUX_KEEP_GAME_TAA` from the environment, the upscaler
/// from the tree's runtime state, computed before the title runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gates {
    pub enabled: bool,
    pub keep_game_taa: bool,
    pub external_upscaler: bool,
}

impl Gates {
    /// What the installed detour uses: every gate was checked by
    /// [`install`] before the hook was placed.
    #[cfg(windows)]
    const ACTIVE: Gates = Gates { enabled: true, keep_game_taa: false, external_upscaler: true };
}

/// What [`mutate`] did with a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// `taa` was stock 1 and is now 0; nothing else changed.
    Written,
    /// `LVINUX_TAA_BYPASS` is not on.
    Off,
    /// `LVINUX_KEEP_GAME_TAA` asks for the title's own TAA.
    Keep,
    /// No external upscaler answers the title's upscale dispatches.
    Inactive,
    /// The slice is not one settings block.
    WrongLength,
    /// The documented fields are not in their domains: not a settings block.
    NotTheBlock,
    /// `taa` is not the stock value (already off, or the player's choice).
    NotStock,
}

/// Whether `LVINUX_TAA_BYPASS` is exactly `1` (trimmed); anything else,
/// including unset, leaves the title as it is.
pub fn asked() -> bool {
    std::env::var("LVINUX_TAA_BYPASS").is_ok_and(|v| parse_switch(&v))
}

fn parse_switch(value: &str) -> bool {
    value.trim() == "1"
}

/// Whether `LVINUX_KEEP_GAME_TAA` asks to keep the title's TAA
/// (`1`, `true`, `on` or `yes`, any case), as larp's variable does.
pub fn keep_game_taa() -> bool {
    std::env::var("LVINUX_KEEP_GAME_TAA").is_ok_and(|v| parse_keep(&v))
}

fn parse_keep(value: &str) -> bool {
    let value = value.trim();
    value == "1"
        || value.eq_ignore_ascii_case("true")
        || value.eq_ignore_ascii_case("on")
        || value.eq_ignore_ascii_case("yes")
}

/// Applies the bypass to `block` when every gate holds and both checks
/// pass; otherwise leaves it untouched. Pure: the detour and the tests call
/// the same function.
pub fn mutate(block: &mut [u8], gates: Gates) -> Outcome {
    if !gates.enabled {
        return Outcome::Off;
    }
    if gates.keep_game_taa {
        return Outcome::Keep;
    }
    if !gates.external_upscaler {
        return Outcome::Inactive;
    }
    if block.len() != BLOCK_LEN {
        return Outcome::WrongLength;
    }
    if !signature_matches(block) {
        return Outcome::NotTheBlock;
    }
    if i32_at(block, TAA_AT) != TAA_STOCK {
        return Outcome::NotStock;
    }
    block[TAA_AT..TAA_AT + 4].copy_from_slice(&TAA_OFF.to_le_bytes());
    Outcome::Written
}

/// What [`raise_rt_shadows`] did with a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RtShadowsOutcome {
    /// At least one field was below its floor and is now at it; nothing else
    /// changed.
    Written,
    /// Neither `LVINUX_RT_SHADOWS` nor `LVINUX_RT_LOW_FLOORS` is on.
    Off,
    /// `LVINUX_RT_SHADOWS` is on without `LVINUX_HW_RT=1`, and no low floor
    /// was above Low.
    NoHardwareRt,
    /// The slice is not one settings block.
    WrongLength,
    /// The documented fields are not in their domains: not a settings block.
    NotTheBlock,
    /// Nothing was below its floor: the sun-shadow field is Medium or above,
    /// the low floors are Low already, or a sentinel below Low was left alone.
    NotLow,
}

/// The floors' gates: the ray-traced sun-shadow switch, hardware ray tracing,
/// and the low floors' own switch, each from its own source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RtShadowsGates {
    pub enabled: bool,
    pub hardware_rt: bool,
    pub low_floors: bool,
}

/// Whether `LVINUX_RT_SHADOWS` is exactly `1` (trimmed); anything else,
/// including unset, leaves the title's ray-traced sun shadows as they are.
pub fn rt_shadows_asked() -> bool {
    std::env::var("LVINUX_RT_SHADOWS").is_ok_and(|v| parse_switch(&v))
}

/// Whether `LVINUX_RT_LOW_FLOORS` is exactly `1` (trimmed); anything else,
/// including unset, leaves `bvh_quality` and `shadow_soft_shadows` as the
/// player left them.
pub fn low_floors_asked() -> bool {
    std::env::var("LVINUX_RT_LOW_FLOORS").is_ok_and(|v| parse_switch(&v))
}

/// Whether hardware ray tracing is on, read as `lvinux-gpu`'s `hwrt` reads
/// it: `LVINUX_HW_RT` exactly `1`. The loader cannot call the GPU crate
/// (it is below it in the graph), so the environment is the shared gate.
pub fn hardware_rt() -> bool {
    std::env::var_os("LVINUX_HW_RT").is_some_and(|v| v == "1")
}

/// The ray-tracing quality mode (`LVINUX_RAY_TRACING`): what the detour
/// writes into the title's `rt_*` fields. Gimmzy's F10 `ray_tracing`
/// (`crates/larp-hle/src/settings.rs:914-950`): `off` turns every ray-traced
/// switch off, `reduced` turns the ray-traced shadows off, `full` leaves the
/// block as the title has it (the default).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RtMode {
    Off,
    Reduced,
    Full,
}

impl RtMode {
    /// Whether the mode writes any field of the block.
    pub const fn writes(self) -> bool {
        !matches!(self, RtMode::Full)
    }

    /// The name the run's line uses.
    pub const fn name(self) -> &'static str {
        match self {
            RtMode::Off => "off",
            RtMode::Reduced => "reduced",
            RtMode::Full => "full",
        }
    }

    /// The byte the detour's static holds (the switch is parsed once, at
    /// install, so a settings apply does not read the environment).
    #[cfg(any(windows, test))]
    const fn code(self) -> u8 {
        match self {
            RtMode::Off => 0,
            RtMode::Reduced => 1,
            RtMode::Full => 2,
        }
    }

    #[cfg(any(windows, test))]
    const fn from_code(code: u8) -> RtMode {
        match code {
            0 => RtMode::Off,
            1 => RtMode::Reduced,
            _ => RtMode::Full,
        }
    }
}

/// Parses `LVINUX_RAY_TRACING`: `off`/`0`, `reduced`/`1`, `full`/`2` (the
/// F10 menu's numbers, any case, trimmed); anything else -- unset, a typo,
/// `on` -- is [`RtMode::Full`], the title's own settings and no writes.
pub fn parse_rt_mode(value: Option<&str>) -> RtMode {
    match value.map(|value| value.trim().to_ascii_lowercase()).as_deref() {
        Some("off" | "0") => RtMode::Off,
        Some("reduced" | "reduce" | "1") => RtMode::Reduced,
        _ => RtMode::Full,
    }
}

/// The mode `LVINUX_RAY_TRACING` asks for; parsed once by [`install`] and
/// kept in the detour's static, so the environment is not read per apply.
pub fn ray_tracing_mode() -> RtMode {
    parse_rt_mode(std::env::var("LVINUX_RAY_TRACING").ok().as_deref())
}

/// A `rt_*` field's kind: the quality fields are `i32`, the on/off ones a
/// single byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RtKind {
    I32,
    Bool,
}

/// One `rt_*` field of the settings block: where it lies, its kind, and
/// whether it is one of the ray-traced *shadow* fields the reduced mode
/// zeroes (gimmzy's key suffix `_shadows`).
#[derive(Debug, Clone, Copy)]
struct RtField {
    at: usize,
    kind: RtKind,
    shadows: bool,
}

impl RtField {
    /// The field's value as an `i32` (a `bool` is one byte, 0 or 1).
    fn value(self, block: &[u8]) -> i32 {
        match self.kind {
            RtKind::I32 => i32_at(block, self.at),
            RtKind::Bool => i32::from(block[self.at]),
        }
    }

    /// Writes 0 into the field.
    fn off(self, block: &mut [u8]) {
        match self.kind {
            RtKind::I32 => set_i32(block, self.at, 0),
            RtKind::Bool => block[self.at] = 0,
        }
    }

    /// The field's width in bytes (the tests' invariant check).
    #[cfg(test)]
    fn len(self) -> usize {
        match self.kind {
            RtKind::I32 => 4,
            RtKind::Bool => 1,
        }
    }
}

/// Every `rt_*` field of larp's table for this build and block
/// (`crates/larp-game/src/settings.rs:946-949`). The table's other two
/// `rt_*` keys (`rt_fast_trace`, `rt_struct_cache`) are `Target::Switch`
/// environment switches with no field here, so they cannot be in this list.
const RT_FIELDS: [RtField; 4] = [
    RtField { at: RT_SHADOWS_AT, kind: RtKind::I32, shadows: true }, // rt_directional_shadows
    RtField { at: RT_LOCAL_SHADOWS_AT, kind: RtKind::I32, shadows: true }, // rt_local_shadows
    RtField { at: RT_LOD_LIGHT_SHADOWS_AT, kind: RtKind::Bool, shadows: true }, // rt_lod_light_shadows
    RtField { at: RT_DYNAMIC_SHADOWS_AT, kind: RtKind::Bool, shadows: true }, // rt_dynamic_shadows
];

/// What [`mutate_rt`] did with a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RtModeOutcome {
    /// At least one field above off was written to 0; nothing else changed.
    Written,
    /// The mode is full: the block is left as the title has it.
    Full,
    /// Every field the mode writes is off already.
    AlreadyOff,
    /// The slice is not one settings block.
    WrongLength,
    /// The documented fields are not in their domains: not a settings block.
    NotTheBlock,
}

/// Applies `mode` to a block: `off` writes every `rt_*` field to 0,
/// `reduced` writes every `rt_*_shadows` field to 0 (every `rt_*` field of
/// this build's table), `full` writes nothing. Only a block that passes the
/// same documented-field check as [`mutate`] is written, and each field is
/// compared first: a field already 0 is not rewritten, while a block whose
/// fields lie outside their documented domains is refused whole and left
/// byte-identical (a non-stock value the mode did not expect is never
/// overwritten at a guessed offset). Pure: the detour and the tests call
/// the same function.
pub fn mutate_rt(block: &mut [u8], mode: RtMode) -> RtModeOutcome {
    if !mode.writes() {
        return RtModeOutcome::Full;
    }
    if block.len() != BLOCK_LEN {
        return RtModeOutcome::WrongLength;
    }
    if !signature_matches(block) {
        return RtModeOutcome::NotTheBlock;
    }
    let mut written = false;
    for field in RT_FIELDS {
        if mode == RtMode::Reduced && !field.shadows {
            continue;
        }
        if field.value(block) != 0 {
            field.off(block);
            written = true;
        }
    }
    if written {
        RtModeOutcome::Written
    } else {
        RtModeOutcome::AlreadyOff
    }
}

/// Applies the floors a block asks for: with `gates.low_floors`, lowers
/// `bvh_quality` and `shadow_soft_shadows` to Low (only values above Low;
/// zero stays Low and a negative sentinel is left alone), and with
/// `gates.enabled` and `gates.hardware_rt`, raises `rt_directional_shadows`
/// to Medium when it is below it. Both writes act on a block that passes the
/// same documented-field checks as [`mutate`]; otherwise it is left
/// byte-identical. Pure: the detour and the tests call the same function.
pub fn raise_rt_shadows(block: &mut [u8], gates: RtShadowsGates) -> RtShadowsOutcome {
    if !gates.enabled && !gates.low_floors {
        return RtShadowsOutcome::Off;
    }
    // Keep the sun-shadow refusals exactly as they were when no low floor is
    // asked: an RT switch without hardware ray tracing is answered before
    // the block is read.
    if gates.enabled && !gates.hardware_rt && !gates.low_floors {
        return RtShadowsOutcome::NoHardwareRt;
    }
    if block.len() != BLOCK_LEN {
        return RtShadowsOutcome::WrongLength;
    }
    if !signature_matches(block) {
        return RtShadowsOutcome::NotTheBlock;
    }
    let mut written = false;
    if gates.low_floors {
        // Gimmzy's condition (`crates/larp-hle/src/settings.rs:946`): only a
        // value above Low is lowered; a zero is Low already and a negative
        // sentinel ("not set", accepted by the domain check) is left alone.
        for at in [BVH_QUALITY_AT, SOFT_SHADOWS_AT] {
            if i32_at(block, at) > RT_LOW {
                set_i32(block, at, RT_LOW);
                written = true;
            }
        }
    }
    if gates.enabled && gates.hardware_rt && i32_at(block, RT_SHADOWS_AT) < RT_SHADOWS_MIN {
        set_i32(block, RT_SHADOWS_AT, RT_SHADOWS_MIN);
        written = true;
    }
    if written {
        return RtShadowsOutcome::Written;
    }
    if gates.enabled && !gates.hardware_rt {
        return RtShadowsOutcome::NoHardwareRt;
    }
    RtShadowsOutcome::NotLow
}

/// The value at a documented field on a slice that passes [`SIGNATURE`];
/// `None` for anything else, so a wrong block's bytes are never interpreted
/// as the field at a guessed offset.
#[cfg(any(windows, test))]
fn read_field(block: &[u8], at: usize) -> Option<i32> {
    if signature_matches(block) {
        Some(i32_at(block, at))
    } else {
        None
    }
}

/// The field at [`RT_SHADOWS_AT`], read back through [`read_field`].
#[cfg(any(windows, test))]
fn read_rt_shadows(block: &[u8]) -> Option<i32> {
    read_field(block, RT_SHADOWS_AT)
}

/// What one settings apply did to the field, for the line the first apply
/// after the hook logs: the value before and after the write, each read back
/// through [`SIGNATURE`], and [`raise_rt_shadows`]'s outcome.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RtSeed {
    before: Option<i32>,
    after: Option<i32>,
    outcome: RtShadowsOutcome,
}

/// Applies [`raise_rt_shadows`] and reads the field back around it: the pure
/// part of the detour's one log line, so the tests can assert what it saw.
#[cfg(any(windows, test))]
fn seed_rt_shadows(block: &mut [u8], gates: RtShadowsGates) -> RtSeed {
    let before = read_rt_shadows(block);
    let outcome = raise_rt_shadows(block, gates);
    let after = read_rt_shadows(block);
    RtSeed { before, after, outcome }
}

/// Whether every field of [`SIGNATURE`] lies in its documented domain.
fn signature_matches(block: &[u8]) -> bool {
    block.len() == BLOCK_LEN && SIGNATURE.iter().all(|&(at, domain)| domain.holds(block, at))
}

fn u32_at(block: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([block[at], block[at + 1], block[at + 2], block[at + 3]])
}

fn i32_at(block: &[u8], at: usize) -> i32 {
    u32_at(block, at) as i32
}

fn set_i32(block: &mut [u8], at: usize, value: i32) {
    block[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn f32_at(block: &[u8], at: usize) -> f32 {
    f32::from_bits(u32_at(block, at))
}

/// What became of [`install`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Installed {
    /// `LVINUX_TAA_BYPASS`, `LVINUX_RT_SHADOWS` and `LVINUX_RT_LOW_FLOORS`
    /// are all off and `LVINUX_RAY_TRACING` asks for `full` (a mode that
    /// writes the `rt_*` fields would otherwise hook the entry on its own).
    Off,
    /// `LVINUX_KEEP_GAME_TAA` asks for the title's own TAA.
    Keep,
    /// No external upscaler answers, so the title's TAA is the only filter.
    NoUpscaler,
    /// `LVINUX_RT_SHADOWS` is on but `LVINUX_HW_RT` is not: nothing seeded.
    NoHardwareRt,
    /// The entry matched [`ENTRY_HASH`] and the detour is in place; `taa`,
    /// `rt_shadows` and `ray_tracing` say which writes it will make.
    /// `rt_shadows` is false while `ray_tracing` is `off` or `reduced`: the
    /// mode owns `rt_directional_shadows` then, and [`entered`] suppresses
    /// the floor (gimmzy's precedence). The low floors are a fourth,
    /// independent write with its own switch, so a request for them alone
    /// also returns this variant (`rt_shadows` false).
    Hooked { taa: bool, rt_shadows: bool, ray_tracing: bool },
    /// Not installed, with the reason.
    Failed(String),
}

/// Which writes the installed detour makes: set by [`install`], read by
/// [`entered`] (a settings apply may run long after the gates were checked).
#[cfg(windows)]
static TAA_ACTIVE: AtomicBool = AtomicBool::new(false);
#[cfg(windows)]
static RT_SHADOWS_ACTIVE: AtomicBool = AtomicBool::new(false);
#[cfg(windows)]
static RT_LOW_FLOORS_ACTIVE: AtomicBool = AtomicBool::new(false);
/// The switch [`install`] parsed once; a settings apply reads this, never
/// the environment.
#[cfg(windows)]
static RT_MODE: AtomicU8 = AtomicU8::new(RtMode::Full.code());

/// What [`install`] decides from its gates alone, before the entry is
/// touched: which writes the detour will make (`Hooked`), or why no hook is
/// wanted. `Hooked` means the entry should be hooked with those writes; the
/// caller then checks the entry itself. The low floors ride the same hook
/// (`RT_LOW_FLOORS_ACTIVE`), so their switch alone is enough for `Hooked`,
/// and so does a ray-tracing mode other than `full` (the `rt_*` write).
#[cfg(any(windows, test))]
fn decide(taa_gates: Gates, rt_gates: RtShadowsGates, rt_mode: RtMode) -> Installed {
    let taa = taa_gates.enabled && !taa_gates.keep_game_taa && taa_gates.external_upscaler;
    // The name is what [`entered`] will actually do: with the mode off or
    // reduced it owns `rt_directional_shadows`, so the floor does not run
    // (gimmzy's `floor` checks `RT_MODE` first,
    // `crates/larp-hle/src/settings.rs:937-943`). [`rt_shadows_floor`] folds
    // the same two gates for the detour, and
    // `the_ray_tracing_mode_suppresses_the_sun_shadow_floor` keeps them in
    // step.
    let rt_shadows = rt_gates.enabled && rt_gates.hardware_rt && rt_mode == RtMode::Full;
    let ray_tracing = rt_mode.writes();
    if taa || rt_shadows || rt_gates.low_floors || ray_tracing {
        return Installed::Hooked { taa, rt_shadows, ray_tracing };
    }
    if !taa_gates.enabled && !rt_gates.enabled {
        return Installed::Off;
    }
    if taa_gates.enabled && taa_gates.keep_game_taa {
        return Installed::Keep;
    }
    if taa_gates.enabled && !taa_gates.external_upscaler {
        return Installed::NoUpscaler;
    }
    Installed::NoHardwareRt
}

/// Whether [`entered`] applies the sun-shadow floor this apply: its own
/// gates, and a mode that does not own `rt_directional_shadows`. The same
/// precedence as [`decide`], kept pure so the two are tested without the
/// detour's statics and cannot drift apart.
#[cfg(any(windows, test))]
fn rt_shadows_floor(active: bool, mode: RtMode) -> bool {
    active && mode == RtMode::Full
}

/// Turns the entry of `frame_settings_mgr_apply` into a detour that runs
/// [`entered`] before the function body, when the TAA bypass, the
/// ray-traced sun-shadow seed, the low floors, or a ray-tracing mode other
/// than `full` ask for it. Call after the image is mapped and bound, before
/// any title thread runs.
///
/// # Safety
/// `base` is the mapped title image of `size` bytes, nothing of it runs
/// yet, and it stays mapped for the process's life.
#[cfg(windows)]
pub unsafe fn install(base: usize, size: usize, external_upscaler: bool) -> Installed {
    let rt_gates = RtShadowsGates {
        enabled: rt_shadows_asked(),
        hardware_rt: hardware_rt(),
        low_floors: low_floors_asked(),
    };
    let rt_mode = ray_tracing_mode();
    let (taa, rt_shadows, ray_tracing) = match decide(
        Gates { enabled: asked(), keep_game_taa: keep_game_taa(), external_upscaler },
        rt_gates,
        rt_mode,
    ) {
        Installed::Hooked { taa, rt_shadows, ray_tracing } => (taa, rt_shadows, ray_tracing),
        other => return other,
    };
    if APPLY_AT.checked_add(ENTRY_LEN).is_none_or(|end| end > size) {
        return Installed::Failed(format!("the apply entry at {APPLY_AT:#x} lies outside the image"));
    }
    // SAFETY: the caller's contract; `hook_entry_hashed` checks the entry's hash
    // before changing a byte.
    match unsafe {
        crate::callhook::hook_entry_hashed(base + APPLY_AT, PROLOGUE_LEN, ENTRY_LEN, ENTRY_HASH, entered)
    } {
        Ok(()) => {
            TAA_ACTIVE.store(taa, Ordering::Relaxed);
            RT_SHADOWS_ACTIVE.store(rt_shadows, Ordering::Relaxed);
            RT_LOW_FLOORS_ACTIVE.store(rt_gates.low_floors, Ordering::Relaxed);
            RT_MODE.store(rt_mode.code(), Ordering::Relaxed);
            Installed::Hooked { taa, rt_shadows, ray_tracing }
        }
        Err(error) => Installed::Failed(format!("{error:#}")),
    }
}

/// At the entry of `frame_settings_mgr_apply(manager, block, flag)`: the
/// block at `rdx` is the one the title is about to make current.
///
/// # Safety
/// Called by the thunk of [`install`] with the saved registers of the
/// detoured function.
#[cfg(windows)]
unsafe extern "C" fn entered(regs: *mut crate::callhook::Regs) {
    if regs.is_null() {
        return;
    }
    // SAFETY: the thunk's saved registers.
    let block = unsafe { (*regs).rdx } as usize;
    // A settings block is a heap pointer: neither null/low nor above the
    // user-mode range. A wrong pointer is refused before it is read.
    if !(0x1_0000..0x0000_8000_0000_0000).contains(&block) {
        return;
    }
    // SAFETY: `frame_settings_mgr_apply`'s second argument is the settings block
    // it is about to copy over its current one: BLOCK_LEN writable bytes
    // (larp's table, this block and build). `mutate`, `mutate_rt` and
    // `raise_rt_shadows` read only documented field offsets and write only
    // `TAA_AT` (0x4cc), `RT_SHADOWS_AT` (0x588), `RT_LOCAL_SHADOWS_AT`
    // (0x58c), `RT_LOD_LIGHT_SHADOWS_AT` (0x590), `RT_DYNAMIC_SHADOWS_AT`
    // (0x591), `BVH_QUALITY_AT` (0x4f8) and `SOFT_SHADOWS_AT` (0x5ac).
    let bytes = unsafe { std::slice::from_raw_parts_mut(block as *mut u8, BLOCK_LEN) };
    if TAA_ACTIVE.load(Ordering::Relaxed) {
        match mutate(bytes, Gates::ACTIVE) {
            Outcome::Written => {
                static SAID: AtomicBool = AtomicBool::new(false);
                if !SAID.swap(true, Ordering::Relaxed) {
                    tracing::info!(
                        at = %format_args!("{TAA_AT:#x}"),
                        len = 4,
                        stock = TAA_STOCK,
                        "taa bypass: the title's TAA is 0 in the settings block it is about to make current"
                    );
                }
            }
            other => tracing::debug!(?other, "taa bypass: the settings block is left as it is"),
        }
    }
    // The mode's `rt_*` write (`LVINUX_RAY_TRACING`): before the floors, and
    // owning `rt_directional_shadows` while it writes. Gimmzy's `floor`
    // checks `RT_MODE` before the sun-shadow floor
    // (`crates/larp-hle/src/settings.rs:937-943`), so with the mode off or
    // reduced the floor must not raise the field the mode just turned off.
    let rt_mode = RtMode::from_code(RT_MODE.load(Ordering::Relaxed));
    if rt_mode.writes() {
        static SAID: AtomicBool = AtomicBool::new(false);
        let first = !SAID.swap(true, Ordering::Relaxed);
        // Read back only through the documented-field check the write makes:
        // an unrecognized slice is not interpreted at a guessed offset.
        let recognized = bytes.len() == BLOCK_LEN && signature_matches(bytes);
        let before: Option<Vec<(usize, i32)>> =
            recognized.then(|| RT_FIELDS.iter().map(|field| (field.at, field.value(bytes))).collect());
        let outcome = mutate_rt(bytes, rt_mode);
        if first {
            tracing::info!(
                mode = rt_mode.name(),
                outcome = ?outcome,
                at = %format_args!(
                    "{RT_SHADOWS_AT:#x}/{RT_LOCAL_SHADOWS_AT:#x}/{RT_LOD_LIGHT_SHADOWS_AT:#x}/{RT_DYNAMIC_SHADOWS_AT:#x}"
                ),
                before = ?before,
                "ray tracing: the first settings apply after the hook, every rt field read back through the settings-block signature"
            );
        } else if outcome != RtModeOutcome::Written {
            tracing::debug!(?outcome, "ray tracing: the settings block is left as it is");
        }
    }
    let rt_shadows = rt_shadows_floor(RT_SHADOWS_ACTIVE.load(Ordering::Relaxed), rt_mode);
    let low_floors = RT_LOW_FLOORS_ACTIVE.load(Ordering::Relaxed);
    if rt_shadows || low_floors {
        // One line for the first apply after the hook: each field read back
        // through the same documented-field check the write makes, before and
        // after. A run then shows what this build's `+0x4f8`, `+0x588` and
        // `+0x5ac` held, which the offsets alone cannot be trusted to mean
        // (`None`: the slice did not pass the signature, so it was not
        // interpreted). Every apply still seeds; only the lines are once.
        static SAID: AtomicBool = AtomicBool::new(false);
        let first = !SAID.swap(true, Ordering::Relaxed);
        let seed =
            seed_rt_shadows(bytes, RtShadowsGates { enabled: rt_shadows, hardware_rt: rt_shadows, low_floors });
        if first {
            tracing::info!(
                at = %format_args!("{RT_SHADOWS_AT:#x}"),
                len = 4,
                medium = RT_SHADOWS_MIN,
                outcome = ?seed.outcome,
                before = ?seed.before,
                after = ?seed.after,
                "rt shadows: the first settings apply after the hook, the field read back through the settings-block signature"
            );
            if low_floors {
                tracing::info!(
                    bvh = %format_args!("{BVH_QUALITY_AT:#x}"),
                    soft = %format_args!("{SOFT_SHADOWS_AT:#x}"),
                    low = RT_LOW,
                    bvh_value = ?read_field(bytes, BVH_QUALITY_AT),
                    soft_value = ?read_field(bytes, SOFT_SHADOWS_AT),
                    "rt low floors: the first settings apply after the hook, the two fields read back through the settings-block signature (LVINUX_RT_LOW_FLOORS)"
                );
            }
        } else if seed.outcome != RtShadowsOutcome::Written {
            tracing::debug!(?seed.outcome, "rt shadows: the settings block is left as it is");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A synthetic settings block: the documented fields at values every
    /// domain accepts (the defaults larp's table names, written by our own
    /// arithmetic, not read from the title). Every other byte stays zero.
    fn stock() -> [u8; BLOCK_LEN] {
        let mut block = [0u8; BLOCK_LEN];
        put_u32(&mut block, 0x490, 15); // gamma
        put_i32(&mut block, 0x4a0, 2); // directional shadow quality: high
        put_i32(&mut block, 0x4a8, 2); // global illumination quality: high
        put_f32(&mut block, 0x4ac, 3.0); // graphics quality preset: ultra
        put_i32(&mut block, TAA_AT, TAA_STOCK);
        put_i32(&mut block, BVH_QUALITY_AT, 2); // bvh_quality: high, above the low floor
        put_i32(&mut block, SOFT_SHADOWS_AT, 2); // soft shadows: high, above the low floor
        put_i32(&mut block, RT_SHADOWS_AT, 0); // ray-traced sun shadows: Low
        put_i32(&mut block, RT_LOCAL_SHADOWS_AT, 2); // ray-traced local shadows: High
        block[RT_LOD_LIGHT_SHADOWS_AT] = 1; // ray-traced distant lights: on
        block[RT_DYNAMIC_SHADOWS_AT] = 1; // ray-traced moving shadows: on
        block[0x56c] = 1; // motion blur on
        put_i32(&mut block, 0x594, 2); // scaling mode 2/3
        put_u32(&mut block, 0x654, 3840);
        put_u32(&mut block, 0x658, 2160);
        put_u32(&mut block, 0x660, 30);
        put_u32(&mut block, 0x664, 1);
        block
    }

    fn put_u32(block: &mut [u8], at: usize, value: u32) {
        block[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn put_i32(block: &mut [u8], at: usize, value: i32) {
        block[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn put_f32(block: &mut [u8], at: usize, value: f32) {
        block[at..at + 4].copy_from_slice(&value.to_bits().to_le_bytes());
    }

    const ACTIVE: Gates = Gates { enabled: true, keep_game_taa: false, external_upscaler: true };
    const INACTIVE: Gates = Gates { enabled: true, keep_game_taa: false, external_upscaler: false };
    const RT_ON: RtShadowsGates =
        RtShadowsGates { enabled: true, hardware_rt: true, low_floors: false };
    const FLOORS_ON: RtShadowsGates =
        RtShadowsGates { enabled: true, hardware_rt: true, low_floors: true };

    /// The first value outside `domain`.
    fn outside(domain: Domain) -> (usize, [u8; 4]) {
        match domain {
            Domain::U32(_, hi) => (4, (hi + 1).to_le_bytes()),
            Domain::I32(_, hi) => (4, (hi + 1).to_le_bytes()),
            Domain::F32(_, hi) => (4, (hi + 1.0).to_bits().to_le_bytes()),
            Domain::Bool => (1, [2, 0, 0, 0]),
        }
    }

    #[test]
    fn the_signature_accepts_the_documented_block_and_refuses_every_wrong_field() {
        let good = stock();
        assert!(signature_matches(&good), "the synthetic block");
        for &(at, domain) in SIGNATURE {
            let (len, bytes) = outside(domain);
            let mut wrong = good;
            wrong[at..at + len].copy_from_slice(&bytes[..len]);
            assert!(!signature_matches(&wrong), "a wrong field at {at:#x}");
            let before = wrong;
            assert_eq!(mutate(&mut wrong, ACTIVE), Outcome::NotTheBlock, "refused at {at:#x}");
            assert_eq!(wrong, before, "nothing written at {at:#x}");
        }
        assert!(!signature_matches(&[0u8; BLOCK_LEN]), "a blank block");
        assert!(!signature_matches(&good[..BLOCK_LEN - 1]), "a short block");
    }

    #[test]
    fn an_active_upscaler_turns_a_stock_taa_to_zero_and_nothing_else() {
        let before = stock();
        let mut after = before;
        assert_eq!(mutate(&mut after, ACTIVE), Outcome::Written);
        let changed: Vec<usize> = before.iter().zip(&after).enumerate().filter(|(_, (a, b))| a != b).map(|(i, _)| i).collect();
        assert!(
            changed.iter().all(|at| (TAA_AT..TAA_AT + 4).contains(at)),
            "only the taa field may change, changed {changed:x?}"
        );
        assert_eq!(i32_at(&after, TAA_AT), TAA_OFF);
        // The title's own block at apply may already carry the value we wrote.
        let before_second = after;
        assert_eq!(mutate(&mut after, ACTIVE), Outcome::NotStock);
        assert_eq!(after, before_second, "already off");
    }

    #[test]
    fn the_bypass_needs_the_switch_the_upscaler_and_the_stock_value() {
        let before = stock();
        for gates in [
            Gates { enabled: false, ..ACTIVE },
            Gates { keep_game_taa: true, ..ACTIVE },
            INACTIVE,
        ] {
            let mut block = before;
            assert_ne!(mutate(&mut block, gates), Outcome::Written, "{gates:?}");
            assert_eq!(block, before, "byte-identical under {gates:?}");
        }
        for value in [0, 2, -1, 8] {
            let mut block = before;
            put_i32(&mut block, TAA_AT, value);
            let unchanged = block;
            assert_eq!(mutate(&mut block, ACTIVE), Outcome::NotStock, "taa {value}");
            assert_eq!(block, unchanged, "taa {value}");
        }
        let mut short = before[..BLOCK_LEN - 1].to_vec();
        assert_eq!(mutate(&mut short, ACTIVE), Outcome::WrongLength);
        let mut long = before.to_vec();
        long.push(0);
        assert_eq!(mutate(&mut long, ACTIVE), Outcome::WrongLength);
    }

    #[test]
    fn the_rt_shadow_seed_raises_low_to_medium_and_leaves_medium_and_high_alone() {
        let before = stock();
        assert_eq!(i32_at(&before, RT_SHADOWS_AT), 0, "the synthetic block is Low");
        let mut low = before;
        assert_eq!(raise_rt_shadows(&mut low, RT_ON), RtShadowsOutcome::Written);
        assert_eq!(i32_at(&low, RT_SHADOWS_AT), RT_SHADOWS_MIN);
        let changed: Vec<usize> =
            before.iter().zip(&low).enumerate().filter(|(_, (a, b))| a != b).map(|(i, _)| i).collect();
        assert!(
            changed.iter().all(|at| (RT_SHADOWS_AT..RT_SHADOWS_AT + 4).contains(at)),
            "only the rt_directional_shadows field may change, changed {changed:x?}"
        );
        for value in [RT_SHADOWS_MIN, RT_SHADOWS_MIN + 1, RT_SHADOWS_MIN + 2] {
            let mut block = before;
            put_i32(&mut block, RT_SHADOWS_AT, value);
            let unchanged = block;
            assert_eq!(raise_rt_shadows(&mut block, RT_ON), RtShadowsOutcome::NotLow, "value {value}");
            assert_eq!(block, unchanged, "value {value}");
        }
    }

    #[test]
    fn the_rt_shadow_seed_needs_the_switch_and_hardware_ray_tracing() {
        let before = stock();
        for gates in [
            RtShadowsGates { enabled: false, hardware_rt: true, low_floors: false },
            RtShadowsGates { enabled: true, hardware_rt: false, low_floors: false },
            RtShadowsGates { enabled: false, hardware_rt: false, low_floors: false },
        ] {
            let mut block = before;
            assert_ne!(raise_rt_shadows(&mut block, gates), RtShadowsOutcome::Written, "{gates:?}");
            assert_eq!(block, before, "byte-identical under {gates:?}");
        }
        let mut short = before[..BLOCK_LEN - 1].to_vec();
        assert_eq!(raise_rt_shadows(&mut short, RT_ON), RtShadowsOutcome::WrongLength);
        let mut blank = [0u8; BLOCK_LEN];
        assert_eq!(raise_rt_shadows(&mut blank, RT_ON), RtShadowsOutcome::NotTheBlock, "not a settings block");
    }

    /// With the low-floors switch on, both defaults drop to Low and the
    /// sun-shadow Medium floor still applies: one function, one block check.
    #[test]
    fn the_low_floors_lower_both_fields_and_keep_the_sun_shadow_floor() {
        let before = stock();
        assert_eq!(i32_at(&before, BVH_QUALITY_AT), 2, "the synthetic block is High");
        assert_eq!(i32_at(&before, SOFT_SHADOWS_AT), 2, "the synthetic block is High");
        assert_eq!(i32_at(&before, RT_SHADOWS_AT), 0, "the synthetic block is Low");
        let mut after = before;
        assert_eq!(raise_rt_shadows(&mut after, FLOORS_ON), RtShadowsOutcome::Written);
        assert_eq!(i32_at(&after, BVH_QUALITY_AT), RT_LOW);
        assert_eq!(i32_at(&after, SOFT_SHADOWS_AT), RT_LOW);
        assert_eq!(i32_at(&after, RT_SHADOWS_AT), RT_SHADOWS_MIN, "the Medium floor still applies");
        let changed: Vec<usize> =
            before.iter().zip(&after).enumerate().filter(|(_, (a, b))| a != b).map(|(i, _)| i).collect();
        assert!(
            changed.iter().all(|at| (BVH_QUALITY_AT..BVH_QUALITY_AT + 4).contains(at)
                || (SOFT_SHADOWS_AT..SOFT_SHADOWS_AT + 4).contains(at)
                || (RT_SHADOWS_AT..RT_SHADOWS_AT + 4).contains(at)),
            "only the three floor fields may change, changed {changed:x?}"
        );
    }

    /// The two fields are untouched when their switch is off, whether or not
    /// the sun-shadow floor runs.
    #[test]
    fn the_low_floors_need_their_switch() {
        let before = stock();
        // The sun-shadow floor alone: only 0x588 changes.
        let mut block = before;
        assert_eq!(raise_rt_shadows(&mut block, RT_ON), RtShadowsOutcome::Written);
        assert_eq!(i32_at(&block, BVH_QUALITY_AT), 2, "bvh_quality untouched");
        assert_eq!(i32_at(&block, SOFT_SHADOWS_AT), 2, "soft shadows untouched");
        // Neither switch: byte-identical.
        let mut block = before;
        assert_eq!(
            raise_rt_shadows(
                &mut block,
                RtShadowsGates { enabled: false, hardware_rt: false, low_floors: false }
            ),
            RtShadowsOutcome::Off
        );
        assert_eq!(block, before);
    }

    /// Gimmzy's condition is `title > 0` (`crates/larp-hle/src/settings.rs:946`):
    /// a value above Low is lowered, zero stays Low, and a negative sentinel
    /// ("not set", accepted by the domain check) is left alone. The low
    /// floors' own switch is enough; hardware ray tracing is not needed for
    /// these two.
    #[test]
    fn the_low_floors_lower_only_values_above_low() {
        for (bvh, soft, written) in [
            (0, 0, false),
            (-1, -1, false),
            (-1, 3, true),
            (0, 2, true),
            (4, 5, true), // Custom/Special levels are above Low too
        ] {
            let mut block = stock();
            put_i32(&mut block, BVH_QUALITY_AT, bvh);
            put_i32(&mut block, SOFT_SHADOWS_AT, soft);
            let gates = RtShadowsGates { enabled: false, hardware_rt: false, low_floors: true };
            let outcome = raise_rt_shadows(&mut block, gates);
            if written {
                assert_eq!(outcome, RtShadowsOutcome::Written, "bvh {bvh}, soft {soft}");
            } else {
                assert_eq!(outcome, RtShadowsOutcome::NotLow, "bvh {bvh}, soft {soft}");
            }
            assert_eq!(i32_at(&block, BVH_QUALITY_AT), if bvh > 0 { RT_LOW } else { bvh }, "bvh {bvh}");
            assert_eq!(i32_at(&block, SOFT_SHADOWS_AT), if soft > 0 { RT_LOW } else { soft }, "soft {soft}");
            assert_eq!(i32_at(&block, RT_SHADOWS_AT), 0, "no sun-shadow write without its gates");
        }
    }

    /// A slice the documented-field check refuses is refused exactly as
    /// before: wrong length, not a settings block, or one of the fields the
    /// floors write outside its domain. Nothing is written.
    #[test]
    fn the_low_floors_refuse_what_the_signature_refuses() {
        let before = stock();
        let mut short = before[..BLOCK_LEN - 1].to_vec();
        assert_eq!(raise_rt_shadows(&mut short, FLOORS_ON), RtShadowsOutcome::WrongLength);
        let mut blank = [0u8; BLOCK_LEN];
        assert_eq!(raise_rt_shadows(&mut blank, FLOORS_ON), RtShadowsOutcome::NotTheBlock);
        for at in [0x594, BVH_QUALITY_AT, SOFT_SHADOWS_AT] {
            let mut wrong = before;
            put_i32(&mut wrong, at, 99);
            let unchanged = wrong;
            assert_eq!(raise_rt_shadows(&mut wrong, FLOORS_ON), RtShadowsOutcome::NotTheBlock, "at {at:#x}");
            assert_eq!(wrong, unchanged, "nothing written at {at:#x}");
        }
    }

    /// The low-floors switch is exactly `1` (trimmed), like the sun-shadow
    /// one; anything else, including unset, leaves the two defaults as the
    /// player left them.
    #[test]
    fn the_low_floor_switch_is_exactly_one() {
        // SAFETY: the only test in this binary that touches this variable.
        unsafe { std::env::set_var("LVINUX_RT_LOW_FLOORS", "1") };
        assert!(low_floors_asked());
        // SAFETY: as above.
        unsafe { std::env::set_var("LVINUX_RT_LOW_FLOORS", " 1 ") };
        assert!(low_floors_asked(), "trimmed");
        for value in ["", "0", "2", "true", "on", "yes"] {
            // SAFETY: as above.
            unsafe { std::env::set_var("LVINUX_RT_LOW_FLOORS", value) };
            assert!(!low_floors_asked(), "{value}");
        }
        // SAFETY: as above.
        unsafe { std::env::remove_var("LVINUX_RT_LOW_FLOORS") };
        assert!(!low_floors_asked(), "unset");
    }

    /// The mode's table: `off` zeroes every `rt_*` field, `reduced` every
    /// `rt_*_shadows` one (all four in this build's table), `full` nothing.
    /// The synthetic block starts with all four above off, so each mode's
    /// write is visible; nothing outside the four fields changes, and a
    /// second pass rewrites nothing.
    #[test]
    fn the_ray_tracing_modes_write_exactly_their_fields() {
        let mut before = stock();
        put_i32(&mut before, RT_SHADOWS_AT, 2); // High
        put_i32(&mut before, RT_LOCAL_SHADOWS_AT, 3); // Ultra
        before[RT_LOD_LIGHT_SHADOWS_AT] = 1;
        before[RT_DYNAMIC_SHADOWS_AT] = 1;

        // full: nothing written, whatever the fields hold.
        let mut full = before;
        assert_eq!(mutate_rt(&mut full, RtMode::Full), RtModeOutcome::Full);
        assert_eq!(full, before, "full leaves the block as the title has it");

        for mode in [RtMode::Off, RtMode::Reduced] {
            let mut after = before;
            assert_eq!(mutate_rt(&mut after, mode), RtModeOutcome::Written, "{mode:?}");
            for field in RT_FIELDS {
                assert_eq!(field.value(&after), 0, "{mode:?}: the field at {:#x}", field.at);
            }
            // Off and reduced are the same write in this build: every rt_*
            // field of the table ends in `_shadows`; the table's two other
            // rt_* keys are Switch environment variables, not block fields.
            let changed: Vec<usize> = before
                .iter()
                .zip(&after)
                .enumerate()
                .filter(|(_, (a, b))| a != b)
                .map(|(i, _)| i)
                .collect();
            assert!(
                changed.iter().all(|at| RT_FIELDS.iter().any(|f| (f.at..f.at + f.len()).contains(at))),
                "{mode:?}: only the rt fields may change, changed {changed:x?}"
            );
            // Compare-then-write: a block already off is not rewritten.
            let once = after;
            assert_eq!(mutate_rt(&mut after, mode), RtModeOutcome::AlreadyOff, "{mode:?}");
            assert_eq!(after, once, "{mode:?}: the second pass writes nothing");
        }
    }

    /// A value the documented-field check does not expect is never
    /// overwritten: the whole block is refused and left byte-identical, for
    /// each field the mode writes and for a non-rt field.
    #[test]
    fn the_ray_tracing_write_refuses_a_block_it_does_not_expect() {
        let before = stock();
        for (at, kind) in [
            (RT_SHADOWS_AT, RtKind::I32),
            (RT_LOCAL_SHADOWS_AT, RtKind::I32),
            (RT_LOD_LIGHT_SHADOWS_AT, RtKind::Bool),
            (RT_DYNAMIC_SHADOWS_AT, RtKind::Bool),
        ] {
            let mut wrong = before;
            match kind {
                RtKind::I32 => put_i32(&mut wrong, at, 99),
                RtKind::Bool => wrong[at] = 2,
            }
            let unchanged = wrong;
            assert_eq!(mutate_rt(&mut wrong, RtMode::Off), RtModeOutcome::NotTheBlock, "at {at:#x}");
            assert_eq!(wrong, unchanged, "nothing written at {at:#x}");
        }
        // A documented field outside the list (the fullscreen width) refuses
        // the block the same way.
        let mut wrong = before;
        put_u32(&mut wrong, 0x654, 99999);
        let unchanged = wrong;
        assert_eq!(mutate_rt(&mut wrong, RtMode::Off), RtModeOutcome::NotTheBlock);
        assert_eq!(wrong, unchanged);
        // Length: not a settings block either; nothing written.
        let mut short = before[..BLOCK_LEN - 1].to_vec();
        let unchanged = short.clone();
        assert_eq!(mutate_rt(&mut short, RtMode::Off), RtModeOutcome::WrongLength);
        assert_eq!(short, unchanged);
        // full writes nothing even on a block that is not recognized.
        let mut blank = [0u8; BLOCK_LEN];
        assert_eq!(mutate_rt(&mut blank, RtMode::Full), RtModeOutcome::Full);
        assert_eq!(blank, [0u8; BLOCK_LEN]);
    }

    /// The switch's mapping: `off`/`0`, `reduced`/`1`, `full`/`2`, any case
    /// and trimmed; anything else (unset, empty, a typo) is `full`, the
    /// default of no writes.
    #[test]
    fn the_ray_tracing_switch_is_off_reduced_or_full() {
        for value in ["off", " OFF ", "0"] {
            assert_eq!(parse_rt_mode(Some(value)), RtMode::Off, "{value:?}");
        }
        for value in ["reduced", "REDUCED", " reduce ", "1"] {
            assert_eq!(parse_rt_mode(Some(value)), RtMode::Reduced, "{value:?}");
        }
        for value in ["full", "Full", "2"] {
            assert_eq!(parse_rt_mode(Some(value)), RtMode::Full, "{value:?}");
        }
        for value in [None, Some(""), Some("on"), Some("true"), Some("ultra"), Some("3")] {
            assert_eq!(parse_rt_mode(value), RtMode::Full, "{value:?}");
        }
        assert_eq!(RtMode::from_code(RtMode::Off.code()), RtMode::Off);
        assert_eq!(RtMode::from_code(RtMode::Reduced.code()), RtMode::Reduced);
        assert_eq!(RtMode::from_code(RtMode::Full.code()), RtMode::Full);
    }

    /// The read-back the first apply logs: a sentinel seeded at the field is
    /// observed before the write and the written value after it. The
    /// sentinel is `-1` (inside the field's domain, so the block stays
    /// recognized, but held by no other field of the synthetic block), and
    /// the read goes through the signature, so a wrong offset or a read on an
    /// unrecognized slice is caught, not reported as a value.
    #[test]
    fn a_sentinel_at_the_rt_field_is_observed_before_and_after_the_seed() {
        const SENTINEL: i32 = -1;
        let mut block = stock();
        put_i32(&mut block, RT_SHADOWS_AT, SENTINEL);
        assert_eq!(read_rt_shadows(&block), Some(SENTINEL), "the sentinel is read back");

        let seed = seed_rt_shadows(&mut block, RT_ON);
        assert_eq!(seed.outcome, RtShadowsOutcome::Written);
        assert_eq!(seed.before, Some(SENTINEL), "the sentinel is observed before the write");
        assert_eq!(seed.after, Some(RT_SHADOWS_MIN), "the written value is observed after it");
        assert_eq!(i32_at(&block, RT_SHADOWS_AT), RT_SHADOWS_MIN);

        // An unrecognized slice is not interpreted: the read-back reports an
        // absent value, and the seed leaves it byte-identical.
        let mut wrong = block;
        put_i32(&mut wrong, 0x594, 99); // scalingMode outside its domain
        put_i32(&mut wrong, RT_SHADOWS_AT, SENTINEL);
        let unchanged = wrong;
        assert_eq!(read_rt_shadows(&wrong), None, "not a settings block");
        let seed = seed_rt_shadows(&mut wrong, RT_ON);
        assert_eq!(seed.outcome, RtShadowsOutcome::NotTheBlock);
        assert_eq!((seed.before, seed.after), (None, None));
        assert_eq!(wrong, unchanged, "nothing written, nothing interpreted");
    }

    /// `install`'s decision, before the entry is checked: the RT switch
    /// without hardware ray tracing is refused with its own reason (nothing
    /// hooked), a run without the RT switch seeds nothing, and each write is
    /// named separately so `run.rs` prints exactly what the detour does.
    #[test]
    fn the_install_decision_names_each_write_and_its_gate() {
        let taa_off = Gates { enabled: false, keep_game_taa: false, external_upscaler: true };
        let taa_on = Gates { enabled: true, keep_game_taa: false, external_upscaler: true };
        let keep = Gates { keep_game_taa: true, ..taa_on };
        let no_upscaler = Gates { external_upscaler: false, ..taa_on };
        let rt_off = RtShadowsGates { enabled: false, hardware_rt: true, low_floors: false };
        let rt_on = RT_ON;
        let rt_no_hw = RtShadowsGates { enabled: true, hardware_rt: false, low_floors: false };
        let full = RtMode::Full;

        // LVINUX_RT_SHADOWS unset: nothing is seeded, whatever the hardware.
        assert_eq!(decide(taa_off, rt_off, full), Installed::Off);
        // Asked without hardware ray tracing: refused before the hook.
        assert_eq!(decide(taa_off, rt_no_hw, full), Installed::NoHardwareRt);
        // Each write named on its own; keeping the title's TAA leaves only
        // the RT write, and an absent upscaler leaves only the RT write too.
        assert_eq!(
            decide(taa_on, rt_on, full),
            Installed::Hooked { taa: true, rt_shadows: true, ray_tracing: false }
        );
        assert_eq!(
            decide(taa_on, rt_off, full),
            Installed::Hooked { taa: true, rt_shadows: false, ray_tracing: false }
        );
        assert_eq!(
            decide(taa_off, rt_on, full),
            Installed::Hooked { taa: false, rt_shadows: true, ray_tracing: false }
        );
        assert_eq!(
            decide(keep, rt_on, full),
            Installed::Hooked { taa: false, rt_shadows: true, ray_tracing: false }
        );
        assert_eq!(
            decide(no_upscaler, rt_on, full),
            Installed::Hooked { taa: false, rt_shadows: true, ray_tracing: false }
        );
        // The TAA-only reasons survive an RT request that cannot seed.
        assert_eq!(decide(keep, rt_no_hw, full), Installed::Keep);
        assert_eq!(decide(no_upscaler, rt_off, full), Installed::NoUpscaler);
        // The low floors' own switch installs the hook even when neither of
        // the two older writes will act: it rides the same detour. With the
        // floors asked, an RT switch without hardware ray tracing still
        // installs (the floors are the write that will act).
        let floors_only = RtShadowsGates { enabled: false, hardware_rt: false, low_floors: true };
        let rt_no_hw_floors = RtShadowsGates { enabled: true, hardware_rt: false, low_floors: true };
        assert_eq!(
            decide(taa_off, floors_only, full),
            Installed::Hooked { taa: false, rt_shadows: false, ray_tracing: false }
        );
        assert_eq!(
            decide(taa_on, floors_only, full),
            Installed::Hooked { taa: true, rt_shadows: false, ray_tracing: false }
        );
        assert_eq!(
            decide(taa_off, rt_no_hw_floors, full),
            Installed::Hooked { taa: false, rt_shadows: false, ray_tracing: false }
        );
        assert_eq!(
            decide(taa_on, rt_no_hw_floors, full),
            Installed::Hooked { taa: true, rt_shadows: false, ray_tracing: false }
        );
        // A mode other than full installs the hook on its own, names its
        // write, and needs neither the RT switch nor its hardware gate: the
        // `rt_*` fields are the title's own settings block fields.
        assert_eq!(
            decide(taa_off, rt_off, RtMode::Off),
            Installed::Hooked { taa: false, rt_shadows: false, ray_tracing: true }
        );
        assert_eq!(
            decide(taa_off, rt_no_hw, RtMode::Reduced),
            Installed::Hooked { taa: false, rt_shadows: false, ray_tracing: true }
        );
        // With the mode off or reduced the floor does not run: the mode owns
        // `rt_directional_shadows`, so `decide` names `rt_shadows` false
        // even with both RT gates on -- the same answer `entered` acts on.
        assert_eq!(
            decide(taa_on, rt_on, RtMode::Off),
            Installed::Hooked { taa: true, rt_shadows: false, ray_tracing: true }
        );
        assert_eq!(
            decide(taa_on, rt_on, RtMode::Reduced),
            Installed::Hooked { taa: true, rt_shadows: false, ray_tracing: true }
        );
    }

    /// The mode owns `rt_directional_shadows`: while it is `off` or
    /// `reduced`, the sun-shadow floor does not run, even with both of its
    /// own gates on. Deleting the mode check in [`rt_shadows_floor`] turns
    /// the two `!` assertions red.
    #[test]
    fn the_ray_tracing_mode_suppresses_the_sun_shadow_floor() {
        assert!(rt_shadows_floor(true, RtMode::Full), "full leaves the floor its own gates");
        assert!(
            !rt_shadows_floor(true, RtMode::Off),
            "off owns rt_directional_shadows, so the floor must not raise it"
        );
        assert!(
            !rt_shadows_floor(true, RtMode::Reduced),
            "reduced owns the shadow fields, so the floor must not raise one"
        );
        assert!(!rt_shadows_floor(false, RtMode::Full), "the floor's own gates still decide");
    }

    #[test]
    fn the_switches_are_exactly_the_documented_values() {
        assert!(parse_switch("1"));
        assert!(parse_switch(" 1 "));
        for value in ["", "0", "2", "true", "on", "yes"] {
            assert!(!parse_switch(value), "{value}");
        }
        for value in ["1", "true", "TRUE", " on ", "yes", "Yes"] {
            assert!(parse_keep(value), "{value}");
        }
        for value in ["", "0", "2", "off", "no", "false"] {
            assert!(!parse_keep(value), "{value}");
        }
    }

    /// The entry hook's hash gate: a wrong hash changes nothing; the right
    /// one places the detour, which sees the arguments and replays the
    /// entry. The bytes and prologue are our own instructions.
    #[cfg(windows)]
    #[test]
    fn a_hashed_entry_hook_refuses_a_wrong_hash_and_sees_the_arguments() {
        use std::sync::atomic::{AtomicU64, Ordering};
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
        };

        static RCX: AtomicU64 = AtomicU64::new(0);
        static RDX: AtomicU64 = AtomicU64::new(0);

        unsafe extern "C" fn before(regs: *mut crate::callhook::Regs) {
            // SAFETY: the thunk's saved registers.
            let saved = unsafe { *regs };
            RCX.store(saved.rcx, Ordering::Relaxed);
            RDX.store(saved.rdx, Ordering::Relaxed);
        }

        // push rbp, rbx, rsi, rdi, r12, r13, r14, r15: 12 bytes, whole
        // instructions, position independent.
        let prologue = [0x55, 0x53, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57];
        let mut code = prologue.to_vec();
        code.extend([0xB8, 42, 0, 0, 0]); // mov eax, 42
        code.extend([0x41, 0x5F, 0x41, 0x5E, 0x41, 0x5D, 0x41, 0x5C, 0x5F, 0x5E, 0x5B, 0x5D]); // pops
        code.push(0xC3); // ret
        // SAFETY: a fresh page of our own, written and run inside it.
        let place = unsafe {
            VirtualAlloc(std::ptr::null(), 0x1000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as *mut u8
        };
        assert!(!place.is_null());
        // SAFETY: the fresh page is ours.
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), place, code.len()) };

        let wrong = blake3::hash(b"not this entry").to_hex().to_string();
        // SAFETY: our page, not running.
        assert!(
            unsafe { crate::callhook::hook_entry_hashed(place as usize, prologue.len(), code.len(), &wrong, before) }
                .is_err()
        );
        // SAFETY: our page, unchanged by the refusal.
        assert_eq!(unsafe { std::slice::from_raw_parts(place, prologue.len()) }, &prologue);

        let right = blake3::hash(&code).to_hex().to_string();
        // SAFETY: our page, not running.
        unsafe {
            crate::callhook::hook_entry_hashed(place as usize, prologue.len(), code.len(), &right, before)
        }
        .unwrap();
        // SAFETY: the page holds the entry and its body; the detour replays the entry.
        let f: extern "C" fn(u64, u64) -> u32 = unsafe { std::mem::transmute(place) };
        assert_eq!(f(7, 9), 42);
        assert_eq!((RCX.load(Ordering::Relaxed), RDX.load(Ordering::Relaxed)), (7, 9));
        // SAFETY: our page, no longer needed.
        unsafe { VirtualFree(place.cast(), 0, MEM_RELEASE) };
    }
}
