//! The title's level-of-detail and culling settings, overridden at load
//! (`LVINUX_LOD_SCALE`, `LVINUX_SMALL_CULL`, `LVINUX_VEHICLE_LOD_BIAS`;
//! each off without it): fewer and cheaper draws for the submitting thread.
//!
//! The title reads them from its own settings (`settings.xml` in its storage,
//! `advancedGraphics`: `lodScale`, `smallCullThreshold`, `vehicleLodBias`),
//! and the same values can be set there with no code at all (with the title
//! closed). These switches do it without touching the title's files, for A/B
//! runs and launch scripts: the places in `CSettingsManager::ApplySettings`
//! (+0x22434a0, game_scarlett_master.exe 1.0.2.1, the function
//! [`crate::frame_rate`] changes the frame rate in) that copy each value from
//! the live settings into the global the engine reads are made to store the
//! value asked for instead. Each place is compared with its pinned BLAKE3
//! first and left alone, said so, if it differs.
//!
//! - +0x224360a: the settings' `lodScale` (`[rsi+0xd4]`) stored to
//!   `+0xa15e200`; the call after it (+0x5edebc0) is handed the same value in
//!   `xmm0` and makes the distance detailed models reach,
//!   `clamp(s, 0, 1) * 950 + 50` metres, into `+0x6b520b0`.
//! - +0x2243651: the settings' `smallCullThreshold` (`[rsi+0x10c]`) stored to
//!   `+0x684984c`.
//! - +0x2243720: the settings' `vehicleLodBias` (`[rsi+0x184]`) passed to its
//!   setter +0x5eef340 (`vmovss [+0x8fe0850], xmm0 ; ret`); the replacement
//!   stores to that global and does not call.
//!
//! The title does not leave the LOD scale there: its LOD start-up (+0x1df5040)
//! stores 1.0 into it about 40 s into a run, while the distance made of it
//! stays. So [`apply_asked`] also keeps the globals of the places that were
//! patched at the values asked for ([`hold`]).
//!
//! What the picture loses: `lodScale` sets the distance detailed models are
//! drawn to (1.0 is 1,000 m; 0.35 is 382 m), so lower-detail models and their
//! pop come nearer. `smallCullThreshold` (1.0 as the title ships) culls small
//! objects sooner the higher it is. `vehicleLodBias` (0.0) picks lower vehicle
//! models the higher it is.
//!
//! The places and globals are lobomfz/VIctory-xmem PR #133's (`df5e808`),
//! taken there from ToLIManl/LVINux-Hydra (`ecbd78be7`, "Stage 14"); the code
//! here is ours. What they measured (their repo, RX 9070 XT, head `df5e808`):
//! `lodScale` 0.1 against 0.6 took the mean frame 30.5 -> 24.3 ms and draws
//! 4,140 -> 2,918; Hydra (RTX 3060, 1080p at 0.667) went 17.4 -> 21.7 fps
//! median at 0.35 / 2.5 / 0.5. issue #446 measured the settings-file route
//! (RTX 3060, `lodScale` 1.0 -> 0.6, `grassLod` 0.8 -> 0.4, three effects
//! off): 5,945 draws / 172 ms -> 4,212 / 125 ms at one spot.
//!
//! That PR keeps each place's expected bytes (`Site.bytes`, 45 bytes of the
//! title's machine code, plus 49 in its `resolution.rs`), which
//! `docs/asset-policy.md` forbids in this repository. This module keeps the
//! places, the globals, each region's length and BLAKE3-64 instead (as
//! [`crate::frame_rate`] and `native_1440p` do): a region that does not hash
//! to its pinned value logs `Differs` and is not written. The replacements
//! are generic x86 built here from the value asked for, never the title's
//! bytes. Each switch is independent: a place that differs is skipped while
//! the others still apply, and only the globals of the places actually
//! patched are held.

#[cfg(windows)]
use std::sync::Arc;
#[cfg(windows)]
use std::sync::atomic::{AtomicBool, Ordering};

/// The global the engine reads the world LOD scale from; written by the
/// [`Kind::LodScale`] place, then turned into a distance
/// (`clamp(s, 0, 1) * 950 + 50` into +0x6b520b0) by the call that follows it
/// (+0x5edebc0), from `xmm0`.
pub(crate) const LOD_SCALE_GLOBAL: usize = 0xa15e200;
/// The distance detailed models reach, in metres, made of it.
#[cfg(windows)]
pub(crate) const LOD_METRES_GLOBAL: usize = 0x6b520b0;
/// The small-object cull threshold's global.
pub(crate) const SMALL_CULL_GLOBAL: usize = 0x684984c;
/// The vehicle LOD bias's global, stored by its setter +0x5eef340
/// (`vmovss [+0x8fe0850], xmm0 ; ret`), which [`Kind::VehicleLodBias`]
/// stores to instead of calling.
pub(crate) const VEHICLE_LOD_BIAS_GLOBAL: usize = 0x8fe0850;

/// The stock build these places are pinned to: the whole file's BLAKE3 (the
/// constant `lvinux_game` knows as the retail build). Another executable's
/// image is left alone unless `LVINUX_ALLOW_MODDED=1`.
pub const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
#[cfg(windows)]
const ALLOW_MODDED_ENV: &str = "LVINUX_ALLOW_MODDED";

#[cfg(windows)]
fn allow_modded() -> bool {
    std::env::var(ALLOW_MODDED_ENV).as_deref() == Ok("1")
}

/// A place to change: its offset in the image, what the title does there,
/// and the length and BLAKE3 (hex) of the bytes there, compared before
/// anything is written; no bytes of the title are kept here.
#[derive(Clone, Copy)]
pub struct Site {
    pub at: usize,
    pub kind: Kind,
    pub len: usize,
    pub hash: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The settings' `lodScale` stored to [`LOD_SCALE_GLOBAL`], the call
    /// after it making the distance from `xmm0`; becomes `mov eax, scale ;
    /// mov [rip+rel32], eax ; vmovd xmm0, eax ; nop` (16 bytes; `eax` is
    /// scratch in this function, `frame_rate` writes it too).
    LodScale,
    /// The settings' `smallCullThreshold` stored to [`SMALL_CULL_GLOBAL`];
    /// becomes `mov dword [rip+rel32], imm32` and six `nop`s (16 bytes).
    SmallCull,
    /// The settings' `vehicleLodBias` passed to its setter, which stores it
    /// to [`VEHICLE_LOD_BIAS_GLOBAL`]; becomes that store itself and three
    /// `nop`s (13 bytes).
    VehicleLodBias,
}

impl Kind {
    fn global(self) -> usize {
        match self {
            Kind::LodScale => LOD_SCALE_GLOBAL,
            Kind::SmallCull => SMALL_CULL_GLOBAL,
            Kind::VehicleLodBias => VEHICLE_LOD_BIAS_GLOBAL,
        }
    }

    #[cfg(windows)]
    fn name(self) -> &'static str {
        match self {
            Kind::LodScale => "world LOD scale",
            Kind::SmallCull => "small-object cull threshold",
            Kind::VehicleLodBias => "vehicle LOD bias",
        }
    }
}

/// The three places (game_scarlett_master.exe 1.0.2.1, image offsets).
pub const SITES: [Site; 3] = [
    // +0x224360a: vmovss xmm0, [rsi+0xd4] ; vmovss [+0xa15e200], xmm0
    Site {
        at: 0x224360a,
        kind: Kind::LodScale,
        len: 16,
        hash: "c2ece5fdb8bc433a1b08c9d087d91c06f4ec1e5b3ea6e19f43d507306538acbb",
    },
    // +0x2243651: vmovss xmm0, [rsi+0x10c] ; vmovss [+0x684984c], xmm0
    Site {
        at: 0x2243651,
        kind: Kind::SmallCull,
        len: 16,
        hash: "55595c4229f8f21a8feea4eb653b05d088e3fd84711c6df4f54bada883b05871",
    },
    // +0x2243720: vmovss xmm0, [rsi+0x184] ; call +0x5eef340
    Site {
        at: 0x2243720,
        kind: Kind::VehicleLodBias,
        len: 13,
        hash: "1e2d98e1dfae6dbd60a9855c513e995ce4f72d756ae5d824c4dc31b744996a8c",
    },
];

/// The distance detailed models reach for a scale, in metres, as the title
/// computes it: `clamp(scale, 0, 1) * 950 + 50` (1.0 -> 1,000 m, 0.35 ->
/// 382.5 m).
pub fn metres(scale: f32) -> f32 {
    scale.clamp(0.0, 1.0) * 950.0 + 50.0
}

/// `rel32` from the end of an instruction at image offset `next` to `to`.
fn rel(to: usize, next: usize) -> [u8; 4] {
    ((to as i64 - next as i64) as i32).to_le_bytes()
}

/// The instruction for `value` alone, in its own bytes (16 for
/// [`Kind::LodScale`], ten for the stores): generic x86 built here, never the
/// title's code. `padded` adds the `nop`s out to the place's length.
pub fn replacement(site: &Site, value: f32) -> Vec<u8> {
    match site.kind {
        // mov eax, scale ; mov [rip+rel32], eax ; vmovd xmm0, eax ; nop
        Kind::LodScale => {
            let mut code = vec![0xb8];
            code.extend(value.to_bits().to_le_bytes());
            code.extend([0x89, 0x05]);
            // The displacement counts from the end of the six-byte store,
            // which starts after the five-byte `mov eax`.
            code.extend(rel(Kind::LodScale.global(), site.at + code.len() + 4));
            code.extend([0xc5, 0xf9, 0x6e, 0xc0, 0x90]);
            code
        }
        // mov dword [rip+rel32], imm32 ; nop ...
        Kind::SmallCull | Kind::VehicleLodBias => {
            let mut code = vec![0xc7, 0x05];
            // The displacement counts from the end of the ten-byte store,
            // past its four bytes of value.
            code.extend(rel(site.kind.global(), site.at + code.len() + 8));
            code.extend(value.to_bits().to_le_bytes());
            code
        }
    }
}

/// The bytes to place at `site` for `value`: [`replacement`]'s instruction
/// and `0x90` out to `site.len`. `None` when the instruction is longer than
/// the place: writing the truncated instruction would run half of it into
/// whatever follows the hashed region, so a place shorter than its own
/// replacement is refused rather than truncated.
#[cfg(any(windows, test))]
fn padded(site: &Site, value: f32) -> Option<Vec<u8>> {
    let mut code = replacement(site, value);
    if code.len() > site.len {
        return None;
    }
    code.resize(site.len, 0x90);
    Some(code)
}

/// What a switch asks for.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Asked {
    pub lod_scale: Option<f32>,
    pub small_cull: Option<f32>,
    pub vehicle_lod_bias: Option<f32>,
}

impl Asked {
    /// The three variables, read once (a switch cannot change mid-run).
    pub fn from_env() -> Asked {
        Asked {
            lod_scale: asked_lod_scale(),
            small_cull: asked_small_cull(),
            vehicle_lod_bias: asked_vehicle_lod_bias(),
        }
    }

    /// Whether any switch is on.
    pub fn any(&self) -> bool {
        self.lod_scale.is_some() || self.small_cull.is_some() || self.vehicle_lod_bias.is_some()
    }
}

/// `LVINUX_LOD_SCALE=<s>`, 0.05 to 1.0 (Hydra's preset: 0.35, then 0.25).
pub fn asked_lod_scale() -> Option<f32> {
    asked("LVINUX_LOD_SCALE", 0.05..=1.0)
}

/// `LVINUX_SMALL_CULL=<t>`, 0.25 to 16 (the title's own 1.0; Hydra's
/// preset: 2.5, then 3.5).
pub fn asked_small_cull() -> Option<f32> {
    asked("LVINUX_SMALL_CULL", 0.25..=16.0)
}

/// `LVINUX_VEHICLE_LOD_BIAS=<b>`, -2 to 4 (the title's own 0.0; Hydra's
/// preset: 0.5, then 1.5).
pub fn asked_vehicle_lod_bias() -> Option<f32> {
    asked("LVINUX_VEHICLE_LOD_BIAS", -2.0..=4.0)
}

/// A number in `range`; unset, empty, any spelling of zero (`0`, `0.0`,
/// `-0.0`, `+0`) or `off` is `None` (the title's own value), as is anything
/// else (said why).
fn asked(var: &str, range: std::ops::RangeInclusive<f32>) -> Option<f32> {
    let spec = std::env::var(var).ok()?;
    let value = parse(&spec, range.clone());
    if value.is_none() && !is_off(&spec) {
        eprintln!(
            "LVInux: {var}={spec}: expected {} to {}, or 0/off for the title's own",
            range.start(),
            range.end()
        );
    }
    value
}

/// The title's own value: `off`, empty, or any spelling of zero [`parse`]
/// accepts (`0`, `0.0`, `-0.0`, `+0`, `0e0`), so [`asked`] does not report
/// such a spelling as rubbish while the run behaves as the title would.
fn is_off(spec: &str) -> bool {
    let s = spec.trim();
    s.is_empty() || s.eq_ignore_ascii_case("off") || s.parse::<f32>().is_ok_and(|v| v == 0.0)
}

pub fn parse(spec: &str, range: std::ops::RangeInclusive<f32>) -> Option<f32> {
    if is_off(spec) {
        return None;
    }
    spec.trim()
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite() && *v != 0.0 && range.contains(v))
}

/// What became of a place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Patched {
    Done,
    /// Its bytes were written (the title sees the value asked for), but a
    /// page could not be put back to its original protection and is left
    /// writable: the patch is live, the protection is not. Not a `Done`.
    Unrestored,
    /// Its bytes are not the ones expected: left alone.
    Differs,
    /// The place could not be written.
    Failed(&'static str),
}

impl Patched {
    /// Whether the place's bytes are in the image now (`Done`, or written
    /// with a page protection left unrestored); only those places have
    /// globals to hold at the values asked for.
    #[cfg(any(windows, test))]
    fn written(self) -> bool {
        matches!(self, Patched::Done | Patched::Unrestored)
    }
}

/// What a place reports once its bytes are written: `Done` when every page
/// went back to its original protection, `Unrestored` when one did not.
#[cfg(any(windows, test))]
fn after_write(restored: bool) -> Patched {
    if restored { Patched::Done } else { Patched::Unrestored }
}

/// What a refused `VirtualProtect` reports: the plain refusal when the pages
/// already made writable went back to their protections, and a message that
/// also says a page is left writable when that undo failed. The status is
/// what [`apply_asked`] prints, so the left-writable page is in the run's
/// own line and not only in a log line.
#[cfg(any(windows, test))]
fn after_refusal(left_writable: bool) -> Patched {
    if left_writable {
        Patched::Failed("Windows would not make it writable, and a page was left writable")
    } else {
        Patched::Failed("Windows would not make it writable")
    }
}

/// Writes what `value` asks for at one place, after checking that the bytes
/// compared hash to the pinned BLAKE3. A place is applied on its own: a
/// `Differs` or `Failed` here leaves the other two to their own calls.
///
/// # Safety
/// The image stays mapped and in-range places are readable. No thread
/// executes this code or changes its mappings until this call returns.
#[cfg(windows)]
pub unsafe fn apply(base: usize, size: usize, value: f32, site: &Site) -> Patched {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let Some(code) = padded(site, value) else {
        return Patched::Failed("replacement longer than the bytes compared");
    };
    if site.at.checked_add(site.len).is_none_or(|end| end > size) {
        return Patched::Failed("outside the image");
    }
    // SAFETY: the caller guarantees readability and stable mappings.
    let bytes = unsafe { std::slice::from_raw_parts((base + site.at) as *const u8, site.len) };
    if blake3::hash(bytes).to_hex().as_str() != site.hash {
        return Patched::Differs;
    }
    let start = base + site.at;
    // Each instruction fits in at most two pages. Ask for one page at a
    // time because VirtualProtect returns only the first page's previous
    // protection.
    let mut permissions = Vec::with_capacity(2);
    for at in [start, start + code.len() - 1] {
        let mut old = 0;
        // SAFETY: the place is inside the image and no code is running.
        if unsafe { VirtualProtect(at as *const _, 1, PAGE_EXECUTE_READWRITE, &mut old) } == 0 {
            let mut left_writable = false;
            for (at, protection) in permissions.into_iter().rev() {
                let mut old = 0;
                // SAFETY: undo the changes made above, nothing has been
                // written yet.
                if unsafe { VirtualProtect(at as *const _, 1, protection, &mut old) } == 0 {
                    left_writable = true;
                    tracing::warn!(
                        offset = at - base,
                        "detail: page protection could not be undone; the page is left writable"
                    );
                }
            }
            return after_refusal(left_writable);
        }
        permissions.push((at, old));
    }
    // SAFETY: every page of this instruction is writable and the title has
    // yet to start executing.
    unsafe {
        std::ptr::copy_nonoverlapping(code.as_ptr(), start as *mut u8, code.len());
        if FlushInstructionCache(GetCurrentProcess(), start as *const _, code.len()) == 0 {
            tracing::warn!(offset = site.at, "detail: instruction cache flush failed");
        }
    }
    let mut restored = true;
    for (at, protection) in permissions.into_iter().rev() {
        let mut old = 0;
        // SAFETY: undo each change in reverse order, which also restores the
        // original protection when two endpoints share a page.
        if unsafe { VirtualProtect(at as *const _, 1, protection, &mut old) } == 0 {
            restored = false;
            tracing::warn!(offset = at - base, "detail: original page protection could not be restored");
        }
    }
    after_write(restored)
}

/// The globals a place's value lives in, once the place is patched.
#[cfg(windows)]
fn hold_values(kind: Kind, value: f32) -> Vec<(usize, f32)> {
    match kind {
        Kind::LodScale => vec![(LOD_SCALE_GLOBAL, value), (LOD_METRES_GLOBAL, metres(value))],
        Kind::SmallCull => vec![(SMALL_CULL_GLOBAL, value)],
        Kind::VehicleLodBias => vec![(VEHICLE_LOD_BIAS_GLOBAL, value)],
    }
}

/// The thread keeping the patched globals at the values asked for.
#[cfg(windows)]
pub struct Hold {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

#[cfg(windows)]
impl Hold {
    /// Ends the thread (at most 50 ms of its sleep away).
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(windows)]
impl Drop for Hold {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Keeps `held` (globals by their image offsets, and their values) at those
/// values: looked at twice a second, put back if the title stored another,
/// and said the first 16 times. The sleep is 50 ms at a time so `stop` ends
/// the thread quickly.
#[cfg(windows)]
fn hold(base: usize, held: Vec<(usize, f32)>) -> Option<Hold> {
    let stop = Arc::new(AtomicBool::new(false));
    let asking = Arc::clone(&stop);
    let spawned = std::thread::Builder::new()
        .name("lvinux-detail".into())
        .spawn(move || {
            let mut said = 0_u32;
            loop {
                for _ in 0..10 {
                    if asking.load(Ordering::Relaxed) {
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                for &(offset, value) in &held {
                    let at = (base + offset) as *mut u32;
                    // SAFETY: an aligned global in the data of the title's
                    // image, which stays mapped; the title reads and writes
                    // it with plain 32-bit loads and stores as well.
                    let was = unsafe { at.read_volatile() };
                    if was == value.to_bits() {
                        continue;
                    }
                    // SAFETY: as above.
                    unsafe { at.write_volatile(value.to_bits()) };
                    if said < 16 {
                        said += 1;
                        tracing::info!(
                            global = format_args!("{offset:#x}"),
                            was = f32::from_bits(was),
                            now = value,
                            "detail: put back to what was asked"
                        );
                    }
                }
            }
        });
    match spawned {
        Ok(thread) => Some(Hold { stop, thread: Some(thread) }),
        Err(e) => {
            tracing::warn!(error = %e, "detail: no thread to keep the values asked for");
            None
        }
    }
}

/// What the switches did, one per switch (`None`: not asked) and the thread
/// keeping the globals of the places that were patched, if any.
#[cfg(windows)]
pub struct Applied {
    pub lod_scale: Option<Patched>,
    pub small_cull: Option<Patched>,
    pub vehicle_lod_bias: Option<Patched>,
    hold: Option<Hold>,
}

#[cfg(windows)]
impl Applied {
    /// Nothing asked, nothing done (also what an unknown build gets).
    pub fn none() -> Applied {
        Applied { lod_scale: None, small_cull: None, vehicle_lod_bias: None, hold: None }
    }

    /// Whether a thread keeps the patched globals at the values asked for.
    pub fn holding(&self) -> bool {
        self.hold.is_some()
    }

    /// Ends the hold thread; the globals stay wherever the title last left
    /// them (the title is exiting).
    pub fn stop(self) {
        if let Some(hold) = self.hold {
            hold.stop();
        }
    }
}

/// Applies what the switches ask for and keeps the globals of the places
/// that matched at the values asked for ([`hold`]); a place whose bytes
/// differ logs why and is skipped while the others still apply. Nothing is
/// written for an executable whose whole-file BLAKE3 is not [`RETAIL_BUILD`]
/// unless `LVINUX_ALLOW_MODDED=1`.
///
/// # Safety
/// The image of `size` bytes at `base` stays mapped and no thread runs its
/// code yet.
#[cfg(windows)]
pub unsafe fn apply_asked(
    base: usize,
    size: usize,
    build: &str,
    asked: Asked,
    sites: &[Site; 3],
) -> Applied {
    // SAFETY: the caller's promise.
    unsafe { apply_asked_with(allow_modded(), base, size, build, asked, sites) }
}

/// [`apply_asked`] with the build gate's answer given, so a test pins both
/// sides of `LVINUX_ALLOW_MODDED` without reading the process environment
/// (`modded`: an unknown build's places may be patched, as `=1` asks).
///
/// # Safety
/// As [`apply_asked`].
#[cfg(windows)]
unsafe fn apply_asked_with(
    modded: bool,
    base: usize,
    size: usize,
    build: &str,
    asked: Asked,
    sites: &[Site; 3],
) -> Applied {
    let mut applied = Applied::none();
    if !asked.any() {
        return applied;
    }
    if build != RETAIL_BUILD && !modded {
        tracing::warn!(build, "detail: not the build these places are pinned to; nothing is patched");
        println!("detail         not the known retail build: the LOD/cull overrides are left alone (LVINUX_ALLOW_MODDED=1 overrides)");
        return applied;
    }
    let mut held: Vec<(usize, f32)> = Vec::new();
    let mut one = |kind: Kind, value: f32| -> Option<Patched> {
        let site = match sites.iter().find(|site| site.kind == kind) {
            Some(site) => site,
            None => {
                tracing::warn!(?kind, "detail: no place for this switch");
                return None;
            }
        };
        // SAFETY: the caller's promise.
        let done = unsafe { apply(base, size, value, site) };
        let offset = format_args!("{:#x}", site.at);
        match done {
            Patched::Done => {
                tracing::info!(site = %offset, ?kind, value, "detail: patched");
                println!("detail         {} {value} at title+{offset}", kind.name());
            }
            Patched::Unrestored => {
                tracing::warn!(
                    site = %offset,
                    ?kind,
                    "detail: patched, but its original page protection could not be restored; the page is left writable"
                );
                println!(
                    "detail         {} {value} at title+{offset}; its page protection could not be restored (the patch is live)",
                    kind.name()
                );
            }
            Patched::Differs => {
                tracing::warn!(
                    site = %offset,
                    ?kind,
                    "detail: the title's bytes there are not the ones expected (another build?); left alone"
                );
                println!(
                    "detail         {} asked, but the bytes at title+{offset} differ: left alone",
                    kind.name()
                );
            }
            Patched::Failed(why) => {
                tracing::warn!(site = %offset, ?kind, why, "detail: not patched");
                println!("detail         {} not applied: {why}", kind.name());
            }
        }
        // Bytes in the image mean the title sees the value asked for (the
        // store is live even when a page protection is left behind), so
        // those are the globals held; `Differs` and `Failed` wrote nothing.
        if done.written() {
            for &(global, value) in &hold_values(kind, value) {
                if global.checked_add(4).is_none_or(|end| end > size) {
                    tracing::warn!(
                        global = format_args!("{global:#x}"),
                        "detail: global outside the image, not held"
                    );
                } else {
                    held.push((global, value));
                }
            }
        }
        Some(done)
    };
    applied.lod_scale = asked.lod_scale.and_then(|value| one(Kind::LodScale, value));
    applied.small_cull = asked.small_cull.and_then(|value| one(Kind::SmallCull, value));
    applied.vehicle_lod_bias = asked.vehicle_lod_bias.and_then(|value| one(Kind::VehicleLodBias, value));
    if !held.is_empty() {
        applied.hold = hold(base, held);
    }
    applied
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where the `rel32` ending at `end` of `code` placed at `at` points.
    fn target(site: &Site, code: &[u8], end: usize) -> usize {
        (site.at as i64
            + end as i64
            + i64::from(i32::from_le_bytes(code[end - 4..end].try_into().unwrap())))
            as usize
    }

    #[test]
    fn the_places_are_pinned_by_hashes_and_the_codes_store_where_the_title_did() {
        for site in &SITES {
            assert_eq!(site.hash.len(), 64);
            assert!(site.hash.bytes().all(|b| b.is_ascii_hexdigit()));
            assert!(replacement(site, 0.35).len() <= site.len);
            assert_eq!(padded(site, 0.35).unwrap().len(), site.len);
        }
        assert_eq!([SITES[0].len, SITES[1].len, SITES[2].len], [16, 16, 13]);

        // mov eax, scale ; mov [rip+rel32], eax ; vmovd xmm0, eax ; nop
        let lod = replacement(&SITES[0], 0.35);
        assert_eq!(lod[0], 0xb8);
        assert_eq!(f32::from_bits(u32::from_le_bytes(lod[1..5].try_into().unwrap())), 0.35);
        assert_eq!(lod[5..7], [0x89, 0x05]);
        assert_eq!(target(&SITES[0], &lod, 11), LOD_SCALE_GLOBAL);
        assert_eq!(lod[11..], [0xc5, 0xf9, 0x6e, 0xc0, 0x90]);

        // mov dword [rip+rel32], imm32, then nops to the length.
        for (site, global, value) in [
            (&SITES[1], SMALL_CULL_GLOBAL, 2.5),
            (&SITES[2], VEHICLE_LOD_BIAS_GLOBAL, 1.5),
        ] {
            assert_eq!(replacement(site, value).len(), 10);
            let code = padded(site, value).unwrap();
            assert_eq!(code[..2], [0xc7, 0x05]);
            // The displacement counts from the end of the ten-byte store.
            let disp = i32::from_le_bytes(code[2..6].try_into().unwrap());
            assert_eq!((site.at as i64 + 10 + i64::from(disp)) as usize, global);
            assert_eq!(f32::from_bits(u32::from_le_bytes(code[6..10].try_into().unwrap())), value);
            assert!(code[10..].iter().all(|&b| b == 0x90));
        }
        assert_eq!(metres(1.0), 1_000.0);
        assert_eq!(metres(0.35), 382.5);
        assert_eq!(metres(2.0), 1_000.0);
    }

    #[test]
    fn a_place_shorter_than_its_replacement_is_refused_not_truncated() {
        // A store is ten bytes (two opcode, `rel32`, `imm32`); a place of
        // nine cannot hold one, and the truncated instruction would run its
        // first nine bytes into the title's next instruction.
        let store = Site { at: 0x2243651, kind: Kind::SmallCull, len: 9, hash: "" };
        assert_eq!(replacement(&store, 2.5).len(), 10);
        assert_eq!(padded(&store, 2.5), None);
        let exact = Site { len: 10, ..store };
        assert_eq!(padded(&exact, 2.5).unwrap(), replacement(&exact, 2.5));
        // The LOD sequence is sixteen bytes exactly (it ends in a `nop`).
        let lod = Site { at: 0x224360a, kind: Kind::LodScale, len: 15, hash: "" };
        assert_eq!(replacement(&lod, 0.35).len(), 16);
        assert_eq!(padded(&lod, 0.35), None);
        // The pinned places fit with room for the padding: 16, 6 and 3
        // bytes of `nop` after the ten-byte stores.
        assert_eq!(padded(&SITES[0], 0.35).unwrap().len(), 16);
        assert_eq!(padded(&SITES[1], 2.5).unwrap().len(), 16);
        assert_eq!(padded(&SITES[2], 1.5).unwrap().len(), 13);
    }

    #[test]
    fn a_failed_protection_restore_is_not_reported_as_a_clean_patch() {
        // A place whose bytes are written reports `Unrestored`, never a
        // clean `Done`, when a page could not be put back to its original
        // protection...
        assert_eq!(after_write(true), Patched::Done);
        assert_eq!(after_write(false), Patched::Unrestored);
        // ...and its globals are still held: the title does see the value
        // asked for even with the page left writable.
        assert!(Patched::Done.written());
        assert!(Patched::Unrestored.written());
        assert!(!Patched::Differs.written());
        assert!(!Patched::Failed("not written").written());
    }

    #[test]
    fn a_failed_undo_is_carried_by_the_refusal() {
        // The second endpoint could not be made writable and the first page
        // went back: a plain refusal, nothing is left behind.
        assert_eq!(
            after_refusal(false),
            Patched::Failed("Windows would not make it writable")
        );
        // The undo of the first page failed too: it stays writable, and the
        // status says so. `apply_asked` prints the failure's `why`, so the
        // run's own line carries the left-writable page; nothing was written
        // in either case.
        let left = after_refusal(true);
        assert_eq!(
            left,
            Patched::Failed("Windows would not make it writable, and a page was left writable")
        );
        assert!(matches!(left, Patched::Failed(why) if why.contains("left writable")));
        assert!(!left.written());
        assert!(!after_refusal(false).written());
    }

    #[test]
    fn switches_parse_and_reject_the_titles_own_and_rubbish() {
        assert_eq!(parse("0.35", 0.05..=1.0), Some(0.35));
        assert_eq!(parse(" 1 ", 0.05..=1.0), Some(1.0));
        assert_eq!(parse("0", 0.05..=1.0), None);
        assert_eq!(parse("off", 0.05..=1.0), None);
        assert_eq!(parse("", 0.05..=1.0), None);
        assert_eq!(parse("1.5", 0.05..=1.0), None);
        assert_eq!(parse("0.01", 0.05..=1.0), None);
        assert_eq!(parse("nan", 0.05..=1.0), None);
        assert_eq!(parse("inf", 0.05..=1.0), None);
        assert_eq!(parse("0", -2.0..=4.0), None, "0 is the title's own bias");
        assert_eq!(parse("0.0", -2.0..=4.0), None);
        assert_eq!(parse("-0.0", -2.0..=4.0), None);
        // Every spelling of zero is the title's own through the shared
        // predicate `asked` uses, so none of them is called rubbish.
        for zero in ["0", "0.0", "-0.0", "+0", "00", "0.00", "0e0", " 0.0 "] {
            assert!(is_off(zero), "{zero:?} is the title's own");
            assert_eq!(parse(zero, -2.0..=4.0), None, "{zero:?} is the title's own");
        }
        assert!(is_off(""));
        assert!(is_off("  "));
        assert!(is_off("off"));
        assert!(is_off("OFF"));
        assert!(!is_off("0.05"));
        assert!(!is_off("-0.5"));
        assert!(!is_off("nan"));
        assert_eq!(parse("-0.5", -2.0..=4.0), Some(-0.5));
        assert_eq!(parse("3.5", 0.25..=16.0), Some(3.5));
        assert_eq!(parse("16", 0.25..=16.0), Some(16.0));
        assert_eq!(parse("16.5", 0.25..=16.0), None);
        assert_eq!(parse("0.2", 0.25..=16.0), None);
        assert!(!Asked::default().any());
        assert!(Asked { lod_scale: Some(0.5), ..Asked::default() }.any());
    }

    #[cfg(windows)]
    fn synthetic(at: usize, kind: Kind, bytes: &[u8]) -> Site {
        Site {
            at,
            kind,
            len: bytes.len(),
            hash: Box::leak(blake3::hash(bytes).to_hex().to_string().into_boxed_str()),
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_place_is_written_only_when_its_bytes_hash() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
        };
        // SAFETY: fresh memory of our own, written and never executed.
        unsafe {
            let place = VirtualAlloc(std::ptr::null(), 0x10000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as *mut u8;
            assert!(!place.is_null());
            let original: Vec<u8> = (0..16).map(|n| if n % 5 == 0 { 0x90 } else { 0xcc }).collect();
            std::ptr::copy_nonoverlapping(original.as_ptr(), place.add(0x200), original.len());
            let lod = synthetic(0x200, Kind::LodScale, &original);
            assert_eq!(apply(place as usize, 0x10000, 0.35, &lod), Patched::Done);
            let after = std::slice::from_raw_parts(place.add(0x200), original.len());
            assert_eq!(after, padded(&lod, 0.35).unwrap().as_slice());

            // The same bytes with one changed before the check: Differs, and
            // the place is left exactly as it was.
            let other: Vec<u8> = (0..16).map(|n| if n % 5 == 0 { 0x90 } else { 0xc3 }).collect();
            let mut changed = other.clone();
            changed[3] ^= 0x01;
            std::ptr::copy_nonoverlapping(changed.as_ptr(), place.add(0x300), changed.len());
            let cull = synthetic(0x300, Kind::SmallCull, &other);
            assert_eq!(apply(place as usize, 0x10000, 2.5, &cull), Patched::Differs);
            assert_eq!(std::slice::from_raw_parts(place.add(0x300), changed.len()), changed.as_slice());

            // A place outside the image is refused before it is read.
            let far = synthetic(0xfff8, Kind::VehicleLodBias, &original);
            assert!(matches!(apply(place as usize, 0x10000, 1.5, &far), Patched::Failed(_)));

            // A place shorter than its own replacement is refused before it
            // is read: the ten-byte store does not fit in nine. The nine
            // bytes there do hash to the expected value, so a guard-less
            // apply would go on and return `Done`, not stop at `Differs`.
            std::ptr::copy_nonoverlapping(original.as_ptr(), place.add(0x400), 9);
            let short = synthetic(0x400, Kind::SmallCull, &original[..9]);
            assert_eq!(
                apply(place as usize, 0x10000, 2.5, &short),
                Patched::Failed("replacement longer than the bytes compared")
            );
            VirtualFree(place.cast(), 0, MEM_RELEASE);
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_switches_apply_one_at_a_time_and_hold_only_what_was_patched() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        const SIZE: usize = 0x10000000;
        const PLACES: [(usize, Kind, f32); 3] = [
            (0x224360a, Kind::LodScale, 0.35),
            (0x2243651, Kind::SmallCull, 2.5),
            (0x2243720, Kind::VehicleLodBias, 1.5),
        ];
        // SAFETY: address space of our own; only the pages touched are committed.
        unsafe {
            let base = VirtualAlloc(std::ptr::null(), SIZE, MEM_RESERVE, PAGE_READWRITE) as *mut u8;
            assert!(!base.is_null());
            let commit = |offset: usize, len: usize| {
                let at = VirtualAlloc(base.add(offset).cast(), len, MEM_COMMIT, PAGE_READWRITE);
                assert_eq!(at, base.add(offset).cast(), "commit at {offset:#x}");
            };
            let mut regions: Vec<(Site, Vec<u8>)> = Vec::new();
            for (i, (at, kind, _)) in PLACES.iter().enumerate() {
                commit(at & !0xfff, 0x1000);
                let len = if *kind == Kind::VehicleLodBias { 13 } else { 16 };
                let bytes: Vec<u8> = (0..len).map(|n| ((n * 7 + i * 3) % 251) as u8).collect();
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), base.add(*at), len);
                regions.push((synthetic(*at, *kind, &bytes), bytes));
            }
            let sites: [Site; 3] = [regions[0].0, regions[1].0, regions[2].0];
            for global in [LOD_SCALE_GLOBAL, LOD_METRES_GLOBAL, SMALL_CULL_GLOBAL, VEHICLE_LOD_BIAS_GLOBAL] {
                commit(global & !0xfff, 0x1000);
            }
            let asked = Asked { lod_scale: Some(0.35), small_cull: Some(2.5), vehicle_lod_bias: Some(1.5) };

            let applied = apply_asked_with(false, base as usize, SIZE, RETAIL_BUILD, asked, &sites);
            assert_eq!(
                [applied.lod_scale, applied.small_cull, applied.vehicle_lod_bias],
                [Some(Patched::Done); 3]
            );
            assert!(applied.holding());
            let wait = |at: usize, want: f32| {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                loop {
                    let was = std::ptr::read_volatile(base.add(at).cast::<u32>());
                    if was == want.to_bits() {
                        return;
                    }
                    assert!(
                        std::time::Instant::now() < deadline,
                        "global {at:#x} still {}, wanted {want}",
                        f32::from_bits(was)
                    );
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
            };
            wait(LOD_SCALE_GLOBAL, 0.35);
            wait(LOD_METRES_GLOBAL, 382.5);
            wait(SMALL_CULL_GLOBAL, 2.5);
            wait(VEHICLE_LOD_BIAS_GLOBAL, 1.5);
            // The title's LOD start-up stores 1.0 over the scale: put back.
            std::ptr::write_volatile(base.add(LOD_SCALE_GLOBAL).cast::<u32>(), 1.0f32.to_bits());
            wait(LOD_SCALE_GLOBAL, 0.35);
            applied.stop();

            // One place changed: it differs and is skipped, the other two
            // apply, and the skipped place's global is not held.
            for (site, bytes) in &regions {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), base.add(site.at), bytes.len());
            }
            let vehicle = regions[2].0.at;
            let byte = std::ptr::read_volatile(base.add(vehicle));
            std::ptr::write_volatile(base.add(vehicle), byte ^ 0x01);
            std::ptr::write_volatile(base.add(VEHICLE_LOD_BIAS_GLOBAL).cast::<u32>(), 9.0f32.to_bits());
            let applied = apply_asked_with(false, base as usize, SIZE, RETAIL_BUILD, asked, &sites);
            assert_eq!(applied.lod_scale, Some(Patched::Done));
            assert_eq!(applied.small_cull, Some(Patched::Done));
            assert_eq!(applied.vehicle_lod_bias, Some(Patched::Differs));
            // Two and a half hold ticks: a held global would have been put
            // back by now; this one has no thread watching it.
            std::thread::sleep(std::time::Duration::from_millis(1_300));
            assert_eq!(
                std::ptr::read_volatile(base.add(VEHICLE_LOD_BIAS_GLOBAL).cast::<u32>()),
                9.0f32.to_bits()
            );
            applied.stop();

            // Another build, the gate refusing (what `LVINUX_ALLOW_MODDED`
            // unset asks for): nothing is read, written or held, whatever
            // the process environment holds.
            for (site, bytes) in &regions {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), base.add(site.at), bytes.len());
            }
            let applied = apply_asked_with(false, base as usize, SIZE, "not the retail build", asked, &sites);
            assert_eq!(
                [applied.lod_scale, applied.small_cull, applied.vehicle_lod_bias],
                [None; 3]
            );
            assert!(!applied.holding());
            for (site, bytes) in &regions {
                assert_eq!(
                    std::slice::from_raw_parts(base.add(site.at), bytes.len()),
                    bytes.as_slice()
                );
            }
            applied.stop();

            // The same unknown build, the gate allowing (what
            // `LVINUX_ALLOW_MODDED=1` asks for): the places patch and their
            // globals are held, with no environment involved.
            let applied = apply_asked_with(true, base as usize, SIZE, "not the retail build", asked, &sites);
            assert_eq!(
                [applied.lod_scale, applied.small_cull, applied.vehicle_lod_bias],
                [Some(Patched::Done); 3]
            );
            assert!(applied.holding());
            // The vehicle global is still the 9.0 the previous phase left:
            // only the new hold thread puts it back, so its arrival shows
            // the thread is running (the LOD global is already 0.35).
            wait(VEHICLE_LOD_BIAS_GLOBAL, 1.5);
            applied.stop();
            VirtualFree(base.cast(), 0, MEM_RELEASE);
        }
    }
}
