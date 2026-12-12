//! Two of ZiZc3's VI-Patch effects (github.com/ZiZc3/VI-Patch), as Darner
//! ports them (`darner-loader`'s `vi_patch`, GPL-3.0): no vignette when
//! aiming or moving fast (`LVINUX_NO_AIM_VIGNETTE=1`) and no lens flare
//! (`LVINUX_NO_LENS_FLARE=1`). Each is off without its switch, and each is
//! left alone -- said so -- when the title's bytes are not the ones the
//! retail build has.
//!
//! The fork's implementation is `apps/larp/src/effects.rs`. What the title
//! does (`game_scarlett_master.exe` 1.0.2.1, image offsets): `+0x496970`
//! applies the exposure spot meter's modifiers by the camera's state,
//! `SPOTMETER_aiming` when aiming and `SPOTMETER_fast` when moving fast.
//! Both bring a black vignette and move the spot the exposure is metered on.
//! Both blocks are skipped: the `jne` that guards each becomes a `jmp`
//! (`+0x496aaf` is the aiming block's window, its `jne` at `+0x496ab6`;
//! `+0x496b47` the fast one's, its `jne` at `+0x496b51`).
//!
//! Lens flare: `+0x494db0` runs the frame's post-effect modifiers, and at
//! `+0x494dc4` (`mov rcx, [rip+...]` then a `call` at `+0x494dcb`) calls
//! `+0x494eb0`, performance mode's. The fork replaces that call with a shim:
//! it makes the same call, then finds `PhotoMode_LensFlaresMin`
//! (`postfx_lens_flares_intensity` 0; joaat `0x17e9_ad94`) in the modifier
//! set at `+0xab468c0` through `+0x494d20` (`find(set, hash)`) and applies it
//! at full strength (1.0) through `+0x52a9890` (`apply(modifier, 1.0, -1)`),
//! every frame. This tree takes the call's return with
//! [`crate::callhook::after_stub`] instead of replacing the call: the slot
//! function runs first and our tail routine applies the modifier after it,
//! the same order the fork's shim has, with the title's registers untouched.
//!
//! Policy: this repository never keeps the title's bytes (`docs/asset-policy.md`),
//! so the fork's expected byte arrays are not embedded here. Each site is
//! pinned by image offset, window length and the BLAKE3-64 of the window
//! (the same shape as [`crate::taa_bypass`]'s entry hash): the mapped bytes
//! are hashed and compared before anything is written, and a build whose
//! window differs is left byte-identical. What is written is our own patch
//! bytes -- the `jmp` opcode over the `jne`, and the new `call rel32` to a
//! thunk of ours -- never the title's code. The lens flare's shim is code of
//! ours too; only the offsets, the window hashes and the joaat constant are
//! pinned.

#[cfg(windows)]
use std::sync::OnceLock;

/// One pinned window of the title's code: where it starts, how long it is,
/// and the BLAKE3 (lowercase hex) of its bytes. No bytes are kept here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Site {
    pub at: usize,
    pub len: usize,
    pub hash: &'static str,
}

/// `SPOTMETER_aiming`'s block (`cmp byte [rip+...], 1 ; jne +27h`): nine
/// bytes, the `jne` at the second-to-last (`+0x496ab6`).
pub const AIM: Site =
    Site { at: 0x49_6aaf, len: 9, hash: "7f16669988274bd92a8eba8bf88d8d9d5cfc3393356bf1aa526948865d6a9e80" };
/// `SPOTMETER_fast`'s block (`test al, 40h ; ... ; jne +43h`): twelve bytes,
/// the `jne` at the second-to-last (`+0x496b51`).
pub const FAST: Site =
    Site { at: 0x49_6b47, len: 12, hash: "4e3565e8dadc716f4a0b399868f6ca4007a8abb2669b3040c39adb2f9257190a" };
/// The lens flare's call site: `mov rcx, [rip+...] ; call +0x494eb0`, the
/// call at `+0x494dc4 + 7`.
pub const FLARE_CALL: Site =
    Site { at: 0x49_4dc4, len: 12, hash: "9b2eed4c326d403f2915a1c5ec97d3c89b0103bad591f36b2886ad8eec967dc4" };

/// The `jne` in [`AIM`]: the whole window is hashed, the byte here becomes
/// the `jmp`.
pub const AIM_JNE: usize = AIM.at + 7;
/// The `jne` in [`FAST`].
pub const FAST_JNE: usize = FAST.at + 10;
/// The `call` inside [`FLARE_CALL`].
pub const FLARE_CALL_AT: usize = FLARE_CALL.at + 7;

/// `+0x494eb0`: the function the lens flare call makes (performance mode's
/// modifiers).
#[cfg(any(windows, test))]
const FLARE_SLOT_AT: usize = 0x49_4eb0;
/// `+0x494d20`: finds a modifier by hash in a set (`(set, hash) -> modifier`).
#[cfg(any(windows, test))]
const FIND_AT: usize = 0x49_4d20;
/// `+0x52a9890`: applies a modifier to this frame
/// (`(modifier, strength, something) -> ()`).
#[cfg(any(windows, test))]
const APPLY_AT: usize = 0x52a_9890;
/// `+0xab468c0`: the modifier set.
#[cfg(any(windows, test))]
const SET_AT: usize = 0xab4_68c0;
/// joaat("photomode_lensflaresmin").
#[cfg(windows)]
const LENS_FLARES_MIN: u32 = 0x17e9_ad94;

/// The `jne rel8` opcode.
#[cfg(any(windows, test))]
const JNE: u8 = 0x75;
/// The `jmp rel8` opcode written over it.
#[cfg(any(windows, test))]
const JMP: u8 = 0xeb;
/// The `call rel32` opcode.
#[cfg(any(windows, test))]
const CALL: u8 = 0xe8;

/// Which of the two effects the environment asks for; both off by default
/// (each is a picture change until an A/B run).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Asked {
    pub no_aim_vignette: bool,
    pub no_lens_flare: bool,
}

impl Asked {
    /// Reads `LVINUX_NO_AIM_VIGNETTE` and `LVINUX_NO_LENS_FLARE`: exactly
    /// `1` (trimmed) turns each on; anything else, including unset, leaves
    /// the title as it is.
    pub fn from_env() -> Asked {
        Asked {
            no_aim_vignette: switched_on("LVINUX_NO_AIM_VIGNETTE"),
            no_lens_flare: switched_on("LVINUX_NO_LENS_FLARE"),
        }
    }

    /// Whether either switch is on.
    pub fn any(self) -> bool {
        self.no_aim_vignette || self.no_lens_flare
    }
}

/// The switches [`Asked::from_env`] reads.
pub fn asked() -> Asked {
    Asked::from_env()
}

/// Whether `name` is exactly `1` (trimmed); anything else, including unset,
/// leaves the effect off.
fn switched_on(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| value.trim() == "1")
}

/// What [`install`] did, one entry per switch that was on: `None` when the
/// switch was off, `Ok` with the patch in place, `Err` with why the site was
/// left alone.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Installed {
    pub aim: Option<Result<(), String>>,
    pub flare: Option<Result<(), String>>,
}

/// Whether `window` hashes to `hash` (BLAKE3, lowercase hex).
#[cfg(any(windows, test))]
fn hashes_to(window: &[u8], hash: &str) -> bool {
    blake3::hash(window).to_hex().as_str() == hash
}

/// Whether `image` holds `window`'s pinned bytes, length included.
#[cfg(any(windows, test))]
fn matches(image: &[u8], window: Site) -> bool {
    window
        .at
        .checked_add(window.len)
        .filter(|&end| end <= image.len())
        .is_some_and(|end| hashes_to(&image[window.at..end], window.hash))
}

/// Where the `jne` to turn into a `jmp` is, if the image holds `window`'s
/// pinned bytes and the byte there is the `jne` the window is known to
/// carry: both sites must answer before either is written (the fork patches
/// both or neither).
#[cfg(any(windows, test))]
fn jne_site(image: &[u8], window: Site) -> Option<usize> {
    let at = window.at + window.len - 2;
    (matches(image, window) && image.get(at) == Some(&JNE)).then_some(at)
}

/// Both vignette sites' `jne` offsets when `image` holds both windows' pinned
/// bytes and both bytes are the expected `jne`: the fork patches both or
/// neither, so one window that does not match leaves the other alone too.
#[cfg(any(windows, test))]
fn both_jne_sites(image: &[u8], first: Site, second: Site) -> Option<(usize, usize)> {
    Some((jne_site(image, first)?, jne_site(image, second)?))
}

/// Whether `code` is `call target` at image offset `site`: the arithmetic of
/// `callhook::is_call_to`, repeated here so the check is testable without
/// the Windows-only hook module.
#[cfg(any(windows, test))]
fn call_aims_at(code: &[u8], site: usize, target: usize) -> bool {
    code.len() >= 5
        && code[0] == CALL
        && (site as i64 + 5 + i64::from(i32::from_le_bytes([code[1], code[2], code[3], code[4]]))) as usize
            == target
}

/// The call address inside the window at `at`, if the window hashes to
/// `hash` and the five bytes at `call` still aim at `target`; `None`
/// otherwise, nothing written.
#[cfg(any(windows, test))]
fn call_in_window(
    image: &[u8],
    at: usize,
    len: usize,
    hash: &str,
    call: usize,
    target: usize,
) -> Option<usize> {
    let end = at.checked_add(len).filter(|&end| end <= image.len())?;
    if call < at || call.checked_add(5)? > end {
        return None;
    }
    if !hashes_to(&image[at..end], hash) {
        return None;
    }
    call_aims_at(&image[call..call + 5], call, target).then_some(call)
}

/// The [`FLARE_CALL`] window's call in `image`, if it is the pinned window
/// and still aims at [`FLARE_SLOT_AT`].
#[cfg(windows)]
fn flare_call(image: &[u8]) -> Option<usize> {
    call_in_window(image, FLARE_CALL.at, FLARE_CALL.len, FLARE_CALL.hash, FLARE_CALL_AT, FLARE_SLOT_AT)
}

/// Whether the three functions the flare tail calls lie inside an image of
/// `size` bytes. Checked before any stub or redirect is made, so a short
/// image is refused instead of a thunk aimed outside it.
#[cfg(any(windows, test))]
fn flare_inside(size: usize) -> bool {
    [FLARE_SLOT_AT, FIND_AT, APPLY_AT, SET_AT].iter().all(|&at| at < size)
}

/// The title's base, for [`after_flare`].
#[cfg(windows)]
static BASE: OnceLock<usize> = OnceLock::new();
/// The [`crate::callhook::after_stub`] of [`after_flare`], taken before any
/// title thread runs.
#[cfg(windows)]
static STUB: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(windows)]
thread_local! {
    /// The return addresses the flare call's hooks took, by thread:
    /// [`before_flare`] pushes, [`after_flare`] pops and gives the address
    /// back to the stub.
    static RETURNS: std::cell::RefCell<Vec<u64>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// At the lens flare call: takes the slot function's return so
/// [`after_flare`] runs once it has made the frame's modifiers.
///
/// # Safety
/// Called by the thunk of [`install`] with the saved registers of the call
/// site.
#[cfg(windows)]
unsafe extern "C" fn before_flare(regs: *mut crate::callhook::Regs) {
    if regs.is_null() {
        return;
    }
    // SAFETY: the thunk's saved registers; `ret` is the return address on
    // the stack, which the thunk owns while it runs the function.
    let regs = unsafe { &mut *regs };
    RETURNS.with(|returns| returns.borrow_mut().push(regs.ret));
    regs.ret = STUB.load(std::sync::atomic::Ordering::Relaxed) as u64;
}

/// Once the slot function has returned: gives its return back and applies
/// `PhotoMode_LensFlaresMin` at full strength, as the fork's shim does.
///
/// # Safety
/// Called by the stub of [`crate::callhook::after_stub`], with the function's
/// `rax` and the slot for the real return address.
#[cfg(windows)]
unsafe extern "C" fn after_flare(_rax: u64, slot: *mut u64) {
    // The stub must give the call back its own return address; without it
    // there is no correct place to return to, so a missed pop aborts (the
    // `mousehook::auto_center_after` idiom) instead of turning the title
    // into a silent self-return.
    let Some(ret) = RETURNS.with(|returns| returns.borrow_mut().pop()) else {
        tracing::error!("effects: the lens flare call returned with no saved return address; aborting");
        std::process::abort();
    };
    // SAFETY: the stub's slot (callhook's contract); the value is the
    // return address the call pushed.
    unsafe { *slot = ret }
    let Some(&base) = BASE.get() else { return };
    type Find = extern "system" fn(usize, u32) -> usize;
    type Apply = extern "system" fn(usize, f32, i32);
    // SAFETY: functions of this exact image, at the offsets pinned to the
    // build whose call window was checked, with the signatures the fork's
    // shim gives them; called on the title's thread as its own call does.
    unsafe {
        let find: Find = std::mem::transmute(base + FIND_AT);
        let apply: Apply = std::mem::transmute(base + APPLY_AT);
        let modifier = find(base + SET_AT, LENS_FLARES_MIN);
        if modifier != 0 {
            apply(modifier, 1.0, -1);
        }
    }
}

/// Applies what the switches ask to the mapped title image of `size` bytes
/// at `base`. Call after the image is mapped and bound, before any title
/// thread runs; each site's window is hashed and compared first, and a
/// window that differs leaves the title byte-identical.
///
/// # Safety
/// `base` is the mapped title image of `size` bytes, nothing of it runs
/// yet, and it stays mapped for the process's life.
#[cfg(windows)]
pub unsafe fn install(base: usize, size: usize, asked: Asked) -> Installed {
    // The windows are hashed and compared with the image borrowed, then the
    // borrow ends before any code is written. Both sites must answer: the
    // fork patches both or neither.
    // SAFETY: the caller's contract: the image is mapped, size_of_image
    // bytes.
    let aim_ready = {
        let image = unsafe { std::slice::from_raw_parts(base as *const u8, size) };
        both_jne_sites(image, AIM, FAST)
    };
    // SAFETY: as above.
    let flare_at = {
        let image = unsafe { std::slice::from_raw_parts(base as *const u8, size) };
        flare_call(image)
    };
    let mut done = Installed::default();
    if asked.no_aim_vignette {
        done.aim = Some(if let Some((aim_jne, fast_jne)) = aim_ready {
            let mut outcome = Ok(());
            for (index, (jne, which)) in
                [(aim_jne, "aiming"), (fast_jne, "fast")].into_iter().enumerate()
            {
                // SAFETY: inside the mapped image (the window hashed to the
                // pinned bytes above); no title thread runs yet.
                if let Err(error) = unsafe { crate::callhook::patch_bytes(base + jne, &[JNE], &[JMP]) } {
                    let mut message = format!(
                        "LVINUX_NO_AIM_VIGNETTE: title+{jne:#x} (the {which} jne) not patched: {error:#}"
                    );
                    // Half a patch is a picture change the switch did not
                    // ask for: put the first site back before reporting.
                    if index == 1 {
                        // SAFETY: inside the mapped image (the aiming window
                        // hashed to the pinned bytes above and this is the
                        // `jmp` just written there); no title thread runs yet.
                        match unsafe { crate::callhook::patch_bytes(base + aim_jne, &[JMP], &[JNE]) } {
                            Ok(()) => message.push_str("; the aiming jne was put back"),
                            Err(undo) => {
                                message.push_str(&format!("; putting the aiming jne back failed: {undo:#}"))
                            }
                        }
                    }
                    outcome = Err(message);
                    break;
                }
            }
            outcome
        } else {
            Err("LVINUX_NO_AIM_VIGNETTE left out: the title's bytes are not the ones expected (another build?)"
                .to_owned())
        });
    }
    if asked.no_lens_flare {
        done.flare = Some(match flare_at {
            Some(call) => install_flare(base, call, size),
            None => Err(
                "LVINUX_NO_LENS_FLARE left out: the title's bytes are not the ones expected (another build?)"
                    .to_owned(),
            ),
        });
    }
    done
}

/// The lens flare shim: takes the call's return and places [`before_flare`]
/// there. The slot function's offsets must lie inside the image, and the
/// call window has already hashed and aimed at the slot.
#[cfg(windows)]
fn install_flare(base: usize, call: usize, size: usize) -> Result<(), String> {
    if !flare_inside(size) {
        return Err(
            "LVINUX_NO_LENS_FLARE left out: the slot function's offsets lie outside this image".to_owned()
        );
    }
    let stub = crate::callhook::after_stub(after_flare)
        .map_err(|error| format!("LVINUX_NO_LENS_FLARE: no return stub: {error:#}"))?;
    let _ = BASE.set(base);
    STUB.store(stub, std::sync::atomic::Ordering::Relaxed);
    // SAFETY: the caller of `install` owns the image; the call window hashed
    // to the pinned bytes and aims at the slot (checked by `flare_call`), and
    // no title thread runs yet.
    unsafe { crate::callhook::redirect_call(base + call, base + FLARE_SLOT_AT, before_flare) }
        .map_err(|error| format!("LVINUX_NO_LENS_FLARE: title+{call:#x} not patched: {error:#}"))
}

/// Turns the `jne` at `jne` into a `jmp` when `image` holds `window`'s pinned
/// bytes and the byte there is the expected `jne`; `Err`, changing nothing,
/// otherwise. The pure form of the runtime write, so the tests exercise the
/// same decision.
#[cfg(test)]
fn jmp_over(image: &mut [u8], window: Site, jne: usize, name: &str) -> Result<(), String> {
    if jne_site(image, window) != Some(jne) {
        return Err(format!(
            "{name} left out: the title's bytes are not the ones expected (another build?)"
        ));
    }
    image[jne] = JMP;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `Site` for `window` at `at`, pinned to the window's own hash: the
    /// title's bytes are never needed to test the mechanism.
    fn site(at: usize, window: &[u8]) -> Site {
        Site {
            at,
            len: window.len(),
            hash: Box::leak(blake3::hash(window).to_hex().to_string().into_boxed_str()),
        }
    }

    fn rel32(from_end: usize, to: usize) -> [u8; 4] {
        ((to as i64 - from_end as i64) as i32).to_le_bytes()
    }

    /// The fork's places: the `jne` is the second-to-last byte of each
    /// window, and the flare call fills the pinned window's last five bytes.
    /// The two `jne` offsets are also pinned literally, so the prose's
    /// arithmetic and the code's cannot drift apart.
    #[test]
    fn the_sites_hold_the_fork_s_jne_and_call_places() {
        assert_eq!(AIM_JNE, 0x49_6ab6);
        assert_eq!(FAST_JNE, 0x49_6b51);
        assert_eq!(AIM_JNE, AIM.at + AIM.len - 2);
        assert_eq!(FAST_JNE, FAST.at + FAST.len - 2);
        assert_eq!(FLARE_CALL_AT, FLARE_CALL.at + 7);
        assert_eq!(FLARE_CALL.at + 7 + 5, FLARE_CALL.at + FLARE_CALL.len, "the call is the window's tail");
    }

    /// A window that does not fit the image is not read: `matches` refuses
    /// rather than slicing past the end (its `end <= image.len()` guard).
    /// Removing that guard makes this test panic here.
    #[test]
    fn a_window_past_the_end_of_a_short_image_does_not_match() {
        let mut window = [0x90u8; 9];
        window[7] = JNE;
        let pinned = site(0x100, &window);

        // Exactly the window's bytes: it fits, and matches.
        let mut image = vec![0u8; 0x109];
        image[0x100..0x109].copy_from_slice(&window);
        assert!(matches(&image, pinned), "a window ending at the image's end fits");

        // One byte short: the window is refused, not read past the end.
        let mut image = vec![0u8; 0x108];
        image[0x100..0x108].copy_from_slice(&window[..8]);
        assert!(!matches(&image, pinned), "a window past the end does not match");
    }

    /// `jne_site` inherits the fit check: a short image has no `jne` site.
    /// Removing `matches`' guard makes this test panic here too.
    #[test]
    fn a_jne_site_past_the_end_of_a_short_image_is_absent() {
        let mut window = [0x90u8; 9];
        window[7] = JNE;
        let pinned = site(0x100, &window);
        let image = vec![0u8; 0x104];
        assert_eq!(jne_site(&image, pinned), None);
    }

    /// `call_in_window`'s own fit check: a window past the image's end is not
    /// read, even with the right hash. Removing its `end <= image.len()`
    /// guard makes this test panic here.
    #[test]
    fn a_call_window_past_the_end_of_a_short_image_is_not_read() {
        let at = 0x100usize;
        let call = at + 7;
        let mut window = [0x90u8; 12];
        window[7] = CALL;
        window[8..12].copy_from_slice(&rel32(call + 5, FLARE_SLOT_AT));
        let hash = blake3::hash(&window).to_hex().to_string();
        // Ten of the twelve bytes exist: the window does not fit.
        let mut image = vec![0u8; at + 10];
        image[at..at + 10].copy_from_slice(&window[..10]);
        assert_eq!(call_in_window(&image, at, 12, &hash, call, FLARE_SLOT_AT), None);
    }

    /// The call's five bytes must lie wholly inside the window: a call below
    /// the window's start, or one whose five bytes run past its end, is not
    /// read even when the window hashes and the bytes do form a call to the
    /// slot. Removing either half of `call_in_window`'s
    /// `call < at || call + 5 > end` guard makes one of these assertions red.
    #[test]
    fn a_call_outside_the_window_is_not_read() {
        let at = 0x100usize;

        // A window that hashes, with a valid call to the slot placed before
        // it. Without the `call < at` half, the call would be read and
        // returned.
        let window = [0x90u8; 12];
        let hash = blake3::hash(&window).to_hex().to_string();
        let call = at - 8;
        let mut image = vec![0u8; 0x200];
        image[at..at + 12].copy_from_slice(&window);
        image[call] = CALL;
        image[call + 1..call + 5].copy_from_slice(&rel32(call + 5, FLARE_SLOT_AT));
        assert_eq!(
            call_in_window(&image, at, 12, &hash, call, FLARE_SLOT_AT),
            None,
            "a call below the window's start is not the window's call"
        );

        // A window that hashes, with a valid call to the slot whose five
        // bytes run past the window's end: the call starts at index 9 and
        // fills 9..14 of the image, while the window (and its hash) is only
        // 0..12, so the last two `rel32` bytes lie outside the hashed slice.
        // Without the `call + 5 > end` half, the call would be returned.
        let call = at + 9;
        let mut window = [0x90u8; 12];
        window[9] = CALL;
        window[10..12].copy_from_slice(&rel32(call + 5, FLARE_SLOT_AT)[..2]);
        let mut image = vec![0u8; 0x200];
        image[at..at + 12].copy_from_slice(&window);
        image[at + 12..at + 14].copy_from_slice(&rel32(call + 5, FLARE_SLOT_AT)[2..]);
        let hash = blake3::hash(&image[at..at + 12]).to_hex().to_string();
        assert_eq!(
            call_in_window(&image, at, 12, &hash, call, FLARE_SLOT_AT),
            None,
            "a call running past the window's end is not read"
        );
    }

    /// Both vignette windows or neither: one window absent leaves both sites
    /// unpatched (the fork patches both or neither). Returning the first site
    /// anyway makes the second assertion red.
    #[test]
    fn both_vignette_windows_must_match_before_either_site_is_patched() {
        let mut first = [0x90u8; 9];
        first[7] = JNE;
        let mut second = [0x90u8; 12];
        second[10] = JNE;
        let a = site(0x100, &first);
        let b = site(0x120, &second);
        let mut image = vec![0u8; 0x200];
        image[0x100..0x109].copy_from_slice(&first);
        image[0x120..0x12c].copy_from_slice(&second);
        assert_eq!(both_jne_sites(&image, a, b), Some((0x107, 0x12a)));

        let mut half = vec![0u8; 0x200];
        half[0x100..0x109].copy_from_slice(&first);
        assert_eq!(both_jne_sites(&half, a, b), None, "one window missing: neither site");
    }

    /// The flare tail's offsets must lie inside the image. The set at
    /// `+0xab468c0` is the furthest of the four, so an image ending there is
    /// refused and one byte more is accepted; removing the check (always
    /// true) or dropping the set from the list turns the `!` assertion red.
    #[test]
    fn the_flare_tail_requires_its_functions_inside_the_image() {
        let furthest = [FLARE_SLOT_AT, FIND_AT, APPLY_AT, SET_AT].into_iter().max().unwrap();
        assert_eq!(furthest, SET_AT, "the modifier set is the furthest of the four");
        for at in [FLARE_SLOT_AT, FIND_AT, APPLY_AT] {
            assert!(at < furthest, "{at:#x} lies below the furthest function");
        }
        assert!(flare_inside(furthest + 1), "one byte past the set holds every function");
        assert!(!flare_inside(furthest), "an image ending at {furthest:#x} does not hold the set");
    }

    /// A matching synthetic window has its `jne` turned into a `jmp`; a
    /// window whose hash differs, or one without the expected `jne`, is left
    /// byte-identical. (The synthetic bytes are ours, not the title's.)
    #[test]
    fn a_pinned_window_installs_and_a_mismatched_one_is_left_alone() {
        let mut window = [0x90u8; 9];
        window[7] = JNE;
        let pinned = site(0x100, &window);
        let mut image = vec![0u8; 0x200];
        image[0x100..0x109].copy_from_slice(&window);
        assert!(jmp_over(&mut image, pinned, 0x107, "test").is_ok());
        assert_eq!(image[0x107], JMP, "the jne became a jmp");

        // A different window hash: not interpreted, nothing written.
        let mut image = vec![0u8; 0x200];
        image[0x100..0x109].copy_from_slice(&window);
        let before = image.clone();
        let other = Site { at: pinned.at, len: pinned.len, hash: "not this build" };
        assert!(jmp_over(&mut image, other, 0x107, "test").is_err());
        assert_eq!(image, before, "a mismatched window is left byte-identical");

        // The right window without the jne it expects: left alone too.
        let plain = [0x90u8; 9];
        let pinned = site(0x100, &plain);
        let mut image = vec![0u8; 0x200];
        image[0x100..0x109].copy_from_slice(&plain);
        let before = image.clone();
        assert!(jmp_over(&mut image, pinned, 0x107, "test").is_err());
        assert_eq!(image, before, "no jne, nothing written");
    }

    /// The flare site is the pinned window's when it hashes and its call
    /// still aims at the slot; another aim or another window is not it.
    #[test]
    fn a_flare_call_is_recognised_only_where_the_window_hashes_and_aims_at_the_slot() {
        let at = 0x100usize;
        let call = at + 7;
        let mut window = [0x90u8; 12];
        window[7] = CALL;
        window[8..12].copy_from_slice(&rel32(call + 5, FLARE_SLOT_AT));
        let hash = blake3::hash(&window).to_hex().to_string();
        let mut image = vec![0u8; 0x200];
        image[at..at + 12].copy_from_slice(&window);
        assert_eq!(call_in_window(&image, at, 12, &hash, call, FLARE_SLOT_AT), Some(call));

        // The same bytes aimed elsewhere: not the slot's call.
        let mut elsewhere = window;
        elsewhere[8..12].copy_from_slice(&rel32(call + 5, FLARE_SLOT_AT + 0x10));
        let elsewhere_hash = blake3::hash(&elsewhere).to_hex().to_string();
        let mut image = vec![0u8; 0x200];
        image[at..at + 12].copy_from_slice(&elsewhere);
        assert_eq!(call_in_window(&image, at, 12, &elsewhere_hash, call, FLARE_SLOT_AT), None);

        // A window whose hash differs: not interpreted at all.
        let mut image = vec![0u8; 0x200];
        image[at..at + 12].copy_from_slice(&window);
        assert_eq!(call_in_window(&image, at, 12, "not this build", call, FLARE_SLOT_AT), None);

        // A call past the window: not read.
        assert_eq!(call_in_window(&image, at, 8, &hash, call, FLARE_SLOT_AT), None);
    }
}
