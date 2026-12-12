//! The title's first-person view (`LVINUX_FIRST_PERSON=1`, off by default),
//! ported in behaviour from the Gimmzy fork's `larp-hle/src/firstperson.rs`
//! (VIctory/larp `crates/larp-hle/src/firstperson.rs`, `FirstPerson` in its
//! `larp-game/src/hooks.rs` for the same build, `b99f876b…`).
//!
//! No control of the title's reaches that view: not the settings' row, not
//! the menu, not F7. The title's own test for it is true when its view mode
//! is 2, and its camera selector then picks the first-person camera. While
//! the option is on, the mode is kept at 2 from the selector's entry
//! ([`selecting`], which runs on the title's camera thread); switched off,
//! the value found there is put back. A short black cut, as when the title
//! changes view. `apps/larp` `hooks.rs` `first_person` is the fork's wiring;
//! its `settings.rs:246` only turns the option on and off, which the
//! environment does here.
//!
//! The selector's arguments are not known, and are not needed: the entry
//! hook ([`crate::callhook::hook_entry_hashed`]) keeps every register and
//! the stack, runs [`before_selector`] with them saved, then replays the
//! seven displacement bytes and jumps on. The routine reads the live object
//! through the title's own accessor (`VIEW_STATE_AT`, no arguments) and
//! hands the u32 at `VIEW_MODE_AT` to [`selecting`].
//!
//! Policy: this repository never keeps the title's bytes
//! (`docs/asset-policy.md`). The selector's entry is pinned by image offset,
//! window length and the BLAKE3-64 of the window (the fork's own seven
//! expected bytes, hashed). A build whose window differs is left
//! byte-identical; the only bytes written are our jump.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// The view mode whose test makes the title pick its first-person camera.
const FIRST_PERSON: u32 = 2;

static ON: AtomicBool = AtomicBool::new(false);
/// The mode is ours, and what the title's was.
static HELD: AtomicBool = AtomicBool::new(false);
static SAVED: AtomicU32 = AtomicU32::new(0);

/// The option's value.
pub fn set(on: bool) {
    ON.store(on, Ordering::Release);
}

/// Whether the option is on.
pub fn on() -> bool {
    ON.load(Ordering::Acquire)
}

/// At the entry of the title's camera selector: the view mode at `mode` is
/// made first person while the option is on, and the title's own again once
/// it is off.
///
/// # Safety
/// `mode` is the title's view mode, readable and writable, on the thread
/// that selects the camera.
pub unsafe fn selecting(mode: *mut u32) {
    // SAFETY: the caller's view mode.
    let now = unsafe { mode.read_unaligned() };
    if on() {
        if now != FIRST_PERSON {
            if !HELD.swap(true, Ordering::Relaxed) {
                SAVED.store(now, Ordering::Relaxed);
            }
            // SAFETY: as above.
            unsafe { mode.write_unaligned(FIRST_PERSON) };
        }
    } else if HELD.swap(false, Ordering::Relaxed) {
        // SAFETY: as above.
        unsafe { mode.write_unaligned(SAVED.load(Ordering::Relaxed)) };
    }
}

/// Image offset of the camera selector (the fork's `FirstPerson::select.rva`).
pub const SELECT_AT: usize = 0x83_17a0;
/// The selector's opening pushes, whole instructions: the window checked
/// and the bytes the entry hook's jump displaces (`41 57 41 56 56 57 53`:
/// push r15, r14, rsi, rdi, rbx), seven bytes. None is a relative branch.
pub const SELECT_LEN: usize = 7;
/// BLAKE3 (lowercase hex) of those seven bytes in the retail build.
pub const SELECT_HASH: &str = "784017362c961645f282c159e5ca7b2656bce3f857e793ed22d4cb0186bc87b9";
/// Image offset of the title's accessor (no arguments) of the object that
/// holds the view mode (the fork's `FirstPerson::view_state`).
pub const VIEW_STATE_AT: usize = 0x507_3c20;
/// The u32 view mode's offset in that object (the fork's `view_mode_at`).
pub const VIEW_MODE_AT: usize = 0x98;

/// `LVINUX_FIRST_PERSON=1` (trimmed) turns the option on; anything else,
/// including unset, leaves the title's selector alone.
pub fn asked() -> bool {
    std::env::var("LVINUX_FIRST_PERSON").is_ok_and(|value| value.trim() == "1")
}

/// What [`install`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Installed {
    /// The switch is off; the title's selector is not touched.
    Off,
    /// The selector's entry matched its pin and the hook is in place.
    Hooked,
    /// Nothing was placed, with the reason (a window that differs, an
    /// offset outside the image, or a hook that could not be made).
    Failed(String),
}

/// The title's base, for [`before_selector`].
#[cfg(windows)]
static BASE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

/// At the entry of the camera selector: reads the view mode through the
/// title's accessor and gives it to [`selecting`]. The selector's own
/// registers, flags and xmm0-5 are saved by the thunk around this call and
/// restored before its prologue runs.
///
/// # Safety
/// Called by the thunk of [`install`] with the saved registers of the
/// detoured entry, on the title's camera thread.
#[cfg(windows)]
unsafe extern "C" fn before_selector(_regs: *mut crate::callhook::Regs) {
    let Some(&base) = BASE.get() else { return };
    type Accessor = extern "system" fn() -> usize;
    // SAFETY: the title's own accessor at the offset the table pins to this
    // exact image, which takes no arguments; called on the camera thread as
    // the title calls it.
    let state = unsafe { std::mem::transmute::<usize, Accessor>(base + VIEW_STATE_AT)() };
    if state == 0 {
        return;
    }
    // SAFETY: the live object whose view mode the title's own test reads
    // (`FirstPerson::view_state` + `view_mode_at`, this build).
    unsafe { selecting((state + VIEW_MODE_AT) as *mut u32) };
}

/// Hooks the title's camera selector when `asked`, after checking that its
/// entry is the retail build's. Call after the image is mapped and bound,
/// before any title thread runs.
///
/// # Safety
/// `base` is the mapped title image of `size` bytes, nothing of it runs
/// yet, and it stays mapped for the process's life.
#[cfg(windows)]
pub unsafe fn install(base: usize, size: usize, asked: bool) -> Installed {
    set(asked);
    if !asked {
        return Installed::Off;
    }
    let select_end = SELECT_AT.saturating_add(SELECT_LEN);
    if select_end > size || VIEW_STATE_AT >= size {
        return Installed::Failed(format!(
            "LVINUX_FIRST_PERSON left out: the selector at title+{SELECT_AT:#x} or its accessor at \
             title+{VIEW_STATE_AT:#x} lies outside this image"
        ));
    }
    let _ = BASE.set(base);
    // SAFETY: the caller's contract; `hook_entry_hashed` hashes the pinned
    // window and changes nothing unless it matches.
    match unsafe {
        crate::callhook::hook_entry_hashed(base + SELECT_AT, SELECT_LEN, SELECT_LEN, SELECT_HASH, before_selector)
    } {
        Ok(()) => Installed::Hooked,
        Err(error) => Installed::Failed(format!(
            "LVINUX_FIRST_PERSON left out: the title's bytes are not the ones expected (another build?): {error:#}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The fork's test, in behaviour (`larp-hle/src/firstperson.rs`): the
    /// hold, the one remembered title value, and the give-back. A second
    /// look must not take 2 for the title's mode.
    #[test]
    fn holds_first_person_and_gives_the_titles_mode_back() {
        let mut mode = 1u32;
        // SAFETY: a u32 of the test's own.
        let mut select = || unsafe {
            selecting(&mut mode);
            mode
        };
        assert_eq!(select(), 1);
        set(true);
        assert_eq!(select(), FIRST_PERSON);
        // Held: a second look does not take 2 for the title's mode.
        assert_eq!(select(), FIRST_PERSON);
        set(false);
        assert_eq!(select(), 1);
        assert_eq!(select(), 1);
    }
}
