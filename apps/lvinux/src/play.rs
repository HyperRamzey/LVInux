//! `lvinux play`, and `lvinux` started with no command at all (a double
//! click): the title with the settings this fork plays with, so that the
//! program alone, put beside the title's `game_scarlett_master.exe`, is all
//! there is to start. What `scripts\play-foxhound.ps1` does, built in.
//!
//! Nothing is written beside the program or into the title's folder: the
//! settings the F1 menu saves (`lvinux-settings.txt`), the logs and NVIDIA's
//! files are kept under `%LOCALAPPDATA%\lvinux`, where the caches and the
//! saves already are.
//!
//! NVIDIA's DLSS and frame generation files are NVIDIA's and are not part of
//! this program. Where they are missing, the first start asks once whether to
//! fetch them from NVIDIA's own GitHub (`lvinux get-dlss` does it later);
//! without them the title runs with its own upscaling.
//!
//! AMD's FSR 3 frame generation files are AMD's, likewise: on a card without
//! DLSS Frame Generation (or with FSR 3 chosen in F1) the first start asks
//! once whether to fetch them from AMD's own GitHub (`lvinux get-fsr`).
//!
//! The one thing that goes beside the program: on a PC whose Direct3D 12 runs
//! no shader model 6.6 (Windows 10's own stops at 6.5), Microsoft's newer
//! runtime, `D3D12\D3D12Core.dll` from Microsoft's NuGet package, after asking
//! (`lvinux get-d3d12`). Windows loads it only from there (main.rs).
//!
//! MFG Unlocker, someone else's mod that unlocks DLSS Frame Generation on RTX
//! 20 and 30 cards, is an option (F1, MFG UNLOCKER; off by default, asked once
//! on such a card): on, it is fetched from its author's GitHub release into
//! `%LOCALAPPDATA%\lvinux\mfg-unlocker` and loaded by this program at a start
//! with DLSS frame generation on or ready (`lvinux get-mfg` fetches it by
//! hand). It writes its own logs and settings beside the program.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// The title's executable, looked for beside this program.
const GAME: &str = "game_scarlett_master.exe";

/// `scripts\get-nvidia-sdks.ps1`, run by Windows PowerShell.
const FETCH: &str = include_str!("../../../scripts/get-nvidia-sdks.ps1");

/// `scripts\get-amd-fsr.ps1`, run by Windows PowerShell.
const FETCH_FSR: &str = include_str!("../../../scripts/get-amd-fsr.ps1");

/// `scripts\get-d3d12.ps1`, run by Windows PowerShell.
const FETCH_D3D12: &str = include_str!("../../../scripts/get-d3d12.ps1");

/// The two AMD files FSR 3 frame generation loads.
const FSR_FILES: [&str; 2] = ["amd_fidelityfx_loader_dx12.dll", "amd_fidelityfx_framegeneration_dx12.dll"];

/// The settings the title is started with (`scripts\play-foxhound.ps1` has
/// the same, with what each is for).
const SETTINGS: &[(&str, &str)] = &[
    // Submission and copy machinery
    ("LVINUX_THIN", "1"),
    ("LVINUX_JOIN_PARTS", "8"),
    ("LVINUX_RELAY", "2"),
    ("LVINUX_RELAY_COPY", "1"),
    ("LVINUX_WIDE_BACK", "1"),
    ("LVINUX_CARD_REHASH_RUNS", "1"),
    ("LVINUX_JOIN_COPIES", "1"),
    ("LVINUX_CARD_STEPS", "2"),
    // Not LVINUX_CARD_AWAKE (a compute job kept running between the submissions): measured in
    // the game it was slower, 17.4 frames a second against 19.0 on an RTX 4070 Ti SUPER, and it
    // held a menu back (#771). `--set LVINUX_CARD_AWAKE=1` turns it on.
    ("LVINUX_CARD_BUFFERS_MIN_KB", "64"),
    ("LVINUX_INDIRECT_WINDOW", "1"),
    ("LVINUX_INDIRECT_BATCH", "2"),
    ("LVINUX_UPLOAD_AHEAD", "1"),
    ("LVINUX_SHOW_AFTER", "1"),
    ("LVINUX_MAP_THREADS", "1"),
    // A frame's texture passes within 8 ms together; helpers woken at each submission's start
    // (foxhound 0.2.0-pre.4, from its PR #13; its launcher sets 8 and 1)
    ("LVINUX_TEXSPK_PASS_MS", "8"),
    ("LVINUX_PASSES_HOT", "1"),
    // The layer's threads a frame waits for, above normal priority (foxhound: cutscene worst second 74.8 -> 63.8 ms)
    ("LVINUX_HELPER_PRIORITY", "1"),
    // Shader writes into big write-combined copies stay on the card
    ("LVINUX_WC_NO_BACK", "1"),
    ("LVINUX_WC_NO_BACK_MIN_KB", "1024"),
    // The title's page-mapping copies kept without Windows views
    ("LVINUX_SOFT_VIEWS", "copies"),
    // Textures
    ("LVINUX_TEXTURE_POOL", "1"),
    ("LVINUX_RIPE_BLOCKS", "0"),
    ("LVINUX_TEXTURE_NO_WAIT", "1"),
    ("LVINUX_TEXTURE_CATCHUP", "1"),
    ("LVINUX_TEXTURE_STAGE_MS", "24"),
    // Off again (2026-11-28) while foliage flickers in play: was "auto".
    ("LVINUX_LEVELS_ON_DEMAND", "0"),
    // Off while foliage flickers in the combined build (#1006 with wave 1, 2026-11-28).
    ("LVINUX_PRELUDE_UPLOADS", "1"),
    ("LVINUX_SHOW_NEW_LATER", "1"),
    // Small textures at 4 KiB in the pool. One switch, RTX 2060, Series S:
    // about 10 fps to 13, about 800 MB less on the card (2026-11-28).
    // The device losses that kept this off are where the switch is read.
    // Off again (2026-11-28): with it on, trees flashed in and out in play.
    ("LVINUX_POOL_SMALL", "0"),
    ("LVINUX_TABLED_REREAD", "1"),
    ("LVINUX_QUEUE_HOST_TEXTURES", "0"),
    // Descriptor heaps' records
    ("LVINUX_HEAP_SYNC_FIRST", "1"),
    ("LVINUX_SYNC_IN_PLACE", "1"),
    ("LVINUX_SPANS_QUICK", "1"),
    ("LVINUX_SYNC_FINE", "1"),
    ("LVINUX_HEAP_SYNC_AT_SUBMIT", "1"),
    // Light without the title's ray tracing
    ("LVINUX_AMBIENT", "0.8"),
    ("LVINUX_AMBIENT_AIR", "1"),
    // (LVINUX_AMBIENT_SPECULAR off: its stand-in reflections took garbage colours, whole
    // vehicles green or purple, 2026-11-28; F1 REFLECTION ESTIMATE turns it on)
    // Rays miss every node while the structure builder is off (no garbage
    // light from unbuilt structures: purple/magenta plants)
    ("LVINUX_BVH_MISS", "1"),
    // NaN and infinity in written colours become 0 (no black blobs spread
    // by blur and the temporal upscaler)
    ("LVINUX_NAN_SCRUB", "1"),
    // Submitting thread: a submission prepared while the one before is sent, big card copies
    // compared only where written lately, table entries a list brought up to date left as they
    // are. Together on an RTX 5080, native 1440p: +4-5 fps (30.9/30.1 to 36.4/34.2), frames over
    // 50 ms 29-44 to 2-25 per 1,000.
    ("LVINUX_SUBMIT_SPLIT", "1"),
    ("LVINUX_LAZY_COMPARE_MB", "64"),
    ("LVINUX_LAZY_NARROW", "1"),
    ("LVINUX_TABLE_SAME", "1"),
    // Pixel programs keep the console's early depth test
    ("LVINUX_EARLY_DEPTH", "1"),
    // Each program's constant table starts where its instructions end, as `scripts\play-foxhound.ps1` does; as a
    // code default a native-Windows RTX 3080 Ti measured 76-224 ms of card time instead of 18-19 (ce27154a), so
    // the translator keeps it off. A saved setting or `--set LVINUX_CODE_TABLE_AFTER=0` turns it off for an A/B.
    ("LVINUX_CODE_TABLE_AFTER", "1"),
    // No pass is left out by default (LVINUX_LEAVE_OUT unset). The decal heap's
    // defragmentation (02384a60fda6f2d0, once 11.85 ms of the card a frame on
    // 64-lane waves spun on 32 lanes) is about 26 us a dispatch now; the heat haze
    // (731a39171b568298) was left out for smears behind characters, from depth the
    // early depth test (LVINUX_EARLY_DEPTH, on) keeps right now. Both run with
    // nothing seen wrong (2026-12-02, RTX 3080, Series S, DLSS Quality, frames
    // captured). The F1 row can still leave out the heat haze, or both.
    // Pipelines the title makes are written down, for `lvinux warm`
    ("LVINUX_PIPELINE_BOOK", "1"),
    // Memory stack (skornuta): texture slots left unused are given back, old command allocators
    // are taken anew, small buffers share card memory (off since .8; on again 2026-11-28)
    ("LVINUX_SLOT_EVICT", "1"),
    // Off (2026-11-30): the marks are a read of their buffer, a branch and an atomic write
    // at every texture a shader picks from the heap, in 839 of a frame's 1231 shaders. On an
    // RTX 3090 at native 1440p a recorded frame took 62.8 ms on the card with them and 52.1
    // without (the same picture), and the opening's two steady stretches 47.6 -> 40.4 and
    // 42.3 -> 37.0 ms a frame (one run each). Without them every slot picked by index
    // counts as sampled lately (the order of uploads, first uploads over the room line);
    // slot eviction by them was off already. `LVINUX_SAMPLED_MARKS=1` has them again.
    ("LVINUX_SAMPLED_MARKS", "0"),
    // Off (2026-11-28): textures it let go flickered on foliage in play.
    ("LVINUX_SAMPLED_EVICT", "0"),
    ("LVINUX_ALLOCATOR_TRIM", "1"),
    ("LVINUX_BUDGET_PACK", "1"),
    // The set the 2026-11-30 native 1440p route benches ran with (route2,
    // DLAA, every run recorded and checked frame by frame): 15.7 fps without
    // it, 17.4-18.4 with it (stack9), dips 12.7-15.7 instead of 8.8-10.
    ("LVINUX_CARD_ALL", "1"),
    ("LVINUX_UAV_FOLD", "1"),
    ("LVINUX_WAIT_SHARE", "1"),
    ("LVINUX_QUIET_WAITS", "1"),
    ("LVINUX_COMPILE_MEMORY", "0"),
    ("LVINUX_TEXTURE_SOFT_MB", "3000"),
    ("LVINUX_CARD_CPU_FILE", "1"),
    // Shader writes copied back only in these memory classes (#3838): copy-back
    // 12.9 -> 10 ms, +1 fps here, confirmed on a 5070 Ti, 5090 and 4080 SUPER.
    // Not used with hardware ray tracing (DXR lighting swapped every frame).
    // MIN_BYTES 1024: smaller write-combined results (exposure) still come back.
    ("LVINUX_UNIFIED_BACK", "wc,coherent,cpu-only,unknown"),
    ("LVINUX_WC_PIECES", "2"),
    ("LVINUX_WC_NO_BACK_PC", "1"),
    ("LVINUX_WC_NO_BACK_MIN_BYTES", "1024"),
];

/// Settings a start keeps from its surroundings. Every other `LVINUX_...`
/// variable of a previous start is cleared before this start's settings are
/// put in (a restart from the menu inherits the last run's environment), so
/// that the previous run does not decide this one: its own choices, and what
/// it changed while it played (a save folder, an exposure, a menu switch read
/// at every use), are gone.
///
/// A switch the player gave is not a previous start's. The first start of a
/// chain carries the `LVINUX_...` names of its own environment (see
/// [`carried_switches`]), so `LVINUX_HW_RT=1 lvinux play` reaches the loader's
/// `hwrt` and `LVINUX_KEEP_RAM_GB=24 lvinux play` reaches [`keep_ram`], both
/// read after `prepare`; only [`ONE_SHOT`], which `main` reads before it, is
/// not carried. A restart inherits the record and keeps carrying them.
///
/// `LVINUX_HOME` and `LVINUX_ADAPTER` are read again after the clearing:
/// the cache and save folders (`Config::load` in `run`), the restart the F1
/// menu or the warm-up starts (which inherits this environment), and the
/// card the host device is made on. Cleared, the caches and saves went to
/// `%LOCALAPPDATA%` with `LVINUX_HOME` set (#472), and a named card was
/// passed over for the one with the most memory.
const KEPT: &[&str] = &[
    "LVINUX_HOME",
    "LVINUX_ADAPTER",
    "LVINUX_CONFIG",
    "LVINUX_GAME_DIR",
    "LVINUX_CACHE_DIR",
    "LVINUX_DATA_DIR",
    "LVINUX_STREAMLINE_DIR",
    "LVINUX_FIDELITYFX_DIR",
    "LVINUX_LOG",
    "LVINUX_ALLOW_MODDED",
    "LVINUX_MENU_PAD",
    "LVINUX_NATIVE_MOUSE",
    "LVINUX_MOUSE_SENS",
    "LVINUX_MOUSE_INVERT_Y",
    "LVINUX_WHEEL_SENS",
    "LVINUX_WHEEL_SCROLL_INVERT",
    "LVINUX_MAP_DRAG_SENS",
    "LVINUX_MAP_DRAG_INVERT",
    "LVINUX_MENU_MOUSE",
    "LVINUX_VEHICLE_AUTO_CENTER",
    "LVINUX_PROMPTS",
    // HDR stays opt-in: no `SETTINGS` entry sets any of these, so a start
    // must keep the player's HDR configuration from its surroundings (a
    // restart from the menu inherits the last run's environment; docs/hdr.md).
    "LVINUX_HDR",
    "LVINUX_HDR_MIN_NITS",
    "LVINUX_HDR_MAX_NITS",
    "LVINUX_HDR_FULL_NITS",
    "LVINUX_HDR_PAPER_WHITE",
    "LVINUX_HDR_OUTPUT",
    "LVINUX_HDR_KDE_CONFIG",
];

/// The switches a start carries from the player's own environment: the
/// `LVINUX_...` names it held before this start's settings were put in,
/// separated by spaces. [`prepare`] writes it into the environment so that a
/// restart the F1 menu starts (which inherits this process's environment)
/// keeps them.
const CARRIED: &str = "LVINUX_MENU_CARRIED";

/// `LVINUX_...` names `main` reads before [`prepare`] puts the settings in
/// (`Command::Play`): one start's own actions, never carried into the next —
/// a carried `LVINUX_CLEAR_SHADERS=1` would clear the shader cache at every
/// restart, and a carried `LVINUX_PRELOAD=1` would preload again at each.
const ONE_SHOT: [&str; 2] = ["LVINUX_PRELOAD", "LVINUX_CLEAR_SHADERS"];

/// A `LVINUX_...` name, in any case, as Windows reads the names.
fn is_switch(name: &str) -> bool {
    name.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("LVINUX_"))
}

/// A `LVINUX_...` variable of the surroundings that is the last start's, not
/// one the player gave: the only ones a start clears. A kept name stays, a
/// carried name stays, and a name this start's settings set is not cleared
/// either — the settings are put in after the clearing, and Windows reads the
/// names without case, so their value is the one left.
fn stale_switch(name: &str, carried: &[String], settings: &BTreeMap<String, String>) -> bool {
    is_switch(name)
        && !KEPT.iter().any(|kept| name.eq_ignore_ascii_case(kept))
        && !carried.iter().any(|kept| name.eq_ignore_ascii_case(kept))
        && !settings.keys().any(|set| name.eq_ignore_ascii_case(set))
}

/// The switches this start carries from the player's own environment.
///
/// `record`: the [`CARRIED`] value of the environment this start inherits, if
/// there is one (a restart from the menu inherits this process's). Without
/// one — the first start of a chain, from a shell or from
/// `scripts\play-foxhound.ps1` — the surroundings are the player's own, and
/// every `LVINUX_...` switch in them is carried save the one-shot actions of
/// [`ONE_SHOT`] and the names this start's settings set themselves (a menu
/// choice or `--set` wins over the surroundings, as it does over the menu
/// file; those names are put in from the settings).
fn carried_switches(
    record: Option<&str>,
    names: impl Iterator<Item = String>,
    settings: &BTreeMap<String, String>,
) -> Vec<String> {
    if let Some(record) = record {
        return record.split_whitespace().map(str::to_owned).collect();
    }
    names
        .filter(|name| is_switch(name))
        .filter(|name| !ONE_SHOT.iter().any(|one| name.eq_ignore_ascii_case(one)))
        .filter(|name| !settings.keys().any(|set| name.eq_ignore_ascii_case(set)))
        .collect()
}

const FG_TYPES: [&str; 4] = ["auto", "dlss", "fsr", "fsr4"];
/// Not a switch: what `settings` turned off for want of DLSS, for `prepare` to say and take out.
const NO_DLSS_NOTE: &str = "LVINUX_MENU_NO_DLSS_NOTE";
/// The default mouse and keyboard bindings, written beside the settings on first use.
const MNK_BINDINGS: &str = include_str!("../../../bindings.ini");

/// Writes the default bindings to `file` if nothing is there, and never over a file that is:
/// the file is made and opened in one step that fails when it exists (`create_new`), and
/// that is taken as done. It was "not a file? then write", two steps: a `bindings.ini` the
/// first could not see (a file the system would not answer for just then, or one made in
/// between by a second start or by the player) was emptied and written over by the second,
/// and the keys the player had set were gone.
fn default_bindings(file: &Path) -> std::io::Result<()> {
    match std::fs::OpenOptions::new().write(true).create_new(true).open(file) {
        Ok(mut new) => new.write_all(MNK_BINDINGS.as_bytes()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

const RESOLUTIONS: [&str; 3] = ["1440", "1080to1440", "4k"];
const DLSS_MODES: [&str; 6] = ["off", "dlaa", "quality", "balanced", "performance", "ultraperformance"];
/// The Series S scene heights the F1 menu offers and the DLSS mode of each: the picture
/// is 1920x1080, the scene that mode's share of it (720: the game's own size, and what
/// it stays at without DLSS: the title's own FidelityFX path from 540 stopped it at the
/// start, 0xc0000094, a division by zero in the title, 2026-11-28).
/// 360 (ultra performance) is also the one size DLSS takes where a driver-side DLSS override
/// at ultra performance answers 640x360 for every mode (an RTX 3060, 2026-11-28).
/// No 1080: with its scene at DLAA's 1920x1080 the Series S title stops during the boot
/// screens (`Mode::on_console`, #707, #710), so DLAA asked on Series S (the DLSS line,
/// `--dlss dlaa`, a 1080 saved before) is 720's quality.
const S_SIZES: [(&str, &str); 4] = [("720", "quality"), ("626", "balanced"), ("540", "performance"), ("360", "ultraperformance")];

#[derive(clap::Args, Clone, Debug)]
pub(crate) struct Play {
    /// The title's executable. Without it: `game_scarlett_master.exe` beside
    /// this program, else in the current folder.
    exe: Option<PathBuf>,
    /// The Series S profile (1280x720 inside: faster, softer).
    #[arg(long)]
    series_s: bool,
    /// 1440: output and scene 2560x1440; 1080to1440: scene 1920x1080
    /// upscaled by the title; 4k: the stock 3840x2160 output.
    #[arg(long, default_value = "1440", value_parser = RESOLUTIONS)]
    res: String,
    /// DLSS in place of the title's upscaling (needs NVIDIA's files); dlaa is
    /// quality on Series S, whose game stops at DLAA's scene size.
    #[arg(long, default_value = "quality", value_parser = DLSS_MODES)]
    dlss: String,
    /// DLSS frame generation on from the start: frames shown for each one
    /// rendered, 2 to 6. Without it, it is off (see `--framegen-ready`).
    #[arg(long, value_parser = clap::value_parser!(u32).range(2..=6))]
    framegen: Option<u32>,
    /// Frame generation made ready but off at the start, so that the F1 menu
    /// switches it while playing. Not by default: ready but off, frames go
    /// through Streamline's swap chain, which held an RTX 5070 Ti's first
    /// playable part at 14 a second (20 without).
    #[arg(long)]
    framegen_ready: bool,
    /// (The default now; still taken.)
    #[arg(long)]
    no_framegen_ready: bool,
    /// Which frame generation: auto (DLSS frame generation where the card has
    /// it, RTX 40 and later, else AMD FSR 3), dlss, fsr, or experimental fsr4 (2X at most).
    /// FSR 4 can use the SDK's PC FidelityFX upscaler. FSR 3
    /// needs AMD's FidelityFX DLLs (`LVINUX_FIDELITYFX_DIR`, else a
    /// `fidelityfx` folder beside this program) and DLSS on, on either console.
    #[arg(long, default_value = "auto", value_parser = FG_TYPES)]
    fg_type: String,
    /// Frames a second at most (30: the title's own rate; 1000: no cap).
    #[arg(long, default_value_t = 1000, value_parser = clap::value_parser!(u32).range(1..=1000))]
    fps: u32,
    /// Add or override a switch, as often as needed: `--set LVINUX_X=1`.
    #[arg(long = "set", value_name = "NAME=VALUE", value_parser = crate::switches::switch_arg)]
    more: Vec<String>,
    /// Make every shader before the title starts (`lvinux preload`, as the
    /// F1 menu's "PRELOAD SHADERS" does): a while, maybe long.
    #[arg(long)]
    pub(crate) preload: bool,
}

/// What a preload is, said before it begins.
pub(crate) fn explain_preload() {
    println!();
    println!("Preloading shaders: every shader of the title is translated, then the pipelines the game");
    println!("made in earlier runs are built, and those it needs while loading are stored where it loads");
    println!("them from at the start, so it does not stop to make them while you play.");
    println!("This takes a while, and possibly a long time, depending on your hardware (CPU above all).");
    println!("What is done is kept: stopped (close this window), the next preload goes on from there.");
    println!("A later update of this build, or a new graphics driver, may need a new preload.");
    println!();
}

/// The cache's folders `clear_shaders` deletes: the translated shaders, and the
/// pipelines made of them with what was written down of them (the pipeline
/// book, the library, the warm-up's progress). The translated title (`images`)
/// is left: it is not made of shaders, and making it again takes a while.
const SHADER_FOLDERS: [&str; 2] = ["shaders", "pipelines"];

/// The F1 menu's "CLEAR SHADER CACHE" (`LVINUX_CLEAR_SHADERS=1` at the start
/// it asks for, #496) and `lvinux clear-shaders`: deletes what the title's
/// shaders were made into so far, so the next start makes them again (as the
/// game goes, or all at once with a preload). Settings, saves and logs are not
/// in the cache and stay; the graphics driver's own copies are in its shader
/// cache, which Windows' Disk Cleanup (DirectX Shader Cache) clears.
pub(crate) fn clear_shaders() -> Result<()> {
    let cfg = lvinux_core::Config::load()?;
    println!("Clearing the shader cache in {} ...", cfg.cache_dir.display());
    let freed = clear_shaders_in(&cfg.cache_dir)
        .with_context(|| format!("clearing the shader cache in {} (is the game still running?)", cfg.cache_dir.display()))?;
    println!("Shader cache cleared: {:.0} MB freed. Shaders are made again as you play, or all at once with a preload.", freed as f64 / 1e6);
    Ok(())
}

/// Deletes `SHADER_FOLDERS` in `cache` and returns how many bytes their files
/// held. A folder that is not there is not an error. A cache inside a source
/// tree is refused before anything is deleted: every other cache path checks
/// the asset policy first (`Config::cache_subdir`), and this one deletes.
fn clear_shaders_in(cache: &Path) -> Result<u64> {
    lvinux_core::ensure_outside_repo(cache)
        .with_context(|| format!("refusing to clear the shader cache in {}", cache.display()))?;
    fn size(dir: &Path) -> u64 {
        let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
        entries
            .flatten()
            .map(|e| match e.file_type() {
                Ok(t) if t.is_dir() => size(&e.path()),
                Ok(t) if t.is_file() => e.metadata().map_or(0, |m| m.len()),
                _ => 0,
            })
            .sum()
    }
    let mut freed = 0;
    for folder in SHADER_FOLDERS {
        let dir = cache.join(folder);
        if !dir.is_dir() {
            continue;
        }
        let held = size(&dir);
        std::fs::remove_dir_all(&dir)?;
        freed += held;
    }
    Ok(freed)
}

/// Runs `lvinux preload` over the title's folder with this start's settings
/// (the translations depend on them), then lets the start go on, whatever came of it.
pub(crate) fn preload(exe: &Path, warmup_mark: Option<&Path>) {
    let folder = exe.parent().map(Path::to_path_buf).unwrap_or_default();
    let began = std::time::Instant::now();
    let done = std::env::current_exe().and_then(|program| {
        std::process::Command::new(program)
            .arg("preload")
            .arg(&folder)
            // Its own lines in this window; the start's log is the title's.
            .env_remove("LVINUX_LOG_FILE")
            .status()
    });
    finish_preload(done, warmup_mark, began.elapsed().as_secs_f64() / 60.0);
}

fn finish_preload(done: std::io::Result<std::process::ExitStatus>, warmup_mark: Option<&Path>, minutes: f64) {
    match done {
        Ok(s) if s.success() => {
            if let Some(mark) = warmup_mark {
                // The marker records a completed preload. Its presence alone matters.
                let written = mark.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| {
                    std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(mark)
                });
                if let Err(e) = written {
                    println!("Could not record the completed preload ({}): {e}", mark.display());
                }
            }
            println!("Shaders preloaded in {minutes:.1} min. Starting the game.");
        }
        Ok(s) => println!("The preload stopped ({s}) after {minutes:.1} min; what it did is kept. Starting the game."),
        Err(e) => println!("The preload did not start ({e}). Starting the game."),
    }
}

/// `path` without the verbatim prefix `fs::canonicalize` gives it on Windows:
/// `\\?\C:\x` becomes `C:\x`, and a network share's `\\?\UNC\server\share\x`
/// (or a mapped drive's) becomes `\\server\share\x`.
fn without_verbatim_prefix(path: &Path) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path.to_path_buf();
    };
    match text.strip_prefix(r"\\?\UNC\") {
        Some(rest) => PathBuf::from(format!(r"\\{rest}")),
        None => PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(text)),
    }
}

/// `%LOCALAPPDATA%\lvinux`, or the folder `LVINUX_HOME` names. Everything
/// under it is written at a start (logs, settings, bindings, fetched SDKs), so
/// it must be outside the source tree — `LVINUX_HOME=<repo>` would otherwise
/// put game-derived files there (asset policy rule #1,
/// `docs/asset-policy.md`).
fn home() -> Result<PathBuf> {
    let home = if let Some(home) = lvinux_core::config::home_override() {
        home
    } else {
        let base = std::env::var_os("LOCALAPPDATA").context("no %LOCALAPPDATA% to keep settings and logs in")?;
        PathBuf::from(base).join("lvinux")
    };
    lvinux_core::ensure_outside_repo(&home)?;
    Ok(home)
}

/// The folder vkd3d-proton keeps the pipelines it compiled in, named at a
/// start: the player's own `VKD3D_SHADER_CACHE_PATH` is kept as it is (`None`
/// here, nothing is set), and without one the cache goes under `home` — the
/// same folder the other caches are in, which [`home`] keeps outside the
/// repository (asset policy rule #1). Named only under Wine ([`prepare`]):
/// native Windows' Direct3D 12 never reads the variable.
fn vkd3d_cache_path(explicit: Option<&OsStr>, home: &Path) -> Option<PathBuf> {
    match explicit {
        Some(named) if !named.is_empty() => None,
        _ => Some(home.join("vkd3d")),
    }
}

/// `lvinux pads`: the pad settings `lvinux-settings.txt` holds (`LVINUX_PAD_BUTTONS`,
/// `LVINUX_GENERIC_PADS`, `LVINUX_DUALSENSE`) put into the environment, as a start puts them,
/// so it shows what the game will read. One already in the environment is kept.
pub fn pad_settings() {
    let Ok(home) = home() else { return };
    let text = std::fs::read_to_string(home.join("lvinux-settings.txt")).unwrap_or_default();
    // The last line of a setting wins, as at a start.
    for (k, v) in parse_menu(&text).into_iter().rev() {
        let pads = k.starts_with("LVINUX_PAD_") || k == "LVINUX_GENERIC_PADS" || k == "LVINUX_DUALSENSE";
        if pads && std::env::var_os(&k).is_none() {
            // SAFETY: called before any other thread is started.
            unsafe { std::env::set_var(k, v) };
        }
    }
}

/// Where `lvinux get-dlss` puts NVIDIA's files.
fn nvidia_home() -> Result<PathBuf> {
    Ok(home()?.join("nvidia-sdk"))
}

fn has_streamline(dir: &Path) -> bool {
    dir.join("sl.interposer.dll").is_file()
}

/// The folder with NVIDIA's files: the one `LVINUX_STREAMLINE_DIR` names,
/// where `get-dlss` puts them, or beside this program (a repository's
/// `nvidia-sdk`, or the files themselves).
fn streamline_dir(here: &Path) -> Option<PathBuf> {
    let named = std::env::var_os("LVINUX_STREAMLINE_DIR").filter(|v| !v.is_empty()).map(PathBuf::from);
    let ours = nvidia_home().ok().map(|d| d.join("Streamline").join("bin").join("x64"));
    let beside = [here.join("nvidia-sdk").join("Streamline").join("bin").join("x64"), here.to_path_buf()];
    named.into_iter().chain(ours).chain(beside).find(|d| has_streamline(d))
}

/// Where `lvinux get-fsr` puts AMD's files.
fn amd_home() -> Result<PathBuf> {
    Ok(home()?.join("amd-fidelityfx"))
}

fn has_fsr(dir: &Path) -> bool {
    FSR_FILES.iter().all(|f| dir.join(f).is_file())
}

/// The folder with AMD's FSR 3 files: the one `LVINUX_FIDELITYFX_DIR` names,
/// where `get-fsr` puts them, or beside this program (a `fidelityfx` folder,
/// a repository's `amd-sdk`, or the files themselves).
fn fidelityfx_dir(here: &Path) -> Option<PathBuf> {
    let named = std::env::var_os("LVINUX_FIDELITYFX_DIR").filter(|v| !v.is_empty()).map(PathBuf::from);
    let ours = amd_home().ok();
    let beside = [here.join("fidelityfx"), here.join("amd-sdk").join("FidelityFX").join("bin"), here.to_path_buf()];
    named.into_iter().chain(ours).chain(beside).find(|d| has_fsr(d))
}

/// The lines `NAME=value` of the menu's file.
fn parse_menu(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .filter(|(k, _)| {
            k.starts_with("LVINUX_") && k.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        })
        .collect()
}

/// The settings of a start and whether it is the Series S profile: the
/// options, what the menu saved over them (`menu`), `--set` over both.
/// `streamline`: the folder with NVIDIA's files, if there is one.
fn settings(o: &Play, menu: &[(String, String)], streamline: Option<&Path>) -> (BTreeMap<String, String>, bool) {
    let saved = |k: &str| menu.iter().rev().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
    let series_s = saved("LVINUX_MENU_CONSOLE").map_or(o.series_s, |c| c == "series-s");
    let res = saved("LVINUX_MENU_RES").filter(|r| RESOLUTIONS.contains(r)).unwrap_or(&o.res);
    let saved_dlss = saved("LVINUX_MENU_DLSS").filter(|d| DLSS_MODES.contains(d));
    let mut dlss = saved_dlss.unwrap_or(&o.dlss);
    // Series S picture: the scene's size, which with DLSS on is its mode (the menu keeps the
    // two matched); not saved yet, it is the DLSS mode's. DLAA has none (`S_SIZES`): 720.
    let s_res = saved("LVINUX_MENU_S_RES")
        .and_then(|r| S_SIZES.iter().find(|(h, _)| *h == r))
        .or_else(|| S_SIZES.iter().find(|(_, m)| *m == dlss))
        .map_or("720", |(h, _)| *h);
    if series_s
        && dlss != "off"
        && let Some((_, mode)) = S_SIZES.iter().find(|(h, _)| *h == s_res)
    {
        dlss = *mode;
    }
    // 0: off; 2 to 6: that many frames shown for each one rendered (1, from an older file: 2).
    let (mut framegen, mut times) = (o.framegen.is_some(), o.framegen.unwrap_or(2));
    if let Some(saved) = saved("LVINUX_MENU_FRAMEGEN") {
        let n = saved.parse::<u32>().ok().filter(|n| (1..=6).contains(n));
        framegen = n.is_some();
        if let Some(n) = n.filter(|n| *n >= 2) {
            times = n;
        }
    }
    let fg_type = saved("LVINUX_MENU_FG_TYPE").filter(|t| FG_TYPES.contains(t)).unwrap_or(&o.fg_type);
    let pc_fsr = fg_type == "fsr4";
    let fps = saved("LVINUX_MENU_FPS")
        .and_then(|f| f.parse::<u32>().ok())
        .filter(|f| (1..=1000).contains(f))
        .unwrap_or(o.fps);

    let mut s: BTreeMap<String, String> = SETTINGS.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
    let mut set = |k: &str, v: &str| drop(s.insert(k.to_owned(), v.to_owned()));
    if !series_s {
        match res {
            "1440" => set("LVINUX_NATIVE_1440P", "1"),
            "1080to1440" => set("LVINUX_RENDER_1080P", "1"),
            _ => {}
        }
    }
    let (mut dlss_on, mut framegen_x) = (false, None);
    if pc_fsr {
        set("LVINUX_PC_FSR", "1");
        // The PC upscaler takes `--dlss`'s mode as its own, as play-foxhound.ps1
        // does; with DLSS off, quality is the only size asked for.
        set("LVINUX_DLSS_MODE", if dlss == "off" { "quality" } else { dlss });
    }
    if !pc_fsr && dlss != "off"
        && let Some(dir) = streamline
    {
        dlss_on = true;
        set("LVINUX_DLSS", "1");
        set("LVINUX_DLSS_MODE", dlss);
        set("LVINUX_STREAMLINE_DIR", &dir.to_string_lossy());
        if framegen {
            framegen_x = Some(times);
        } else if o.framegen_ready && !o.no_framegen_ready {
            framegen_x = Some(0); // ready, off
        }
        if let Some(x) = framegen_x {
            set("LVINUX_FRAMEGEN", "1");
            set("LVINUX_FRAMEGEN_X", &x.to_string());
            // Frame generation takes 1.5 to 2 GB of the card's memory, which the layer
            // otherwise fills with textures: on from the start it is left a fifth of the
            // budget; ready but off, a little less is held back.
            set("LVINUX_TEXTURE_ROOM_PERCENT", if framegen { "80" } else { "86" });
            set("LVINUX_FRAMEGEN_ROOM_RESERVE", "1");
        }
    }
    // AMD FSR 3 frame generation, made ready as DLSS frame generation is: auto, the layer uses
    // it only where DLSS frame generation does not run; fsr, DLSS frame generation is not asked.
    // The layer checks the files and the card and says at the start what runs and why not.
    // Only with DLSS upscaling on (not DLAA, which runs at native resolution): it never runs
    // without DLSS's upscaling, and made ready without it (the
    // title's FidelityFX then left with AMD's files) the title stopped during the boot screens
    // (0x80000003 at +0x2219650, or exit code 3; #331, #459: --no-framegen-ready avoided it).
    let wants_fg = framegen || o.framegen_ready && !o.no_framegen_ready;
    if (pc_fsr || dlss_on && dlss != "dlaa" && fg_type != "dlss") && wants_fg {
        set("LVINUX_FSR_FRAMEGEN", if pc_fsr { "4" } else { "1" });
        if matches!(fg_type, "fsr" | "fsr4") {
            s.remove("LVINUX_FRAMEGEN");
        }
        let mut set = |k: &str, v: &str| drop(s.insert(k.to_owned(), v.to_owned()));
        let x = *framegen_x.get_or_insert(if framegen { times } else { 0 });
        set("LVINUX_FRAMEGEN_X", &x.to_string());
        if !s.contains_key("LVINUX_TEXTURE_ROOM_PERCENT") {
            s.insert("LVINUX_TEXTURE_ROOM_PERCENT".to_owned(), if framegen { "80" } else { "86" }.to_owned());
            s.insert("LVINUX_FRAMEGEN_ROOM_RESERVE".to_owned(), "1".to_owned());
        }
    }
    let mut set = |k: &str, v: &str| drop(s.insert(k.to_owned(), v.to_owned()));
    set("LVINUX_FRAME_INTERVAL_US", &(1_000_000.0 / f64::from(fps)).round().to_string());
    for (k, v) in menu.iter().filter(|(k, _)| !k.starts_with("LVINUX_MENU_")) {
        if k == "LVINUX_TEXTURE_ROOM_PERCENT" {
            s.remove("LVINUX_FRAMEGEN_ROOM_RESERVE");
        }
        if v.is_empty() {
            s.remove(k);
        } else {
            s.insert(k.clone(), v.clone());
        }
    }
    for (k, v) in o.more.iter().filter_map(|m| m.split_once('=')) {
        if k.trim() == "LVINUX_TEXTURE_ROOM_PERCENT" {
            s.remove("LVINUX_FRAMEGEN_ROOM_RESERVE");
        }
        s.insert(k.trim().to_owned(), v.trim().to_owned());
    }
    // For the menu: what it shows as the current choices.
    let mut set = |k: &str, v: &str| drop(s.insert(k.to_owned(), v.to_owned()));
    set("LVINUX_MENU_CONSOLE", if series_s { "series-s" } else { "series-x" });
    set("LVINUX_MENU_RES", res);
    set("LVINUX_MENU_S_RES", if dlss_on { s_res } else { "720" });
    // A failed SDK download disables the runtime for this start. F1 still edits the saved mode.
    set("LVINUX_MENU_DLSS", if dlss_on { dlss } else { saved_dlss.unwrap_or("off") });
    let menu_framegen = if pc_fsr && framegen { times } else { framegen_x.unwrap_or(0) };
    set("LVINUX_MENU_FRAMEGEN", &menu_framegen.to_string());
    set("LVINUX_MENU_FG_TYPE", fg_type);
    set("LVINUX_MENU_FPS", &fps.to_string());
    if !dlss_on && !pc_fsr {
        let mut off = Vec::new();
        if fg_type != "dlss" && (framegen || o.framegen_ready && !o.no_framegen_ready) {
            off.push("FRAME GEN OFF: DLSS IS OFF (FSR 3 NEEDS DLSS'S UPSCALING)");
        }
        if series_s && s_res != "720" {
            off.push("SERIES S PICTURE SET BACK TO 1280X720: OTHER SIZES NEED DLSS");
        }
        if !off.is_empty() {
            set(NO_DLSS_NOTE, &off.join("\n"));
        }
    }
    (s, series_s)
}

/// `year-month-day-hour-minute-second` (UTC) of `seconds` since 1970.
fn stamp(seconds: u64) -> String {
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    // (Howard Hinnant's civil-from-days.)
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (day, month) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}{month:02}{day:02}-{:02}{:02}{:02}", rest / 3600, rest % 3600 / 60, rest % 60)
}

/// A new log file's name under `logs`, the ten newest kept (see
/// [`crate::logs`], ordered by modification time: the pre-2026-11-27 `play-`
/// names and today's do not sort side by side).
fn log_file(logs: &Path) -> Result<PathBuf> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    crate::logs::new_file(logs, &stamp(now), std::process::id())
        .with_context(|| format!("creating {}", logs.display()))
}

/// Runs the fetcher: NVIDIA's files from NVIDIA's GitHub into `to`.
fn fetch(to: &Path) -> Result<()> {
    std::fs::create_dir_all(to).with_context(|| format!("creating {}", to.display()))?;
    let script = to.join("get-nvidia-sdks.ps1");
    std::fs::write(&script, FETCH).with_context(|| format!("writing {}", script.display()))?;
    let status = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .arg("-To")
        .arg(to)
        .status()
        .context("starting Windows PowerShell")?;
    let _ = std::fs::remove_file(&script);
    anyhow::ensure!(
        status.success() && has_streamline(&to.join("Streamline").join("bin").join("x64")),
        "NVIDIA's files did not arrive (see above); the title runs without DLSS and frame generation"
    );
    Ok(())
}

/// `lvinux get-dlss`.
pub(crate) fn get_dlss() -> Result<()> {
    let to = nvidia_home()?;
    let _ = std::fs::remove_file(to.join("declined"));
    fetch(&to)
}

/// Asks once, at a start without NVIDIA's files, whether to fetch them.
/// `picked`: DLSS was turned on in the F1 menu, which says they are fetched at
/// the next start: they are, without asking, also after an earlier "no"
/// (players who said no and later picked DLSS in F1 saw it turn off again at
/// every start, #514).
fn offer_dlss(picked: bool) {
    let Ok(to) = nvidia_home() else { return };
    if picked {
        println!("DLSS was picked in the F1 menu: fetching NVIDIA's DLSS and frame generation files from");
        println!("github.com/NVIDIA-RTX/Streamline (NVIDIA's own, under NVIDIA's licences; about 70 MB, once).");
        let _ = std::fs::remove_file(to.join("declined"));
        if let Err(e) = fetch(&to) {
            println!("{e:#}");
        }
        return;
    }
    let declined = to.join("declined");
    if declined.exists() || !std::io::stdin().is_terminal() {
        println!("No NVIDIA files: running without DLSS and frame generation (`lvinux get-dlss` fetches them).");
        return;
    }
    println!("NVIDIA's DLSS and frame generation files are not on this PC yet. They are NVIDIA's own,");
    println!("under NVIDIA's licences, and come from github.com/NVIDIA-RTX/Streamline (about 70 MB, once).");
    print!("Download them now? [Y/n] ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    let _ = std::io::stdin().read_line(&mut answer);
    if answer.trim().to_ascii_lowercase().starts_with('n') {
        let _ = std::fs::create_dir_all(&to);
        let _ = std::fs::write(&declined, "asked once; `lvinux get-dlss` fetches them\r\n");
        println!("Not downloaded. `lvinux get-dlss` does it later; the title runs with its own upscaling.");
    } else if let Err(e) = fetch(&to) {
        println!("{e:#}");
    }
}

/// Runs the AMD fetcher: AMD's FSR 3 files from AMD's GitHub into `to`.
fn fetch_fsr(to: &Path) -> Result<()> {
    std::fs::create_dir_all(to).with_context(|| format!("creating {}", to.display()))?;
    let script = to.join("get-amd-fsr.ps1");
    std::fs::write(&script, FETCH_FSR).with_context(|| format!("writing {}", script.display()))?;
    let status = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .arg("-To")
        .arg(to)
        .status()
        .context("starting Windows PowerShell")?;
    let _ = std::fs::remove_file(&script);
    anyhow::ensure!(
        status.success() && has_fsr(to),
        "AMD's files did not arrive (see above); the title runs without FSR 3 frame generation"
    );
    Ok(())
}

/// `lvinux get-fsr`.
pub(crate) fn get_fsr() -> Result<()> {
    let to = amd_home()?;
    let _ = std::fs::remove_file(to.join("declined"));
    fetch_fsr(&to)
}

/// Asks once, at a start that would use FSR 3 without AMD's files, whether to fetch them.
fn offer_fsr(card: &str) {
    let Ok(to) = amd_home() else { return };
    let declined = to.join("declined");
    if declined.exists() || !std::io::stdin().is_terminal() {
        println!("No AMD FSR 3 files: frame generation stays off on this card (`lvinux get-fsr` fetches them).");
        return;
    }
    if card.is_empty() {
        println!("FSR 3 frame generation is chosen, and AMD's files for it are not on this PC yet.");
    } else {
        println!("This card ({card}) has no DLSS frame generation (it needs an RTX 40 or later), but AMD's");
        println!("FSR 3 frame generation runs on it (2x). AMD's files for it are not on this PC yet.");
    }
    println!("They are AMD's own, under AMD's licence, and come from github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK");
    println!("(about 30 MB, once).");
    print!("Download them now? [Y/n] ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    let _ = std::io::stdin().read_line(&mut answer);
    if answer.trim().to_ascii_lowercase().starts_with('n') {
        let _ = std::fs::create_dir_all(&to);
        let _ = std::fs::write(&declined, "asked once; `lvinux get-fsr` fetches them\r\n");
        println!("Not downloaded. `lvinux get-fsr` does it later; the title runs without frame generation.");
    } else if let Err(e) = fetch_fsr(&to) {
        println!("{e:#}");
    }
}

/// `scripts\get-mfg-unlocker.ps1`, run by Windows PowerShell.
const FETCH_MFG: &str = include_str!("../../../scripts/get-mfg-unlocker.ps1");

/// The mod's DLL, under its own name: loaded by this program (main.rs, [`load_mfg`]), not by
/// Windows in place of one of its own, so nothing is renamed or put beside the game.
const MFG_DLL: &str = "MFGUnlocker.dll";

/// Where `lvinux get-mfg` puts MFG Unlocker.
fn mfg_home() -> Result<PathBuf> {
    Ok(home()?.join("mfg-unlocker"))
}

/// A GeForce RTX of the 20 or 30 series ("NVIDIA GeForce RTX 3080", "... RTX 2060 SUPER"): DLSS
/// runs, DLSS Frame Generation only with MFG Unlocker. (Its model number is read as the layer
/// reads it, past a mark in the name.) Not the workstation cards: an "RTX 2000 Ada Generation"
/// runs DLSS Frame Generation itself (#312).
fn older_rtx(name: &str) -> bool {
    lvinux_hle::streamline::rtx_generation(name).is_some_and(|(series, workstation)| !workstation && matches!(series, 20 | 30))
}

/// Runs the fetcher: MFG Unlocker from its author's GitHub release into `to`.
fn fetch_mfg(to: &Path) -> Result<()> {
    std::fs::create_dir_all(to).with_context(|| format!("creating {}", to.display()))?;
    let script = to.join("get-mfg-unlocker.ps1");
    std::fs::write(&script, FETCH_MFG).with_context(|| format!("writing {}", script.display()))?;
    let status = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .arg("-To")
        .arg(to)
        .status()
        .context("starting Windows PowerShell")?;
    let _ = std::fs::remove_file(&script);
    anyhow::ensure!(
        status.success() && to.join(MFG_DLL).is_file(),
        "MFG Unlocker did not arrive (see above); the game runs without it"
    );
    Ok(())
}

/// `lvinux get-mfg`: fetches it (F1's MFG UNLOCKER turns it on).
pub(crate) fn get_mfg() -> Result<()> {
    let to = mfg_home()?;
    let _ = std::fs::remove_file(to.join("declined"));
    fetch_mfg(&to)?;
    println!("Turn it on in the game: F1, MFG UNLOCKER, ON (or `lvinux play --set LVINUX_MFG_UNLOCKER=1`).");
    Ok(())
}

/// Asks once, on an RTX 20 or 30 card, whether to turn MFG Unlocker on. No is the default: it is
/// someone else's mod, NVIDIA does not support what it does, and it was not tested here.
/// `true`: turned on (saved in `menu_file`, as the F1 menu would).
fn offer_mfg(card: &str, menu_file: &Path) -> bool {
    let Ok(to) = mfg_home() else { return false };
    let declined = to.join("declined");
    if declined.exists() || !std::io::stdin().is_terminal() {
        return false;
    }
    println!("This card ({card}) runs DLSS, but NVIDIA's DLSS frame generation only on RTX 40 and later.");
    println!("MFG Unlocker, someone else's mod (github.com/dashdogy/MFG-Unlocker, MIT licence, about 5 MB),");
    println!("unlocks it on RTX 20 and 30 cards. NVIDIA does not support that, and it was not tested with");
    println!("this game. On, it is downloaded now and loaded by lvinux.exe at every start with DLSS frame");
    println!("generation on or ready; F1, MFG UNLOCKER turns it off again. Off, the game uses AMD's FSR 3");
    println!("frame generation (2x) on this card.");
    print!("Turn MFG Unlocker on? [y/N] ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    let _ = std::io::stdin().read_line(&mut answer);
    let _ = std::fs::create_dir_all(&to);
    if !answer.trim().to_ascii_lowercase().starts_with('y') {
        let _ = std::fs::write(&declined, "asked once; F1, MFG UNLOCKER turns it on\r\n");
        println!("Left off. F1, MFG UNLOCKER turns it on later.");
        return false;
    }
    let mut text = std::fs::read_to_string(menu_file).unwrap_or_default();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push_str("\r\n");
    }
    text.push_str("LVINUX_MFG_UNLOCKER=1\r\n");
    if let Err(e) = std::fs::write(menu_file, text) {
        println!("Could not save the choice ({e}); on for this start only.");
    }
    true
}

/// What FORCE 3X ON RTX 40 turns on in the start's settings: MFG Unlocker, and 3x frame
/// generation where it is on at 2x (off stays off; 4x to 6x stay).
fn force_mfg(s: &mut std::collections::BTreeMap<String, String>) {
    s.insert("LVINUX_MFG_UNLOCKER".to_owned(), "1".to_owned());
    if s.get("LVINUX_FRAMEGEN_X").is_some_and(|x| x == "2") {
        s.insert("LVINUX_FRAMEGEN_X".to_owned(), "3".to_owned());
        s.insert("LVINUX_MENU_FRAMEGEN".to_owned(), "3".to_owned());
    }
}

/// With MFG Unlocker on: the DLL, fetched first where it is missing (no question: turning it on
/// was the choice). `None`: not there (the reason said).
fn mfg_dll() -> Option<PathBuf> {
    let to = mfg_home().ok()?;
    let dll = to.join(MFG_DLL);
    if !dll.is_file() {
        println!("MFG UNLOCKER is on and not on this PC yet: downloading it.");
        if let Err(e) = fetch_mfg(&to) {
            println!("{e:#}");
            return None;
        }
    }
    Some(dll)
}

/// Whether a start with these settings loads MFG Unlocker: on (F1, MFG UNLOCKER), with DLSS frame
/// generation on or made ready (`LVINUX_FRAMEGEN=1`), the one thing it unlocks. Without that
/// (off, AMD's FSR 3 picked, or no DLSS) it would only be someone else's hooks in the game's
/// DirectX, for nothing: on an RTX 3060 with frame generation off, black and glitching textures
/// went away once it was off (#955).
fn mfg_loaded(s: &BTreeMap<String, String>) -> bool {
    let on = |k: &str| s.get(k).is_some_and(|v| v.trim() == "1");
    on("LVINUX_MFG_UNLOCKER") && on("LVINUX_FRAMEGEN")
}

/// Loads MFG Unlocker's DLL into this process, before the layer makes its device or loads
/// Streamline: it wraps NVIDIA's frame generation from there, as it would loaded by Windows in
/// place of `winmm.dll`. It writes its own logs and settings (`RTXMFG-...`) beside the program;
/// Backspace opens its menu.
fn load_mfg_dll(dll: &Path) {
    match lvinux_hle::streamline::load_mod("MFG Unlocker (F1, MFG UNLOCKER)", dll) {
        Ok(()) => println!("MFG Unlocker loaded ({}). Backspace opens its menu.", dll.display()),
        Err(code) => println!("MFG Unlocker did not load (Windows error {code}): running without it."),
    }
}

/// Loads MFG Unlocker (`LVINUX_MFG_UNLOCKER_DLL`, set by [`prepare`] with the option on).
pub(crate) fn load_mfg() {
    let Some(dll) = std::env::var_os("LVINUX_MFG_UNLOCKER_DLL").filter(|v| !v.is_empty()).map(PathBuf::from) else {
        return;
    };
    load_mfg_dll(&dll);
}

/// The same for `lvinux run` (what `scripts\play-foxhound.ps1` and the Steam program that runs
/// it start): that launcher only puts the F1 menu's `LVINUX_MFG_UNLOCKER=1` into the
/// environment and never named the DLL — that was `lvinux play`'s doing — so the mod was on in
/// the settings and never loaded in a game started from the script. Loaded under the condition
/// `lvinux play` uses (#955, #1089: with `LVINUX_FRAMEGEN=1`, the one thing it unlocks), and
/// with that off it is left out and not fetched either; the reason is said in this window and in
/// the start's log.
pub(crate) fn load_mfg_from_menu() {
    let on = |k: &str| std::env::var(k).is_ok_and(|v| v.trim() == "1");
    if !on("LVINUX_MFG_UNLOCKER") {
        return;
    }
    if !on("LVINUX_FRAMEGEN") {
        println!("MFG Unlocker is on but not loaded: this start has no DLSS frame generation (off, or");
        println!("AMD's FSR 3 picked), the one thing it unlocks. A start with it on or ready loads it.");
        return;
    }
    if let Some(dll) = mfg_dll() {
        load_mfg_dll(&dll);
    }
}

/// Loads every mod DLL of `%LOCALAPPDATA%\lvinux\mods`, by name, after MFG Unlocker's own
/// slot: mods that are not it, in their own place, each named in the log. A DLL that does not
/// load says so and costs the run nothing.
pub(crate) fn load_mods() {
    let Some(dir) = home().ok().map(|h| h.join("mods")) else {
        return;
    };
    let Ok(listed) = std::fs::read_dir(&dir) else {
        return;
    };
    let mut dlls: Vec<PathBuf> = listed
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dll")))
        .collect();
    dlls.sort();
    for dll in dlls {
        let name = dll.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        match lvinux_hle::streamline::load_mod(&format!("mod {name} (lvinux\\mods)"), &dll) {
            Ok(()) => println!("Mod {name} loaded ({}).", dll.display()),
            Err(code) => println!("Mod {name} did not load (Windows error {code}): running without it."),
        }
    }
}

/// `D3D12` beside this program: where Windows looks for Microsoft's newer
/// Direct3D 12 runtime (main.rs's `D3D12SDKPath`).
fn d3d12_dir() -> Result<PathBuf> {
    let program = std::env::current_exe().context("this program's own path")?;
    Ok(program.parent().map(Path::to_path_buf).unwrap_or_default().join("D3D12"))
}

/// The highest shader model the game's GPU runs, and that GPU's name, asked by
/// a process of our own (`lvinux shader-model`: a process keeps the first
/// Direct3D 12 runtime it loads, and this one is yet to choose). `None`: no
/// answer.
fn shader_model() -> Option<((u32, u32), Option<String>)> {
    let program = std::env::current_exe().ok()?;
    let out = std::process::Command::new(program)
        .arg("shader-model")
        .env_remove("LVINUX_LOG_FILE")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    read_shader_model(&String::from_utf8_lossy(&out.stdout))
}

/// What `lvinux shader-model` printed: the model (the last line with a dot) and the card it
/// asked (its `card ...` line), so that a refusal names the card it measured (#1035).
fn read_shader_model(text: &str) -> Option<((u32, u32), Option<String>)> {
    let (major, minor) = text.lines().rev().find_map(|l| l.trim().split_once('.'))?;
    let card = text.lines().find_map(|l| l.trim().strip_prefix("card ")).map(str::trim).filter(|c| !c.is_empty());
    Some(((major.parse().ok()?, minor.parse().ok()?), card.map(str::to_owned)))
}

/// Runs the fetcher: Microsoft's D3D12Core.dll from nuget.org into `to`.
fn fetch_d3d12(to: &Path) -> Result<()> {
    std::fs::create_dir_all(to).with_context(|| format!("creating {} (beside lvinux.exe)", to.display()))?;
    let script = std::env::temp_dir().join(format!("lvinux-get-d3d12-{}.ps1", std::process::id()));
    std::fs::write(&script, FETCH_D3D12).with_context(|| format!("writing {}", script.display()))?;
    let status = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .arg("-To")
        .arg(to)
        .status()
        .context("starting Windows PowerShell")?;
    let _ = std::fs::remove_file(&script);
    anyhow::ensure!(
        status.success() && to.join("D3D12Core.dll").is_file(),
        "Microsoft's Direct3D 12 runtime did not arrive (see above)"
    );
    Ok(())
}

/// `lvinux get-d3d12`.
pub(crate) fn get_d3d12() -> Result<()> {
    fetch_d3d12(&d3d12_dir()?)
}

/// What the answers about the shader model make of a start.
#[derive(Debug, PartialEq, Eq)]
enum Model {
    /// The runtime runs what the translated shaders need.
    Run,
    /// Windows 10's own Direct3D 12 reports enough and refuses the root
    /// signatures the translated shaders need: run, saying it may close.
    RunOnWindows10,
    /// Below what the shaders need: stop, naming the model that was answered.
    Stop((u32, u32)),
    /// No answer either way: run, as it always did (the host's log says why).
    NoAnswer,
}

/// The fresh answer decides: the fetch may have replaced the runtime since
/// `found` was asked, and an answer from before it may never pass a start the
/// runtime now refuses (Windows 10 that did not take Microsoft's runtime
/// still reports 6.5: #1035). `found` stands in only when the fresh probe gave
/// no answer. `windows_10`: Windows 10 without Microsoft's runtime, whose own
/// Direct3D 12 reports 6.6+ and still refuses these root signatures.
fn decide_model(
    found: Option<(u32, u32)>,
    fresh: Option<(u32, u32)>,
    windows_10: bool,
    needed: (u32, u32),
) -> Model {
    match fresh.or(found) {
        None => Model::NoAnswer,
        Some(model) if model < needed => Model::Stop(model),
        Some(_) if windows_10 => Model::RunOnWindows10,
        Some(_) => Model::Run,
    }
}

/// Makes sure the GPU runs the translated shaders' model (6.6) before the
/// title starts: where Windows' own Direct3D 12 does not (Windows 10),
/// Microsoft's newer runtime is fetched beside this program, after asking.
/// Below 6.6 every pipeline is refused and the title closes within seconds,
/// so a start that still cannot run it stops here, saying why.
///
/// On Windows 10 the runtime is fetched even where its own reports 6.6 or
/// more (an up-to-date driver says 6.8): Windows 10's own Direct3D 12
/// refuses the root signatures the translated shaders need (descriptor
/// heaps indexed directly), and the title closed a second after its first
/// frame (2026-11-27, Windows 10 21H2 LTSC with an RTX 4060, issue #290;
/// #123 and discussion #186 found the same refusal).
///
/// Under Wine and Proton nothing is checked or fetched: Wine says Windows 10,
/// but its Direct3D 12 is vkd3d-proton, which never loads Microsoft's
/// D3D12Core.dll and takes those root signatures (and the fetcher needs a
/// PowerShell that Proton does not have, so it asked at every start).
fn check_shader_model() -> Result<()> {
    if crate::on_wine() {
        return Ok(());
    }
    let needed = lvinux_hle::streamline::SHADER_MODEL_NEEDED;
    // None: no device was made at all (Windows 10 22H2 with main.rs's D3D12SDKVersion and no
    // D3D12\ beside lvinux.exe), so there is no shader model to answer: fetch as below 6.6.
    let asked = shader_model();
    let on = asked.as_ref().and_then(|(_, card)| card.as_deref()).map(|c| format!(" on {c}")).unwrap_or_default();
    let found = asked.map(|(model, _)| model);
    let to = d3d12_dir()?;
    let had = to.join("D3D12Core.dll").is_file();
    let windows_10 = !had && crate::windows_build().is_some_and(|build| build < 22000);
    if found.is_some_and(|found| found >= needed) && !windows_10 {
        return Ok(());
    }
    // The answer from after the fetch: `Some(answer)` when the fetch was made
    // (the answer may be `None`: not even then could a device be made).
    let mut fresh = None;
    if !had {
        match found {
            Some(found) if found < needed => {
                println!("This PC's Direct3D 12 runs shader model {}.{}{on}, and the game's translated shaders need 6.6.", found.0, found.1);
                println!("Windows 10's own Direct3D 12 stops at 6.5; Microsoft's newer runtime (the D3D12 Agility SDK)");
                println!("runs 6.6.");
            }
            Some(_) => {
                println!("This is Windows 10: its own Direct3D 12 refuses root signatures the game's translated shaders");
                println!("need, and the game would close at the start. Microsoft's newer runtime (the D3D12 Agility SDK)");
                println!("takes them.");
            }
            None => {
                println!("No Direct3D 12 device could be made with this PC's own runtime, and the game's translated");
                println!("shaders need shader model 6.6. Microsoft's newer runtime (the D3D12 Agility SDK) runs 6.6.");
            }
        }
        println!("It is Microsoft's own, under Microsoft's licence, from nuget.org (about 22 MB, once),");
        println!("and goes into {}.", to.display());
        let yes = if std::io::stdin().is_terminal() {
            print!("Download it now? [Y/n] ");
            let _ = std::io::stdout().flush();
            let mut answer = String::new();
            let _ = std::io::stdin().read_line(&mut answer);
            !answer.trim().to_ascii_lowercase().starts_with('n')
        } else {
            true
        };
        if yes {
            match fetch_d3d12(&to) {
                Ok(()) => {
                    // This process is yet to load Direct3D 12: it asks for the file now there.
                    crate::match_d3d12_core();
                    let now = shader_model().map(|(model, _)| model);
                    fresh = Some(now);
                    match now {
                        Some(now) if now >= needed => {
                            println!("Shader model {}.{} with Microsoft's runtime. Starting the game.", now.0, now.1);
                            return Ok(());
                        }
                        Some(now) => {
                            println!("With Microsoft's runtime the GPU{on} still runs shader model {}.{}.", now.0, now.1);
                        }
                        None => println!("With Microsoft's runtime still no Direct3D 12 device could be made."),
                    }
                }
                Err(e) => println!("{e:#}"),
            }
        }
    }
    // The answer after the fetch; without one, ask now. The fresh answer
    // decides: the fetch replaces the runtime this process loads, so the answer
    // from before it may not pass a start the runtime now refuses.
    let fresh = fresh.unwrap_or_else(|| shader_model().map(|(model, _)| model));
    match decide_model(found, fresh, windows_10, needed) {
        Model::Run | Model::NoAnswer => Ok(()),
        Model::RunOnWindows10 => {
            println!("Starting with Windows 10's own Direct3D 12: the game may close at the start.");
            println!("`lvinux get-d3d12` fetches Microsoft's newer runtime later.");
            Ok(())
        }
        Model::Stop(now) => anyhow::bail!(
            "this PC's Direct3D 12 runs shader model {}.{}{on}, and the game needs 6.6: every shader would be \
             refused and the game would close at once. {}",
            now.0,
            now.1,
            if to.join("D3D12Core.dll").is_file() {
                runtime_in_place_advice(crate::windows_build())
            } else {
                "`lvinux get-d3d12` fetches Microsoft's newer runtime into D3D12 beside lvinux.exe; \
                 or use Windows 11"
                    .to_owned()
            }
        ),
    }
}

/// What to do when Microsoft's runtime is beside lvinux.exe and the card still runs below 6.6,
/// on Windows `build`. Windows 10 loads that runtime only from version 1909 with its updates
/// (build 18363.1350, or 19041.789 for 2004 and 20H2; Microsoft's "Getting started with the
/// Agility SDK"), so there an older Windows is as likely as the driver: #1035 had the runtime
/// fetched and still 6.5, on a card whose driver runs 6.8.
fn runtime_in_place_advice(build: Option<u32>) -> String {
    match build {
        Some(build) if build < 22000 => format!(
            "Microsoft's newer runtime is in place (D3D12 beside lvinux.exe), and this Windows 10 \
             (build {build}) did not take it. Windows 10 loads it from version 1909 with its updates \
             (build 18363.1350, or 19041.789 for 2004 and 20H2; 1809 and LTSC 2019 not at all): \
             update Windows (Windows Update), or the graphics driver"
        ),
        _ => "Microsoft's newer runtime is in place (D3D12 beside lvinux.exe), so it is the graphics \
              driver: update it, or use Windows 11"
            .to_owned(),
    }
}

/// DLLs beside this program under the names of Windows' own that it loads (a
/// mod's proxy: MFG Unlocker as `winmm.dll` unlocks DLSS Frame Generation on
/// RTX 20 and 30 cards), for the log: a report then says what else ran.
fn mod_dlls(here: &Path) -> Vec<String> {
    const NAMES: [&str; 7] = ["winmm.dll", "version.dll", "dxgi.dll", "d3d12.dll", "xinput1_4.dll", "dinput8.dll", "winhttp.dll"];
    NAMES.iter().filter(|n| here.join(n).is_file()).map(|n| (*n).to_owned()).collect()
}

/// RAM and page file together, in GB, that the game needs at least: while it runs
/// foxhound's test PC commits about 48 GB in all (31 GB of RAM, the rest in its page
/// file), and past Windows' limit allocations fail and the title stops ("Failed to
/// allocate ...").
const MEMORY_NEEDED_GB: u64 = 52;

/// The most the page files may grow to, in MB, from `PagingFiles` ("path min max"
/// a file, in MB): `None` where Windows manages a size (it grows as needed:
/// `?:\pagefile.sys`, a path alone, or `0 0`) or an entry cannot be read; 0 with no
/// page file.
fn page_files_most_mb(files: &[String]) -> Option<u64> {
    let mut most = 0;
    for file in files {
        if file.starts_with('?') {
            return None;
        }
        // From the end: a path may hold spaces.
        let mut words = file.split_whitespace().rev();
        let (Some(max), Some(min), Some(_path)) = (words.next(), words.next(), words.next()) else { return None };
        let (Ok(min), Ok(max)) = (min.parse::<u64>(), max.parse::<u64>()) else { return None };
        if min == 0 && max == 0 {
            return None;
        }
        most += max;
    }
    Some(most)
}

/// The warning before a start where Windows can give programs less memory than
/// [`MEMORY_NEEDED_GB`] (`ram` bytes, the page files as [`page_files_most_mb`]
/// reads them); `None` where there is enough or Windows manages the page file's size.
/// (foxhound 0.2.0-pre.4's launcher asks before Play; this one says so and starts,
/// since its restarts open a console of their own where a question would wait.)
fn memory_warning(ram: u64, files: &[String]) -> Option<String> {
    let most_mb = page_files_most_mb(files)?;
    let ram_gb = ram as f64 / (1u64 << 30) as f64;
    let total_gb = ram_gb + most_mb as f64 / 1024.0;
    if total_gb >= MEMORY_NEEDED_GB as f64 {
        return None;
    }
    let file = if most_mb == 0 { "no page file".to_owned() } else { format!("a page file of at most {:.0} GB", most_mb as f64 / 1024.0) };
    let needed_mb = (MEMORY_NEEDED_GB as f64 - ram_gb).ceil() * 1024.0;
    Some(format!(
        "Windows can give programs at most {total_gb:.0} GB of memory on this PC: {ram_gb:.0} GB of RAM and {file}.\n\
         While the game runs it can take about 48 GB; when Windows runs out, the game stops, often with \"Failed to allocate\".\n\
         Fix: Start, type \"View advanced system settings\", then Performance: Settings, Advanced, Virtual memory: Change.\n\
         Tick \"Automatically manage paging file size for all drives\" (or set a maximum of at least {needed_mb:.0} MB),\n\
         then restart Windows."
    ))
}

/// The file that says this lvinux.exe (its bytes) had its first start, where
/// every shader was made before the game ran: `%LOCALAPPDATA%\lvinux\warmed\<hash>`.
/// `None`: the exe could not be read.
fn warmup_mark(home: &Path, program: &Path) -> Option<PathBuf> {
    let bytes = std::fs::read(program).ok()?;
    let hash = blake3::hash(&bytes).to_hex();
    let mark = home.join("warmed").join(&hash.as_str()[..16]);
    (!mark.is_file()).then_some(mark)
}

/// Keep paths as environment values when PowerShell starts the launcher again.
fn set_restart(
    settings: &mut BTreeMap<String, String>,
    program: &Path,
    exe: &Path,
    options: &Play,
) {
    settings.insert(
        "LVINUX_MENU_PLAY".to_owned(),
        program.to_string_lossy().into_owned(),
    );
    settings.insert(
        "LVINUX_MENU_EXE".to_owned(),
        exe.to_string_lossy().into_owned(),
    );
    // The title can change the process directory. Relative config paths must still
    // resolve from the directory in which the launcher was started.
    if let Ok(cwd) = std::env::current_dir() {
        settings.insert(
            "LVINUX_MENU_CWD".to_owned(),
            cwd.to_string_lossy().into_owned(),
        );
    }
    settings.insert("LVINUX_MENU_ARGS".to_owned(), restart_args(options));
}

/// What a start needs once its settings are in the environment.
pub(crate) struct Ready {
    pub(crate) exe: PathBuf,
    pub(crate) series_s: bool,
    /// The first start of this lvinux.exe: every shader is made before the
    /// game runs (`preload`), since the driver has none of them yet.
    pub(crate) warmup_mark: Option<PathBuf>,
}

/// Finds the title, puts the settings into the environment and names the
/// log file (`LVINUX_LOG_FILE`). Called first thing, before any thread of
/// ours is started and before logging is set up.
pub(crate) fn prepare(o: &Play) -> Result<Ready> {
    let program = std::env::current_exe().context("this program's own path")?;
    let here = program.parent().map(Path::to_path_buf).unwrap_or_default();
    let exe = match &o.exe {
        Some(exe) => exe.clone(),
        None => [here.join(GAME), PathBuf::from(GAME)].into_iter().find(|p| p.is_file()).with_context(|| {
            format!(
                "no {GAME} beside this program ({}): put the program into your own dump's folder, \
                 or name the title's executable (`lvinux play <path to {GAME}>`)",
                here.display()
            )
        })?,
    };
    anyhow::ensure!(exe.is_file(), "no {}", exe.display());
    let exe =
        std::fs::canonicalize(&exe).map_or(exe, |canonical| without_verbatim_prefix(&canonical));

    check_shader_model()?;
    if let Some((ram, files)) = lvinux_hle::streamline::ram_and_page_files()
        && let Some(warning) = memory_warning(ram, &files)
    {
        println!("{warning}");
    }

    let home = home()?;
    std::fs::create_dir_all(&home).with_context(|| format!("creating {}", home.display()))?;
    let menu_file = home.join("lvinux-settings.txt");
    let menu = parse_menu(&std::fs::read_to_string(&menu_file).unwrap_or_default());
    let picked = menu.iter().rev().find(|(k, _)| k == "LVINUX_MENU_DLSS").map(|(_, v)| v.as_str());
    let (planned, _) = settings(o, &menu, Some(Path::new(".")));
    let uses_pc_fsr = planned.get("LVINUX_PC_FSR").is_some_and(|v| v == "1");
    if !uses_pc_fsr && planned.contains_key("LVINUX_DLSS") && streamline_dir(&here).is_none() {
        offer_dlss(picked.is_some_and(|d| DLSS_MODES.contains(&d)));
    }
    let streamline = streamline_dir(&here);
    let (mut s, series_s) = settings(o, &menu, streamline.as_deref());
    // vkd3d-proton compiles the title's pipelines on the CPU and keeps them in a
    // shader cache of its own: under umu-run nothing names one, so every run
    // compiles every pipeline again (docs/linux-proton.md, "Compiled pipelines
    // between runs": three minutes into play, NVIDIA's compiler was 46 % of the
    // CPU samples). Named under `home` unless the player named one, which is
    // kept; native Windows' Direct3D 12 never reads it.
    if crate::on_wine()
        && let Some(cache) = vkd3d_cache_path(std::env::var_os("VKD3D_SHADER_CACHE_PATH").as_deref(), &home)
    {
        if let Err(e) = std::fs::create_dir_all(&cache) {
            println!("vkd3d-proton's shader cache folder was not made ({}): {e}", cache.display());
        }
        println!("vkd3d-proton shader cache: {}", cache.display());
        s.insert("VKD3D_SHADER_CACHE_PATH".to_owned(), cache.to_string_lossy().into_owned());
    }
    let no_dlss_note = s.remove(NO_DLSS_NOTE).unwrap_or_default();
    // Mouse and keyboard (F1, MOUSE AND KEYBOARD; ItsMK1/LVInux-MnK-patches, GPL-3.0): the
    // bindings in `bindings.ini` here, written with the defaults the first time; a
    // LVINUX_MNK_BINDINGS already set (--set) names another file.
    if s.get("LVINUX_MNK").is_some_and(|v| v == "1") && !s.contains_key("LVINUX_MNK_BINDINGS") {
        let file = home.join("bindings.ini");
        let _ = default_bindings(&file);
        if file.is_file() {
            println!("mouse/keyboard on: keys and sensitivity in {}", file.display());
            s.insert("LVINUX_MNK_BINDINGS".to_owned(), file.to_string_lossy().into_owned());
        }
    }
    // FSR 3 made ready: AMD's files, asked for only where they would be used (FSR 3 chosen,
    // or a card without DLSS Frame Generation).
    if s.contains_key("LVINUX_FSR_FRAMEGEN") || uses_pc_fsr {
        if !uses_pc_fsr && fidelityfx_dir(&here).is_none() {
            let chosen = s.get("LVINUX_MENU_FG_TYPE").is_some_and(|t| matches!(t.as_str(), "fsr" | "fsr4"));
            let card = lvinux_hle::streamline::adapter_name().unwrap_or_default();
            if chosen || !lvinux_hle::streamline::dlss_framegen_card(&card) {
                offer_fsr(if chosen { "" } else { &card });
            }
        }
        if let Some(dir) = fidelityfx_dir(&here) {
            s.insert("LVINUX_FIDELITYFX_DIR".to_owned(), dir.to_string_lossy().into_owned());
        }
    }
    // MFG Unlocker (F1, MFG UNLOCKER): DLSS frame generation on RTX 20 and 30 cards. Asked once
    // on such a card with DLSS on, where the choice was never made and no mod DLL is beside us.
    let mods = mod_dlls(&here);
    if s.contains_key("LVINUX_DLSS")
        && !menu.iter().any(|(k, _)| k == "LVINUX_MFG_UNLOCKER")
        && !s.contains_key("LVINUX_MFG_UNLOCKER")
        && mods.is_empty()
        && let Some(card) = lvinux_hle::streamline::adapter_name().filter(|c| older_rtx(c))
        && offer_mfg(&card, &menu_file)
    {
        s.insert("LVINUX_MFG_UNLOCKER".to_owned(), "1".to_owned());
    }
    // F1's FORCE 3X ON RTX 40 (`LVINUX_FORCE_MFG_RTX40=1`): MFG Unlocker on, and frame generation
    // at 3x where it was on at 2x. The layer still asks Streamline how many frames the card gives
    // and keeps 2x if the mod did not raise that (`streamline.rs`, "more frames asked").
    let forced = s.get("LVINUX_FORCE_MFG_RTX40").map(String::as_str)
        .or_else(|| menu.iter().find(|(k, _)| k == "LVINUX_FORCE_MFG_RTX40").map(|(_, v)| v.as_str()))
        == Some("1");
    if forced {
        force_mfg(&mut s);
    }
    // Fetched once it is on, as turning it on said; loaded only where it unlocks something.
    if s.get("LVINUX_MFG_UNLOCKER").is_some_and(|v| v == "1")
        && let Some(dll) = mfg_dll()
    {
        if mfg_loaded(&s) {
            s.insert("LVINUX_MFG_UNLOCKER_DLL".to_owned(), dll.to_string_lossy().into_owned());
        } else {
            println!("MFG Unlocker is on but not loaded: this start has no DLSS frame generation (off, or");
            println!("AMD's FSR 3 picked), the one thing it unlocks. A start with it on or ready loads it.");
        }
    }
    // The first start of this lvinux.exe (no mark for its bytes yet): every shader is made
    // before the game runs (main.rs calls `preload`), so the driver has them all before the
    // title's first frame instead of making them while the world loads.
    // `--set LVINUX_WARMUP_RESTART=<seconds>`: the warm-up restart instead.
    // Only with DLSS Frame Generation ready or on: its swap chain (Streamline's) is what held
    // a first run at 14 fps (#515, #574); without it a first run plays at full speed.
    let warmup_mark = if !s.contains_key("LVINUX_WARMUP_RESTART")
        && s.get("LVINUX_FRAMEGEN").is_some_and(|v| v == "1")
    {
        warmup_mark(&home, &program)
    } else {
        None
    };
    if warmup_mark.is_some() {
        println!("First start of this version of lvinux.exe: preloading shaders before the game starts.");
        println!("This can take a while and is recorded once it succeeds.");
    }
    // Where the menu saves, and how it starts the title again: with this start's options.
    s.insert("LVINUX_MENU_FILE".to_owned(), menu_file.to_string_lossy().into_owned());
    set_restart(&mut s, &program, &exe, o);
    let log = log_file(&home.join("logs"))?;
    let console = if series_s { "series-s" } else { "series-x" };
    let line: Vec<String> = s.iter().map(|(k, v)| format!("{k}={v}")).collect();
    let mods_line = if mods.is_empty() {
        String::new()
    } else {
        println!("Beside this program, loaded in its place by Windows: {} (a mod, e.g. MFG Unlocker).", mods.join(", "));
        format!("# beside lvinux.exe (mods, loaded instead of Windows' own): {}\n", mods.join(" "))
    };
    let note_lines: String = no_dlss_note.lines().map(|l| format!("# {l}\n")).collect();
    for l in no_dlss_note.lines() {
        println!("{l}");
    }
    std::fs::write(&log, format!("# console={console} build=release switches: {}\n{mods_line}{note_lines}", line.join(" ")))
        .with_context(|| format!("writing {}", log.display()))?;
    println!("Log: {}", log.display());
    s.insert("LVINUX_LOG_FILE".to_owned(), log.to_string_lossy().into_owned());

    let names: Vec<String> = std::env::vars_os().filter_map(|(k, _)| k.into_string().ok()).collect();
    let record_in = std::env::var(CARRIED).ok();
    let carried = carried_switches(record_in.as_deref(), names.iter().cloned(), &s);
    let leftover = leftovers(names.iter().cloned(), &carried, &s);
    let record = carried.join(" ");
    // SAFETY: the first thing this process does: no other thread of ours runs yet.
    unsafe {
        for k in leftover {
            std::env::remove_var(k);
        }
        for (k, v) in &s {
            std::env::set_var(k, v);
        }
        // Not in `s`: the record of the player's switches, for the restarts
        // this process starts (they inherit its environment).
        std::env::set_var(CARRIED, record);
    }
    keep_ram();
    Ok(Ready { exe, series_s, warmup_mark })
}

/// `LVINUX_KEEP_RAM_GB=<n>` (unset: nothing): a hard minimum of `n` GB for
/// this process's working set, so that Windows does not trim the game's
/// memory out to the page file under pressure. On a 32 GB PC the game
/// commits about 28 GB; when the PC ran low, Windows cut its working set
/// from 15 GB to 2 GB at once and the game ran at half speed for minutes
/// while it read its memory back from disk. Other programs are paged out
/// instead. Too large a number for the PC, and Windows refuses it (logged).
fn keep_ram() {
    let Some(gb) = std::env::var("LVINUX_KEEP_RAM_GB")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|gb| *gb > 0)
    else {
        return;
    };
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn SetProcessWorkingSetSizeEx(process: isize, min: usize, max: usize, flags: u32) -> i32;
        fn GetLastError() -> u32;
    }
    // QUOTA_LIMITS_HARDWS_MIN_ENABLE: the minimum is kept even under
    // pressure; QUOTA_LIMITS_HARDWS_MAX_DISABLE: the maximum is only a hint.
    const FLAGS: u32 = 0x1 | 0x8;
    let min = gb << 30;
    // SAFETY: our own process's pseudo handle and plain sizes.
    let (ok, error) = unsafe {
        let ok = SetProcessWorkingSetSizeEx(GetCurrentProcess(), min, min.saturating_mul(2), FLAGS) != 0;
        (ok, if ok { 0 } else { GetLastError() })
    };
    if ok {
        println!("Memory: at least {gb} GB of the game's memory is kept in RAM (LVINUX_KEEP_RAM_GB).");
    } else {
        println!("Memory: Windows refused to keep {gb} GB in RAM (error {error}); running without it.");
    }
}

/// What a plain `lvinux play` puts into the environment, for `shaders`, `warm` and
/// `preload` run on their own: several of these switches are part of the shader cache
/// key, so translations and pipelines made without them are not the ones a start looks for.
/// A variable already set stays as it is, and a start's `--set` is not known here (as a
/// `preload` that `play` runs gets those through the environment it already has).
pub(crate) fn apply_defaults() {
    #[derive(clap::Parser)]
    struct Plain {
        #[command(flatten)]
        play: Play,
    }
    use clap::Parser;
    let Ok(home) = home() else { return };
    let menu = parse_menu(&std::fs::read_to_string(home.join("lvinux-settings.txt")).unwrap_or_default());
    let (s, _) = settings(&Plain::parse_from(["play"]).play, &menu, None);
    // SAFETY: before anything else is set up: no other thread of ours runs yet.
    unsafe {
        for (k, v) in s.iter().filter(|(k, _)| std::env::var_os(k).is_none()) {
            std::env::set_var(k, v);
        }
    }
}

/// A PowerShell word holding `text` as it is.
fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// The arguments the warm-up and the F1 menu's restarts start the title
/// again with (`LVINUX_MENU_ARGS`, after `& $env:LVINUX_MENU_PLAY` in PowerShell):
/// this start's own options, so those given on the command line (`--series-s`,
/// `--dlss`, `--framegen`, `--set` ...) are kept. The F1 menu's saved console,
/// resolution, DLSS and frame generation choices win over the plain options, as
/// at every start; a `--set` switch wins over the saved file, since it is
/// applied after the menu's lines. A preload is not asked again.
fn restart_args(o: &Play) -> String {
    let mut args = vec!["play".to_owned(), "$env:LVINUX_MENU_EXE".to_owned()];
    if o.series_s {
        args.push("--series-s".to_owned());
    }
    args.extend(["--res".to_owned(), quoted(&o.res), "--dlss".to_owned(), quoted(&o.dlss)]);
    if let Some(x) = o.framegen {
        args.extend(["--framegen".to_owned(), x.to_string()]);
    }
    if o.framegen_ready && !o.no_framegen_ready {
        args.push("--framegen-ready".to_owned());
    }
    args.extend(["--fg-type".to_owned(), quoted(&o.fg_type), "--fps".to_owned(), o.fps.to_string()]);
    for more in &o.more {
        args.extend(["--set".to_owned(), quoted(more)]);
    }
    args.join(" ")
}

/// The `LVINUX_...` variables to clear: the last start's, not this one's.
/// Names compare without case, as Windows reads them: a differently cased
/// leftover would survive the clearing and still answer the settings'
/// lookups.
fn leftovers(
    names: impl Iterator<Item = String>,
    carried: &[String],
    settings: &BTreeMap<String, String>,
) -> Vec<String> {
    names.filter(|k| stale_switch(k, carried, settings)).collect()
}

/// After a start that went wrong in a window of its own (a double click):
/// the text stays until a key is pressed.
pub(crate) fn hold_window() {
    if std::io::stdin().is_terminal() {
        print!("Press Enter to close this window.");
        let _ = std::io::stdout().flush();
        let _ = std::io::stdin().read_line(&mut String::new());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clearing_the_shader_cache_leaves_the_translated_title() {
        let cache = std::env::temp_dir().join(format!("lvinux-clear-shaders-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&cache);
        for (file, bytes) in [("shaders/00/a.bin", 3), ("shaders/01/b.bin", 4), ("pipelines/known-pipelines.bin", 5), ("images/title.dll", 7)] {
            let path = cache.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, vec![0u8; bytes]).unwrap();
        }
        assert_eq!(clear_shaders_in(&cache).unwrap(), 12);
        assert!(!cache.join("shaders").exists());
        assert!(!cache.join("pipelines").exists());
        assert!(cache.join("images/title.dll").is_file());
        // Again, with nothing left to clear.
        assert_eq!(clear_shaders_in(&cache).unwrap(), 0);
        let _ = std::fs::remove_dir_all(&cache);
    }

    /// The delete is refused inside the source tree before anything is
    /// removed, as `Config::cache_subdir` refuses to make such a cache.
    #[test]
    fn clearing_a_cache_inside_the_repository_is_refused() {
        let inside = Path::new(env!("CARGO_MANIFEST_DIR")).join("cache-not-cleared");
        let err = clear_shaders_in(&inside).unwrap_err();
        assert!(format!("{err:#}").contains("source tree"), "{err:#}");
        assert!(!inside.exists());
    }

    /// The answer from after the fetch decides, and the answer from before it
    /// may never pass a start that a lower fresh answer refuses (#1035: Windows
    /// 10 fetched Microsoft's runtime, still reported 6.5, and the title closed).
    #[test]
    fn the_fresh_shader_model_decides_over_the_one_from_before_the_fetch() {
        let needed = (6, 6);
        let high = (6, 8);
        let low = (6, 5);
        let cases = [
            (Some(high), Some(high), false, Model::Run),
            (Some(high), Some(low), false, Model::Stop(low)),
            (Some(low), Some(high), false, Model::Run),
            (Some(low), Some(low), false, Model::Stop(low)),
            (Some(high), Some(high), true, Model::RunOnWindows10),
            (Some(high), Some(low), true, Model::Stop(low)),
            (Some(low), Some(high), true, Model::RunOnWindows10),
            (Some(high), None, false, Model::Run),
            (Some(low), None, false, Model::Stop(low)),
            (None, None, false, Model::NoAnswer),
            (None, Some(low), false, Model::Stop(low)),
            (Some(low), Some(needed), false, Model::Run),
        ];
        for (found, fresh, windows_10, want) in cases {
            assert_eq!(
                decide_model(found, fresh, windows_10, needed),
                want,
                "found {found:?}, fresh {fresh:?}, windows_10 {windows_10}"
            );
        }
    }

    #[test]
    fn an_unsuccessful_preload_is_retried_on_the_next_start() {
        use std::os::windows::process::ExitStatusExt;
        use std::process::ExitStatus;

        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("launcher");
        std::fs::write(&program, b"test launcher").unwrap();
        let mark = warmup_mark(dir.path(), &program).unwrap();
        assert!(!mark.exists());

        finish_preload(Err(std::io::ErrorKind::NotFound.into()), Some(&mark), 0.0);
        assert_eq!(warmup_mark(dir.path(), &program).as_deref(), Some(mark.as_path()));

        finish_preload(Ok(ExitStatus::from_raw(1)), Some(&mark), 0.0);
        assert_eq!(warmup_mark(dir.path(), &program).as_deref(), Some(mark.as_path()));

        finish_preload(Ok(ExitStatus::from_raw(0)), Some(&mark), 0.0);
        assert!(mark.is_file());
        assert!(warmup_mark(dir.path(), &program).is_none());
    }

    /// The default bindings are written where there is no file, and a file that is there is
    /// kept as it is, whatever it holds: also an empty one, and a folder of that name.
    #[test]
    fn the_default_bindings_are_never_written_over_a_file_that_is_there() {
        let home = std::env::temp_dir().join(format!("lvinux-default-bindings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let file = home.join("bindings.ini");
        default_bindings(&file).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), MNK_BINDINGS);
        for own in ["Y = E\nSensitivity = 0.3\n", ""] {
            std::fs::write(&file, own).unwrap();
            default_bindings(&file).expect("a file already there is not an error");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), own);
        }
        // no folder to write in: an error, and nothing made
        let nowhere = home.join("gone").join("bindings.ini");
        assert!(default_bindings(&nowhere).is_err());
        assert!(!nowhere.exists());
        let _ = std::fs::remove_dir_all(&home);
    }

    fn options() -> Play {
        Play {
            exe: None,
            series_s: false,
            res: "1440".to_owned(),
            dlss: "quality".to_owned(),
            framegen: None,
            framegen_ready: false,
            no_framegen_ready: false,
            fg_type: "auto".to_owned(),
            fps: 1000,
            more: Vec::new(),
            preload: false,
        }
    }

    /// The clearing takes every `LVINUX_...` variable of a previous start
    /// however it is cased, and leaves the kept paths: Windows reads the names
    /// without case, so `lvinux_framegen` would answer a `LVINUX_FRAMEGEN`
    /// lookup and survive the settings.
    #[test]
    fn a_differently_cased_lvinux_leftover_is_cleared_too() {
        let names = [
            "lvinux_framegen",
            "LVInux_Fps",
            "LVINUX_GAME_DIR",
            "OTHER_LVINUX",
            "lvinux_lowercase",
        ];
        let gone = leftovers(names.into_iter().map(String::from), &[], &BTreeMap::new());
        assert_eq!(
            gone,
            ["lvinux_framegen", "LVInux_Fps", "lvinux_lowercase"]
        );
    }

    /// A switch the player gives at launch is read after `prepare` (`keep_ram`
    /// here, the loader's `hwrt` and detail switches in `run`), so it must
    /// survive the clearing; only the one-shot actions `main` reads first are
    /// dropped. The F1 menu's restarts inherit the record and carry it on.
    #[test]
    fn a_switch_given_at_launch_survives_the_clearing() {
        let settings = BTreeMap::new();
        let surroundings: Vec<String> = ["LVINUX_HW_RT", "LVINUX_KEEP_RAM_GB", "LVINUX_PRELOAD"]
            .into_iter()
            .map(String::from)
            .collect();
        // The first start of a chain: a shell (or `scripts\play-foxhound.ps1`)
        // gives the surroundings, and there is no record yet.
        let carried = carried_switches(None, surroundings.iter().cloned(), &settings);
        assert_eq!(carried, ["LVINUX_HW_RT", "LVINUX_KEEP_RAM_GB"], "preload acts on one start only");
        let gone = leftovers(surroundings.iter().cloned(), &carried, &settings);
        assert_eq!(gone, ["LVINUX_PRELOAD"]);

        // A restart inherits the record, and with it the player's switches; the
        // last start's own settings and its runtime values are cleared.
        let record = carried.join(" ");
        let restart: Vec<String> = ["LVINUX_HW_RT", "LVINUX_KEEP_RAM_GB", "LVINUX_DLSS", "LVINUX_SAVE_DATA"]
            .into_iter()
            .map(String::from)
            .collect();
        let carried = carried_switches(Some(&record), restart.iter().cloned(), &settings);
        let gone = leftovers(restart.iter().cloned(), &carried, &settings);
        assert_eq!(gone, ["LVINUX_DLSS", "LVINUX_SAVE_DATA"]);
    }

    /// A menu choice or `--set` is put in after the clearing, so it takes its
    /// value from this start's settings even where a previous start wrote the
    /// name; a name it does not set is the previous start's and goes.
    #[test]
    fn the_settings_of_a_start_win_over_the_last_starts_environment() {
        // The last start had 80; `--set LVINUX_TEXTURE_ROOM_PERCENT=70` now.
        let mut env = BTreeMap::from([("LVINUX_TEXTURE_ROOM_PERCENT".to_owned(), "80".to_owned())]);
        let settings = BTreeMap::from([("LVINUX_TEXTURE_ROOM_PERCENT".to_owned(), "70".to_owned())]);
        for k in leftovers(env.keys().cloned(), &[], &settings) {
            env.remove(&k);
        }
        for (k, v) in &settings {
            env.insert(k.clone(), v.clone());
        }
        assert_eq!(env["LVINUX_TEXTURE_ROOM_PERCENT"], "70");
        // A switch the menu turned off is not in this start's settings: the
        // environment the restart inherited must not turn it back on.
        assert!(stale_switch("LVINUX_FRAMEGEN", &[], &settings));
    }

    /// A path the last start wrote, or wrote while it played, is cleared; the
    /// path settings a start keeps (`KEPT`) are not.
    #[test]
    fn a_path_of_the_last_start_is_cleared() {
        for name in ["LVINUX_LOG_FILE", "LVINUX_MENU_FILE", "LVINUX_SAVE_DATA", "LVINUX_SAVE_SHARE"] {
            assert!(stale_switch(name, &[], &BTreeMap::new()), "{name}");
        }
        assert!(!stale_switch("LVINUX_HOME", &[], &BTreeMap::new()));
    }

    #[test]
    fn restart_arguments_keep_the_title_path_out_of_powershell_source() {
        let launcher = Path::new(r"C:\Player’s files\lvinux.exe");
        let title = Path::new(r"D:\Jeux 雪\Player's game.exe");
        let mut settings = BTreeMap::new();
        for (ready, disabled) in [(false, false), (true, false), (true, true)] {
            let o = Play {
                framegen_ready: ready,
                no_framegen_ready: disabled,
                ..options()
            };
            set_restart(&mut settings, launcher, title, &o);
            assert_eq!(Path::new(&settings["LVINUX_MENU_PLAY"]), launcher);
            assert_eq!(Path::new(&settings["LVINUX_MENU_EXE"]), title);
            assert_eq!(
                Path::new(&settings["LVINUX_MENU_CWD"]),
                std::env::current_dir().unwrap()
            );
            let args = &settings["LVINUX_MENU_ARGS"];
            assert!(args.starts_with("play $env:LVINUX_MENU_EXE "));
            assert_eq!(
                args.split_whitespace().any(|arg| arg == "--framegen-ready"),
                ready && !disabled
            );
        }
    }

    #[test]
    fn a_restart_keeps_the_options_of_the_command_line() {
        use clap::Parser;
        #[derive(clap::Parser)]
        struct Line {
            #[command(flatten)]
            play: Play,
        }
        let first = [
            "x", "--series-s", "--dlss", "performance", "--framegen", "2", "--fg-type", "dlss", "--set", "LVINUX_MFG_UNLOCKER=1", "--set",
            "LVINUX_X=a b's", "--preload",
        ];
        let o = Line::try_parse_from(first).unwrap().play;
        let args = restart_args(&o);
        assert_eq!(
            args,
            r"play $env:LVINUX_MENU_EXE --series-s --res '1440' --dlss 'performance' --framegen 2 --fg-type 'dlss' --fps 1000 --set 'LVINUX_MFG_UNLOCKER=1' --set 'LVINUX_X=a b''s'"
        );
        // Read back as PowerShell reads it: the same options again, and no preload.
        let mut words: Vec<String> = Vec::new();
        let (mut word, mut open, mut chars) = (String::new(), false, args.chars().peekable());
        while let Some(c) = chars.next() {
            match c {
                '\'' if open && chars.peek() == Some(&'\'') => {
                    word.push('\'');
                    chars.next();
                }
                '\'' => open = !open,
                ' ' if !open => words.push(std::mem::take(&mut word)),
                _ => word.push(c),
            }
        }
        words.push(word);
        assert_eq!(words[1], "$env:LVINUX_MENU_EXE");
        let again = Line::try_parse_from(std::iter::once("x".to_owned()).chain(words.into_iter().skip(2))).unwrap().play;
        assert_eq!(restart_args(&again), args);
        assert!(o.preload && !again.preload);
        let plain = Line::try_parse_from(["x"]).unwrap().play;
        assert_eq!(
            restart_args(&plain),
            r"play $env:LVINUX_MENU_EXE --res '1440' --dlss 'quality' --fg-type 'auto' --fps 1000"
        );
    }

    #[test]
    fn the_verbatim_prefix_goes_and_a_share_keeps_its_server() {
        let plain = |p: &str| without_verbatim_prefix(Path::new(p));
        assert_eq!(
            plain(r"\\?\C:\Games\GTA6\game_scarlett_master.exe"),
            Path::new(r"C:\Games\GTA6\game_scarlett_master.exe")
        );
        // What `canonicalize` gives a title on a network share or mapped drive: still a share.
        assert_eq!(
            plain(r"\\?\UNC\nas\games\GTA6\game_scarlett_master.exe"),
            Path::new(r"\\nas\games\GTA6\game_scarlett_master.exe")
        );
        assert_eq!(
            plain(r"D:\dump\game_scarlett_master.exe"),
            Path::new(r"D:\dump\game_scarlett_master.exe")
        );
    }

    #[test]
    fn play_keeps_the_storage_paths_when_resetting_switches() {
        let none = BTreeMap::new();
        for name in ["LVINUX_HOME", "LVINUX_Home", "LVINUX_CACHE_DIR", "LVINUX_DATA_DIR"] {
            assert!(!stale_switch(name, &[], &none), "{name}");
        }
        assert!(stale_switch("LVINUX_PRELOAD", &[], &none));
        assert!(stale_switch("LVINUX_LOG_FILE", &[], &none));
    }

    /// HDR is opt-in: `SETTINGS` names none of the seven switches, so a start
    /// must keep the player's HDR configuration from its surroundings (a
    /// restart from the menu inherits the last run's environment, docs/hdr.md).
    /// Every other `LVINUX_...` name is still cleared.
    #[test]
    fn play_keeps_the_hdr_switches_when_resetting_switches() {
        let hdr = [
            "LVINUX_HDR",
            "LVINUX_HDR_MIN_NITS",
            "LVINUX_HDR_MAX_NITS",
            "LVINUX_HDR_FULL_NITS",
            "LVINUX_HDR_PAPER_WHITE",
            "LVINUX_HDR_OUTPUT",
            "LVINUX_HDR_KDE_CONFIG",
        ];
        let none = BTreeMap::new();
        for name in hdr {
            assert!(!stale_switch(name, &[], &none), "{name}");
            // Windows reads environment names case-insensitively.
            assert!(!stale_switch(name.to_ascii_lowercase().as_str(), &[], &none), "{name} lowercased");
            assert!(SETTINGS.iter().all(|(k, _)| *k != name), "{name} stays opt-in");
        }
        // Not a blanket `LVINUX_HDR_*` exemption: only the seven names above.
        assert!(stale_switch("LVINUX_HDR_UNKNOWN", &[], &none));
        assert!(stale_switch("LVINUX_PRELOAD", &[], &none));
        assert!(!stale_switch("NOT_LVINUX_HDR", &[], &none));
    }

    /// A start names vkd3d-proton's shader cache under the same
    /// `%LOCALAPPDATA%\lvinux` as the other caches, and only where the player
    /// named none: a folder of their own is kept (the start sets nothing).
    #[test]
    fn the_vkd3d_shader_cache_is_named_once_and_never_over_the_players() {
        let home = Path::new(r"C:\Users\player\AppData\Local\lvinux");
        let ours = home.join("vkd3d");
        assert_eq!(vkd3d_cache_path(None, home), Some(ours.clone()), "unset: ours, under home");
        // An empty value names nothing (the other path settings treat it so too).
        assert_eq!(vkd3d_cache_path(Some(OsStr::new("")), home), Some(ours));
        // Named by the player: kept, whatever it is and however it is cased.
        for mine in [r"D:\caches\vkd3d", r"Z:\home\player\.cache\lvinux\vkd3d"] {
            assert_eq!(vkd3d_cache_path(Some(OsStr::new(mine)), home), None, "{mine}");
        }
    }

    #[test]
    fn a_plain_start_is_the_launchers() {
        let dir = Path::new(r"C:\nvidia");
        let (s, series_s) = settings(&options(), &[], Some(dir));
        assert!(!series_s);
        for (k, v) in SETTINGS {
            assert_eq!(s.get(*k).map(String::as_str), Some(*v), "{k}");
        }
        let get = |k: &str| s.get(k).map(String::as_str);
        assert_eq!(get("LVINUX_NATIVE_1440P"), Some("1"));
        assert_eq!((get("LVINUX_DLSS"), get("LVINUX_DLSS_MODE")), (Some("1"), Some("quality")));
        assert_eq!(get("LVINUX_STREAMLINE_DIR"), Some(r"C:\nvidia"));
        // frame generation off and not made ready: no swap chain of Streamline's, no memory held back
        assert!(!s.contains_key("LVINUX_FRAMEGEN") && !s.contains_key("LVINUX_FRAMEGEN_X"));
        assert!(!s.contains_key("LVINUX_FSR_FRAMEGEN") && !s.contains_key("LVINUX_TEXTURE_ROOM_PERCENT"));
        // ready, off, with a little memory held back for it, when asked
        let mut o = options();
        o.framegen_ready = true;
        let (s, _) = settings(&o, &[], Some(dir));
        let get = |k: &str| s.get(k).map(String::as_str);
        assert_eq!((get("LVINUX_FRAMEGEN"), get("LVINUX_FRAMEGEN_X")), (Some("1"), Some("0")));
        assert_eq!(get("LVINUX_TEXTURE_ROOM_PERCENT"), Some("86"));
        assert_eq!(get("LVINUX_FRAMEGEN_ROOM_RESERVE"), Some("1"));
        assert_eq!(get("LVINUX_FRAME_INTERVAL_US"), Some("1000"));
        assert_eq!((get("LVINUX_MENU_DLSS"), get("LVINUX_MENU_FRAMEGEN")), (Some("quality"), Some("0")));
        assert_eq!((get("LVINUX_MENU_CONSOLE"), get("LVINUX_MENU_FPS")), (Some("series-x"), Some("1000")));
    }

    /// The play defaults leave no pass out, keep the sampled-slot marks off and put the code
    /// table after the instructions; the switches still take a value from the menu (or `--set`).
    #[test]
    fn the_play_defaults_leave_no_pass_out_and_sampled_marks_off() {
        let dir = Path::new(r"C:\nvidia");
        let (s, _) = settings(&options(), &[], Some(dir));
        assert!(!s.contains_key("LVINUX_LEAVE_OUT"), "no pass is left out by default");
        assert_eq!(s.get("LVINUX_SAMPLED_MARKS").map(String::as_str), Some("0"));
        assert_eq!(s.get("LVINUX_CODE_TABLE_AFTER").map(String::as_str), Some("1"));
        let menu = parse_menu("LVINUX_LEAVE_OUT=731a39171b568298\r\nLVINUX_SAMPLED_MARKS=1\r\n");
        let (s, _) = settings(&options(), &menu, Some(dir));
        assert_eq!(s.get("LVINUX_LEAVE_OUT").map(String::as_str), Some("731a39171b568298"));
        assert_eq!(s.get("LVINUX_SAMPLED_MARKS").map(String::as_str), Some("1"));
        let mut o = options();
        o.more = vec!["LVINUX_CODE_TABLE_AFTER=0".to_owned()];
        let (s, _) = settings(&o, &[], Some(dir));
        assert_eq!(s.get("LVINUX_CODE_TABLE_AFTER").map(String::as_str), Some("0"));
    }

    #[test]
    fn without_nvidias_files_there_is_no_dlss() {
        let (s, _) = settings(&options(), &[], None);
        let get = |k: &str| s.get(k).map(String::as_str);
        assert!(!s.contains_key("LVINUX_DLSS") && !s.contains_key("LVINUX_FRAMEGEN"));
        assert_eq!(get("LVINUX_MENU_DLSS"), Some("off"));
        // nor FSR 3 frame generation, off and not made ready
        assert!(!s.contains_key("LVINUX_FSR_FRAMEGEN") && !s.contains_key("LVINUX_FRAMEGEN_X"));
        assert!(!s.contains_key("LVINUX_TEXTURE_ROOM_PERCENT"));
        assert_eq!(get("LVINUX_MENU_FG_TYPE"), Some("auto"));
        // nor when asked: made ready without DLSS, the title's own FidelityFX check stopped the
        // game (#331, #459)
        let mut o = options();
        o.framegen_ready = true;
        let (s, _) = settings(&o, &[], None);
        assert!(!s.contains_key("LVINUX_FSR_FRAMEGEN") && !s.contains_key("LVINUX_FRAMEGEN_X"));
    }

    #[test]
    fn saved_dlss_is_shown_even_when_the_download_failed() {
        let mut o = options();
        o.dlss = "off".into();
        let menu = parse_menu("LVINUX_MENU_DLSS=quality\r\nLVINUX_MENU_DLSS=balanced\r\n");
        let (missing, _) = settings(&o, &menu, None);
        assert_eq!(missing["LVINUX_MENU_DLSS"], "balanced");
        assert!(!missing.contains_key("LVINUX_DLSS"));
        assert!(!missing.contains_key("LVINUX_DLSS_MODE"));
        let (installed, _) = settings(&o, &menu, Some(Path::new("sdk")));
        assert_eq!(installed["LVINUX_DLSS_MODE"], "balanced");
        assert_eq!(installed["LVINUX_DLSS"], "1");
    }

    #[test]
    fn experimental_fsr4_uses_pc_upscaling_without_streamline() {
        let mut options = options();
        options.fg_type = "fsr4".to_owned();
        options.framegen = Some(2);
        let (fsr4, _) = settings(&options, &[], None);
        assert_eq!(fsr4["LVINUX_PC_FSR"], "1");
        assert_eq!(fsr4["LVINUX_FSR_FRAMEGEN"], "4");
        assert_eq!(fsr4["LVINUX_DLSS_MODE"], "quality");
        assert_eq!(fsr4["LVINUX_MENU_FRAMEGEN"], "2");
        assert!(!fsr4.contains_key("LVINUX_DLSS"));
        assert!(!fsr4.contains_key("LVINUX_FRAMEGEN"));
        // `--dlss` picks the PC upscaler's size too, as play-foxhound.ps1 does.
        let mut performance = options.clone();
        performance.dlss = "performance".to_owned();
        let (settings, _) = settings(&performance, &[], None);
        assert_eq!(settings["LVINUX_DLSS_MODE"], "performance");
    }

    #[test]
    fn what_dlss_off_turns_off_is_said() {
        let note = |o: &Play, menu: &str, dir: Option<&Path>| settings(o, &parse_menu(menu), dir).0.remove(NO_DLSS_NOTE);
        let mut o = options();
        assert_eq!(note(&o, "", None), None);
        (o.series_s, o.framegen, o.dlss) = (true, Some(2), "performance".to_owned());
        let said = note(&o, "", None).unwrap();
        assert!(said.contains("FRAME GEN OFF") && said.contains("SERIES S PICTURE"), "{said}");
        assert_eq!(note(&o, "", Some(Path::new("x"))), None);
        // DLSS off chosen, at the game's own 720: only frame generation is lost
        let said = note(&o, "LVINUX_MENU_DLSS=off\r\nLVINUX_MENU_S_RES=720\r\n", Some(Path::new("x"))).unwrap();
        assert!(said.contains("FRAME GEN OFF") && !said.contains("SERIES S PICTURE"), "{said}");
        // FSR 4 on AMD's PC upscaler: no DLSS, but frame generation is FSR 4's.
        let mut o = options();
        (o.fg_type, o.framegen, o.dlss) = ("fsr4".to_owned(), Some(2), "quality".to_owned());
        assert_eq!(note(&o, "", None), None);
    }

    #[test]
    fn fsr_chosen_leaves_dlss_frame_generation_unasked() {
        let mut o = options();
        o.framegen = Some(3);
        let menu = parse_menu("LVINUX_MENU_FG_TYPE=fsr\r\n");
        let (s, _) = settings(&o, &menu, Some(Path::new("x")));
        let get = |k: &str| s.get(k).map(String::as_str);
        assert_eq!((get("LVINUX_DLSS"), get("LVINUX_FRAMEGEN")), (Some("1"), None));
        assert_eq!((get("LVINUX_FSR_FRAMEGEN"), get("LVINUX_FRAMEGEN_X")), (Some("1"), Some("3")));
        assert_eq!((get("LVINUX_MENU_FG_TYPE"), get("LVINUX_MENU_FRAMEGEN")), (Some("fsr"), Some("3")));
        // dlss: no FSR 3
        o.fg_type = "dlss".to_owned();
        let (s, _) = settings(&o, &[], Some(Path::new("x")));
        assert_eq!((s.get("LVINUX_FRAMEGEN").map(String::as_str), s.get("LVINUX_FSR_FRAMEGEN")), (Some("1"), None));
    }

    #[test]
    fn dlaa_does_not_enable_fsr_frame_generation() {
        // DLAA runs at native resolution (scale 1.0), not upscaling; FSR 3 frame generation
        // crashes without DLSS upscaling (0x80000003 at +0x2219650, #663).
        let mut o = options();
        o.dlss = "dlaa".to_owned();
        o.framegen = Some(3);
        let (s, _) = settings(&o, &[], Some(Path::new("x")));
        let get = |k: &str| s.get(k).map(String::as_str);
        assert_eq!(get("LVINUX_DLSS"), Some("1"));
        assert_eq!(get("LVINUX_DLSS_MODE"), Some("dlaa"));
        // FSR 3 must not be set: DLAA is not upscaling
        assert!(!s.contains_key("LVINUX_FSR_FRAMEGEN"));
        // DLSS frame generation itself is fine with DLAA
        assert_eq!(get("LVINUX_FRAMEGEN"), Some("1"));
    }

    #[test]
    fn what_the_menu_saved_goes_over_the_options() {
        let menu = parse_menu(
            "# Saved by the F1 menu\r\nLVINUX_MENU_FRAMEGEN=6\r\nLVINUX_MENU_CONSOLE=series-s\r\n\
             LVINUX_MENU_DLSS=performance\r\nLVINUX_MENU_FPS=60\r\nLVINUX_BVH_BUILDER=\r\n\
             LVINUX_AMBIENT=0.5\r\nLVINUX_EARLY_DEPTH=\r\nnot a setting=1\r\n",
        );
        let (s, series_s) = settings(&options(), &menu, Some(Path::new("x")));
        let get = |k: &str| s.get(k).map(String::as_str);
        assert!(series_s);
        // the Series S profile has no picture size of its own
        assert_eq!(get("LVINUX_NATIVE_1440P"), None);
        assert_eq!((get("LVINUX_DLSS_MODE"), get("LVINUX_FRAMEGEN_X")), (Some("performance"), Some("6")));
        assert_eq!(get("LVINUX_TEXTURE_ROOM_PERCENT"), Some("80"));
        assert_eq!(get("LVINUX_FRAME_INTERVAL_US"), Some("16667"));
        // a switch with a value is set, an empty one unset; the menu's own choices are not switches
        assert_eq!((get("LVINUX_AMBIENT"), get("LVINUX_EARLY_DEPTH")), (Some("0.5"), None));
        assert_eq!(get("LVINUX_BVH_BUILDER"), None);
        assert_eq!(get("LVINUX_MENU_FRAMEGEN"), Some("6"));
    }

    #[test]
    fn the_series_s_picture_sets_the_scene() {
        let get = |s: &BTreeMap<String, String>, k: &str| s.get(k).cloned();
        let s_menu = |more: &str| parse_menu(&format!("LVINUX_MENU_CONSOLE=series-s\r\n{more}"));
        // not saved yet: the DLSS mode's size, and the mode as it was
        let (s, _) = settings(&options(), &s_menu("LVINUX_MENU_DLSS=balanced\r\n"), Some(Path::new("x")));
        assert_eq!(get(&s, "LVINUX_MENU_S_RES").as_deref(), Some("626"));
        assert_eq!(get(&s, "LVINUX_DLSS_MODE").as_deref(), Some("balanced"));
        // 540 with DLSS: its performance mode, whatever the DLSS line held
        let (s, _) = settings(&options(), &s_menu("LVINUX_MENU_DLSS=quality\r\nLVINUX_MENU_S_RES=540\r\n"), Some(Path::new("x")));
        assert_eq!(get(&s, "LVINUX_DLSS_MODE").as_deref(), Some("performance"));
        assert_eq!(get(&s, "LVINUX_MENU_DLSS").as_deref(), Some("performance"));
        assert_eq!(get(&s, "LVINUX_FSR_PATH"), None);
        // 360 with DLSS: ultra performance
        let (s, _) = settings(&options(), &s_menu("LVINUX_MENU_DLSS=quality
LVINUX_MENU_S_RES=360
"), Some(Path::new("x")));
        assert_eq!(get(&s, "LVINUX_DLSS_MODE").as_deref(), Some("ultraperformance"));
        assert_eq!(get(&s, "LVINUX_MENU_S_RES").as_deref(), Some("360"));
        // no DLAA on Series S (its game stops at that scene size): 720 at quality, from the
        // DLSS line, a 1080 saved before, or --dlss dlaa
        for more in ["LVINUX_MENU_DLSS=dlaa\r\n", "LVINUX_MENU_DLSS=dlaa\r\nLVINUX_MENU_S_RES=1080\r\n"] {
            let (s, _) = settings(&options(), &s_menu(more), Some(Path::new("x")));
            assert_eq!(get(&s, "LVINUX_DLSS_MODE").as_deref(), Some("quality"), "{more}");
            assert_eq!((get(&s, "LVINUX_MENU_S_RES").as_deref(), get(&s, "LVINUX_MENU_DLSS").as_deref()), (Some("720"), Some("quality")));
        }
        let mut o = options();
        (o.series_s, o.dlss) = (true, "dlaa".to_owned());
        let (s, series_s) = settings(&o, &[], Some(Path::new("x")));
        assert!(series_s);
        assert_eq!(get(&s, "LVINUX_DLSS_MODE").as_deref(), Some("quality"));
        // Series X keeps it
        let (s, _) = settings(&options(), &parse_menu("LVINUX_MENU_DLSS=dlaa\r\n"), Some(Path::new("x")));
        assert_eq!(get(&s, "LVINUX_DLSS_MODE").as_deref(), Some("dlaa"));
        // without DLSS (off, or no NVIDIA files): the game's 720, never the title's FidelityFX path
        for (more, dir) in [("LVINUX_MENU_DLSS=off\r\nLVINUX_MENU_S_RES=540\r\n", Some(Path::new("x"))), ("LVINUX_MENU_S_RES=540\r\n", None)] {
            let (s, _) = settings(&options(), &s_menu(more), dir);
            assert_eq!((get(&s, "LVINUX_DLSS"), get(&s, "LVINUX_FSR_PATH"), get(&s, "LVINUX_DLSS_MODE")), (None, None, None));
            assert_eq!(get(&s, "LVINUX_MENU_S_RES").as_deref(), Some("720"));
        }
        // 720 without DLSS: the game as it is
        let (s, _) = settings(&options(), &s_menu("LVINUX_MENU_DLSS=off\r\nLVINUX_MENU_S_RES=720\r\n"), None);
        assert_eq!((get(&s, "LVINUX_FSR_PATH"), get(&s, "LVINUX_DLSS_MODE")), (None, None));
        // Series X: the Series S size changes nothing
        let (s, series_s) = settings(&options(), &parse_menu("LVINUX_MENU_S_RES=540\r\n"), Some(Path::new("x")));
        assert!(!series_s);
        assert_eq!((get(&s, "LVINUX_DLSS_MODE").as_deref(), get(&s, "LVINUX_FSR_PATH")), (Some("quality"), None));
    }

    #[test]
    fn options_and_set_are_applied() {
        let mut o = options();
        (o.res, o.dlss, o.framegen, o.fps) = ("1080to1440".to_owned(), "off".to_owned(), Some(4), 30);
        o.more = vec!["LVINUX_AMBIENT=0".to_owned(), "LVINUX_NEW = 2".to_owned()];
        let (s, _) = settings(&o, &[], Some(Path::new("x")));
        let get = |k: &str| s.get(k).map(String::as_str);
        assert_eq!((get("LVINUX_RENDER_1080P"), get("LVINUX_NATIVE_1440P")), (Some("1"), None));
        // no DLSS, so no frame generation either
        assert_eq!((get("LVINUX_DLSS"), get("LVINUX_FRAMEGEN")), (None, None));
        assert_eq!(get("LVINUX_FRAME_INTERVAL_US"), Some("33333"));
        assert_eq!((get("LVINUX_AMBIENT"), get("LVINUX_NEW")), (Some("0"), Some("2")));
    }

    /// `--set` is applied after the F1 menu's lines, so it wins over them (the
    /// plain options are the other way round: the menu's saved choices win).
    #[test]
    fn set_wins_over_the_menu_file() {
        let mut o = options();
        o.more = vec!["LVINUX_AMBIENT=1".to_owned()];
        let (s, _) = settings(&o, &parse_menu("LVINUX_AMBIENT=0.5\r\n"), None);
        assert_eq!(s["LVINUX_AMBIENT"], "1");
    }

    #[test]
    fn an_explicit_texture_room_limit_is_not_marked_as_a_frame_generation_reserve() {
        let mut o = options();
        o.more = vec!["LVINUX_TEXTURE_ROOM_PERCENT=92".to_owned()];
        let (s, _) = settings(&o, &[], Some(Path::new(r"C:\nvidia")));
        assert_eq!(s.get("LVINUX_TEXTURE_ROOM_PERCENT").map(String::as_str), Some("92"));
        assert!(!s.contains_key("LVINUX_FRAMEGEN_ROOM_RESERVE"));
    }

    /// AMD's files are offered only to cards without DLSS Frame Generation (or FSR 3 chosen).
    #[test]
    fn cards_with_dlss_frame_generation() {
        use lvinux_hle::streamline::dlss_framegen_card as fg;
        assert!(fg("NVIDIA GeForce RTX 5070") && fg("NVIDIA GeForce RTX 4070 SUPER") && fg("NVIDIA GeForce RTX 5090 Laptop GPU"));
        assert!(!fg("NVIDIA GeForce RTX 3080 Ti") && !fg("NVIDIA GeForce RTX 2060") && !fg("NVIDIA GeForce GTX 1080"));
        assert!(!fg("AMD Radeon RX 7900 XTX") && !fg("Intel(R) Arc(TM) A770 Graphics") && !fg(""));
        // Workstation cards: the name says the generation, not the number (#312).
        assert!(fg("NVIDIA RTX PRO 4000 Blackwell SFF Edition") && fg("NVIDIA RTX PRO 6000 Blackwell Workstation Edition"));
        assert!(fg("NVIDIA RTX 2000 Ada Generation") && fg("NVIDIA RTX 6000 Ada Generation") && fg("NVIDIA RTX 3500 Ada Generation Laptop GPU"));
        assert!(!fg("Quadro RTX 5000") && !fg("NVIDIA Quadro RTX 4000") && !fg("NVIDIA RTX A4500") && !fg("NVIDIA RTX A500 Laptop GPU"));
    }

    #[test]
    fn rtx_generations_from_names() {
        use lvinux_hle::streamline::rtx_generation as rg;
        assert_eq!(rg("NVIDIA GeForce RTX 3070"), Some((30, false)));
        assert_eq!(rg("NVIDIA GeForce RTX 5090 Laptop GPU"), Some((50, false)));
        assert_eq!(rg("NVIDIA RTX PRO 4000 Blackwell SFF Edition"), Some((50, true)));
        assert_eq!(rg("NVIDIA RTX 2000E Ada Generation"), Some((40, true)));
        assert_eq!(rg("NVIDIA RTX A2000 12GB"), Some((30, true)));
        assert_eq!(rg("Quadro RTX 8000"), Some((20, true)));
        assert_eq!((rg("NVIDIA GeForce GTX 1080"), rg("AMD Radeon RX 7900 XTX"), rg("")), (None, None, None));
    }

    /// With Microsoft's runtime in place and still below 6.6, Windows 10 is told its floor for
    /// that runtime, not only the driver.
    #[test]
    fn the_runtime_in_place_advice_names_windows_10s_floor() {
        // Windows 10: its version is as likely as the driver (#1035).
        let ten = runtime_in_place_advice(Some(17763));
        assert!(ten.contains("build 17763") && ten.contains("1909") && ten.contains("18363.1350"), "{ten}");
        assert!(ten.contains("update Windows") && ten.contains("graphics driver"), "{ten}");
        // Windows 11, or the build unknown: the driver, as before.
        for build in [Some(22631), None] {
            let other = runtime_in_place_advice(build);
            assert!(other.contains("so it is the graphics driver") && !other.contains("1909"), "{other}");
        }
    }

    /// MFG Unlocker is offered only to RTX 20 and 30 cards.
    #[test]
    fn cards_offered_mfg_unlocker() {
        assert!(older_rtx("NVIDIA GeForce RTX 3080 Ti") && older_rtx("NVIDIA GeForce RTX 2060 SUPER") && older_rtx("NVIDIA GeForce RTX 3050 Laptop GPU"));
        assert!(!older_rtx("NVIDIA GeForce RTX 5070") && !older_rtx("NVIDIA GeForce RTX 4090") && !older_rtx("NVIDIA GeForce GTX 1080"));
        assert!(!older_rtx("NVIDIA RTX A2000") && !older_rtx("AMD Radeon RX 7900 XTX") && !older_rtx(""));
        assert!(!older_rtx("NVIDIA RTX 2000 Ada Generation") && !older_rtx("NVIDIA RTX 3500 Ada Generation Laptop GPU"));
        assert!(!older_rtx("NVIDIA RTX PRO 2000 Blackwell") && !older_rtx("Quadro RTX 5000"));
        // A mark in the name (#1028).
        assert!(older_rtx("NVIDIA GeForce RTX\u{2122} 3080") && !older_rtx("NVIDIA GeForce RTX\u{2122} 5080"));
        // Ada workstation cards numbered 2000 and 3000 have DLSS Frame Generation of their own.
        assert!(!older_rtx("NVIDIA RTX 2000 Ada Generation") && !older_rtx("NVIDIA RTX 3000 Ada Generation Laptop GPU"));
    }

    /// `lvinux shader-model`'s answer is read as the model and the card asked, so that a
    /// refusal names the card it measured (#1035); an answer without a card line still reads.
    #[test]
    fn the_shader_model_answer_names_its_card() {
        let answer = "card NVIDIA GeForce RTX 5070 Ti\r\nruntime C:\\WINDOWS\\SYSTEM32\\D3D12Core.dll\r\n6.8\r\n";
        assert_eq!(read_shader_model(answer), Some(((6, 8), Some("NVIDIA GeForce RTX 5070 Ti".to_owned()))));
        let older = "runtime C:\\Games\\D3D12\\D3D12Core.dll\r\n6.5\r\n";
        assert_eq!(read_shader_model(older), Some(((6, 5), None)));
        // no model: no answer, whatever else was printed
        let none = "card Intel(R) UHD Graphics 630\r\nruntime C:\\WINDOWS\\SYSTEM32\\D3D12Core.dll\r\nnone\r\n";
        assert_eq!(read_shader_model(none), None);
        assert_eq!(read_shader_model(""), None);
    }

    /// MFG Unlocker on is loaded only in a start with DLSS frame generation on or ready, the one
    /// thing it unlocks: not with it off, as in #955's run, nor with FSR 3 picked.
    #[test]
    fn mfg_unlocker_is_loaded_only_with_dlss_frame_generation() {
        let dir = Path::new(r"C:\nvidia");
        let on = parse_menu("LVINUX_MFG_UNLOCKER=1\r\n");
        let loaded = |o: &Play, menu: &[(String, String)]| mfg_loaded(&settings(o, menu, Some(dir)).0);
        let mut o = options();
        // frame generation off and not made ready, the default
        assert!(!loaded(&o, &on));
        o.framegen = Some(2);
        assert!(loaded(&o, &on));
        assert!(!loaded(&o, &parse_menu("LVINUX_MFG_UNLOCKER=1\r\nLVINUX_MENU_FG_TYPE=fsr\r\n")));
        // the option off: never asked, or turned off in the menu
        assert!(!loaded(&o, &[]));
        assert!(!loaded(&o, &parse_menu("LVINUX_MFG_UNLOCKER=1\r\nLVINUX_MFG_UNLOCKER=\r\n")));
        // ready but off: the F1 menu switches it on while playing, so the mod is there for it
        o.framegen = None;
        o.framegen_ready = true;
        assert!(loaded(&o, &on));
        // without NVIDIA's files there is no DLSS, nor its frame generation
        assert!(!mfg_loaded(&settings(&o, &on, None).0));
    }

    /// Settings read again after `prepare` clears the others survive it.
    #[test]
    fn paths_and_the_named_card_are_kept() {
        for k in [
            "LVINUX_HOME",
            "LVINUX_ADAPTER",
            "LVINUX_CACHE_DIR",
            "LVINUX_DATA_DIR",
            "LVINUX_WHEEL_SCROLL_INVERT",
            "LVINUX_MAP_DRAG_SENS",
            "LVINUX_MAP_DRAG_INVERT",
            "LVINUX_MENU_MOUSE",
            "LVINUX_VEHICLE_AUTO_CENTER",
        ] {
            assert!(KEPT.contains(&k), "{k}");
        }
    }

    #[test]
    fn controller_menu_mode_survives_startup_cleanup() {
        assert!(KEPT.contains(&"LVINUX_MENU_PAD"));
        assert!(!KEPT.contains(&"LVINUX_MENU_ARGS"));
    }

    #[test]
    fn stamps_are_dates() {
        assert_eq!(stamp(0), "19700101-000000");
        assert_eq!(stamp(1_795_753_200), "20261127-042000");
        assert_eq!(stamp(951_782_400), "20000229-000000");
    }

    /// The page files' most, as Windows keeps them; a size Windows manages is none.
    #[test]
    fn page_files_as_windows_keeps_them() {
        let files = |f: &[&str]| f.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(page_files_most_mb(&[]), Some(0), "no page file");
        assert_eq!(page_files_most_mb(&files(&[r"C:\pagefile.sys 16384 32768"])), Some(32768));
        assert_eq!(page_files_most_mb(&files(&[r"C:\pagefile.sys 1024 2048", r"D:\page files\pagefile.sys 4096 8192"])), Some(10240));
        // Managed by Windows: on every drive, for a drive, or "System managed size".
        assert_eq!(page_files_most_mb(&files(&[r"?:\pagefile.sys"])), None);
        assert_eq!(page_files_most_mb(&files(&[r"C:\pagefile.sys"])), None);
        assert_eq!(page_files_most_mb(&files(&[r"C:\pagefile.sys 0 0"])), None);
        assert_eq!(page_files_most_mb(&files(&[r"C:\pagefile.sys 1024 2048", r"D:\pagefile.sys 0 0"])), None);
        // Not read: no warning.
        assert_eq!(page_files_most_mb(&files(&[r"C:\pagefile.sys some 2048"])), None);
    }

    /// The warning before a start: RAM and page file under 52 GB, a size Windows manages never.
    #[test]
    fn memory_warned_under_52_gb() {
        const GB: u64 = 1 << 30;
        let files = |f: &[&str]| f.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let warning = memory_warning(32 * GB, &files(&[r"C:\pagefile.sys 4096 8192"])).expect("40 GB in all");
        assert!(warning.contains("at most 40 GB") && warning.contains("32 GB of RAM and a page file of at most 8 GB"), "{warning}");
        assert!(warning.contains("at least 20480 MB"), "{warning}");
        assert!(memory_warning(16 * GB, &[]).expect("16 GB in all").contains("no page file"));
        assert_eq!(memory_warning(32 * GB, &files(&[r"C:\pagefile.sys 16384 20480"])), None, "52 GB");
        assert_eq!(memory_warning(64 * GB, &[]), None);
        assert_eq!(memory_warning(16 * GB, &files(&[r"?:\pagefile.sys"])), None);
    }
}
