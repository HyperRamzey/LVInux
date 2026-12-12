//! Runs a title's original x86-64 code natively, inside our process.
//!
//! Xbox Series X|S executables are x86-64 PE32+ images built for a Zen 2
//! CPU, so the machine code needs no translation. What differs is the
//! platform underneath, so the loader's job is to:
//!
//! 1. [`prepare()`] a lightly patched copy of the image (pure, portable): mark
//!    it as a DLL, remove its entry point and import directory, and detach
//!    its TLS callbacks, so the Windows loader maps it, relocates it,
//!    allocates its static TLS and registers its unwind tables, but runs
//!    none of its code and resolves none of its imports;
//! 2. load that copy as a real module (debuggers, profilers, crash dumps
//!    and stack walks all see it); this step is Windows-only;
//! 3. map the DLLs the title ships beside it the same way
//!    (`load_title_dlls`);
//! 4. bind every import ourselves through an [`ImportResolver`], our
//!    runtime (`lvinux-hle`), the host or the title's DLLs, and route
//!    anything unresolved to a generated stub that reports exactly what
//!    was called;
//! 5. initialise the title's DLLs, then run TLS callbacks and the entry
//!    point on a thread with the stack size the image asks for; from then
//!    on, pass every thread start and end on to the attached images.

#[cfg(windows)]
pub mod callhook;
#[cfg(windows)]
mod console_insn;
#[cfg(windows)]
mod crash;
#[cfg(windows)]
pub mod descriptor_sites;
pub mod detail;
/// Two of ZiZc3's VI-Patch effects (`LVINUX_NO_AIM_VIGNETTE`, `LVINUX_NO_LENS_FLARE`).
pub mod effects;
/// The title's first-person view (`LVINUX_FIRST_PERSON`).
pub mod firstperson;
#[cfg(windows)]
pub mod heap_sites;
pub mod frame_rate;
pub mod prepare;
#[cfg(any(windows, test))]
pub mod rt_preset;
#[cfg(any(windows, test))]
pub(crate) mod publish;
pub mod resolve;
pub mod scenes;
/// The title's own TAA beside an external upscaler (`LVINUX_TAA_BYPASS`).
pub mod taa_bypass;
/// Dynamic weather and seasonal schedule fixes (`LVINUX_WEATHER_FIX`), from
/// sov87's larp-weather-fix through the Gimmzy fork. The eleven sites are
/// pinned; the loader cannot place the detours yet, so nothing is written.
pub mod weather;
#[cfg(windows)]
mod profile;
#[cfg(windows)]
mod stacks;
#[cfg(windows)]
mod threads;
#[cfg(windows)]
mod thunks;
#[cfg(windows)]
mod tls;
#[cfg(windows)]
pub mod write_sites;
#[cfg(windows)]
mod windows;

#[cfg(windows)]
pub use crash::{
    locate, log_crash, log_crashes_to, note_title_output, report_crashes, report_unhandled,
};
#[cfg(all(windows, feature = "diagnostics"))]
pub use crash::save_on_crash;
pub use prepare::{PrepareError, PreparedImage, prepare};
pub use resolve::{ImportResolver, Provenance, Resolution};
// Exported in every Windows build: `profile_on_schedule` is (release runs
// profile too), so `stacks` is compiled either way; keeping the dump entry
// points public leaves no unreferenced code and costs nothing (both do
// nothing without `LVINUX_STACKS` or a crash).
#[cfg(windows)]
pub use stacks::{dump_stacks, dump_stacks_on_schedule};
#[cfg(windows)]
pub use profile::profile_on_schedule;
#[cfg(windows)]
pub use threads::disable_thread_calls;
#[cfg(windows)]
pub use threads::exit_notices;
#[cfg(windows)]
pub use thunks::{UnimplementedPolicy, unimplemented_call_count};
#[cfg(windows)]
pub use windows::{
    BindReport, LoadedImage, MissingImport, SlotError, WithTitleDlls, load, load_title_dll,
    load_title_dlls,
};

/// The variables that name the runner, in the order the line lists them:
/// the ones the Proton script itself reads (`proton:316-1826`), never the
/// rest of the environment, which can hold secrets.
const RUNNER_VARS: [&str; 12] = [
    "PROTONPATH",
    "WINEDLLPATH",
    "STEAM_COMPAT_APP_ID",
    "STEAM_COMPAT_CLIENT_INSTALL_PATH",
    "STEAM_COMPAT_CONFIG",
    "STEAM_COMPAT_DATA_PATH",
    "STEAM_COMPAT_FEX_CONFIG",
    "STEAM_COMPAT_INSTALL_PATH",
    "STEAM_COMPAT_LIBRARY_PATHS",
    "STEAM_COMPAT_MEDIA_PATH",
    "STEAM_COMPAT_TRANSCODED_MEDIA_PATH",
    "GAMEID",
];

/// Names the runner once at startup (`docs/roadmap.md`, the R11 marker): the
/// variables above, then the first three lines of the prefix's
/// `config_info` (its version, font and library paths). Proton prints these
/// only under `PROTON_LOG=1`; a support log of ours should say which runner
/// produced it without asking for that. Values are quoted so a path with
/// spaces stays one field; an unset variable says `<unset>`.
pub fn log_runner() {
    let var = |name: &str| std::env::var(name).ok();
    let config_info =
        config_info_dir(&var).and_then(|dir| std::fs::read_to_string(dir.join("config_info")).ok());
    tracing::info!(target: "lvinux", "runner {}", runner_line(&var, config_info.as_deref()));
}

/// Where `config_info` is written: beside `$WINEPREFIX` (umu-run, a prefix
/// root) or `$STEAM_COMPAT_DATA_PATH` (Steam, whose compat data directory
/// holds it — `compatdata/<id>/config_info`), the first set and non-empty.
fn config_info_dir(lookup: &impl Fn(&str) -> Option<String>) -> Option<std::path::PathBuf> {
    ["WINEPREFIX", "STEAM_COMPAT_DATA_PATH"]
        .iter()
        .filter_map(|name| lookup(name))
        .find(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
}

/// The one-line runner report, from a variable lookup and the `config_info`
/// text (none: no file): pure, so the host tests cover present, missing and
/// partial values without an environment or a prefix.
fn runner_line(lookup: &impl Fn(&str) -> Option<String>, config_info: Option<&str>) -> String {
    let mut fields: Vec<String> = RUNNER_VARS
        .iter()
        .map(|&name| match lookup(name).filter(|value| !value.is_empty()) {
            Some(value) => format!("{name}={value:?}"),
            None => format!("{name}=<unset>"),
        })
        .collect();
    let info: Vec<String> =
        config_info.map(|text| text.lines().take(3).map(|line| format!("{line:?}")).collect()).unwrap_or_default();
    fields.push(if info.is_empty() {
        "config_info=<none>".to_owned()
    } else {
        format!("config_info: {}", info.join(" | "))
    });
    fields.join(" ")
}

/// `DLL_PROCESS_ATTACH`, for TLS callbacks.
pub const DLL_PROCESS_ATTACH: u32 = 1;
/// `DLL_PROCESS_DETACH`.
pub const DLL_PROCESS_DETACH: u32 = 0;

#[cfg(test)]
mod tests {
    /// A variable lookup over fixed pairs, as an environment would be.
    fn vars(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: std::collections::HashMap<String, String> =
            pairs.iter().map(|&(name, value)| (name.to_owned(), value.to_owned())).collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn runner_line_names_every_variable_and_the_config_info() {
        let lookup = vars(&[
            ("PROTONPATH", "/arm"),
            ("WINEDLLPATH", "/arm/files/lib"),
            ("STEAM_COMPAT_DATA_PATH", "/data"),
            ("GAMEID", "0"),
        ]);
        let line = super::runner_line(
            &lookup,
            Some("CachyOS-11.0-100\n/arm/files/share/fonts/\n/arm/files/lib/\n0\n"),
        );
        assert_eq!(
            line,
            "PROTONPATH=\"/arm\" WINEDLLPATH=\"/arm/files/lib\" STEAM_COMPAT_APP_ID=<unset> \
             STEAM_COMPAT_CLIENT_INSTALL_PATH=<unset> STEAM_COMPAT_CONFIG=<unset> \
             STEAM_COMPAT_DATA_PATH=\"/data\" STEAM_COMPAT_FEX_CONFIG=<unset> \
             STEAM_COMPAT_INSTALL_PATH=<unset> STEAM_COMPAT_LIBRARY_PATHS=<unset> \
             STEAM_COMPAT_MEDIA_PATH=<unset> STEAM_COMPAT_TRANSCODED_MEDIA_PATH=<unset> \
             GAMEID=\"0\" config_info: \"CachyOS-11.0-100\" | \"/arm/files/share/fonts/\" | \
             \"/arm/files/lib/\""
        );
    }

    #[test]
    fn runner_line_marks_every_missing_variable_and_a_missing_config_info() {
        let line = super::runner_line(&vars(&[]), None);
        assert_eq!(
            line,
            "PROTONPATH=<unset> WINEDLLPATH=<unset> STEAM_COMPAT_APP_ID=<unset> \
             STEAM_COMPAT_CLIENT_INSTALL_PATH=<unset> STEAM_COMPAT_CONFIG=<unset> \
             STEAM_COMPAT_DATA_PATH=<unset> STEAM_COMPAT_FEX_CONFIG=<unset> \
             STEAM_COMPAT_INSTALL_PATH=<unset> STEAM_COMPAT_LIBRARY_PATHS=<unset> \
             STEAM_COMPAT_MEDIA_PATH=<unset> STEAM_COMPAT_TRANSCODED_MEDIA_PATH=<unset> \
             GAMEID=<unset> config_info=<none>"
        );
    }

    #[test]
    fn runner_line_takes_three_config_info_lines() {
        let line = super::runner_line(&vars(&[]), Some("one\ntwo\nthree\nfour\n"));
        assert!(line.ends_with("config_info: \"one\" | \"two\" | \"three\""));
        let partial = super::runner_line(&vars(&[]), Some("version\nfonts\n"));
        assert!(partial.ends_with("config_info: \"version\" | \"fonts\""));
    }

    #[test]
    fn config_info_dir_reads_the_wine_prefix_then_steam() {
        use std::path::PathBuf;
        let both = vars(&[("WINEPREFIX", "/prefix"), ("STEAM_COMPAT_DATA_PATH", "/data")]);
        assert_eq!(super::config_info_dir(&both), Some(PathBuf::from("/prefix")));
        let steam = vars(&[("STEAM_COMPAT_DATA_PATH", "/data")]);
        assert_eq!(super::config_info_dir(&steam), Some(PathBuf::from("/data")));
        let empty = vars(&[("WINEPREFIX", "")]);
        assert_eq!(super::config_info_dir(&empty), None);
    }
}
