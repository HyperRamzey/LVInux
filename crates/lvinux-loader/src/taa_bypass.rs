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

use std::sync::atomic::{AtomicBool, Ordering};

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
const SIGNATURE: &[(usize, Domain)] = &[
    (0x490, Domain::U32(0, 100)),   // graphics.gamma, default 15 of 0..=30
    (0x4a0, Domain::I32(-1, 8)),    // directional shadow quality, enum 0..=5
    (0x4a8, Domain::I32(-1, 8)),    // global illumination quality, enum 0..=5
    (0x4ac, Domain::F32(-1.0, 8.0)), // graphics quality preset
    (TAA_AT, Domain::I32(-1, 8)),   // graphics.taa, stock 1 of 0..=2
    (0x56c, Domain::Bool),          // advancedGraphics.motionBlur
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

fn f32_at(block: &[u8], at: usize) -> f32 {
    f32::from_bits(u32_at(block, at))
}

/// What became of [`install`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Installed {
    /// `LVINUX_TAA_BYPASS` is not on.
    Off,
    /// `LVINUX_KEEP_GAME_TAA` asks for the title's own TAA.
    Keep,
    /// No external upscaler answers, so the title's TAA is the only filter.
    NoUpscaler,
    /// The entry matched [`ENTRY_HASH`] and the detour is in place.
    Hooked,
    /// Not installed, with the reason.
    Failed(String),
}

/// Turns the entry of `frame_settings_mgr_apply` into a detour that runs
/// [`entered`] before the function body. Call after the image is mapped and
/// bound, before any title thread runs.
///
/// # Safety
/// `base` is the mapped title image of `size` bytes, nothing of it runs
/// yet, and it stays mapped for the process's life.
#[cfg(windows)]
pub unsafe fn install(base: usize, size: usize, external_upscaler: bool) -> Installed {
    if !asked() {
        return Installed::Off;
    }
    if keep_game_taa() {
        return Installed::Keep;
    }
    if !external_upscaler {
        return Installed::NoUpscaler;
    }
    if APPLY_AT.checked_add(ENTRY_LEN).is_none_or(|end| end > size) {
        return Installed::Failed(format!("the apply entry at {APPLY_AT:#x} lies outside the image"));
    }
    // SAFETY: the caller's contract; `hook_entry_hashed` checks the entry's hash
    // before changing a byte.
    match unsafe {
        crate::callhook::hook_entry_hashed(base + APPLY_AT, PROLOGUE_LEN, ENTRY_LEN, ENTRY_HASH, entered)
    } {
        Ok(()) => Installed::Hooked,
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
    // (larp's table, this block and build). `mutate` reads only documented
    // field offsets and writes only `TAA_AT`.
    let bytes = unsafe { std::slice::from_raw_parts_mut(block as *mut u8, BLOCK_LEN) };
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
