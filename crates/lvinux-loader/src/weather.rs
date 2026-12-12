//! Dynamic weather progression and seasonal schedule fixes, ported from
//! sov87's larp-weather-fix (github.com/sov87/larp-weather-fix, commit
//! `4a675df`, GPL-3.0-or-later) as the Gimmzy fork carries it
//! (`apps/larp/src/weather.rs`; there the switch is `LARP_WEATHER_FIX`,
//! here `LVINUX_WEATHER_FIX`). Eleven sites, and nothing placed unless all
//! eleven match.
//!
//! The fork's fix discovers every seasonal weather equivalence and
//! cycle/subseason hash at run time from the title's loaded in-memory
//! `SetEntry` / `CycleEntry` / `DayPattern` tables; no title data tables or
//! asset strings are embedded. Its eleven sites are one three-byte code
//! patch (`mov r8b, 1` -> `mov r8b, bl`, which honours `bPersist=0` on an
//! overtime transition) and ten function-entry detours. Each detour is a
//! routine of the function's own signature behind `larp_loader::detour`,
//! which leaves the original callable as a trampoline (`ORIG_*`): a hook
//! can change an argument, call the original again, skip it, and choose
//! what the function returns.
//!
//! This loader cannot place them yet, and the gap is in the hook
//! primitives, not in the table:
//!
//! - [`crate::callhook::hook_entry_hashed`] runs our routine and then
//!   resumes the original: the routine cannot call the original as a
//!   trampoline, cannot skip it, and cannot set its return value.
//!   `after_stub` observes `rax` only; the stub restores it.
//! - [`crate::callhook::Regs`] carries the general registers and flags
//!   only. The thunk saves xmm0-5 around our routine, but no primitive
//!   exposes them, and `eval_offset_hours` takes its first argument
//!   (`hours_ahead: f32`) in xmm0.
//!
//! Four of the ten detours need exactly those primitives:
//! `find_weather_in_season` and `update_overtime` return a value of their
//! own, `get_prev_day_pattern` returns a pointer of its own, and
//! `eval_offset_hours` shifts an xmm0 argument; `handoff_to_dynamic` and
//! `find_weather_in_season` also call the original again with a changed
//! argument. Because the fork places all eleven or none, none is placed
//! here: [`install`] verifies the eleven windows (so a future detour cannot
//! half-apply) and then reports the missing facility without writing a
//! byte.
//!
//! Policy: this repository never keeps the title's bytes
//! (`docs/asset-policy.md`). Each site is pinned by image offset, window
//! length and the BLAKE3-64 of the window the fork's table checks (its
//! `Function::entry`, and the patch's `old`). The mapped bytes are hashed
//! and compared before anything would be written; a build whose window
//! differs is left byte-identical and the refusal names the site.

/// One pinned site: where the fork's table puts it, the number of bytes it
/// checks, and the BLAKE3 (lowercase hex) of those bytes in the retail
/// build. No bytes are kept here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Site {
    /// The fork's name for the function (or the patch), as logged.
    pub name: &'static str,
    /// Its image offset (`Function::rva` or `Load::rva`).
    pub at: usize,
    /// The bytes the fork checks there: its `entry`, or the patch's `old`.
    pub len: usize,
    /// BLAKE3-64 of those `len` bytes.
    pub hash: &'static str,
    /// Offsets in the window of 32-bit RIP-relative displacements, for a
    /// future entry hook that replays the window elsewhere (the fork's
    /// `rip_relative`); empty for the patch.
    pub rip_relative: &'static [usize],
}

/// The fork's `overtime_persist_patch` (`mov r8b, 1` -> `mov r8b, bl`).
pub const OVERTIME_PERSIST_PATCH: usize = 0;
/// `clear_weather_persist`, `reset_weather_overrides`, ...
pub const CLEAR_WEATHER_PERSIST: usize = 1;
pub const RESET_WEATHER_OVERRIDES: usize = 2;
pub const FIND_WEATHER_IN_SEASON: usize = 3;
pub const HANDOFF_TO_DYNAMIC: usize = 4;
pub const EVAL_OFFSET_HOURS: usize = 5;
pub const GET_PREV_DAY_PATTERN: usize = 6;
pub const UPDATE_DYNAMIC: usize = 7;
pub const UPDATE_OVERTIME: usize = 8;
pub const WEATHER_CLOCK_SAVE: usize = 9;
pub const WEATHER_CLOCK_LOAD: usize = 10;

/// The eleven sites of the fork's table, in its installation order: the one
/// patch, then the ten entry detours.
pub const SITES: [Site; 11] = [
    // `Load { rva: 0x3e9_5141, old: &[0x41, 0xB0, 0x01], new: &[0x41, 0x88, 0xD8] }`.
    Site {
        name: "overtime_persist_patch",
        at: 0x3e9_5141,
        len: 3,
        hash: "e57e977aa4129ef76432b0002af67ace9bf3a1e1d882012cf622ce91ad5cfb1a",
        rip_relative: &[],
    },
    // `mov ecx, [rip + ...]` (m_forceTypeIndex), RIP-relative at 2.
    Site {
        name: "clear_weather_persist",
        at: 0x3eb_8510,
        len: 6,
        hash: "18cc15c65e58669de2794afa873b8dbd83d1b25bd10f828c7b7bb5d121f2605b",
        rip_relative: &[2],
    },
    // push rsi; sub rsp, 20h.
    Site {
        name: "reset_weather_overrides",
        at: 0x3e8_fc40,
        len: 5,
        hash: "688a4227070969424c75f0a25532a498f39eb0365a47f67325c97781706004ad",
        rip_relative: &[],
    },
    // push r15, r14, r13.
    Site {
        name: "find_weather_in_season",
        at: 0x237_0a60,
        len: 6,
        hash: "3d55bbeaa91b99fa1f77dc3760e16341f2c05e8b8fa53ad4b9eae157f11b439a",
        rip_relative: &[],
    },
    // push rsi, rdi, rbx; sub rsp, 40h.
    Site {
        name: "handoff_to_dynamic",
        at: 0x237_0c10,
        len: 7,
        hash: "183c2e9371bdb2479ec808a3091bdc67e0d41f3d7299f28b4d4df551ded062f5",
        rip_relative: &[],
    },
    // sub rsp, 38h; mov r8, rdx.
    Site {
        name: "eval_offset_hours",
        at: 0x237_0e40,
        len: 7,
        hash: "cf5aac608c4d53362c6ab4df83b14bdeee7af769a01c2e145ef6c1030a766a70",
        rip_relative: &[],
    },
    // mov edx, [rcx]; mov rax, [rip + ...] (m_weatherSetsPtr), at 5.
    Site {
        name: "get_prev_day_pattern",
        at: 0x237_0f00,
        len: 9,
        hash: "a330812a7564186d8236d3b61ebbd60339fa7cff3d0ce21de07904e4cc08caf0",
        rip_relative: &[5],
    },
    // push rsi; sub rsp, 50h.
    Site {
        name: "update_dynamic",
        at: 0x237_0f50,
        len: 5,
        hash: "56374ae85960fd533e5cf53a6ca19fddba2bf04103d1f49b0e3f608300e6f5a0",
        rip_relative: &[],
    },
    // push r14, rsi, rdi, rbx.
    Site {
        name: "update_overtime",
        at: 0x237_1b40,
        len: 5,
        hash: "5fd475451c47f0c5acf3fc5659256478e10ff502a00080a91812511445c5038a",
        rip_relative: &[],
    },
    // push rsi, rdi; sub rsp, 28h.
    Site {
        name: "weather_clock_save",
        at: 0x288_0cb0,
        len: 6,
        hash: "f66cd1c11b5a3cd775838060b59ad9ad32ab5b989b885dc10615c1ae28800a22",
        rip_relative: &[],
    },
    // push rsi; sub rsp, 20h.
    Site {
        name: "weather_clock_load",
        at: 0x288_0d50,
        len: 5,
        hash: "688a4227070969424c75f0a25532a498f39eb0365a47f67325c97781706004ad",
        rip_relative: &[],
    },
];

/// The facility this loader lacks for the fork's detours, as the startup
/// line says it.
pub const MISSING: &str = "this loader has no detour with a callable original (a trampoline), no access to the xmm \
                            argument registers, and no way to choose a function's return value; four of the ten detours \
                            need them (crates/lvinux-loader/src/callhook.rs)";

/// `LVINUX_WEATHER_FIX=1` turns the fix on. As the fork's own parser
/// (`env_disabled`), unset or a value of `""`, `0`, `off`, `false` or `no`
/// (trimmed, case-insensitive) leaves it out; anything else asks for it.
pub fn asked() -> bool {
    std::env::var("LVINUX_WEATHER_FIX").is_ok_and(|value| {
        !matches!(value.trim().to_ascii_lowercase().as_str(), "" | "0" | "off" | "false" | "no")
    })
}

/// What the all-or-nothing site check decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Every window matched. The fork places the eleven sites on this; this
    /// loader cannot place them yet (the module docs name the missing
    /// primitives), so nothing is written.
    Installed,
    /// A window differed, or did not fit in the image: nothing is placed,
    /// and `site` names the first site that refused, with why.
    Refused { site: &'static str, reason: String },
}

/// The all-or-nothing gate over the real table: every site's window hashes
/// to its pin, or the first that does not is named with why. Nothing is
/// written either way.
pub fn verify(image: &[u8]) -> Verdict {
    verify_sites(image, &SITES)
}

/// [`verify`] over any table (the tests pin their own synthetic windows):
/// all sites must match, and a mismatch names the site and the offset.
pub fn verify_sites(image: &[u8], sites: &[Site]) -> Verdict {
    for site in sites {
        let Some(end) = site.at.checked_add(site.len).filter(|&end| end <= image.len()) else {
            return Verdict::Refused {
                site: site.name,
                reason: format!(
                    "title+{:#x}: the {}-byte window lies past the image's {} bytes",
                    site.at,
                    site.len,
                    image.len()
                ),
            };
        };
        let actual = blake3::hash(&image[site.at..end]).to_hex();
        if actual.as_str() != site.hash {
            return Verdict::Refused {
                site: site.name,
                reason: format!(
                    "title+{:#x}: the {}-byte window hashes to {actual}, not {}",
                    site.at, site.len, site.hash
                ),
            };
        }
    }
    Verdict::Installed
}

/// What [`install`] did. `Blocked` is the all-or-nothing gate passing over a
/// loader that cannot place the detours yet; nothing is ever written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Installed {
    /// `LVINUX_WEATHER_FIX` is off; the title's bytes are not touched.
    Off,
    /// All eleven windows matched, but [`MISSING`] keeps the fix out; the
    /// title's bytes are untouched.
    Blocked(String),
    /// A window differed (or the image is too small): nothing was placed.
    Refused(String),
}

/// Verifies the eleven windows and, when they all match, reports the
/// missing facility instead of placing the fix. Call after the image is
/// mapped and bound, before any title thread runs. Nothing here writes a
/// byte, whatever the verdict: the fork's eleven sites are all or nothing,
/// and this loader can express six of the ten detours at most.
///
/// # Safety
/// `base` is the mapped title image of `size` bytes and stays mapped.
#[cfg(windows)]
pub unsafe fn install(base: usize, size: usize, asked: bool) -> Installed {
    if !asked {
        return Installed::Off;
    }
    // SAFETY: the caller's contract: `size` mapped bytes.
    let image = unsafe { std::slice::from_raw_parts(base as *const u8, size) };
    match verify(image) {
        Verdict::Refused { site, reason } => Installed::Refused(format!(
            "LVINUX_WEATHER_FIX left out: {site} at {reason}; the eleven sites are all-or-nothing, nothing placed"
        )),
        Verdict::Installed => Installed::Blocked(format!(
            "LVINUX_WEATHER_FIX blocked: all eleven sites match, but {MISSING}; nothing placed"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A synthetic image and table: our own bytes (never the title's) at
    /// the real table's names and window lengths, pinned to their own
    /// hashes.
    fn synthetic() -> (Vec<u8>, Vec<Site>) {
        let mut image = vec![0u8; 0x400];
        let mut sites = Vec::with_capacity(SITES.len());
        for (i, real) in SITES.iter().enumerate() {
            let at = 0x100 + i * 0x40;
            let window: Vec<u8> =
                (0..real.len).map(|j| (0xa0 + i as u8).wrapping_add(j as u8)).collect();
            image[at..at + real.len].copy_from_slice(&window);
            sites.push(Site {
                name: real.name,
                at,
                len: real.len,
                hash: Box::leak(blake3::hash(&window).to_hex().to_string().into_boxed_str()),
                rip_relative: &[],
            });
        }
        (image, sites)
    }

    /// All eleven synthetic windows match: the gate admits the fix. (The
    /// title's bytes are not needed to test the mechanism.)
    #[test]
    fn all_eleven_sites_matching_installs() {
        let (image, sites) = synthetic();
        assert_eq!(sites.len(), 11, "the fork has eleven sites");
        assert_eq!(verify_sites(&image, &sites), Verdict::Installed);
    }

    /// One changed byte in one window refuses everything, and the reason
    /// names the site, its offset and the hash that failed.
    #[test]
    fn one_mismatched_window_refuses_and_names_its_site() {
        let (mut image, sites) = synthetic();
        let changed = GET_PREV_DAY_PATTERN;
        let site = sites[changed];
        image[site.at + site.len / 2] ^= 0xff;
        match verify_sites(&image, &sites) {
            Verdict::Refused { site: named, reason } => {
                assert_eq!(named, sites[changed].name, "the first mismatched site is named");
                assert!(
                    reason.contains(&format!("title+{:#x}", sites[changed].at)),
                    "the reason names the offset: {reason}"
                );
                assert!(reason.contains("hashes to"), "the reason names the hash: {reason}");
            }
            Verdict::Installed => panic!("a changed window must refuse"),
        }
    }

    /// A window that does not fit the image refuses too, naming its site.
    #[test]
    fn a_window_past_the_image_is_refused() {
        let (image, sites) = synthetic();
        match verify_sites(&image[..0x102], &sites) {
            Verdict::Refused { site: named, reason } => {
                assert_eq!(named, SITES[0].name);
                assert!(reason.contains("past the image"), "the reason says what happened: {reason}");
            }
            Verdict::Installed => panic!("a window past the image must refuse"),
        }
    }

    /// The table is eleven distinct sites, each pinned by a BLAKE3-64, and
    /// every RIP-relative displacement lies inside its window.
    #[test]
    fn the_table_is_eleven_distinct_sites_pinned_to_this_build() {
        assert_eq!(SITES.len(), 11);
        let mut ats = std::collections::BTreeSet::new();
        for site in SITES {
            assert!(site.at != 0, "{}: no offset", site.name);
            assert!(site.len >= 3, "{}: a window shorter than the patch's three bytes", site.name);
            assert_eq!(site.hash.len(), 64, "{}: not a BLAKE3-64", site.name);
            assert!(site.hash.bytes().all(|b| b.is_ascii_hexdigit()), "{}: not hex", site.name);
            assert!(ats.insert(site.at), "{}: two sites at one offset", site.name);
            for &disp in site.rip_relative {
                assert!(disp + 4 <= site.len, "{}: a displacement past the window", site.name);
            }
        }
    }
}
