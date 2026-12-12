use std::path::Path;

use anyhow::{Context, Result};

use crate::{Console, Unimplemented};

#[path = "native_1440p.rs"]
mod native_1440p;

#[path = "heap_budget.rs"]
mod heap_budget;

/// The image folder `images` with `suffix` added to its name, made if it is
/// missing: an image patched further goes beside the others.
fn image_folder_with(images: &Path, suffix: &str) -> Result<std::path::PathBuf> {
    let name = images.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let dir = images.with_file_name(format!("{name}-{suffix}"));
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    Ok(dir)
}

#[cfg(any(windows, test))]
const SKIP_CPU_CHECK_ENV: &str = "LVINUX_SKIP_CPU_CHECK";

#[cfg(any(windows, test))]
fn skip_cpu_check(value: Option<&str>) -> bool {
    value == Some("1")
}

#[cfg(any(windows, test))]
fn check_cpu_features_with(has_avx2: bool, skip_env: Option<&str>) -> Result<()> {
    if has_avx2 || skip_cpu_check(skip_env) {
        return Ok(());
    }
    anyhow::bail!(
        "this CPU does not support AVX2, which Xbox Series titles require; \
         set {SKIP_CPU_CHECK_ENV}=1 to bypass this check (for example under CPU emulation such as Intel SDE)"
    );
}

/// Pre-flight check of a known build's startup archive (`KnownBuild::startup_archive`):
/// there, readable, and an RPF9 archive ("9FPR"), else an error that names the file.
/// Ported from Marvisak/VIctory a3acc87 (Peter Bonanni).
#[cfg(windows)]
fn check_startup_archive(path: &Path) -> Result<()> {
    use std::io::Read;
    let mut magic = [0; 4];
    std::fs::File::open(path).and_then(|mut file| file.read_exact(&mut magic)).with_context(|| {
        format!(
            "cannot read the startup archive {}: the title stops at its start without it. \
             Check that this file from your package is there and readable",
            path.display()
        )
    })?;
    anyhow::ensure!(
        magic == *b"9FPR",
        "{} is not an RPF9 archive (it starts with {magic:02X?}): the title stops at its start with it. \
         Restore it from your package",
        path.display()
    );
    Ok(())
}

/// `LVINUX_ARCHIVE_CHECK=0`: [`check_archives`] is not done.
#[cfg(windows)]
const ARCHIVE_CHECK_ENV: &str = "LVINUX_ARCHIVE_CHECK";

/// The package's archives that do not start as RPF9 ones ("9FPR"): every `.rpf` beside the
/// executable and under its `pack` folder. All 22 of Series 1.0.2.1's are RPF9 (counted by
/// superboynick in Marvisak/VIctory#12), so one that is not is damaged. In
/// Marvisak/VIctory#3492 a resumed download had left a file of the right size with its first
/// 16 MiB zeroed (`pack\story000_restofworld\story000_restofworld.rpf`), and the title
/// trapped at +0x29defb1 one to four minutes into the start, which names nothing. Blocks
/// zeroed further in are not seen here.
#[cfg(windows)]
fn damaged_archives(title_dir: &Path) -> Vec<std::path::PathBuf> {
    use std::io::Read;
    let is_rpf = |p: &Path| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("rpf"));
    let beside = std::fs::read_dir(title_dir).into_iter().flatten().flatten().map(|e| e.path());
    let pack = walkdir::WalkDir::new(title_dir.join("pack")).into_iter().flatten().map(|e| e.into_path());
    let mut damaged: Vec<std::path::PathBuf> = beside
        .chain(pack)
        .filter(|p| is_rpf(p) && p.is_file())
        .filter(|p| {
            let mut magic = [0; 4];
            !std::fs::File::open(p).and_then(|mut f| f.read_exact(&mut magic)).is_ok_and(|()| magic == *b"9FPR")
        })
        .collect();
    damaged.sort();
    damaged
}

/// The archives of `names` not beside the executable, each with the files there whose name
/// begins as its own and ends in `.rpf`: a second copy of a download is saved as
/// `appdata0 (1).rpf`, which the title never opens (#1190: its stop was the one a missing
/// `appdata0.rpf` gives, until the files were renamed).
#[cfg(windows)]
fn missing_archives(title_dir: &Path, names: &[&str]) -> Vec<(String, Vec<String>)> {
    let present: Vec<String> = std::fs::read_dir(title_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_file())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names
        .iter()
        .filter(|name| !title_dir.join(name).is_file())
        .map(|name| {
            let stem = name.strip_suffix(".rpf").unwrap_or(name).to_ascii_lowercase();
            let mut alike: Vec<String> = present
                .iter()
                .filter(|p| {
                    let p = p.to_ascii_lowercase();
                    p.starts_with(&stem) && p.ends_with(".rpf")
                })
                .cloned()
                .collect();
            alike.sort();
            ((*name).to_owned(), alike)
        })
        .collect()
}

/// Before a known build runs: its archives are beside the executable by their names
/// ([`missing_archives`]) and start as RPF9 ones ([`damaged_archives`]), else an error that
/// names them, unless `LVINUX_ARCHIVE_CHECK=0`.
#[cfg(windows)]
fn check_archives(title_dir: &Path, names: &[&str]) -> Result<()> {
    if std::env::var(ARCHIVE_CHECK_ENV).is_ok_and(|v| v.trim() == "0") {
        return Ok(());
    }
    let missing: Vec<String> = missing_archives(title_dir, names)
        .into_iter()
        .map(|(name, alike)| match alike.as_slice() {
            [] => name,
            _ => format!("{name} (there is {}: rename it if it is that archive)", alike.join(", ")),
        })
        .collect();
    anyhow::ensure!(
        missing.is_empty(),
        "{} of the game's archives are not beside {}: {}. The title stops without them. Put the \
         package's archives in the folder of game_scarlett_master.exe (`--set {ARCHIVE_CHECK_ENV}=0` \
         starts anyway)",
        missing.len(),
        title_dir.display(),
        missing.join("; ")
    );
    let damaged = damaged_archives(title_dir);
    let names: Vec<String> =
        damaged.iter().map(|p| p.strip_prefix(title_dir).unwrap_or(p).display().to_string()).collect();
    anyhow::ensure!(
        names.is_empty(),
        "{} of the game's archives do not start as RPF9 archives, so they are damaged (often blocks \
         zeroed by an interrupted or resumed download): {}. The title stops on them later, at an \
         address that names nothing. Restore them from your package (`--set {ARCHIVE_CHECK_ENV}=0` \
         starts anyway)",
        names.len(),
        names.join(", ")
    );
    Ok(())
}

/// Pre-flight check before executing title code: Xbox Series binaries are
/// compiled for Zen 2 and require AVX2.
#[cfg(windows)]
fn check_cpu_features() -> Result<()> {
    #[cfg(target_arch = "x86_64")]
    let has_avx2 = std::arch::is_x86_feature_detected!("avx2");
    #[cfg(not(target_arch = "x86_64"))]
    let has_avx2 = true;
    let skip = std::env::var(SKIP_CPU_CHECK_ENV).ok();
    check_cpu_features_with(has_avx2, skip.as_deref())
}

#[cfg(any(windows, test))]
const SKIP_FILE_CHECK_ENV: &str = "LVINUX_SKIP_FILE_CHECK";

/// A known build's required files (`lvinux_game::RequiredFile`) in the
/// package folder `dir`. One that is not there stops the run before the
/// title does, naming it, unless `skip` is `1` or nothing is executed. The
/// title would stop later, with nothing saying why. One of another size is
/// only told: there may be packagings that run with it.
#[cfg(any(windows, test))]
fn check_package_files(
    build: &'static lvinux_game::KnownBuild,
    dir: &Path,
    execute: bool,
    skip: Option<&str>,
) -> Result<()> {
    let check = lvinux_game::check_package(build, dir);
    let shown = |path: &str| {
        path.split('/')
            .fold(dir.to_path_buf(), |p, part| p.join(part))
            .display()
            .to_string()
    };
    for (file, size) in &check.other_size {
        println!(
            "package files  {} is {size} bytes, not {} as in a copy that runs: if the title stops while loading, check this file",
            shown(file.path),
            file.size
        );
    }
    if check.missing.is_empty() {
        return Ok(());
    }
    let list: Vec<String> = check
        .missing
        .iter()
        .map(|f| format!("{} is not there: without it {}", shown(f.path), f.without))
        .collect();
    let message = format!(
        "the game's files are incomplete, or from another packaging than this executable: {}. \
         Verify the game's files, or copy them again",
        list.join("; ")
    );
    println!("missing files  {message}");
    if execute && skip != Some("1") {
        anyhow::bail!("{message} ({SKIP_FILE_CHECK_ENV}=1 runs it anyway)");
    }
    Ok(())
}

/// The executable a run was pointed at: the file itself, or, given a folder, the one
/// executable in it (of several, the one whose name begins with `game`).
/// What to tell when the executable is not the retail build that the 1440p
/// and DLSS patches know: often it is that build, changed in place by
/// another tool (an FPS unlock changed 6 bytes and kept the stock file as
/// `.exe.bak`: issue #6 of the public repository). A file beside it whose
/// name begins as the executable's, of the same size, that hashes to the
/// retail build is named.
fn changed_copy(exe: &Path) -> String {
    let len = std::fs::metadata(exe).map_or(0, |m| m.len());
    let stem = exe.file_stem().and_then(|s| s.to_str()).unwrap_or_default().to_ascii_lowercase();
    let stock = exe
        .parent()
        .and_then(|dir| std::fs::read_dir(dir).ok())
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|p| {
            p.as_path() != exe
                && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.to_ascii_lowercase().starts_with(&stem))
                && std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() == len)
        })
        .find(|p| std::fs::read(p).is_ok_and(|bytes| blake3::hash(&bytes).to_hex().as_str() == native_1440p::RETAIL_BUILD));
    match stock {
        Some(stock) => format!(
            "{} is not the unchanged retail executable: it was changed in place (for example by an FPS patch). The unchanged one is {}: copy it back over the changed one. {WITHOUT_THE_1440P_PATCH} (For more than 30 fps, F1's FRAME RATE CAP needs no patch.)",
            exe.display(),
            stock.display()
        ),
        None => format!(
            "{} is not the unchanged retail executable of version 1.0.2.1 (another build, or changed in place, for example by an FPS patch): restore it. {WITHOUT_THE_1440P_PATCH}",
            exe.display()
        ),
    }
}

/// What starts with an executable the 1440p patch does not know ([`changed_copy`]): that patch
/// is what the Series X 2560x1440 picture (`1440`, `1080to1440`) needs, with DLSS on or off,
/// so "DLSS off", as this said before, did not help (#1300).
const WITHOUT_THE_1440P_PATCH: &str = "The 2560x1440 picture needs that file, with DLSS on or off. Without it, \
     set SERIES X PICTURE to 3840X2160 (`LVINUX_MENU_RES=4k` in lvinux-settings.txt) or CONSOLE to SERIES S: \
     those start with this file, though DLSS may then leave the game's own upscaling in place.";

fn title_executable(given: &Path) -> Result<std::path::PathBuf> {
    if !given.is_dir() {
        anyhow::ensure!(given.exists(), "{} does not exist: give the title's executable, or the folder it is in", given.display());
        return Ok(given.to_path_buf());
    }
    let mut exes: Vec<std::path::PathBuf> = std::fs::read_dir(given)
        .with_context(|| format!("listing {}", given.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("exe")))
        .collect();
    exes.sort();
    let game = |p: &std::path::PathBuf| {
        p.file_name().is_some_and(|n| n.to_string_lossy().to_ascii_lowercase().starts_with("game"))
    };
    if exes.len() > 1 && exes.iter().filter(|p| game(p)).count() == 1 {
        exes.retain(game);
    }
    match exes.as_slice() {
        [one] => Ok(one.clone()),
        [] => anyhow::bail!(
            "{} is a folder with no executable in it: give the title's executable, or the folder it is in",
            given.display()
        ),
        _ => anyhow::bail!("{} is a folder with {} executables in it: give the title's own", given.display(), exes.len()),
    }
}

/// The scene scale to patch the title's FidelityFX path in at
/// (`native_1440p::prepare_upscaler`), if at all, and what to say of a
/// change to what was asked.
///
/// `wanted`: something needs that path (DLSS, either frame generation, or
/// `LVINUX_FSR_PATH=1`). With DLSS taking the upscalings
/// (`dlss_available`) any scale goes. Without it the title's own FidelityFX
/// upscales, and its shipping FSR4 carries the Series S tables only (1280x720
/// or 1920x1080 in, 1920x1080 out): at another size its context is not made
/// and the title, which does not look, divides by zero at its first upscaling
/// (0xc0000094). So without DLSS the path is left out on Series X (a 1440p or
/// 4K output), and on Series S (a 1920x1080 output) the scene is at 1280x720
/// unless it is the output's own size.
#[cfg(windows)]
fn upscaler_mode(
    wanted: bool,
    dlss_available: bool,
    series_s: bool,
    asked: lvinux_hle::streamline::Mode,
) -> (Option<lvinux_hle::streamline::Mode>, Option<&'static str>) {
    use lvinux_hle::streamline::Mode;
    match (wanted, dlss_available, series_s) {
        (false, _, _) => (None, None),
        (true, true, _) => (Some(asked), None),
        (true, false, false) => (
            None,
            Some(
                "the title's FidelityFX path is left out: without DLSS the title's own FidelityFX upscales, which takes the Series S sizes only (1920x1080 out), and at this output the title stops at its first upscaling; frame generation and LVINUX_FSR_PATH need DLSS on Series X",
            ),
        ),
        (true, false, true) if matches!(asked, Mode::Dlaa | Mode::Quality) => (Some(asked), None),
        (true, false, true) => (
            Some(Mode::Quality),
            Some(
                "scene at 1280x720 (quality): without DLSS the title's own FidelityFX upscales, which takes 1280x720 or 1920x1080 in only",
            ),
        ),
    }
}

#[cfg(windows)]
pub fn run(
    exe: &Path,
    unimplemented: Unimplemented,
    strict: bool,
    execute: bool,
    console: Console,
) -> Result<()> {
    use std::sync::Arc;
    use lvinux_hle::{HleResolver, HostPolicy};
    use lvinux_loader::{BindReport, UnimplementedPolicy, WithTitleDlls};

    // Under Wine the layer (vkd3d-proton) is asked not to offer the card the
    // extension the title's shaders fault on (#542), before it makes a device.
    crate::quiet_raw_chains();

    if execute {
        check_cpu_features()?;
    }
    // A title that relaunched itself: the old process must be gone first.
    lvinux_hle::modules::lifecycle::wait_for_previous();
    let cfg = lvinux_core::Config::load()?;
    // Names the Wine/Proton runner (Proton does so only under `PROTON_LOG=1`),
    // so a support log says which one produced it (docs/roadmap.md, the R11 marker).
    lvinux_loader::log_runner();
    if let Some(dir) = cfg.prepare_page_files()? {
        lvinux_hle::modules::xmem::use_page_files(dir);
    }
    if std::env::var("LVINUX_CARD_CPU_FILE").as_deref() == Ok("1") {
        // cache_subdir enforces the asset policy; the absolute path survives
        // a title changing its process working directory after startup.
        let folder = cfg.cache_subdir("cpu-mirrors")?.canonicalize()?;
        lvinux_hle::cpu_mirror_files(folder)?;
    }
    // DLSS and frame generation (`LVINUX_DLSS`, `LVINUX_FRAMEGEN`): Streamline
    // is loaded before anything of the title or the host GPU, and fails soft;
    // only if it offers one of them does the title render through its
    // FidelityFX path, which DLSS takes over (`native_1440p::prepare_upscaler`).
    let mut asked = lvinux_hle::streamline::Asked::from_env().map_err(anyhow::Error::msg)?;
    asked.series_s = matches!(console, Console::SeriesS);
    // No DLAA on Series S (`Mode::on_console`): the scene stays the title's own 1280x720,
    // also when frame generation alone would keep it at the picture's size.
    if asked.fit_console() {
        println!("upscaling      no DLAA on Series S: its 1920x1080 scene stops the game at the start; the game's 1280x720 (quality) instead");
    }
    // A full-size scene fits only where it is no larger than the title's own:
    // Series X with the 1440p output (below), not its 2160p one nor Series S.
    let output_1440p = ["LVINUX_RENDER_1080P", "LVINUX_NATIVE_1440P"].iter().any(|v| std::env::var(v).as_deref() == Ok("1"));
    let full_size_fits = matches!(console, Console::SeriesX) && output_1440p;
    let mode = asked.mode.for_scene(full_size_fits);
    if mode != asked.mode {
        println!(
            "upscaling      {} needs a scene the size of the output, which the title has no room for here (only Series X with the 1440p output): {} instead",
            asked.mode.name(),
            mode.name()
        );
        asked.mode = mode;
    }
    let available = lvinux_hle::streamline::init(&asked);
    let pc_fsr = execute
        && !available.dlss
        && std::env::var("LVINUX_PC_FSR").as_deref() == Ok("1")
        && lvinux_hle::modules::fidelityfx::init_pc(&asked.fidelityfx_dir);
    let pc_fg4 = pc_fsr && asked.fsr_framegen
        && lvinux_hle::streamline::enable_host_fsr4(&asked.fidelityfx_dir);
    // `LVINUX_FSR_PATH=1`: the title's FidelityFX path at LVINUX_DLSS_MODE's
    // scale with its own FidelityFX upscaling (no Streamline): DLSS's
    // comparison (Series S only: see `upscaler_mode`).
    let fsr_path = std::env::var_os("LVINUX_FSR_PATH").is_some_and(|v| v == "1");
    // (FSR 3 frame generation reads the upscaling's inputs as DLSS Frame
    // Generation does: the title renders through its FidelityFX path too.)
    // Series S keeps its established title dimensions. Series X uses the
    // existing startup scale patch only when the host upscaler passed preflight.
    let pc_mode = pc_fsr && matches!(console, Console::SeriesX);
    let (upscaler, changed) = upscaler_mode(
        available.dlss || available.framegen || available.fsr_framegen || pc_mode || fsr_path,
        // The PC upscaler takes the title's upscalings as DLSS does, so the
        // Series X "no DLSS" refusal is not for it. Passing `available.dlss`
        // alone, as the combine did, left the title's FidelityFX path out
        // and no PC upscaler was ever made (LVINUX_PC_FSR=1 run, 2026-11-29:
        // "upscaler available", then no context created). As AwkGrep256's c2717306 had it.
        available.dlss || pc_mode,
        asked.series_s,
        asked.mode,
    );
    if pc_fsr {
        println!("upscaling      PC FidelityFX; experimental FSR 4 frame generation {}", if pc_fg4 { "requested" } else { "off" });
    }
    if let Some(why) = changed {
        println!("upscaling      {why}");
    }
    // An external upscaler answering the title's upscale dispatches: DLSS
    // (`streamline::upscaling`, set by `init` above) or the PC FidelityFX
    // provider (`pc_fsr`). With one active, the title's own TAA is a second
    // temporal filter on top of it (`lvinux_loader::taa_bypass`).
    let external_upscaler = lvinux_hle::streamline::upscaling() || pc_fsr;
    // What this card does for frame generation (also on the picture for the first seconds).
    for (i, line) in lvinux_hle::streamline::notice_at_start().iter().enumerate() {
        println!("{}{line}", if i == 0 { "frame gen      " } else { "               " });
    }
    // Without a playback device the title freezes at the story's loading screen (issue #305).
    if lvinux_hle::modules::audio::output::has_playback_device() == Some(false) {
        use lvinux_hle::modules::audio::output::NO_OUTPUT_NOTICE;
        for (i, line) in NO_OUTPUT_NOTICE.iter().enumerate() {
            println!("{}{line}", if i == 0 { "audio          " } else { "               " });
        }
        lvinux_hle::start_notice::add(&NO_OUTPUT_NOTICE);
    }
    if let Some(mode) = upscaler.filter(|_| fsr_path && !asked.any()) {
        println!("upscaling      the title's own FidelityFX at the {} scale (LVINUX_FSR_PATH=1)", mode.name());
    }
    if asked.any() {
        println!(
            "upscaling      DLSS {}, frame generation {}{}",
            if available.dlss { "on" } else if asked.dlss { "asked, not available" } else { "off" },
            if available.framegen { "on" } else if asked.framegen { "asked, not available" } else { "off" },
            upscaler.map(|m| format!(", scene at the {} scale ({})", m.name(), m.scale())).unwrap_or_default()
        );
    }
    // A folder in place of the executable: the title's executable in it (reading a folder
    // as a file fails with "Access is denied", which says nothing of the mistake).
    let found = title_executable(exe)?;
    let exe = found.as_path();
    let original = std::fs::read(exe).with_context(|| format!("reading {}", exe.display()))?;
    let mut prepared = lvinux_loader::prepare(&original)?;
    let hash = prepared.original_hash.to_hex();
    let build = lvinux_game::identify(&hash);
    match build {
        Some(build) => {
            println!("build          {} ({hash})", build.label);
            // The archive the title opens first: without it, or with another file in its
            // place, the title stops in its package mounts at a breakpoint (+0x2237178)
            // before any window, which names nothing (Marvisak/VIctory#8 and #12).
            if execute {
                let title_dir = exe.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
                // Every archive of the package first, by name (a look-alike named) and by its
                // start (`missing_archives`, `damaged_archives`), then upstream's check.
                check_archives(title_dir, build.archives)?;
                check_startup_archive(&title_dir.join(build.startup_archive))?;
            }
        }
        None => println!("build          unknown ({hash})"),
    }
    if let Some(build) = build {
        let skip = std::env::var(SKIP_FILE_CHECK_ENV).ok();
        check_package_files(build, exe.parent().unwrap_or(Path::new(".")), execute, skip.as_deref())?;
    }
    // (Not with the title's FidelityFX path asked for: DLSS, frame
    // generation and `LVINUX_FSR_PATH` take the title's FidelityFX
    // upscaler, which the known build's patches turn off.)
    apply_title_patches(&mut prepared, build, upscaler.is_none())?;

    // A 1440p output instead of the Series X's 4K one (`native_1440p`): the
    // patched image goes to a folder of its own, beside the stock one.
    let render_1080p = std::env::var("LVINUX_RENDER_1080P").as_deref() == Ok("1");
    let native_1440p = render_1080p || std::env::var("LVINUX_NATIVE_1440P").as_deref() == Ok("1");
    let images = if native_1440p {
        anyhow::ensure!(matches!(console, Console::SeriesX), "1440p output needs the Series X profile");
        if upscaler.is_some() && render_1080p {
            println!("display        LVINUX_RENDER_1080P is left out: LVINUX_DLSS_MODE sets the scene's size");
        }
        let (w, h) = native_1440p::prepare(&mut prepared, render_1080p && upscaler.is_none())
            .map_err(|e| if build.is_some() { e } else { e.context(changed_copy(exe)) })?;
        // The display mode reported to the title stays the 3840x2160 default
        // (`dxgi::display_size`), as on Series S: the output is 1440p from the
        // title's own settings (`native_1440p::prepare`).
        // SAFETY: nothing else runs yet; the title reads this later.
        unsafe {
            std::env::set_var("LVINUX_NATIVE_1440P", "1");
        }
        match upscaler.map(|mode| (mode, native_1440p::prepare_upscaler(&mut prepared, mode))) {
            Some((mode, Ok(()))) => {
                let [rw, rh] = mode.render_size([native_1440p::width(), native_1440p::height()]);
                println!(
                    "display        {}x{} SDR, scene {rw}x{rh} through the title's FidelityFX path ({})",
                    native_1440p::width(),
                    native_1440p::height(),
                    mode.name()
                );
                cfg.cache_subdir(&format!("images/native-{}x{}-upscaler-{}-sdr", native_1440p::width(), native_1440p::height(), mode.name()))?
            }
            other => {
                if let Some((_, Err(e))) = other {
                    println!("upscaling      the title's FidelityFX path was not patched in: {e:#}");
                }
                println!("display        {}x{} SDR, scene {w}x{h}", native_1440p::width(), native_1440p::height());
                cfg.cache_subdir(&format!("images/{}-{}x{}-sdr", if render_1080p { "1080p-to" } else { "native" }, native_1440p::width(), native_1440p::height()))?
            }
        }
    } else if let Some(mode) = upscaler {
        match native_1440p::prepare_upscaler(&mut prepared, mode) {
            Ok(()) => {
                println!("display        the title's output, scene at {} of it through its FidelityFX path ({})", mode.scale(), mode.name());
                cfg.cache_subdir(&format!("images/upscaler-{}", mode.name()))?
            }
            Err(e) => {
                println!("upscaling      the title's FidelityFX path was not patched in: {e:#}");
                cfg.cache_subdir("images")?
            }
        }
    } else if std::env::var("LVINUX_RENDERER_TEMPORAL").as_deref() == Ok("1") {
        match native_1440p::prepare_temporal(&mut prepared) {
            Ok(()) => {
                println!("display        the title's own temporal pass (renderer 6), not its FidelityFX path (LVINUX_RENDERER_TEMPORAL=1)");
                cfg.cache_subdir("images/renderer-temporal")?
            }
            Err(e) => {
                println!("display        the renderer was not patched: {e:#}");
                cfg.cache_subdir("images")?
            }
        }
    } else if std::env::var("LVINUX_NATIVE_4K").as_deref() == Ok("1") && matches!(console, Console::SeriesX) {
        // The scene at the output's size with no upscaler at all: the stock
        // path, its temporal pass at scale 1 (`prepare_native_scene`). With
        // DLSS on, `LVINUX_DLSS_MODE=dlaa` above is the full-size scene.
        match native_1440p::prepare_native_scene(&mut prepared) {
            Ok(()) => {
                println!("display        the title's output, scene at its full size through the title's own temporal pass (no upscaler)");
                cfg.cache_subdir("images/native-scene")?
            }
            Err(e) => {
                println!("display        the full-size scene was not patched in: {e:#}");
                cfg.cache_subdir("images")?
            }
        }
    } else {
        cfg.cache_subdir("images")?
    };
    // Room for a full-size scene on Series X (`heap_budget`): the title's
    // render-target heap and its scene pool made bigger, each in a folder of
    // its own beside the others.
    let series_x = matches!(console, Console::SeriesX);
    let images = match heap_budget::rt_heap_asked().filter(|_| series_x) {
        Some(bytes) => match heap_budget::prepare_rt_heap(&mut prepared, bytes) {
            Ok(()) => {
                println!("memory         render-target heap {} MB (stock 2199 MB)", bytes >> 20);
                image_folder_with(&images, &format!("rtheap{}", bytes >> 20))?
            }
            Err(e) => {
                println!("memory         the render-target heap was not made bigger: {e:#}");
                images
            }
        },
        None => images,
    };
    let images = match heap_budget::scene_pool_asked().filter(|_| series_x) {
        Some(units) => match heap_budget::prepare_scene_pool(&mut prepared, units) {
            Ok(array) => {
                println!("memory         scene pool {} MB (stock 710 MB), its array of units in a new section at +{array:#x}", units / 16);
                image_folder_with(&images, &format!("scenepool{}", units / 16))?
            }
            Err(e) => {
                println!("memory         the scene pool was not made bigger: {e:#}");
                images
            }
        },
        None => images,
    };
    lvinux_hle::modules::d3d12x::use_shader_cache(cfg.cache_subdir("shaders")?);
    // The DirectStorage read prefetch's folder, resolved here while the
    // launcher's config is in hand: the lazy path at the title's first
    // `DStorageGetFactory` calls `Config::load()`, which opens
    // "lvinux.toml" against the process cwd, and the title changes it
    // (review-dstorage finding 1). `use_cache` is idempotent with that
    // lazy path: whichever runs first starts the prefetch, once.
    lvinux_hle::modules::dstorage::use_cache(cfg.cache_subdir("dstorage")?);
    let image = lvinux_loader::load(&prepared, &images)?;
    // The program is mapped from the copy `load` wrote: the file's bytes
    // and their patched copy are not read again, and were held for the
    // whole run (two blocks of 114.7 MB each for the title, in
    // physical memory: run 65's memory map).
    let image_name = prepared.file_name();
    drop(prepared);
    drop(original);
    lvinux_hle::runtime::set_main_image(image.base());
    lvinux_hle::runtime::set_image_path(image.base(), exe);
    println!(
        "mapped at      {:#x} (preferred {:#x})",
        image.base(),
        image.info().image_base
    );
    let resolver = HleResolver::new(if strict {
        HostPolicy::none()
    } else {
        HostPolicy::default()
    });
    let wanted = |dll: &str| title_dll(&resolver.host, dll);
    let title_dir = exe.parent().unwrap_or(Path::new("."));
    // A missing manifest leaves id 0 and no storage quota.
    let manifest =
        std::fs::read_to_string(title_dir.join("MicrosoftGame.config")).unwrap_or_default();
    let title = lvinux_hle::runtime::Title::from_manifest(&manifest);
    let storage = cfg.data_subdir(&format!("{:08X}/storage", title.id))?;
    println!(
        "title          {:08X}, storage {} ({} MB)",
        title.id,
        storage.display(),
        title.storage_bytes >> 20
    );
    // The console's fixed drives: the package as `G:`, temporary files `T:`.
    lvinux_hle::modules::files::mount_at('G', title_dir);
    let temp = cfg.data_subdir(&format!("{:08X}/temp", title.id))?;
    lvinux_hle::modules::files::mount_at('T', &temp);
    // The F1 menu's save sharing, and an import it staged put in place before the title runs.
    if let Some(data) = storage.parent()
        && let Some(line) = lvinux_hle::save_share::start(data, title_dir)
    {
        println!("saves          {line}");
    }
    lvinux_hle::runtime::set_title(lvinux_hle::runtime::Title { storage, ..title });
    lvinux_hle::console::set(match console {
        Console::SeriesX => lvinux_hle::console::Console::SeriesX,
        Console::SeriesS => lvinux_hle::console::Console::SeriesS,
    });
    println!("console        {}", lvinux_hle::console::current().name());
    let dlls = lvinux_loader::load_title_dlls(image.info(), title_dir, &images, &wanted)?;
    for (name, dll) in &dlls {
        println!("title dll      {name} at {:#x}", dll.base());
        lvinux_hle::runtime::set_image_path(dll.base(), &title_dir.join(name));
    }
    let imported: Vec<&str> = image
        .info()
        .imports
        .iter()
        .map(|m| m.dll.as_str())
        .collect();
    let mapped: Vec<&str> = dlls.iter().map(|(name, _)| name.as_str()).collect();
    let absent = absent_title_dlls(&imported, &mapped, &wanted);
    if !absent.is_empty() {
        let message = format!(
            "{} not in {}, and neither the host nor LVInux provides {}: the package is \
             incomplete; copy every file of the package next to the executable",
            absent.join(", "),
            title_dir.display(),
            if absent.len() == 1 { "it" } else { "them" },
        );
        println!("missing dlls   {message}");
        // None of their imports can be bound, so the title stops at its first
        // call into one (the game, build 1.0.2.1, at +0x2237178 during
        // System Init, #930) with nothing saying why. Stubs only if asked for.
        if execute && matches!(unimplemented, Unimplemented::Trap) {
            anyhow::bail!(
                "the title's own DLLs are missing: {message} (`--unimplemented zero` runs it anyway)"
            );
        }
    }

    let policy = match unimplemented {
        Unimplemented::Trap => UnimplementedPolicy::Trap,
        Unimplemented::Zero => UnimplementedPolicy::ReturnZero,
    };
    let with_dlls = WithTitleDlls {
        inner: &resolver,
        dlls: &dlls,
    };
    // The title's Bink exports go through the movie skipper when
    // LVINUX_SKIP_BINK asks for it (bound as before otherwise); beneath
    // the FidelityFX interposer, which only looks at its own DLL.
    let with_dlls = lvinux_hle::modules::bink::SkipMovies { inner: &with_dlls };
    // The builder's two methods get wrappers when compacted sizes are
    // answered; every other import binds as before.
    let with_dlls = BuilderWatch(&with_dlls);
    let show = |name: &str, report: BindReport| {
        println!(
            "bound          {name}: {} hle, {} host, {} title, {} missing",
            report.hle,
            report.host,
            report.title,
            report.missing.len()
        );
        for m in &report.missing {
            println!("  missing      {}!{}", m.dll, m.symbol);
        }
    };
    for (name, dll) in &dlls {
        show(name, dll.bind_imports(&with_dlls, policy)?);
    }
    let exe_name = exe.file_name().unwrap_or_default().to_string_lossy();
    // The title's FidelityFX calls go through ours when DLSS or frame
    // generation is on (bound as before otherwise).
    let interposed = lvinux_hle::modules::fidelityfx::Interpose { inner: &with_dlls };
    show(&exe_name, image.bind_imports(&interposed, policy)?);
    // Prompts follow the settings only, nothing is detected: keyboard keys
    // when CONTROLS is KEYBOARD or MOUSE AND KEYBOARD is on, the title's own
    // Xbox pictures otherwise. (Keys used to be drawn unless
    // LVINUX_PROMPTS said otherwise, so players on a pad saw keys.)
    if execute && keyboard_selected() {
        show_keys_in_prompts(&image, build);
    } else if execute {
        println!("prompts        gamepad pictures: CONTROLS is not KEYBOARD and MOUSE AND KEYBOARD is off");
    }
    if execute {
        let size = image.info().size_of_image as usize;
        // SAFETY: the image stays mapped, and nothing of it has run yet.
        unsafe { lvinux_loader::write_sites::apply_asked(&image_name, image.base(), size) };
    }
    // Ray-tracing / global-illumination preset (`LVINUX_RT_PRESET=balanced|performance`,
    // off by default: a visual-quality trade). `LVINUX_RT_PRESET_SCAN=1` walks the
    // image's `.data` and logs the preset signature's hits. The table offset is pinned
    // to the known retail build (`lvinux_game::identify`), so another executable is left
    // alone. The effect on the frame is unmeasured until an A/B run (`docs/roadmap.md`,
    // R0a).
    if execute && build.is_some() {
        use lvinux_loader::rt_preset::{Patched, apply, asked};
        if let Some(which) = asked() {
            let size = image.info().size_of_image as usize;
            // SAFETY: the image stays mapped, and nothing of it has run yet.
            let done = unsafe { apply(image.base(), size, which) };
            match done {
                Patched::Done => println!(
                    "rt preset      {} profile written to the title's GI preset 1 (LVINUX_RT_PRESET)",
                    which.name()
                ),
                Patched::Differs => println!(
                    "rt preset      {} asked, but the pinned GI preset is not the stock one: left alone",
                    which.name()
                ),
                Patched::Scanned(hits) => {
                    println!("rt preset      scan found {hits} signature hits (see the log); nothing changed")
                }
                Patched::Failed(why) => println!("rt preset      {} not applied: {why}", which.name()),
            }
        }
    } else if execute && build.is_none() && lvinux_loader::rt_preset::asked().is_some() {
        println!(
            "rt preset      the GI preset table offset is pinned to the known retail build; this executable is unknown, so it is left alone"
        );
    }
    // Descriptor heap hooks (LVINUX_HEAP_HOOKS=1): every store of the title's
    // into its view heap goes through our view of its pages and notes its
    // slots, so a round of the heaps' records reads those slots and no others
    // (`lvinux-gpu`'s `heap_hooks`). All of them or none: a site whose bytes
    // differ leaves the title as it is, and says which.
    if execute && lvinux_hle::heap_hooks::on() {
        use lvinux_loader::heap_sites::{apply, sites};
        let size = image.info().size_of_image as usize;
        let sites = sites();
        // SAFETY: the image stays mapped, nothing of it has run yet, and the
        // cells and the call are statics of `lvinux-gpu`.
        match unsafe { apply(image.base(), size, lvinux_hle::heap_hooks::cells_address(), lvinux_hle::heap_hooks::resolve_address(), &sites) } {
            Ok((hooked, mirror)) => {
                println!("heap hooks: {} places of the title's stores into its view heap hooked", hooked.len());
                lvinux_hle::heap_hooks::hooked(image.base(), size, hooked.iter().map(|h| (h.span, h.stub, h.len)).collect(), mirror);
                // The trace of the writers no hook took, beside the crash log.
                lvinux_hle::heap_hooks::trace_to(temp.with_file_name("heap-writers.tsv"));
            }
            Err(why) => {
                println!("heap hooks: off for this executable: {why}");
                lvinux_hle::heap_hooks::refused(&why);
            }
        }
    }
    // The heap's check and feed (`LVINUX_HEAP_CHECK=1`, `LVINUX_HEAP_FEED=1`;
    // diagnostics builds only): the title's own statements that a range of
    // its graphics heap is written, heard by 17 entry hooks. The check
    // compares them with a model of what went up at each flip and each
    // submission; the feed takes their bytes and has them copied into one
    // buffer in the card's memory before the submission's lists
    // (`lvinux-gpu`'s `heapfeed` and `host::heapfeed`). With both switches
    // off the title's code is not touched.
    #[cfg(all(windows, feature = "diagnostics"))]
    if execute
        && let Some(build) = build
        && (lvinux_hle::heapfeed::check_on() || lvinux_hle::heapfeed::feed_on())
    {
        match lvinux_game::hooks::heap_events(build.blake3) {
            Some(events) => heap_events::install(events, image.base()),
            None => println!("heap check: no heap-events table for this build: off"),
        }
    }
    // The frame rate. LVINUX_FRAME_INTERVAL_MS, or else
    // LVINUX_FRAME_INTERVAL_US (the launcher's no-cap default of 1000):
    // our frame clock ticks at that interval (lvinux-gpu), and the title
    // is given the matching rate in place of its setting's 30
    // (LVINUX_TITLE_FPS overrides it; `off` leaves the title alone).
    // The US switch used to move only our clock. The title then kept its
    // 30, and a frame that ran past 33.3 ms waited for the next tick of
    // that clock: the present locked at 66.7 ms while the frame was ~30 ms
    // of work.
    if execute {
        use lvinux_loader::frame_rate::{
            Patched, SITES, apply, asked_interval_ms, asked_interval_us, title_interval_us, title_rate,
        };
        let coupled = asked_interval_ms();
        let clock = coupled
            .map(|ms| (ms, "LVINUX_FRAME_INTERVAL_MS"))
            .or_else(|| asked_interval_us().map(|us| (us as f64 / 1000.0, "LVINUX_FRAME_INTERVAL_US")));
        if let Some((ms, from)) = clock {
            let asked = std::env::var("LVINUX_TITLE_FPS").ok();
            if let Some(rate) = title_rate(ms, asked.as_deref()) {
                let size = image.info().size_of_image as usize;
                // SAFETY: the image stays mapped and nothing of it has run yet.
                let done = unsafe { apply(image.base(), size, rate, &SITES) };
                if done.iter().all(|&status| status == Patched::Done) {
                    println!("frame rate: our clock {ms} ms ({from}); the title's rate {rate} ({} reads patched; it asks for {} us at 60 Hz)", done.len(), title_interval_us(rate, false));
                } else {
                    if coupled.is_some() {
                        lvinux_hle::decline_coupled_interval();
                    }
                    eprintln!("frame rate: could not patch all title-rate sites for {from}={ms} ms");
                }
            } else if asked.as_deref().is_some_and(|spec| spec.trim() == "off") {
                println!("frame rate: our clock {ms} ms ({from}); the title's own rate left as it is");
            } else {
                if coupled.is_some() {
                    lvinux_hle::decline_coupled_interval();
                }
                eprintln!("frame rate: invalid LVINUX_TITLE_FPS with {from}={ms} ms");
            }
        }
    }
    // The level-of-detail and culling settings (`LVINUX_LOD_SCALE`,
    // `LVINUX_SMALL_CULL`, `LVINUX_VEHICLE_LOD_BIAS`; each off without it):
    // the three places in `CSettingsManager::ApplySettings` that copy the
    // title's live settings into the globals the engine reads are made to
    // store the value asked for instead, each region checked by BLAKE3 first
    // (`lvinux_loader::detail`). The title's LOD start-up stores 1.0 about
    // 40 s in, so the globals of the places patched are put back twice a
    // second until it exits.
    let detail = if execute {
        let size = image.info().size_of_image as usize;
        // SAFETY: the image stays mapped and nothing of it has run yet.
        unsafe {
            lvinux_loader::detail::apply_asked(
                image.base(),
                size,
                &hash,
                lvinux_loader::detail::Asked::from_env(),
                &lvinux_loader::detail::SITES,
            )
        }
    } else {
        lvinux_loader::detail::Applied::none()
    };
    if !execute {
        println!("not executing (pass --execute to start the title)");
        return Ok(());
    }
    lvinux_loader::report_crashes();
    lvinux_loader::log_crashes_to(temp.with_file_name("crashes.log"));
    lvinux_hle::runtime::use_console_timers();
    // SAFETY: the title image is mapped and bound, and no title thread runs yet.
    unsafe { lvinux_hle::mousehook::install(image.base()) };
    // The title's own TAA beside an external upscaler (`LVINUX_TAA_BYPASS=1`,
    // off by default: a picture change until an A/B run). With DLSS or the PC
    // FidelityFX provider answering the title's upscales, the title's TAA is
    // a second temporal filter in series (`lvinux_loader::taa_bypass`, after
    // larp's b76c36c): its `graphics.taa` field is written to 0 in the
    // settings block `frame_settings_mgr_apply` is about to make current.
    // The same detour carries the ray-traced sun-shadow floor
    // (`LVINUX_RT_SHADOWS=1` with `LVINUX_HW_RT=1`, off by default: it costs
    // frame rate): `rt_directional_shadows` is raised to Medium at Low.
    // The same detour also carries the ray-tracing quality mode
    // (`LVINUX_RAY_TRACING=off|reduced|full`, default `full`: no writes):
    // every `rt_*` field of the settings block is written to 0 at `off`,
    // every `rt_*_shadows` field at `reduced` (gimmzy's F10 `ray_tracing`).
    // Nothing is hooked when none asks.
    let ray_tracing = lvinux_loader::taa_bypass::ray_tracing_mode();
    if lvinux_loader::taa_bypass::asked()
        || lvinux_loader::taa_bypass::rt_shadows_asked()
        || lvinux_loader::taa_bypass::low_floors_asked()
        || ray_tracing.writes()
    {
        if build.is_none() {
            println!(
                "settings seed  the apply entry is pinned to the known retail build; this executable is unknown, so it is left alone"
            );
        } else {
            use lvinux_loader::taa_bypass::{Installed, RtMode, install};
            let size = image.info().size_of_image as usize;
            // SAFETY: the image is mapped, imports are bound, and no title thread runs yet.
            match unsafe { install(image.base(), size, external_upscaler) } {
                Installed::Hooked { taa, rt_shadows, ray_tracing: rt_writes } => {
                    if taa {
                        println!(
                            "taa bypass     the title's TAA is turned off in its settings block while the external upscaler runs (LVINUX_TAA_BYPASS)"
                        );
                    } else if lvinux_loader::taa_bypass::asked() {
                        // The RT seed alone installed the hook: still say why
                        // the TAA write did not, as the TAA-only arms below do.
                        if lvinux_loader::taa_bypass::keep_game_taa() {
                            println!("taa bypass     the title's TAA stays on (LVINUX_KEEP_GAME_TAA)");
                        } else {
                            println!("taa bypass     no external upscaler answers: the title's TAA stays on");
                        }
                    }
                    if rt_shadows {
                        println!(
                            "rt shadows     the title's ray-traced sun shadows are raised to Medium in its settings block (LVINUX_RT_SHADOWS)"
                        );
                    } else if lvinux_loader::taa_bypass::rt_shadows_asked() {
                        // The floor is off because the mode owns the field
                        // (off/reduced) or because hardware ray tracing is
                        // not on; say which, so the line matches the write
                        // `entered` will make.
                        if ray_tracing.writes() && lvinux_loader::taa_bypass::hardware_rt() {
                            println!(
                                "rt shadows     not raised: LVINUX_RAY_TRACING={} owns the title's rt fields (the mode's write wins)",
                                ray_tracing.name()
                            );
                        } else {
                            println!(
                                "rt shadows     not seeded: LVINUX_RT_SHADOWS=1 needs LVINUX_HW_RT=1"
                            );
                        }
                    }
                    // The arm's `ray_tracing` is the bool of whether the
                    // detour writes; the wording is the requested mode,
                    // parsed once at startup as `install` parses it again
                    // (`ray_tracing_mode`).
                    if rt_writes {
                        println!(
                            "ray tracing    the title's ray-traced {} turned off in its settings block (LVINUX_RAY_TRACING={})",
                            if ray_tracing == RtMode::Off { "settings are" } else { "shadows are" },
                            ray_tracing.name()
                        );
                    }
                }
                Installed::Keep => println!("taa bypass     the title's TAA stays on (LVINUX_KEEP_GAME_TAA)"),
                Installed::NoUpscaler => {
                    println!("taa bypass     no external upscaler answers: the title's TAA stays on")
                }
                Installed::NoHardwareRt => println!(
                    "rt shadows     not seeded: LVINUX_RT_SHADOWS=1 needs LVINUX_HW_RT=1"
                ),
                Installed::Off => {}
                Installed::Failed(why) => println!("settings seed  not installed: {why}"),
            }
        }
    }
    // Two of ZiZc3's VI-Patch effects (github.com/ZiZc3/VI-Patch, as Darner
    // ports them: `darner-loader`'s `vi_patch`, GPL-3.0), each off by
    // default and each pinned to the retail build's bytes by BLAKE3 before
    // anything is written (`lvinux_loader::effects`): no vignette when
    // aiming or moving fast (`LVINUX_NO_AIM_VIGNETTE=1`) and no lens flare
    // (`LVINUX_NO_LENS_FLARE=1`). Each site's window is hashed and compared
    // first; another build is left byte-identical.
    let effects = lvinux_loader::effects::asked();
    if effects.any() {
        if build.is_none() {
            println!(
                "effects patch  the sites are pinned to the known retail build; this executable is unknown, so it is left alone"
            );
        } else {
            let size = image.info().size_of_image as usize;
            // SAFETY: the image is mapped, imports are bound, and no title thread runs yet.
            let done = unsafe { lvinux_loader::effects::install(image.base(), size, effects) };
            match done.aim {
                Some(Ok(())) => {
                    println!("effects patch  no vignette when aiming or moving fast (LVINUX_NO_AIM_VIGNETTE)")
                }
                Some(Err(why)) => println!("effects patch  {why}"),
                None => {}
            }
            match done.flare {
                Some(Ok(())) => println!("effects patch  no lens flare (LVINUX_NO_LENS_FLARE)"),
                Some(Err(why)) => println!("effects patch  {why}"),
                None => {}
            }
        }
    }
    // The title's first-person view (`LVINUX_FIRST_PERSON=1`, off by
    // default), ported in behaviour from the Gimmzy fork's
    // `larp-hle/src/firstperson.rs`: at the entry of the camera selector our
    // code holds the view mode at 2 (what the title's own first-person test
    // reads) while the option is on, remembers the title's own value once,
    // and gives it back when switched off (`lvinux_loader::firstperson`).
    // The entry's seven-byte window is pinned by BLAKE3 before the jump is
    // written; another build is left byte-identical.
    if lvinux_loader::firstperson::asked() {
        use lvinux_loader::firstperson::{Installed, install};
        let size = image.info().size_of_image as usize;
        // SAFETY: the image is mapped, imports are bound, and no title thread runs yet.
        match unsafe { install(image.base(), size, true) } {
            Installed::Hooked => println!(
                "first person   the title's camera selector is held at its first-person mode (LVINUX_FIRST_PERSON)"
            ),
            Installed::Off => {}
            Installed::Failed(why) => println!("first person   {why}"),
        }
    }
    // Dynamic weather and seasonal schedule fixes (github.com/sov87/
    // larp-weather-fix, commit 4a675df, GPL-3.0-or-later, as the Gimmzy fork
    // carries them: `apps/larp/src/weather.rs`), off by default and
    // all-or-nothing over eleven pinned sites (`lvinux_loader::weather`).
    // The fork detours ten functions through a callable original and shifts
    // an xmm0 argument; this loader has neither facility, so the eleven
    // windows are verified and the fix is reported blocked, nothing written.
    if lvinux_loader::weather::asked() {
        use lvinux_loader::weather::{Installed, install};
        let size = image.info().size_of_image as usize;
        // SAFETY: the image is mapped, imports are bound, and no title thread runs yet.
        match unsafe { install(image.base(), size, true) } {
            Installed::Blocked(why) => println!("weather fix     {why}"),
            Installed::Refused(why) => println!("weather fix     {why}"),
            Installed::Off => {}
        }
    }
    #[cfg(feature = "diagnostics")]
    diagnostics(&image, &cfg);
    // `LVINUX_PROFILE` in release builds too (the busiest threads' stacks, sampled; nothing
    // without the variable): what a slow run spends its time on, at the speed it really runs.
    #[cfg(all(windows, not(feature = "diagnostics")))]
    lvinux_loader::profile_on_schedule(lvinux_hle::frame_phase);
    // In every build, so a release run can be timed on the game clock.
    timers(image.base(), image.info().size_of_image as usize);
    // The capture is diagnostics only: a run set up for it on a plain build
    // would otherwise save no picture and say nothing.
    #[cfg(not(feature = "diagnostics"))]
    if std::env::var_os("LVINUX_CAPTURE").is_some() {
        eprintln!("LVInux: LVINUX_CAPTURE is set, but this build has no diagnostics feature: nothing is captured");
    }
    quiet_title_watchdog(image.base(), image.info().size_of_image as usize);
    let late = LateDlls {
        host: resolver.host.clone(),
        title_dir: title_dir.to_owned(),
        cache_dir: images,
        policy,
        mapped: std::sync::Mutex::new(dlls.clone()),
        lock: LoaderLock::default(),
    };
    lvinux_hle::runtime::set_title_dll_loader(Box::new(move |file| {
        late.load(file, show).map_err(|e| format!("{e:#}"))
    }));
    // The screen stays on while the title runs: the pad's input reaches the
    // title through GameInput's synthetic pad, which the system's own activity
    // timer never counts, so the power plan's display timeout would turn the
    // picture off with the pad still in hand (`LVINUX_KEEP_AWAKE=0`: leave it
    // to the power plan). Held until the title's main thread ends.
    let _awake = if lvinux_hle::awake::asked() {
        match lvinux_hle::awake::hold() {
            Some(held) => {
                println!("display        the screen stays on while the title runs");
                Some(held)
            }
            None => {
                println!("display        the screen could not be held on: the power plan's timeouts apply");
                None
            }
        }
    } else {
        println!("display        the power plan's own screen timeout (LVINUX_KEEP_AWAKE=0)");
        None
    };
    // SAFETY: imports are bound; from here on we run title code.
    let main = unsafe { Arc::new(image).spawn_main(dlls)? };
    let code = main
        .join()
        .map_err(|_| anyhow::anyhow!("title main thread panicked"))??;
    // The detail overrides' hold thread has nothing left to keep.
    detail.stop();
    println!("title exited with {code}");
    lvinux_hle::heap_hooks::write_trace();
    Ok(())
}

/// Whether the settings ask for keyboard prompts: CONTROLS is KEYBOARD
/// (`LVINUX_CONTROLS=keyboard`) or MOUSE AND KEYBOARD is on (`LVINUX_MNK=1`).
fn keyboard_selected() -> bool {
    keyboard_selected_by(std::env::var("LVINUX_CONTROLS").ok().as_deref(), std::env::var("LVINUX_MNK").ok().as_deref())
}

fn keyboard_selected_by(controls: Option<&str>, mnk: Option<&str>) -> bool {
    controls.is_some_and(|c| c.eq_ignore_ascii_case("keyboard")) || mnk == Some("1")
}

#[cfg(test)]
mod prompt_choice_tests {
    use super::keyboard_selected_by;

    /// Keys only when keyboard is selected; a pad setting or nothing set gives the Xbox pictures.
    #[test]
    fn keys_only_when_keyboard_is_selected() {
        assert!(keyboard_selected_by(Some("keyboard"), None));
        assert!(keyboard_selected_by(None, Some("1")));
        assert!(keyboard_selected_by(Some("gamepad"), Some("1")));
        assert!(!keyboard_selected_by(None, None));
        assert!(!keyboard_selected_by(Some("gamepad"), None));
        assert!(!keyboard_selected_by(Some("dualsense"), Some("0")));
    }
}

/// Hands the prompt renderer the keys MOUSE AND KEYBOARD binds to each pad
/// control (`bindings.ini`, read by `mnk::prompt_keys`) before the hook is
/// placed, so a prompt shows `E` where the stand-in pad would picture `A`.
/// The renderer takes keys once (`prompts::use_bound_keys` sets a `OnceLock`);
/// `false` when there are none — mouse and keyboard off, or its file does not
/// read — or keys were given already, and the stand-in pad's picture stays.
#[cfg(windows)]
fn bind_prompt_keys(
    get: impl FnOnce() -> Option<Vec<(lvinux_core::pad::PadControl, Vec<u8>)>>,
) -> bool {
    get().is_some_and(lvinux_game::prompts::use_bound_keys)
}

#[cfg(windows)]
fn show_keys_in_prompts(
    image: &lvinux_loader::LoadedImage,
    build: Option<&lvinux_game::KnownBuild>,
) {
    let Some(build) = build else {
        println!("prompts        gamepad pictures: keyboard prompts require a known build");
        return;
    };
    if !lvinux_hle::modules::gameinput::uses_stock_key_prompts() {
        println!("prompts        gamepad pictures: controller mode or legacy keyboard profile");
        return;
    }
    // The prompts show the profile's own keys, not the stand-in pad's; without a
    // readable profile the stand-in keys stay, and the line says so.
    if bind_prompt_keys(lvinux_hle::modules::gameinput::prompt_keys) {
        println!("prompts        keyboard keys: bindings.ini's keys shown");
    } else {
        println!("prompts        keyboard keys: no readable bindings.ini, the stand-in pad's keys shown");
    }
    // SAFETY: the original executable's hash matched this build. The mapped
    // image is bound and no title thread is running yet.
    match unsafe { lvinux_game::prompts::hook::install(image, build.key_prompts) } {
        Ok(()) => println!("prompts        keyboard keys: hook placed"),
        Err(refused) => println!("prompts        gamepad pictures: {refused}"),
    }
}

#[cfg(all(test, windows))]
mod prompt_binding_tests {
    use super::bind_prompt_keys;
    use lvinux_core::pad::PadControl;

    /// The keys are handed over once, and only when there are keys: a missing
    /// `bindings.ini` leaves the stand-in pad's pictures, and a second hand-over
    /// is refused because the renderer already holds keys.
    #[test]
    fn the_bound_keys_are_handed_to_the_prompts_once() {
        assert!(!bind_prompt_keys(|| None), "no keys: the stand-in pad's pictures stay");
        let keys = vec![(PadControl::A, vec![b'E'])];
        assert!(bind_prompt_keys(|| Some(keys.clone())), "bindings.ini's keys are taken");
        assert!(!bind_prompt_keys(|| Some(keys)), "the renderer takes keys once");
    }

    /// The source the hook is given is MOUSE AND KEYBOARD's own profile: on a
    /// bare runner, with no `LVINUX_MNK_BINDINGS`, the reader itself has no
    /// keys, so the stand-in pad's pictures stay. Asserted on the reader, not
    /// through `bind_prompt_keys`: the sibling's `BOUND_KEYS` is process-wide
    /// and would mask a reader that had started returning keys.
    #[test]
    fn the_key_source_is_the_mouse_and_keyboard_profile() {
        if std::env::var_os("LVINUX_MNK_BINDINGS").is_some() {
            // A profile set in this environment gives the reader keys where a
            // bare runner has none; the assertion below is about the bare case.
            return;
        }
        assert!(
            lvinux_hle::modules::gameinput::prompt_keys().is_none(),
            "no profile: no keys"
        );
    }
}

/// The debugging aids (README): scheduled stack dumps, watched values and
/// memory saved on a crash.
#[cfg(all(windows, feature = "diagnostics"))]
fn diagnostics(image: &lvinux_loader::LoadedImage, cfg: &lvinux_core::Config) {
    lvinux_loader::dump_stacks_on_schedule();
    lvinux_loader::profile_on_schedule(lvinux_hle::frame_phase);
    lvinux_hle::modules::audio::capture::start();
    watch(image.base(), image.info().size_of_image as usize);
    poke(image.base(), image.info().size_of_image as usize);
    // Debugging aid: `LVINUX_CRASH_SAVE=<rva>:<len>,...` (hex) writes those
    // title ranges to `crash-<rva>.bin` in the cache dir on a crash.
    let size = image.info().size_of_image as usize;
    let ranges = std::env::var("LVINUX_CRASH_SAVE").unwrap_or_default();
    let hex = |s: &str| usize::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok();
    lvinux_loader::save_on_crash(
        ranges
            .split(',')
            .filter_map(|r| r.split_once(':'))
            .filter_map(|(rva, len)| Some((hex(rva)?, hex(len)?)))
            .filter(|&(rva, len)| rva.checked_add(len).is_some_and(|end| end <= size))
            .map(|(rva, len)| {
                let file = cfg.cache_dir.join(format!("crash-{rva:x}.bin"));
                (image.base() + rva, len, file)
            })
            .collect(),
    );
}

/// Debugging aid: `LVINUX_WATCH=<rva>,...` (hex) logs the u32 at each
/// title+rva whenever it changes, polled every 5 ms (an engine's state, say).
#[cfg(all(windows, feature = "diagnostics"))]
fn watch(base: usize, size: usize) {
    let Ok(list) = std::env::var("LVINUX_WATCH") else {
        return;
    };
    let rvas: Vec<usize> = list
        .split(',')
        .filter_map(|r| usize::from_str_radix(r.trim().trim_start_matches("0x"), 16).ok())
        .filter(|&rva| rva.checked_add(4).is_some_and(|end| end <= size))
        .collect();
    std::thread::spawn(move || {
        let mut seen = vec![None; rvas.len()];
        loop {
            for (&rva, seen) in rvas.iter().zip(&mut seen) {
                // SAFETY: four bytes inside the mapped image, checked above.
                let value = unsafe { ((base + rva) as *const u32).read_volatile() };
                if *seen != Some(value) {
                    eprintln!("LVInux: title+{rva:#x} = {value:#x}");
                    *seen = Some(value);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    });
}

/// Debugging aid: `LVINUX_TIMER_LOG=1` logs the title's timers once a
/// second (`lvinux_loader::frame_rate`): its frame time and limiter flag,
/// and each timer's two times, step in seconds and in milliseconds. Whether
/// game time keeps to the wall clock at any frame rate is read from these.
#[cfg(windows)]
fn timers(base: usize, size: usize) {
    use lvinux_loader::frame_rate::{FRAME_US, LIMITER_ON, TIMERS};
    if std::env::var("LVINUX_TIMER_LOG").ok().as_deref() != Some("1") {
        return;
    }
    if TIMERS.iter().chain([&FRAME_US, &LIMITER_ON]).any(|&rva| rva + 0x14 > size) {
        return;
    }
    std::thread::spawn(move || {
        let start = std::time::Instant::now();
        let u32_at = |rva: usize| {
            // SAFETY: inside the mapped image (checked above), title data.
            unsafe { ((base + rva) as *const u32).read_volatile() }
        };
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let timers: Vec<String> = TIMERS
                .iter()
                .map(|&t| {
                    let step = f32::from_bits(u32_at(t + 0xc));
                    format!("{} {} {step:.4} {}", u32_at(t), u32_at(t + 4), u32_at(t + 0x10))
                })
                .collect();
            eprintln!(
                "LVInux: the title's timers at {} ms: frame_us {} limiter {} frames {}; timers (time ms, frames, step s, step ms): {}",
                start.elapsed().as_millis(),
                u32_at(FRAME_US),
                u32_at(LIMITER_ON) & 0xff,
                lvinux_hle::frames_begun(),
                timers.join(" | ")
            );
        }
    });
}

/// The title's watchdog thread ends the process when the title's heartbeat has not changed for 30
/// one-second ticks: it writes `0x4D8BD421` to address 0 (`+0x23cf683`, an access violation
/// that reads as a crash). Here a stall that recovers (a long shader build or stream-in on a slow
/// PC) is not a hang, and every run on an RTX 5060 Laptop that ended at `+0x23cf683` had stood 30 s
/// with its frames stopped first. Bit 0 of the byte at `+0x71b6340` is the watchdog's quit flag:
/// set, its thread leaves before it counts (found in trustno1-coder/VIctory-NVIDIA#1428). Set here
/// only for the image this was read from: the trap must be where it was found. Set again every
/// half second, as the title may clear it while it starts. `LVINUX_TITLE_WATCHDOG=1`: the
/// title's watchdog is left alone.
#[cfg(windows)]
fn quiet_title_watchdog(base: usize, size: usize) {
    const TRAP: usize = 0x23cf683;
    const TRAP_BYTES: [u8; 11] = [0xc7, 0x04, 0x25, 0x00, 0x00, 0x00, 0x00, 0x21, 0xd4, 0x8b, 0x4d];
    const QUIT: usize = 0x71b6340;
    if std::env::var_os("LVINUX_TITLE_WATCHDOG").is_some_and(|v| v == "1") {
        return;
    }
    if TRAP + TRAP_BYTES.len() > size || QUIT >= size {
        return;
    }
    // SAFETY: inside the mapped image (checked above); code is readable.
    let found = unsafe { std::slice::from_raw_parts((base + TRAP) as *const u8, TRAP_BYTES.len()) };
    if found != TRAP_BYTES {
        eprintln!("LVInux: the title's watchdog was not found where it is in the image this was made for: left alone");
        return;
    }
    eprintln!(
        "LVInux: the title's 30 s watchdog is told to quit, so a long stall is not ended as a crash at +0x23cf683 \
         (LVINUX_TITLE_WATCHDOG=1: left alone)"
    );
    let flag = base + QUIT;
    let started = std::thread::Builder::new().name("lvinux-watchdog-off".to_owned()).spawn(move || {
        loop {
            // SAFETY: a byte of the image's writable data (the flag the watchdog reads), checked above.
            let byte = unsafe { &*(flag as *const std::sync::atomic::AtomicU8) };
            byte.fetch_or(1, std::sync::atomic::Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    });
    if let Err(error) = started {
        eprintln!("LVInux: the title's watchdog could not be told to quit: {error}");
    }
}

#[cfg(not(windows))]
fn quiet_title_watchdog(_: usize, _: usize) {}

/// Debugging aid: `LVINUX_POKE=<rva>:<byte>,...` (hex) writes the byte at
/// each title+rva twice a second. A title that ends itself when its main
/// loop has not ticked for a while (the game: 30 s) runs on
/// through slower frames with its tick flag poked. The address must be
/// writable title data.
#[cfg(all(windows, feature = "diagnostics"))]
fn poke(base: usize, size: usize) {
    let Ok(list) = std::env::var("LVINUX_POKE") else {
        return;
    };
    let hex = |s: &str| usize::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok();
    let pokes: Vec<(usize, u8)> = list
        .split(',')
        .filter_map(|p| p.split_once(':'))
        .filter_map(|(rva, byte)| Some((hex(rva)?, u8::try_from(hex(byte)?).ok()?)))
        .filter(|&(rva, _)| rva < size)
        .collect();
    std::thread::spawn(move || {
        loop {
            for &(rva, byte) in &pokes {
                // SAFETY: a byte inside the mapped image, checked above.
                unsafe { ((base + rva) as *mut u8).write_volatile(byte) };
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    });
}

/// DLLs the host or our runtime provide are never taken from the title.
#[cfg(windows)]
fn title_dll(host: &lvinux_hle::HostPolicy, dll: &str) -> bool {
    !host.allows(dll) && !lvinux_hle::registry().iter().any(|m| m.serves(dll))
}

/// Binds imports of the title's acceleration-structure builder to the
/// wrappers that answer its compacted-size queries, when they are on.
#[cfg(windows)]
struct BuilderWatch<'a>(&'a dyn lvinux_loader::ImportResolver);

#[cfg(windows)]
impl lvinux_loader::ImportResolver for BuilderWatch<'_> {
    fn resolve(&self, dll: &str, symbol: &lvinux_pe::ImportSymbol) -> lvinux_loader::Resolution {
        use lvinux_loader::{Provenance, Resolution};
        let found = self.0.resolve(dll, symbol);
        if let Resolution::Found {
            address,
            provenance: Provenance::Title,
        } = found
            && dll.eq_ignore_ascii_case("XboxBvhBuilder.dll")
            && let lvinux_pe::ImportSymbol::Name { name, .. } = symbol
            && let Some(wrapper) = lvinux_hle::dxr::hook(name, address)
        {
            return Resolution::Found {
                address: wrapper,
                provenance: Provenance::Title,
            };
        }
        found
    }
}

/// The DLLs among `imported` (the main image's static imports) that must
/// come from the title's folder (`wanted`) but were not mapped from it:
/// none of their imports can be bound. Each named once, case ignored.
#[cfg(any(windows, test))]
fn absent_title_dlls(
    imported: &[&str],
    mapped: &[&str],
    wanted: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    let mut absent: Vec<String> = Vec::new();
    for &dll in imported {
        let known = |list: &[&str]| list.iter().any(|m| m.eq_ignore_ascii_case(dll));
        if wanted(dll) && !known(mapped) && !absent.iter().any(|a| a.eq_ignore_ascii_case(dll)) {
            absent.push(dll.to_owned());
        }
    }
    absent
}

/// Title DLLs the title loads itself (`LoadLibrary`) that nothing imports,
/// e.g. The title's upscaler behind its FidelityFX loader.
#[cfg(windows)]
struct LateDlls {
    host: lvinux_hle::HostPolicy,
    title_dir: std::path::PathBuf,
    cache_dir: std::path::PathBuf,
    policy: lvinux_loader::UnimplementedPolicy,
    /// Every title DLL mapped so far, to bind new ones against.
    mapped: std::sync::Mutex<Vec<(String, lvinux_loader::LoadedImage)>>,
    lock: LoaderLock,
}

#[cfg(windows)]
impl LateDlls {
    /// Every `LoadLibrary` of the title comes here first. Returns a title
    /// image called `file`, mapping it and the title DLLs it needs first,
    /// binding them and running their `DllMain` on the calling thread, as
    /// the Windows loader would; `None` if `file` is no title image.
    fn load(
        &self,
        file: &str,
        show: impl Fn(&str, lvinux_loader::BindReport),
    ) -> Result<Option<usize>> {
        self.load_with(
            file,
            |wanted| lvinux_loader::load_title_dll(file, &self.title_dir, &self.cache_dir, wanted),
            |name, dll, resolver| {
                println!(
                    "title dll      {name} at {:#x} (loaded by the title)",
                    dll.base()
                );
                show(name, dll.bind_imports(resolver, self.policy)?);
                Ok(())
            },
            |_, dll| {
                // SAFETY: bound above, dependencies attached first.
                unsafe { dll.attach() }
            },
        )
    }

    fn load_with(
        &self,
        file: &str,
        map: impl FnOnce(&dyn Fn(&str) -> bool) -> Result<Vec<(String, lvinux_loader::LoadedImage)>>,
        mut bind: impl FnMut(
            &str,
            &lvinux_loader::LoadedImage,
            &dyn lvinux_loader::ImportResolver,
        ) -> Result<()>,
        mut attach: impl FnMut(&str, &lvinux_loader::LoadedImage) -> Result<()>,
    ) -> Result<Option<usize>> {
        use lvinux_hle::runtime::{forget_image, image_named, publish_images, stage_image_path};
        // Waits while another thread initialises a DLL; a `DllMain` that
        // loads another DLL re-enters.
        self.lock.hold(|| {
            if let Some(base) = image_named(file) {
                return Ok(Some(base));
            }
            let new = {
                let mut mapped = self.mapped.lock().unwrap_or_else(|e| e.into_inner());
                let wanted = |dll: &str| title_dll(&self.host, dll) && image_named(dll).is_none();
                let new = map(&wanted)?;
                let hle = lvinux_hle::HleResolver::new(self.host.clone());
                let old = lvinux_loader::WithTitleDlls {
                    inner: &hle,
                    dlls: &mapped,
                };
                let resolver = lvinux_loader::WithTitleDlls {
                    inner: &old,
                    dlls: &new,
                };
                // As at startup: Bink imports of DLLs loaded later too
                // (LVINUX_SKIP_BINK; bound as before otherwise).
                let resolver = lvinux_hle::modules::bink::SkipMovies { inner: &resolver };
                let bound = (|| -> Result<()> {
                    for (name, dll) in &new {
                        bind(name, dll, &resolver)?;
                    }
                    Ok(())
                })();
                if let Err(error) = bound {
                    for (_, dll) in new.into_iter().rev() {
                        // SAFETY: never attached or published, so no title code holds it.
                        unsafe { dll.unload() };
                    }
                    return Err(error);
                }
                for (name, dll) in &new {
                    stage_image_path(dll.base(), &self.title_dir.join(name));
                }
                // Visible to this thread before their `DllMain`s run (which
                // may load more), and hidden from other threads until every
                // `DllMain` in this batch succeeds.
                mapped.extend(new.iter().cloned());
                new
            };
            if new.is_empty() {
                return Ok(None);
            }
            let failed = new.iter().enumerate().find_map(|(i, (name, dll))| {
                attach(name, dll)
                    .err()
                    .map(|e| (i, e.context(format!("attaching {name}"))))
            });
            let bases: Vec<_> = new.iter().map(|(_, d)| d.base()).collect();
            let Some((i, error)) = failed else {
                publish_images(&bases);
                return Ok(new.last().map(|(_, dll)| dll.base()));
            };
            // As `LoadLibrary` does when a `DllMain` fails: detach what this
            // load attached (the failed one too) and unmap all of it.
            self.mapped
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(_, d)| !bases.contains(&d.base()));
            for (_, done) in new[..=i].iter().rev() {
                // SAFETY: attached (or failing to) on this thread just now.
                unsafe { done.detach() };
            }
            for (_, dll) in new.into_iter().rev() {
                forget_image(dll.base());
                // SAFETY: detached, and never published to any other thread.
                unsafe { dll.unload() };
            }
            Err(error)
        })
    }
}

/// The Windows loader lock's shape: one thread at a time, re-entered by
/// the thread that holds it.
#[cfg(windows)]
#[derive(Default)]
struct LoaderLock {
    owner: std::sync::Mutex<(Option<std::thread::ThreadId>, usize)>,
    free: std::sync::Condvar,
}

#[cfg(windows)]
impl LoaderLock {
    fn hold<T>(&self, f: impl FnOnce() -> T) -> T {
        let me = std::thread::current().id();
        let lock = || self.owner.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut owner = lock();
            while owner.0.is_some_and(|o| o != me) {
                owner = self.free.wait(owner).unwrap_or_else(|e| e.into_inner());
            }
            *owner = (Some(me), owner.1 + 1);
        }
        // A panic in `f` (a title DLL's DllMain) must not leave the lock held:
        // every other thread that loads a DLL would wait in `free` forever. The
        // guard releases it on both paths.
        struct Release<'a>(&'a LoaderLock);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                let mut owner = self.0.owner.lock().unwrap_or_else(|e| e.into_inner());
                owner.1 -= 1;
                if owner.1 == 0 {
                    owner.0 = None;
                    self.0.free.notify_one();
                }
            }
        }
        let _release = Release(self);
        f()
    }
}

#[cfg(test)]
mod package_tests {
    use super::check_package_files;

    #[test]
    fn a_missing_required_file_stops_the_run_unless_skipped() {
        let build = &lvinux_game::KNOWN_BUILDS[0];
        assert!(!build.required_files.is_empty());
        let dir = std::env::temp_dir().join(format!("lvinux-package-check-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let err = check_package_files(build, &dir, true, None).unwrap_err().to_string();
        assert!(err.contains("ttdb_graphics.ttpf") && err.contains("LVINUX_SKIP_FILE_CHECK=1"), "{err}");
        assert!(check_package_files(build, &dir, true, Some("1")).is_ok());
        assert!(check_package_files(build, &dir, false, None).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod absent_tests {
    use super::absent_title_dlls;

    #[test]
    fn title_dlls_missing_from_the_folder_are_named_once() {
        // The host provides kernel32, our runtime d3d12_xs; the rest are the
        // title's own (#930: the four DLLs beside the executable missing).
        let wanted = |dll: &str| {
            !["KERNEL32.dll", "d3d12_xs.dll"]
                .iter()
                .any(|h| h.eq_ignore_ascii_case(dll))
        };
        let imported = [
            "KERNEL32.dll",
            "d3d12_xs.dll",
            "XboxBvhBuilder.dll",
            "MSVCP140.dll",
            "Bink2Scarlett.dll",
            "xboxbvhbuilder.dll",
        ];
        let mapped = ["msvcp140.dll"];
        assert_eq!(
            absent_title_dlls(&imported, &mapped, &wanted),
            ["XboxBvhBuilder.dll", "Bink2Scarlett.dll"]
        );
    }

    #[test]
    fn a_complete_package_has_nothing_absent() {
        let wanted = |dll: &str| dll.starts_with("Title");
        assert!(absent_title_dlls(&["Title.dll", "Host.dll"], &["TITLE.DLL"], &wanted).is_empty());
        assert!(absent_title_dlls(&[], &[], &wanted).is_empty());
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier, Mutex};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("lvinux-late-dll-{tag}-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Writes a real PE DLL (a copy of Windows' `version.dll` with a unique
    /// trailing overlay tag so each test DLL gets its own prepared cache file
    /// and its own distinct Windows `HMODULE` / base address).
    fn write_unique_dll(dir: &Path, name: &str, tag: &[u8]) {
        let mut bytes = std::fs::read(
            PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\version.dll"),
        )
        .unwrap();
        bytes.extend_from_slice(tag);
        std::fs::write(dir.join(name), bytes).unwrap();
    }

    fn load_prepared(
        title_dir: &Path,
        cache_dir: &Path,
        name: &str,
    ) -> lvinux_loader::LoadedImage {
        let original = std::fs::read(title_dir.join(name)).unwrap();
        let prepared = lvinux_loader::prepare(&original).unwrap();
        lvinux_loader::load(&prepared, cache_dir).unwrap()
    }

    fn is_module_mapped(base: usize) -> bool {
        const FROM_ADDRESS: u32 = 0x4;
        const UNCHANGED_REFCOUNT: u32 = 0x2;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetModuleHandleExW(
                flags: u32,
                module_name: *const u16,
                module: *mut *mut c_void,
            ) -> i32;
        }
        let mut handle = std::ptr::null_mut();
        // SAFETY: `FROM_ADDRESS | UNCHANGED_REFCOUNT` queries whether `base`
        // currently falls inside a mapped module without mutating refcounts.
        unsafe {
            GetModuleHandleExW(
                FROM_ADDRESS | UNCHANGED_REFCOUNT,
                base as *const u16,
                &mut handle,
            ) != 0
        }
    }

    fn wide_nul(text: &str) -> Vec<u16> {
        std::ffi::OsStr::new(text)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn late_dlls(title_dir: &Path, cache_dir: &Path) -> Arc<super::LateDlls> {
        let mut host = lvinux_hle::HostPolicy::default();
        // `System32\version.dll` imports `msvcrt.dll`, which is outside the
        // console's default UCRT allowlist.
        host.allow.push("msvcrt.dll".to_owned());
        Arc::new(super::LateDlls {
            host,
            title_dir: title_dir.to_owned(),
            cache_dir: cache_dir.to_owned(),
            policy: lvinux_loader::UnimplementedPolicy::ReturnZero,
            mapped: Mutex::new(Vec::new()),
            lock: super::LoaderLock::default(),
        })
    }

    fn cleanup_loaded(late: &super::LateDlls, bases: &[usize]) {
        let mut removed = Vec::new();
        {
            let mut mapped = late.mapped.lock().unwrap();
            let mut i = 0;
            while i < mapped.len() {
                if bases.contains(&mapped[i].1.base()) {
                    removed.push(mapped.remove(i).1);
                } else {
                    i += 1;
                }
            }
        }
        for dll in removed.into_iter().rev() {
            lvinux_hle::runtime::forget_image(dll.base());
            // SAFETY: test teardown after all observer threads joined.
            unsafe {
                dll.detach();
                dll.unload();
            }
        }
    }

    /// Serialises tests that inspect freed `HMODULE` addresses so a sibling
    /// test cannot remap a freshly-unloaded address before the assertion runs.
    static MODULE_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn late_dll_stays_hidden_from_other_threads_during_attach_and_rolls_back_on_failure() {
        let _serial = MODULE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use lvinux_hle::modules::kernel::{GetModuleFileNameW, GetModuleHandleW};
        use lvinux_hle::runtime::{image_named, image_path};

        let title = TempDir::new("fail-title");
        let cache = TempDir::new("fail-cache");
        let dep_name = "late_fail_dep.dll";
        let top_name = "late_fail_top.dll";
        write_unique_dll(title.path(), dep_name, b"late-fail-dep-1");
        write_unique_dll(title.path(), top_name, b"late-fail-top-1");
        let late = late_dlls(title.path(), cache.path());

        let entered = Arc::new(Barrier::new(2));
        let checked = Arc::new(Barrier::new(2));
        let bases = Arc::new(Mutex::new((0usize, 0usize)));

        let observer_entered = entered.clone();
        let observer_checked = checked.clone();
        let observer_bases = bases.clone();
        let observer = std::thread::spawn(move || {
            observer_entered.wait();
            let (dep_base, top_base) = *observer_bases.lock().unwrap();
            let seen = (
                image_named(dep_name),
                image_named(top_name),
                GetModuleHandleW(wide_nul(dep_name).as_ptr()) as usize,
                GetModuleHandleW(wide_nul(top_name).as_ptr()) as usize,
                image_path(dep_base),
                image_path(top_base),
            );
            observer_checked.wait();
            seen
        });

        let title_dir = title.path().to_owned();
        let cache_dir = cache.path().to_owned();
        let outcome = late.load_with(
            top_name,
            |_| {
                let dep = load_prepared(&title_dir, &cache_dir, dep_name);
                let top = load_prepared(&title_dir, &cache_dir, top_name);
                *bases.lock().unwrap() = (dep.base(), top.base());
                Ok(vec![(dep_name.to_owned(), dep), (top_name.to_owned(), top)])
            },
            |_, dll, resolver| {
                dll.bind_imports(resolver, late.policy)?;
                Ok(())
            },
            |name, dll| {
                // SAFETY: bound above; real `version.dll` attach so rollback detach is valid.
                unsafe { dll.attach() }?;
                if name == top_name {
                    // The loading thread itself must still see both DLLs inside `DllMain`.
                    let (dep_base, top_base) = *bases.lock().unwrap();
                    assert_eq!(image_named(dep_name), Some(dep_base));
                    assert_eq!(image_named(top_name), Some(top_base));
                    let mut buf = [0u16; 512];
                    let len = GetModuleFileNameW(
                        dll.base() as *mut c_void,
                        buf.as_mut_ptr(),
                        buf.len() as u32,
                    ) as usize;
                    let reported = String::from_utf16_lossy(&buf[..len]);
                    assert!(
                        reported.to_ascii_lowercase().ends_with(top_name),
                        "loading thread should see title path during DllMain, got {reported}"
                    );
                    entered.wait();
                    checked.wait();
                    anyhow::bail!("DllMain returned FALSE");
                }
                Ok(())
            },
        );

        let (other_dep, other_top, other_dep_h, other_top_h, other_dep_path, other_top_path) =
            observer.join().unwrap();
        assert!(outcome.is_err(), "failed attach must propagate error");

        assert_eq!(
            other_dep, None,
            "other thread observed dep before attach finished"
        );
        assert_eq!(
            other_top, None,
            "other thread observed top before attach finished"
        );
        assert_eq!(other_dep_h, 0, "GetModuleHandleW exposed unattached dep");
        assert_eq!(other_top_h, 0, "GetModuleHandleW exposed unattached top");
        assert_eq!(
            other_dep_path, None,
            "image_path exposed unattached dep to other thread"
        );
        assert_eq!(
            other_top_path, None,
            "image_path exposed unattached top to other thread"
        );

        let (dep_base, top_base) = *bases.lock().unwrap();
        assert_eq!(image_named(dep_name), None);
        assert_eq!(image_named(top_name), None);
        assert_eq!(image_path(dep_base), None);
        assert_eq!(image_path(top_base), None);
        assert!(late.mapped.lock().unwrap().is_empty());
        assert_eq!(lvinux_loader::disable_thread_calls(dep_base), None);
        assert_eq!(lvinux_loader::disable_thread_calls(top_base), None);
        assert!(
            !is_module_mapped(dep_base),
            "dep must be unmapped after rollback"
        );
        assert!(
            !is_module_mapped(top_base),
            "top must be unmapped after rollback"
        );
    }

    #[test]
    fn late_dll_publishes_to_other_threads_only_after_attach_succeeds() {
        let _serial = MODULE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use lvinux_hle::modules::kernel::GetModuleHandleW;
        use lvinux_hle::runtime::image_named;

        let title = TempDir::new("ok-title");
        let cache = TempDir::new("ok-cache");
        let dll_name = "late_ok_pub.dll";
        write_unique_dll(title.path(), dll_name, b"late-ok-pub-1");
        let late = late_dlls(title.path(), cache.path());

        let entered = Arc::new(Barrier::new(2));
        let checked = Arc::new(Barrier::new(2));
        let published = Arc::new(Barrier::new(2));

        let o_entered = entered.clone();
        let o_checked = checked.clone();
        let o_published = published.clone();
        let o_late = late.clone();
        let observer = std::thread::spawn(move || {
            o_entered.wait();
            let during_named = image_named(dll_name);
            let during_handle = GetModuleHandleW(wide_nul(dll_name).as_ptr()) as usize;
            o_checked.wait();
            o_published.wait();
            let after_named = image_named(dll_name);
            let after_handle = GetModuleHandleW(wide_nul(dll_name).as_ptr()) as usize;
            let after_load = o_late.load(dll_name, |_, _| {}).unwrap();
            (
                during_named,
                during_handle,
                after_named,
                after_handle,
                after_load,
            )
        });

        let title_dir = title.path().to_owned();
        let cache_dir = cache.path().to_owned();
        let loaded_base = late
            .load_with(
                dll_name,
                |wanted| lvinux_loader::load_title_dll(dll_name, &title_dir, &cache_dir, wanted),
                |_, dll, resolver| {
                    dll.bind_imports(resolver, late.policy)?;
                    Ok(())
                },
                |_, dll| {
                    // SAFETY: bound above.
                    unsafe { dll.attach() }?;
                    entered.wait();
                    checked.wait();
                    Ok(())
                },
            )
            .unwrap()
            .expect("title DLL loaded");
        published.wait();

        let (during_named, during_handle, after_named, after_handle, after_load) =
            observer.join().unwrap();
        let mapped_count = late.mapped.lock().unwrap().len();
        cleanup_loaded(&late, &[loaded_base]);

        assert_eq!(
            during_named, None,
            "other thread saw DLL before attach finished"
        );
        assert_eq!(
            during_handle, 0,
            "GetModuleHandleW saw DLL before attach finished"
        );
        assert_eq!(after_named, Some(loaded_base));
        assert_eq!(after_handle, loaded_base);
        assert_eq!(after_load, Some(loaded_base));
        assert_eq!(
            mapped_count, 1,
            "re-loading published DLL must not map a duplicate"
        );
        assert!(late.mapped.lock().unwrap().is_empty());
        assert!(!is_module_mapped(loaded_base));
    }

    #[test]
    fn late_dll_bind_failure_unloads_all_mapped_dlls_and_leaves_no_stale_paths() {
        let _serial = MODULE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use lvinux_hle::runtime::{image_named, image_path};

        let title = TempDir::new("bind-title");
        let cache = TempDir::new("bind-cache");
        let dep_name = "late_bind_dep.dll";
        let top_name = "late_bind_top.dll";
        write_unique_dll(title.path(), dep_name, b"late-bind-dep-1");
        write_unique_dll(title.path(), top_name, b"late-bind-top-1");
        let late = late_dlls(title.path(), cache.path());

        let title_dir = title.path().to_owned();
        let cache_dir = cache.path().to_owned();
        let mut bases = (0usize, 0usize);
        let outcome = late.load_with(
            top_name,
            |_| {
                let dep = load_prepared(&title_dir, &cache_dir, dep_name);
                let top = load_prepared(&title_dir, &cache_dir, top_name);
                bases = (dep.base(), top.base());
                Ok(vec![(dep_name.to_owned(), dep), (top_name.to_owned(), top)])
            },
            |name, dll, resolver| {
                if name == top_name {
                    anyhow::bail!("simulated bind failure on {name}");
                }
                dll.bind_imports(resolver, late.policy)?;
                Ok(())
            },
            |_, _| panic!("attach must never run after bind failure"),
        );

        assert!(outcome.is_err(), "bind failure must return Err");
        let (dep_base, top_base) = bases;
        assert_eq!(
            image_named(dep_name),
            None,
            "dep path leaked into IMAGE_PATHS after bind failure"
        );
        assert_eq!(image_named(top_name), None);
        assert_eq!(image_path(dep_base), None);
        assert_eq!(image_path(top_base), None);
        assert!(late.mapped.lock().unwrap().is_empty());
        assert_eq!(
            lvinux_loader::disable_thread_calls(dep_base),
            None,
            "dep stayed in threads::IMAGES"
        );
        assert_eq!(
            lvinux_loader::disable_thread_calls(top_base),
            None,
            "top stayed in threads::IMAGES"
        );
        assert!(
            !is_module_mapped(dep_base),
            "dep remained mapped after bind failure"
        );
        assert!(
            !is_module_mapped(top_base),
            "top remained mapped after bind failure"
        );
    }

    #[test]
    fn late_dll_reentrant_load_keeps_outer_hidden_and_inner_published_independently() {
        let _serial = MODULE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use lvinux_hle::runtime::image_named;

        let title = TempDir::new("reent-title");
        let cache = TempDir::new("reent-cache");
        let outer_name = "late_reent_outer.dll";
        let inner_name = "late_reent_inner.dll";
        write_unique_dll(title.path(), outer_name, b"late-reent-outer-1");
        write_unique_dll(title.path(), inner_name, b"late-reent-inner-1");
        let late = late_dlls(title.path(), cache.path());

        let entered = Arc::new(Barrier::new(2));
        let checked = Arc::new(Barrier::new(2));

        let o_entered = entered.clone();
        let o_checked = checked.clone();
        let observer = std::thread::spawn(move || {
            o_entered.wait();
            let during = (image_named(outer_name), image_named(inner_name));
            o_checked.wait();
            during
        });

        let title_dir = title.path().to_owned();
        let cache_dir = cache.path().to_owned();
        let mut outer_base = 0usize;
        let mut inner_base = 0usize;
        let outcome = late.load_with(
            outer_name,
            |wanted| lvinux_loader::load_title_dll(outer_name, &title_dir, &cache_dir, wanted),
            |_, dll, resolver| {
                dll.bind_imports(resolver, late.policy)?;
                Ok(())
            },
            |_, dll| {
                // SAFETY: bound above.
                unsafe { dll.attach() }?;
                outer_base = dll.base();
                // Re-entrant load of the attaching DLL itself returns the staged base.
                assert_eq!(late.load(outer_name, |_, _| {}).unwrap(), Some(outer_base));
                // Re-entrant load of an independent DLL attaches and publishes it.
                inner_base = late
                    .load(inner_name, |_, _| {})
                    .unwrap()
                    .expect("inner loaded");
                assert_ne!(inner_base, outer_base);
                entered.wait();
                checked.wait();
                anyhow::bail!("outer DllMain returned FALSE");
            },
        );

        let (other_outer, other_inner) = observer.join().unwrap();
        assert!(outcome.is_err());

        let inner_still_visible = image_named(inner_name);
        let outer_after = image_named(outer_name);
        let mapped_bases: Vec<usize> = late
            .mapped
            .lock()
            .unwrap()
            .iter()
            .map(|(_, d)| d.base())
            .collect();
        let outer_still_mapped = is_module_mapped(outer_base);
        let inner_still_mapped = is_module_mapped(inner_base);
        cleanup_loaded(&late, &[inner_base]);

        assert_eq!(
            other_outer, None,
            "other thread saw outer while outer DllMain ran"
        );
        assert_eq!(
            other_inner,
            Some(inner_base),
            "completed inner DLL should be published"
        );
        assert_eq!(outer_after, None, "failed outer DLL must be forgotten");
        assert_eq!(
            inner_still_visible,
            Some(inner_base),
            "inner DLL must stay published after outer rollback"
        );
        assert_eq!(mapped_bases, [inner_base]);
        assert!(
            !outer_still_mapped,
            "outer DLL must be unmapped after rollback"
        );
        assert!(inner_still_mapped, "inner DLL must remain mapped");
    }

    /// An executable the 1440p patch does not know is told what starts without it, the 4K
    /// picture or the Series S profile, and not "DLSS off", which does not help (#1300).
    #[test]
    fn a_changed_executable_is_told_what_starts_without_the_patch() {
        let dir = std::env::temp_dir().join(format!("lvinux-changed-exe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("game_scarlett_master.exe");
        std::fs::write(&exe, b"not the retail build").unwrap();
        let told = super::changed_copy(&exe);
        assert!(told.contains(&exe.display().to_string()) && told.contains("restore it"), "{told}");
        assert!(told.contains("LVINUX_MENU_RES=4k") && told.contains("SERIES S"), "{told}");
        assert!(!told.contains("DLSS off") && !told.contains("1080p class"), "{told}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn loader_lock_is_reentrant_and_exclusive() {
        let lock = Arc::new(super::LoaderLock::default());
        assert_eq!(lock.hold(|| lock.hold(|| 7)), 7);
        let order = Arc::new(Mutex::new(Vec::new()));
        let other = lock.hold(|| {
            let (theirs, their_order) = (lock.clone(), order.clone());
            let other = std::thread::spawn(move || {
                theirs.hold(|| their_order.lock().unwrap().push(2));
            });
            std::thread::sleep(std::time::Duration::from_millis(50));
            order.lock().unwrap().push(1);
            other
        });
        other.join().unwrap();
        assert_eq!(*order.lock().unwrap(), [1, 2]);
    }

    /// A panic while the lock is held (a title DLL's DllMain) must release it:
    /// without the drop guard `owner` stayed set and every other loader waited
    /// in `free` forever.
    #[test]
    fn a_panicking_load_releases_the_loader_lock() {
        let lock = Arc::new(super::LoaderLock::default());
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            lock.hold(|| panic!("a DLL's DllMain failed"));
        }));
        let (said, heard) = std::sync::mpsc::channel();
        let theirs = lock.clone();
        std::thread::spawn(move || {
            theirs.hold(|| ());
            let _ = said.send(());
        });
        assert!(
            heard.recv_timeout(std::time::Duration::from_secs(5)).is_ok(),
            "the loader lock was not released by the panic"
        );
    }

    /// Without DLSS the title's own FidelityFX upscales: never at a Series X
    /// output, and on Series S only from 1280x720 or 1920x1080.
    #[test]
    fn the_titles_own_upscaler_gets_only_sizes_it_takes() {
        use super::upscaler_mode;
        use lvinux_hle::streamline::Mode;
        let all = [Mode::Dlaa, Mode::Quality, Mode::Balanced, Mode::Performance, Mode::UltraPerformance];
        for mode in all {
            // Nothing needs the path: it is not patched in.
            for (dlss, series_s) in [(false, false), (true, false), (false, true), (true, true)] {
                assert_eq!(upscaler_mode(false, dlss, series_s, mode), (None, None));
            }
            // DLSS takes the upscalings: the scale asked, on both consoles.
            assert_eq!(upscaler_mode(true, true, false, mode), (Some(mode), None));
            assert_eq!(upscaler_mode(true, true, true, mode), (Some(mode), None));
            // Series X without DLSS: left out, and said why.
            let (x, why) = upscaler_mode(true, false, false, mode);
            assert_eq!(x, None);
            assert!(why.is_some_and(|w| w.contains("Series X")), "{why:?}");
            // Series S without DLSS: a scene its tables take.
            let (s, why) = upscaler_mode(true, false, true, mode);
            let s = s.expect("patched in on Series S");
            assert!(matches!(s, Mode::Dlaa | Mode::Quality), "{mode:?} -> {s:?}");
            assert!([[1920, 1080], [1280, 720]].contains(&s.render_size([1920, 1080])), "{s:?}");
            assert_eq!(why.is_some(), s != mode, "{mode:?}");
        }
    }

    #[test]
    fn cpu_feature_check_matches_host() {
        let skip = std::env::var(super::SKIP_CPU_CHECK_ENV).ok();
        #[cfg(target_arch = "x86_64")]
        let expected_ok =
            std::arch::is_x86_feature_detected!("avx2") || skip.as_deref() == Some("1");
        #[cfg(not(target_arch = "x86_64"))]
        let expected_ok = true;
        assert_eq!(super::check_cpu_features().is_ok(), expected_ok);
    }
}

#[cfg(all(test, windows))]
mod startup_archive_tests {
    /// Series 1.0.2.1 is known with its startup archive, which is checked before the title
    /// runs: an RPF9 one passes; another file, one too short and none at all are named.
    #[test]
    fn the_startup_archive_is_checked_before_the_title_runs() {
        let build = lvinux_game::identify("B99F876B74D4A77F03AF5F878223B27BD647B5C35A79D5DECD9F716504239E93").unwrap();
        assert_eq!((build.label, build.startup_archive), ("Xbox Series master", "appdata0.rpf"));
        let dir = std::env::temp_dir().join(format!("lvinux-startup-archive-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = |name: &str, bytes: &[u8]| {
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        assert!(super::check_startup_archive(&file("rpf9.rpf", b"9FPR\0\0\0\0")).is_ok());
        let cases = [
            (file("rpf7.rpf", b"RPF7\0\0\0\0"), "is not an RPF9 archive"),
            (file("short.rpf", b"9F"), "cannot read the startup archive"),
            (dir.join("missing.rpf"), "cannot read the startup archive"),
        ];
        for (path, says) in cases {
            let error = format!("{:#}", super::check_startup_archive(&path).unwrap_err());
            assert!(error.contains(says) && error.contains(&path.display().to_string()), "{error}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Every `.rpf` beside the executable and under `pack` must start as RPF9: a zeroed one
    /// (as Marvisak/VIctory#3492's), a short one and a foreign one are named, in order and
    /// relative to the folder; other files and folders are not looked at.
    #[test]
    fn damaged_archives_of_the_package_are_named() {
        let dir = std::env::temp_dir().join(format!("lvinux-archives-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for sub in ["pack/story000_restofworld", "pack/story000/data", "backup"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        let file = |name: &str, bytes: &[u8]| std::fs::write(dir.join(name), bytes).unwrap();
        file("appdata0.rpf", b"9FPR\0\0\0\0");
        file("levels.RPF", b"9FPR\0\0\0\0");
        file("audio.rpf", &[0; 64]);
        file("pack/story000/data/maps.rpf", b"9FPR\0\0\0\0");
        file("pack/story000_restofworld/story000_restofworld.rpf", &[0; 64]);
        file("pack/story000/data/short.rpf", b"9F");
        file("pack/story000/data/maps.ttpf", &[0; 64]);
        file("backup/appdata0.rpf", &[0; 64]);
        file("notes.txt", b"not an archive");
        let damaged: Vec<String> = super::damaged_archives(&dir)
            .iter()
            .map(|p| p.strip_prefix(&dir).unwrap().to_string_lossy().replace('\\', "/"))
            .collect();
        assert_eq!(
            damaged,
            ["audio.rpf", "pack/story000/data/short.rpf", "pack/story000_restofworld/story000_restofworld.rpf"]
        );
        let error = format!("{:#}", super::check_archives(&dir, &[]).unwrap_err());
        assert!(error.starts_with("3 of the game's archives") && error.contains("audio.rpf"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
        // a whole package passes
        let whole = std::env::temp_dir().join(format!("lvinux-archives-whole-{}", std::process::id()));
        std::fs::create_dir_all(whole.join("pack/a")).unwrap();
        std::fs::write(whole.join("common.rpf"), b"9FPR\0\0\0\0").unwrap();
        std::fs::write(whole.join("pack/a/b.rpf"), b"9FPR\0\0\0\0").unwrap();
        assert!(super::check_archives(&whole, &["common.rpf"]).is_ok());
        let _ = std::fs::remove_dir_all(&whole);
    }

    /// An archive of the known build missing beside the executable is named, with a download's
    /// second copy beside it (`appdata0 (1).rpf`, as in #1190) offered as what it may be; the
    /// build's own list names the twelve.
    #[test]
    fn missing_archives_are_named_with_their_look_alikes() {
        let build = lvinux_game::identify("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93").unwrap();
        assert_eq!(build.archives.len(), 12);
        assert!(build.archives.contains(&build.startup_archive));
        let dir = std::env::temp_dir().join(format!("lvinux-archives-missing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for name in build.archives.iter().filter(|n| !["appdata0.rpf", "levels.rpf", "data.rpf"].contains(n)) {
            std::fs::write(dir.join(name), b"9FPR\0\0\0\0").unwrap();
        }
        std::fs::write(dir.join("appdata0 (1).rpf"), b"9FPR\0\0\0\0").unwrap();
        std::fs::write(dir.join("levels(2).rpf"), b"9FPR\0\0\0\0").unwrap();
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        let missing = super::missing_archives(&dir, build.archives);
        assert_eq!(
            missing,
            [
                ("appdata0.rpf".to_owned(), vec!["appdata0 (1).rpf".to_owned()]),
                ("data.rpf".to_owned(), vec![]),
                ("levels.rpf".to_owned(), vec!["levels(2).rpf".to_owned()]),
            ]
        );
        let error = format!("{:#}", super::check_archives(&dir, build.archives).unwrap_err());
        assert!(error.starts_with("3 of the game's archives are not beside"), "{error}");
        assert!(error.contains("appdata0.rpf (there is appdata0 (1).rpf: rename it"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod cpu_check_tests {
    use super::{SKIP_CPU_CHECK_ENV, check_cpu_features_with};

    #[test]
    fn avx2_present_passes() {
        assert!(check_cpu_features_with(true, None).is_ok());
        assert!(check_cpu_features_with(true, Some("0")).is_ok());
        assert!(check_cpu_features_with(true, Some("1")).is_ok());
    }

    #[test]
    fn avx2_missing_fails_with_clear_error() {
        for skip in [None, Some(""), Some("0"), Some("true")] {
            let err = check_cpu_features_with(false, skip).unwrap_err();
            let msg = err.to_string();
            assert!(msg.contains("AVX2"), "unexpected error: {msg}");
            assert!(msg.contains("Xbox Series"), "unexpected error: {msg}");
            assert!(msg.contains(SKIP_CPU_CHECK_ENV), "unexpected error: {msg}");
        }
    }

    #[test]
    fn skip_env_var_bypasses_missing_avx2() {
        assert!(check_cpu_features_with(false, Some("1")).is_ok());
    }
}

#[cfg(not(windows))]
pub fn run(_: &Path, _: Unimplemented, _: bool, _: bool, _: Console) -> Result<()> {
    anyhow::bail!("running titles requires Windows")
}

/// Bytes as lower-case hex.
#[cfg(windows)]
fn hex_str(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The known build's code patches (`LVINUX_TITLE_PATCHES=0`: none; none
/// either unless `own_upscaler`: they make the title keep its own upscaler,
/// and the FidelityFX path of DLSS and frame generation needs the title's
/// choice left alone), then
/// any from `LVINUX_TITLE_PATCH=<rva>:<old hex>:<new hex>,...` and
/// `LVINUX_SKIP_TO_IIS`. The old
/// bytes must be there (another build of the title is refused), and the
/// patched copy has a file name of its own.
#[cfg(windows)]
fn apply_title_patches(
    prepared: &mut lvinux_loader::PreparedImage,
    build: Option<&lvinux_game::KnownBuild>,
    own_upscaler: bool,
) -> Result<()> {
    let mut patches = Vec::new();
    let mut names = Vec::new();
    if !own_upscaler && build.is_some_and(|b| !b.patches.is_empty()) {
        println!("title patch    none: the title's FidelityFX path is asked for, its choice of upscaler is left to it");
    } else if std::env::var("LVINUX_TITLE_PATCHES").as_deref() != Ok("0") {
        for p in build.map_or(&[][..], |b| b.patches) {
            patches.push((p.rva, p.expect.to_vec(), p.write.to_vec()));
            names.push(p.name.to_owned());
        }
    }
    let spec = std::env::var("LVINUX_TITLE_PATCH").unwrap_or_default();
    for one in spec.split(',').filter(|p| !p.trim().is_empty()) {
        let parts: Vec<&str> = one.split(':').collect();
        anyhow::ensure!(
            parts.len() == 3,
            "LVINUX_TITLE_PATCH entry is not <rva>:<old>:<new>: {one}"
        );
        let rva = u32::from_str_radix(parts[0].trim().trim_start_matches("0x"), 16)?;
        patches.push((rva, from_hex(parts[1])?, from_hex(parts[2])?));
        names.push("LVINUX_TITLE_PATCH".to_owned());
    }
    // `LVINUX_SKIP_TO_IIS=1` or `all`: the title's -skipToIIS switch (`lvinux_loader::scenes`).
    let skip = std::env::var("LVINUX_SKIP_TO_IIS").unwrap_or_default();
    for p in lvinux_loader::scenes::patches(skip.trim()) {
        patches.push(p);
        names.push("LVINUX_SKIP_TO_IIS".to_owned());
    }
    if patches.is_empty() {
        return Ok(());
    }
    prepared.patch(&patches)?;
    for ((rva, old, new), name) in patches.iter().zip(names) {
        println!(
            "title patch    +{rva:#x} {name}: {} -> {}",
            hex_str(old),
            hex_str(new)
        );
    }
    Ok(())
}

/// Bytes from hex digits.
#[cfg(windows)]
fn from_hex(s: &str) -> Result<Vec<u8>> {
    let s = s.trim();
    // The length and the slices below count bytes: a multi-byte character of
    // even byte length would split the first slice at a non-boundary and panic.
    anyhow::ensure!(s.is_ascii(), "not hex digits: {s}");
    anyhow::ensure!(s.len().is_multiple_of(2), "odd hex length: {s}");
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(anyhow::Error::from))
        .collect()
}

/// The title's statements that a range of its graphics heap is written,
/// heard for the heap's check (`lvinux_hle::heapfeed`): each hook turns its
/// function's arguments into byte ranges of title memory and tells the
/// check's model. The table for the build is `lvinux_game::hooks::HeapEvents`;
/// the table's semantics, the transient pages' marks and every walk below
/// are ported from larp-amd `52b2746` (`apps/larp/src/heap_events.rs`),
/// adapted from that loader's replacing detours to this one's entry hooks
/// (`lvinux_loader::callhook`): a `Before` runs at the function's entry and
/// the title's own body then runs, so a hook that needs the bytes at the
/// function's return takes the return (an after stub) and stashes its
/// arguments on a per-thread stack.
///
/// Nothing here runs unless `LVINUX_HEAP_CHECK=1` in a diagnostics build:
/// the installer is called only then, and every `Before` returns at once
/// while `heapfeed::on()` is false. With the switch off the title's code is
/// not touched and no hook of ours is reached.
#[cfg(all(windows, feature = "diagnostics"))]
mod heap_events {
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;
    use std::mem::size_of;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering, fence};
    use std::sync::{Condvar, Mutex, OnceLock, PoisonError};

    use lvinux_game::hooks::{Function, HeapEvents};
    use lvinux_hle::heapfeed::{self, Event};
    use lvinux_loader::callhook::{self, Before, Regs};

    /// The build's table and the image's base, set before the first hook is
    /// placed.
    static TABLE: OnceLock<(&'static HeapEvents, usize)> = OnceLock::new();

    /// The hooks that take the return, by the frames their after stubs
    /// dispatch on.
    const KICK: u8 = 4;
    const KICK_ASYNC: u8 = 5;
    const END_PHASE_SUBMIT: u8 = 6;
    const MATERIAL_CREATE: u8 = 7;
    const MATERIAL_SET_PARAM: u8 = 8;
    const MATERIAL_COPY_PARAM: u8 = 9;
    const MATERIAL_SET_TEXTURE: u8 = 10;
    const MATERIAL_REBUILD_TEXTURES: u8 = 11;
    const MATERIAL_BIND: u8 = 12;
    const RECORD_REBUILD: u8 = 13;
    const DRAWPACKET_BUILD: u8 = 14;
    const VIEW_FINISH: u8 = 16;

    /// A field of a title structure.
    ///
    /// # Safety
    /// `address` is readable for a `T`.
    unsafe fn load<T: Copy>(address: usize) -> T {
        // SAFETY: by the contract.
        unsafe { (address as *const T).read_unaligned() }
    }

    /// A title global, which other threads may store meanwhile (a single
    /// aligned load).
    ///
    /// # Safety
    /// `address` is a global of the title's image, aligned for a `T`.
    unsafe fn global<T: Copy>(address: usize) -> T {
        // SAFETY: by the contract.
        unsafe { (address as *const T).read_volatile() }
    }

    /// What the hooks saw that the reading of the title's code says does not
    /// happen, since the start, by the indices below; and how often a
    /// material's bind ended while a setter of material instances ran on
    /// another thread, and of those how often it was of the bound material
    /// ([`setters_done`]).
    static SEEN: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
    const WALK_STOPPED: usize = 0;
    const OUTSIDE: usize = 1;
    const STALE_MARK: usize = 2;
    const KICK_BELOW_TRIM: usize = 3;
    const END_PHASE_BELOW_TRIM: usize = 4;
    const ASYNC_KICK_ALLOCATED: usize = 5;
    const BIND_WHILE_SETTING: usize = 6;
    const BIND_WAITED: usize = 7;

    fn seen(what: usize, n: u64) {
        SEEN[what].fetch_add(n, Ordering::Relaxed);
    }

    /// The flips between two lines of [`SEEN`].
    const FLIPS_PER_LINE: u64 = 300;
    static FLIPS: AtomicU64 = AtomicU64::new(0);

    /// A walk's bound where the title gives none (the entries of a batch, and
    /// the pages before the pool is known): a guard against a wrong offset on
    /// a title thread, far above what a batch holds.
    const WALK_GUARD: usize = 1 << 16;

    /// The transient pool as `transient_pool_init` made it, and per page the
    /// cursor its holder had at its last kick (0: none since its last release).
    struct Pool {
        base: usize,
        page: usize,
        marks: Box<[AtomicUsize]>,
    }

    impl Pool {
        /// The mark of the page at `memory`, if it is a page of the pool.
        fn mark(&self, memory: usize) -> Option<&AtomicUsize> {
            let offset = memory.wrapping_sub(self.base);
            if !offset.is_multiple_of(self.page) {
                return None;
            }
            self.marks.get(offset / self.page)
        }
    }

    /// The hooks' own state: how far each frame heap's write-back job went
    /// (per heap of `FrameHeapGlobals::written_back`, the base it wrote back
    /// from and the end of its range; (0, 0) none since the last flip), and
    /// the transient pages' marks.
    struct Marks {
        heaps: Mutex<[(usize, usize); 3]>,
        pool: OnceLock<Pool>,
    }

    static MARKS: Marks = Marks { heaps: Mutex::new([(0, 0); 3]), pool: OnceLock::new() };

    impl Marks {
        /// The write-back job wrote heap `i` back from its base to `end`.
        fn job_wrote(&self, i: usize, base: usize, end: usize) {
            self.heaps.lock().unwrap_or_else(PoisonError::into_inner)[i] = (base, end);
        }

        /// Where the job's range of heap `i` ended, if it was of the buffer at
        /// `base`; forgotten either way (the flip moves the heap on).
        fn job_end(&self, i: usize, base: usize) -> Option<usize> {
            let (of, end) = std::mem::take(&mut self.heaps.lock().unwrap_or_else(PoisonError::into_inner)[i]);
            (of == base && base != 0).then_some(end)
        }

        /// The transient pool, once the title has made it.
        fn pool(&self, t: &HeapEvents, image: usize) -> Option<&Pool> {
            if let Some(pool) = self.pool.get() {
                return Some(pool);
            }
            let tp = &t.transient;
            // SAFETY: the title's globals, aligned, in its mapped image;
            // written once by `transient_pool_init` before any page is handed
            // out.
            let (base, page, count) = unsafe {
                (
                    global::<usize>(image + tp.pool_base),
                    global::<u32>(image + tp.page_size) as usize,
                    global::<u32>(image + tp.page_count) as usize,
                )
            };
            if base == 0 || page == 0 || count == 0 {
                return None;
            }
            let marks = (0..count).map(|_| AtomicUsize::new(0)).collect();
            let _ = self.pool.set(Pool { base, page, marks });
            self.pool.get()
        }
    }

    /// A hook's arguments and taken return, on the thread that took it.
    #[derive(Clone, Copy)]
    struct Frame {
        site: u8,
        ret: u64,
        a: [u64; 4],
        b: [u64; 4],
    }

    thread_local! {
        /// The returns this thread's hooked functions took, innermost last:
        /// a hooked function may nest in another (a kick in a kick, a setter
        /// in a material call), and each after stub pops its own.
        static PENDING: RefCell<Vec<Frame>> = const { RefCell::new(Vec::new()) };
    }

    /// The after stub every hook shares: [`returned`] dispatches by the
    /// frame's site.
    static STUB: AtomicUsize = AtomicUsize::new(0);

    /// At a hook that needs the function's return: stashes the frame and
    /// points the return at the after stub.
    ///
    /// # Safety
    /// `regs` is the thunk's saved registers at the function's entry.
    unsafe fn take(regs: *mut Regs, site: u8, a: [u64; 4], b: [u64; 4]) {
        let stub = STUB.load(Ordering::Relaxed);
        if stub == 0 {
            return;
        }
        // SAFETY: the thunk's saved registers.
        let ret = unsafe { (*regs).ret };
        PENDING.with(|p| p.borrow_mut().push(Frame { site, ret, a, b }));
        // SAFETY: as above: the return address is writable.
        unsafe { (*regs).ret = stub as u64 };
    }

    /// The after stub's routine: the function returned with `rax`; its frame
    /// says what to announce now, and `slot` takes the real return address.
    unsafe extern "C" fn returned(rax: u64, slot: *mut u64) {
        let Some(frame) = PENDING.with(|p| p.borrow_mut().pop()) else { return };
        // SAFETY: the stub's slot on its own stack.
        unsafe { *slot = frame.ret };
        match frame.site {
            KICK_ASYNC => unsafe { kick_async_done(&frame) },
            MATERIAL_CREATE => material_written(frame.a[0] as usize, true, true),
            MATERIAL_SET_PARAM => unsafe { param_set_done(&frame) },
            MATERIAL_COPY_PARAM => unsafe { param_copied_done(&frame) },
            MATERIAL_SET_TEXTURE => {
                material_written(frame.a[0] as usize, false, true);
                setting_leave(frame.a[0] as usize);
            }
            MATERIAL_REBUILD_TEXTURES => {
                material_written(frame.a[0] as usize, false, true);
                setting_leave(frame.a[0] as usize);
            }
            MATERIAL_BIND => unsafe { bind_done(&frame) },
            KICK | END_PHASE_SUBMIT => keep_done(),
            RECORD_REBUILD => unsafe { record_rebuilt_done(rax, &frame) },
            DRAWPACKET_BUILD => unsafe { drawpacket_built_done(&frame) },
            VIEW_FINISH => unsafe { view_finished_done(frame.a[0] as usize) },
            _ => {}
        }
    }

    /// The stub's routine as a [`Before`] table names it.
    fn after() -> callhook::After {
        returned
    }

    /// The names of the frame heaps' buffers, by heap and buffer slot, for
    /// the check's report.
    const FRAME_HEAP_BUFFERS: [[&str; 3]; 6] = [
        ["frame heap 0, buffer 0", "frame heap 0, buffer 1", "frame heap 0, buffer 2"],
        ["frame heap 1, buffer 0", "frame heap 1, buffer 1", "frame heap 1, buffer 2"],
        ["frame heap 2, buffer 0", "frame heap 2, buffer 1", "frame heap 2, buffer 2"],
        ["frame heap 3, buffer 0", "frame heap 3, buffer 1", "frame heap 3, buffer 2"],
        ["frame heap 4, buffer 0", "frame heap 4, buffer 1", "frame heap 4, buffer 2"],
        ["frame heap 5, buffer 0", "frame heap 5, buffer 1", "frame heap 5, buffer 2"],
    ];

    /// `xmem_cache_writeback_range(address, len)`: the range is final; a
    /// range from the current base of a heap the job writes back is the
    /// job's (no other writer starts there), and its end is that heap's
    /// mark. Then the function.
    unsafe extern "C" fn written_back(regs: *mut Regs) {
        if !heapfeed::on() {
            return;
        }
        let Some(&(t, image)) = TABLE.get() else { return };
        // SAFETY: the thunk's saved registers: the function's two arguments.
        let (address, len) = unsafe { ((*regs).rcx as usize, (*regs).rdx as usize) };
        if len > 0 {
            heapfeed::written(address, len, Event::WriteBack);
        }
        let f = &t.frame_heaps;
        for (i, &heap) in f.written_back.iter().enumerate() {
            // SAFETY: the title's global, eight bytes per heap.
            let base: usize = unsafe { global(image + f.base + size_of::<u64>() * heap) };
            if base != 0 && base == address {
                MARKS.job_wrote(i, base, address + len);
            }
        }
    }

    /// `frameheap_flip()`: before the function, the bottom-up ranges of
    /// heaps 1 to 3 that the job did not write back (from its mark, or from
    /// the base without one, to the bottom cursor), the buffers of heaps 4
    /// and 5 as the card's own, the transient pool, and the check.
    unsafe extern "C" fn flipping(regs: *mut Regs) {
        let _ = regs;
        if !heapfeed::on() {
            return;
        }
        let Some(&(t, image)) = TABLE.get() else { return };
        // SAFETY: the table's globals of this image; the flip runs on the
        // update thread with the render thread idle, so each heap's base and
        // cursors are those of the ending frame.
        unsafe { flip_ranges(t, image) };
        let flips = FLIPS.fetch_add(1, Ordering::Relaxed) + 1;
        if flips.is_multiple_of(FLIPS_PER_LINE) {
            print_seen();
        }
    }

    /// # Safety
    /// `t` is the table of the image at `image`, whose frame heaps and pool
    /// are laid out.
    unsafe fn flip_ranges(t: &HeapEvents, image: usize) {
        let f = &t.frame_heaps;
        for (i, &heap) in f.written_back.iter().enumerate() {
            // SAFETY: by the contract, eight bytes per heap each; the
            // state's low dword is the bottom cursor.
            let (base, state) = unsafe {
                (
                    global::<usize>(image + f.base + size_of::<u64>() * heap),
                    global::<u64>(image + f.state + size_of::<u64>() * heap),
                )
            };
            let start = MARKS.job_end(i, base).unwrap_or(base);
            let end = base + (state as u32) as usize;
            if base != 0 && end > start {
                heapfeed::written(start, end - start, Event::Flip);
            }
        }
        // The heap's parts by name, for the check's report: every buffer of
        // frame heaps 1 to 5 and the gpupool region.
        let mut parts = Vec::with_capacity(FRAME_HEAP_BUFFERS.len() * f.buffer_slots + 1);
        for (heap, names) in FRAME_HEAP_BUFFERS.iter().enumerate().skip(1) {
            // SAFETY: by the contract.
            unsafe {
                let count = (global::<u32>(image + f.counts + size_of::<u32>() * heap) as usize).min(f.buffer_slots);
                let size = global::<u32>(image + f.sizes + size_of::<u32>() * heap) as usize;
                for (slot, &name) in names.iter().enumerate().take(count) {
                    let buffer: usize = global(image + f.buffers + f.buffer_stride * heap + size_of::<u64>() * slot);
                    if buffer != 0 && size != 0 {
                        parts.push(heapfeed::Region { name, from: buffer, to: buffer + size });
                    }
                }
            }
        }
        // SAFETY: by the contract: the gpupool region's address and size.
        let (pool, bytes) = unsafe { (global::<usize>(image + f.gpupool), global::<u64>(image + f.gpupool_size) as usize) };
        if pool != 0 && bytes != 0 {
            parts.push(heapfeed::Region { name: "the gpupool region", from: pool, to: pool + bytes });
        }
        let tp = &t.transient;
        // SAFETY: by the contract.
        let (transient, transient_bytes) =
            unsafe { (global::<usize>(image + tp.pool_base), global::<u64>(image + tp.pool_size) as usize) };
        heapfeed::flip_state(&parts, (transient, transient + transient_bytes));
        heapfeed::flipped();
    }

    /// The line of what the hooks saw ([`SEEN`]).
    fn print_seen() {
        let n = |i: usize| SEEN[i].load(Ordering::Relaxed);
        println!(
            "heap events: since the start: page walks stopped at the pool's length {}, pages or cursors outside the \
             pool {}, marks of a page's earlier lifetime {}; bytes below the trimmed cursor at the nested enqueue: \
             kicks {}, ends of phase {}; transient bytes allocated inside an async kick {}; material binds ended while a \
             material setter ran {}, waiting for a setter of the bound material {}",
            n(WALK_STOPPED),
            n(OUTSIDE),
            n(STALE_MARK),
            n(KICK_BELOW_TRIM),
            n(END_PHASE_BELOW_TRIM),
            n(ASYNC_KICK_ALLOCATED),
            n(BIND_WHILE_SETTING),
            n(BIND_WAITED),
        );
    }

    /// Each page on the freed chains of a batch's entries, the pages the
    /// title releases with the batch: `each(pool, memory, page size)`.
    ///
    /// # Safety
    /// `batch` is a submit batch the title passed to an enqueue or a discard,
    /// alive for the call, laid out as the table says; `t` is the table of
    /// the image at `image`.
    unsafe fn walk_freed(t: &HeapEvents, image: usize, batch: usize, each: impl FnMut(Option<&Pool>, usize, usize)) {
        let tp = &t.transient;
        // SAFETY: by the contract.
        unsafe { walk_pages(t, image, batch, tp.entry_freed_at, tp.page_next_at, each) };
    }

    /// Each page on one chain of a batch's entries: the chain whose head is
    /// at `head_at` of an entry and whose link is at `next_at` of a page
    /// record.
    ///
    /// # Safety
    /// As [`walk_freed`]; the two offsets are those of one of an entry's page
    /// chains.
    unsafe fn walk_pages(
        t: &HeapEvents,
        image: usize,
        batch: usize,
        head_at: usize,
        next_at: usize,
        mut each: impl FnMut(Option<&Pool>, usize, usize),
    ) {
        let tp = &t.transient;
        let pool = MARKS.pool(t, image);
        // SAFETY: by the contract, the title's global.
        let page = pool.map_or_else(|| unsafe { global::<u32>(image + tp.page_size) } as usize, |p| p.page);
        if batch == 0 || page == 0 {
            return;
        }
        // A page is on one chain at a time.
        let most = pool.map_or(WALK_GUARD, |p| p.marks.len());
        let (mut entries, mut pages) = (0, 0);
        // SAFETY: by the contract: the batch's entries and their freed page
        // chains, each ending at 0, every link read only when not 0.
        unsafe {
            let mut entry: usize = load(batch + tp.batch_entries_at);
            while entry != 0 {
                entries += 1;
                if entries > WALK_GUARD {
                    seen(WALK_STOPPED, 1);
                    return;
                }
                let mut record: usize = load(entry + head_at);
                while record != 0 {
                    pages += 1;
                    if pages > most {
                        seen(WALK_STOPPED, 1);
                        return;
                    }
                    each(pool, load(record + tp.page_memory_at), page);
                    record = load(record + next_at);
                }
                entry = load(entry + tp.entry_next_at);
            }
        }
    }

    /// The pages on the freed chains of a batch's entries are final: each
    /// goes up whole, or below its mark if it was kicked (the bytes above
    /// went up at the kicks), and its mark is forgotten.
    ///
    /// # Safety
    /// As [`walk_freed`].
    unsafe fn release_freed(t: &HeapEvents, image: usize, batch: usize) {
        // SAFETY: by the contract.
        unsafe { walk_freed(t, image, batch, release_page) };
    }

    /// What a keep-enqueue's context holds at its nested enqueue: its kept
    /// page's memory (0: none), and the page it kept at its keep-enqueue
    /// before with the cursor it had there, if it has left that page since.
    #[derive(Clone, Copy, Default)]
    struct Held {
        kept: usize,
        left: Option<(usize, usize)>,
    }

    /// Per context (its page state's address): the page it kept at its last
    /// keep-enqueue of the graphics queue and its cursor there, which is that
    /// page's mark until the page is released.
    static LAST_KEPT: Mutex<BTreeMap<usize, (usize, usize)>> = Mutex::new(BTreeMap::new());

    /// The pages a batch of the graphics queue names, at its enqueue. Its
    /// freed pages are final ([`release_freed`]). So are the pages its
    /// context retired and still holds: a context changes page when the
    /// current one is full and drops only its own reference to the old one
    /// (`transient_alloc_new_page`), while every constants block bound from
    /// it keeps one until its slot is bound again or the context closes
    /// (`gctx_release_slot_page_refs`, which no kick calls). Such a page is
    /// on no freed chain and is not the kept page, and the lists a kick
    /// enqueues read it. The title names those pages at the enqueue: every
    /// page first taken since the context's enqueue before is on a chain of
    /// the batch's entries (`transient_page_take`), and the one other page
    /// written since then is the page kept there, which we know by its mark.
    /// Each that is neither freed nor kept goes up, whole, or below its mark.
    ///
    /// # Safety
    /// As [`walk_freed`].
    unsafe fn enqueue_pages(t: &HeapEvents, image: usize, batch: usize, held: Held) {
        let tp = &t.transient;
        let mut freed = Vec::new();
        // SAFETY: by the contract.
        unsafe {
            walk_freed(t, image, batch, |pool, memory, page| {
                freed.push(memory);
                release_page(pool, memory, page);
            });
            walk_pages(t, image, batch, tp.entry_taken_at, tp.page_next_taken_at, |_, memory, page| {
                if memory != 0 && memory != held.kept && !freed.contains(&memory) {
                    heapfeed::written(memory, page, Event::TransientRetired);
                }
            });
        }
        // The page kept at the keep-enqueue before, left since and not
        // released with this batch (its mark is still that cursor).
        if let Some((memory, cursor)) = held.left
            && cursor > memory
            && let Some(mark) = MARKS.pool(t, image).and_then(|p| p.mark(memory))
            && mark.load(Ordering::Acquire) == cursor
        {
            heapfeed::written(memory, cursor - memory, Event::TransientRetired);
        }
    }

    /// One released page at `memory`, `page` bytes.
    fn release_page(pool: Option<&Pool>, memory: usize, page: usize) {
        if memory == 0 {
            seen(OUTSIDE, 1);
            return;
        }
        let end = memory + page;
        let mark = match pool.and_then(|p| p.mark(memory)) {
            Some(mark) => mark.swap(0, Ordering::AcqRel),
            None => {
                seen(OUTSIDE, 1);
                0
            }
        };
        let top = match mark {
            0 => end,
            m if (memory..=end).contains(&m) => m,
            _ => {
                seen(STALE_MARK, 1);
                end
            }
        };
        if top > memory {
            heapfeed::written(memory, top - memory, Event::TransientRelease);
        }
    }

    /// A context's page state as it stands.
    #[derive(Clone, Copy)]
    struct PageState {
        /// The page record (0: no page), the page's memory and the cursor.
        record: usize,
        memory: usize,
        cursor: usize,
        /// The bytes left below the cursor.
        left: usize,
    }

    /// # Safety
    /// `cmdbuf` is a context's page state, laid out as `t` says.
    unsafe fn page_state(t: &HeapEvents, cmdbuf: usize) -> PageState {
        let tp = &t.transient;
        // SAFETY: by the contract; the record's memory read only when there
        // is a record.
        unsafe {
            let record: usize = load(cmdbuf + tp.page_at);
            PageState {
                record,
                memory: if record == 0 { 0 } else { load(record + tp.page_memory_at) },
                cursor: load(cmdbuf + tp.cursor_at),
                left: load::<u32>(cmdbuf + tp.left_at) as usize,
            }
        }
    }

    /// Where a cursor stands after the trim before a keep-enqueue.
    fn trimmed(t: &HeapEvents, state: PageState) -> usize {
        state.cursor - (state.cursor % t.transient.trim).min(state.left)
    }

    /// The kept page of `cmdbuf` as it stands: from its cursor up to its
    /// mark, or to its end without one, is final, and the mark moves to the
    /// cursor. The state read, if the context has a page in the pool.
    ///
    /// # Safety
    /// As [`page_state`]; `t` is the table of the image at `image`.
    unsafe fn kept(t: &HeapEvents, image: usize, cmdbuf: usize) -> Option<PageState> {
        // SAFETY: by the contract.
        let state = unsafe { page_state(t, cmdbuf) };
        if state.record == 0 {
            return None;
        }
        let pool = MARKS.pool(t, image)?;
        let end = state.memory + pool.page;
        if state.memory == 0 || !(state.memory..=end).contains(&state.cursor) {
            seen(OUTSIDE, 1);
            return None;
        }
        // A page outside the pool has no mark: its kicks and its release each
        // tell it whole.
        let previous = match pool.mark(state.memory) {
            Some(mark) => mark.swap(state.cursor, Ordering::AcqRel),
            None => {
                seen(OUTSIDE, 1);
                0
            }
        };
        let top = match previous {
            0 => end,
            m if (state.cursor..=end).contains(&m) => m,
            _ => {
                seen(STALE_MARK, 1);
                end
            }
        };
        if top > state.cursor {
            heapfeed::written(state.cursor, top - state.cursor, Event::TransientKick);
        }
        Some(state)
    }

    /// A keep-enqueue of the graphics queue running on this thread: its
    /// context's page state, that state at the outer function's entry, and
    /// the count of [`SEEN`] for the cursor's fall beyond the trim.
    #[derive(Clone, Copy)]
    struct Keeping {
        cmdbuf: usize,
        entry: PageState,
        below_trim: usize,
    }

    thread_local! {
        /// The keep-enqueue this thread is in, until the nested enqueue takes
        /// it or the outer function returns.
        static KEEPING: Cell<Option<Keeping>> = const { Cell::new(None) };
        /// The notes the outer keep-enqueues held before the innermost one,
        /// put back at their returns (innermost last).
        static KEPT_BEFORE: RefCell<Vec<Option<Keeping>>> = const { RefCell::new(Vec::new()) };
    }

    /// At a keep-enqueue of `cmdbuf`: notes it for the nested enqueue, and
    /// saves what was noted before.
    ///
    /// # Safety
    /// As [`page_state`].
    unsafe fn keep_note(t: &HeapEvents, cmdbuf: usize, below_trim: usize) {
        // SAFETY: by the contract.
        let entry = unsafe { page_state(t, cmdbuf) };
        let before = KEEPING.replace(Some(Keeping { cmdbuf, entry, below_trim }));
        KEPT_BEFORE.with(|b| b.borrow_mut().push(before));
    }

    /// At the return of the outer keep-enqueue: puts back what it found
    /// noted.
    fn keep_done() {
        let before = KEPT_BEFORE.with(|b| b.borrow_mut().pop()).flatten();
        KEEPING.set(before);
    }

    /// At the nested enqueue of a keep-enqueue on this thread (after the list
    /// close and the trim, before anything is posted): the kept page from the
    /// cursor as it stands now, and how far the cursor fell beyond the trim
    /// since the outer entry, on the same page. What the context holds, for
    /// [`enqueue_pages`].
    ///
    /// # Safety
    /// As [`kept`]; the note's page state is the title's, alive while the
    /// outer function runs.
    unsafe fn kept_at_enqueue(t: &HeapEvents, image: usize, keeping: Keeping) -> Held {
        // SAFETY: by the contract.
        let now = unsafe { kept(t, image, keeping.cmdbuf) };
        let mut last = LAST_KEPT.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(now) = now else {
            last.remove(&keeping.cmdbuf);
            return Held::default();
        };
        let before = last.insert(keeping.cmdbuf, (now.memory, now.cursor));
        drop(last);
        if now.record == keeping.entry.record {
            let expected = trimmed(t, keeping.entry);
            if now.cursor < expected {
                seen(keeping.below_trim, (expected - now.cursor) as u64);
            }
        }
        Held { kept: now.memory, left: before.filter(|b| b.0 != now.memory) }
    }

    /// `frame_gpuqueue_enqueue_lists(batch, ...)`: a keep-enqueue this
    /// thread is in reports its context's kept page; the batch's freed pages
    /// are final, and the pages its context retired and still holds; then the
    /// function.
    unsafe extern "C" fn enqueueing_lists(regs: *mut Regs) {
        if !heapfeed::on() {
            return;
        }
        let Some(&(t, image)) = TABLE.get() else { return };
        // SAFETY: the thunk's saved registers: the function's first argument.
        let batch = unsafe { (*regs).rcx as usize };
        // SAFETY: the context of the keep-enqueue this call is nested in, on
        // this thread.
        let held = KEEPING.take().map_or_else(Held::default, |keeping| unsafe { kept_at_enqueue(t, image, keeping) });
        // SAFETY: the batch the title passed, alive for this call.
        unsafe { enqueue_pages(t, image, batch, held) };
    }

    /// `frame_gpuqueue_enqueue_batch(queue, batch, ...)`: the batch's freed
    /// pages are final; then the function.
    unsafe extern "C" fn enqueueing_batch(regs: *mut Regs) {
        if !heapfeed::on() {
            return;
        }
        let Some(&(t, image)) = TABLE.get() else { return };
        // SAFETY: the thunk's saved registers: the function's second argument.
        let batch = unsafe { (*regs).rdx as usize };
        // SAFETY: the batch the title passed, alive for this call.
        unsafe { release_freed(t, image, batch) };
    }

    /// `frame_gpuqueue_discard_batch_items_q(queue, batch)`: the pages on the
    /// batch's freed chains go back to the free list unexecuted; nothing goes
    /// up (no list reads them), and their marks are forgotten so that none
    /// outlives the release. Then the function.
    unsafe extern "C" fn discarding(regs: *mut Regs) {
        if !heapfeed::on() {
            return;
        }
        let Some(&(t, image)) = TABLE.get() else { return };
        // SAFETY: the thunk's saved registers: the function's second argument.
        let batch = unsafe { (*regs).rdx as usize };
        // SAFETY: the batch the title passed, alive for this call.
        unsafe {
            walk_freed(t, image, batch, |pool, memory, _| {
                if let Some(mark) = pool.and_then(|p| p.mark(memory)) {
                    mark.store(0, Ordering::Release);
                }
            })
        };
    }

    /// `gctx_kick_q(cmdbuf, &token, ctx)`: the kick is noted on this thread
    /// for the nested `frame_gpuqueue_enqueue_lists`, which reports the kept
    /// page after the close and the trim; the note is put back at the
    /// function's return. Then the function.
    unsafe extern "C" fn kicking(regs: *mut Regs) {
        if !heapfeed::on() {
            return;
        }
        let Some(&(t, _)) = TABLE.get() else { return };
        // SAFETY: the thunk's saved registers: the function's first argument,
        // the context's page state, alive for this call.
        let cmdbuf = unsafe { (*regs).rcx as usize };
        // SAFETY: as above.
        unsafe {
            keep_note(t, cmdbuf, KICK_BELOW_TRIM);
            take(regs, KICK, [0; 4], [0; 4]);
        }
    }

    /// `gctx_end_phase_submit(ctx)`: when the context's flag says it
    /// enqueues, as [`kicking`] for its page state; then the function.
    unsafe extern "C" fn phase_submitting(regs: *mut Regs) {
        if !heapfeed::on() {
            return;
        }
        let Some(&(t, _)) = TABLE.get() else { return };
        let tp = &t.transient;
        // SAFETY: the thunk's saved registers: the context the title passed,
        // alive for this call; its flag byte and its page state.
        unsafe {
            let ctx = (*regs).rcx as usize;
            if load::<u8>(ctx + tp.submit_flag_at) == tp.submit_flag {
                keep_note(t, ctx + tp.context_cmdbuf_at, END_PHASE_BELOW_TRIM);
                take(regs, END_PHASE_SUBMIT, [ctx as u64, 0, 0, 0], [0; 4]);
            }
        }
    }

    /// `cctx_kick_async_q(cmdbuf, &token, cctx)`: the kept page from its
    /// cursor at entry is final (the batch may be enqueued on another thread
    /// before the function returns); then the function, and if the cursor
    /// fell beyond the trim meanwhile on the same page, those bytes too,
    /// counted, with the mark lowered to the cursor.
    unsafe extern "C" fn kicking_async(regs: *mut Regs) {
        if !heapfeed::on() {
            return;
        }
        let Some(&(t, image)) = TABLE.get() else { return };
        // SAFETY: the thunk's saved registers: the context's page state the
        // title passed, alive for this call and after it (its context's).
        let cmdbuf = unsafe { (*regs).rcx as usize };
        // SAFETY: as above.
        let entry = unsafe { kept(t, image, cmdbuf) };
        let Some(state) = entry else { return };
        // SAFETY: as above; the return is taken for the cursor's fall.
        unsafe {
            take(
                regs,
                KICK_ASYNC,
                [cmdbuf as u64, 0, 0, 0],
                [state.record as u64, state.memory as u64, state.cursor as u64, state.left as u64],
            );
        }
    }

    /// # Safety
    /// The frame's cmdbuf is the context a kick was noted for, alive since.
    unsafe fn kick_async_done(frame: &Frame) {
        let Some(&(t, image)) = TABLE.get() else { return };
        let cmdbuf = frame.a[0] as usize;
        let entry = PageState {
            record: frame.b[0] as usize,
            memory: frame.b[1] as usize,
            cursor: frame.b[2] as usize,
            left: frame.b[3] as usize,
        };
        // SAFETY: as above.
        unsafe {
            let now = page_state(t, cmdbuf);
            let expected = trimmed(t, entry);
            if now.record == entry.record && now.cursor < expected {
                heapfeed::written(now.cursor, entry.cursor - now.cursor, Event::TransientKick);
                if let Some(mark) = MARKS.pool(t, image).and_then(|p| p.mark(entry.memory)) {
                    mark.store(now.cursor, Ordering::Release);
                }
                seen(ASYNC_KICK_ALLOCATED, (expected - now.cursor) as u64);
            }
        }
    }

    /// A material's instances as its structures hold them now.
    struct Instances {
        /// S, the handles H (0: none), the blocks n and the table's slots t.
        shader: usize,
        handles: usize,
        blocks: usize,
        slots: usize,
    }

    /// # Safety
    /// `material` is 0 or a material the title passed, alive for the call,
    /// laid out as `t` says.
    unsafe fn instances(t: &HeapEvents, material: usize) -> Option<Instances> {
        let m = &t.materials;
        if material == 0 {
            return None;
        }
        // SAFETY: by the contract: P at +0, S at P+0, each read only when
        // not 0.
        unsafe {
            let p: usize = load(material);
            if p == 0 {
                return None;
            }
            let shader: usize = load(p);
            if shader == 0 {
                return None;
            }
            Some(Instances {
                shader,
                handles: load(material + m.handles_at),
                blocks: usize::from(load::<u8>(shader + m.block_count_at)),
                slots: usize::from(load::<u8>(p + m.table_slots_at)),
            })
        }
    }

    /// Handle `i` of the instances (its pointer at +0).
    fn handle(t: &HeapEvents, of: &Instances, i: usize) -> usize {
        of.handles + t.materials.handle * i
    }

    /// # Safety
    /// `of` was read by [`instances`] with handles; handle `i` exists.
    unsafe fn stamp(t: &HeapEvents, of: &Instances, i: usize) -> u64 {
        // SAFETY: by the contract.
        unsafe { load(handle(t, of, i) + t.materials.stamp_at) }
    }

    /// Block `k`'s instance is final.
    ///
    /// # Safety
    /// `of` was read by [`instances`] with handles.
    unsafe fn block_written(t: &HeapEvents, of: &Instances, k: usize) {
        if k >= of.blocks {
            return;
        }
        // SAFETY: by the contract: handle k of n, and the shader's sizes (u16
        // each), read only when not 0.
        unsafe {
            let sizes: usize = load(of.shader + t.materials.block_sizes_at);
            if sizes == 0 {
                return;
            }
            let size = usize::from(load::<u16>(sizes + size_of::<u16>() * k));
            let ptr: usize = load(handle(t, of, k));
            if ptr != 0 && size != 0 {
                heapfeed::written(ptr, size, Event::Material);
            }
        }
    }

    /// The texture-index table's instance is final.
    ///
    /// # Safety
    /// `of` was read by [`instances`] with handles.
    unsafe fn table_written(t: &HeapEvents, of: &Instances) {
        if of.slots == 0 {
            return;
        }
        // SAFETY: by the contract: with slots, the handles are n + 1 and the
        // table's is H[n].
        let ptr: usize = unsafe { load(handle(t, of, of.blocks)) };
        if ptr != 0 {
            heapfeed::written(ptr, t.materials.table_slot * of.slots, Event::Material);
        }
    }

    /// The setters of a material's instances in flight, which can be inside
    /// their function while another thread binds that material, by the
    /// material each was passed. A bind that names an instance a setter is
    /// replacing takes bytes of an instance still being written, so the bind's
    /// announcement waits for the setter's ([`setters_done`]).
    struct Setters {
        materials: Mutex<Vec<usize>>,
        done: Condvar,
    }

    static SETTERS: Setters = Setters { materials: Mutex::new(Vec::new()), done: Condvar::new() };

    /// How many entries [`SETTERS`] holds: read by every bind with no lock, so
    /// that binds take the lock only while some setter is in flight.
    static SETTING: AtomicUsize = AtomicUsize::new(0);

    /// A setter of the material's instances in flight on this thread, from
    /// before its function to after its announcement: the count's increment
    /// is a locked instruction, so it is visible before any store or load of
    /// the function (the handle's store, the stamp's test).
    fn setting_enter(material: usize) {
        let mut materials = SETTERS.materials.lock().unwrap_or_else(PoisonError::into_inner);
        materials.push(material);
        SETTING.fetch_add(1, Ordering::SeqCst);
    }

    /// Left after the setter's announcement is queued.
    fn setting_leave(material: usize) {
        let mut materials = SETTERS.materials.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(i) = materials.iter().position(|&m| m == material) {
            materials.swap_remove(i);
        }
        SETTING.fetch_sub(1, Ordering::SeqCst);
        drop(materials);
        SETTERS.done.notify_all();
    }

    /// At the end of a bind of `material`, with a setter in flight somewhere:
    /// waits until no setter of `material` is (its announcement is queued).
    fn setters_done(material: usize) {
        seen(BIND_WHILE_SETTING, 1);
        let mut materials = SETTERS.materials.lock().unwrap_or_else(PoisonError::into_inner);
        if !materials.contains(&material) {
            return;
        }
        seen(BIND_WAITED, 1);
        while materials.contains(&material) {
            materials = SETTERS.done.wait(materials).unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// The instances of the material at `material`, as its writer left them.
    fn material_written(material: usize, blocks: bool, table: bool) {
        let Some(&(t, _)) = TABLE.get() else { return };
        // SAFETY: the material the title passed to the writer, alive at its
        // return; the handles read only when not 0.
        unsafe {
            let Some(of) = instances(t, material).filter(|of| of.handles != 0) else { return };
            if blocks {
                for k in 0..of.blocks {
                    block_written(t, &of, k);
                }
            }
            if table {
                table_written(t, &of);
            }
        }
    }

    /// `gbuf_material_cb_instances_create_q(material)`: the function, then
    /// every block and the table.
    unsafe extern "C" fn material_created(regs: *mut Regs) {
        if !heapfeed::on() {
            return;
        }
        if TABLE.get().is_none() {
            return;
        }
        // SAFETY: the thunk's saved registers: the function's argument, and
        // the return, taken for the instances at it.
        let material = unsafe { (*regs).rcx };
        unsafe { take(regs, MATERIAL_CREATE, [material, 0, 0, 0], [0; 4]) };
    }

    /// `gbuf_material_set_cb_param_q(material, param, source, size)`: the
    /// function, then the parameter's block (its handle read after the
    /// function, which may have replaced it); parameter 0 writes nothing. A
    /// setter in flight from before the function to after the block.
    unsafe extern "C" fn material_param_set(regs: *mut Regs) {
        if !heapfeed::on() {
            return;
        }
        let Some(&(_, _)) = TABLE.get() else { return };
        // SAFETY: the thunk's saved registers: the function's four arguments.
        let (material, param, source, size) = unsafe {
            ((*regs).rcx as usize, (*regs).rdx as usize, (*regs).r8 as usize, (*regs).r9 as usize)
        };
        setting_enter(material);
        // SAFETY: as above; the return is taken for the block.
        unsafe {
            take(
                regs,
                MATERIAL_SET_PARAM,
                [material as u64, param as u64, source as u64, size as u64],
                [0; 4],
            )
        };
    }

    /// # Safety
    /// The frame's material is the one the setter was called for, alive since.
    unsafe fn param_set_done(frame: &Frame) {
        let material = frame.a[0] as usize;
        // A byte, in the low byte of its register.
        let param = frame.a[1] as usize & 0xff;
        if param != 0
            && let Some(&(t, _)) = TABLE.get()
        {
            let m = &t.materials;
            // SAFETY: the material the title passed, alive at the return: its
            // shader's parameter table (read only when not 0) and the block it
            // names.
            unsafe {
                if let Some(of) = instances(t, material).filter(|of| of.handles != 0) {
                    let params: usize = load(of.shader + m.params_at);
                    if params != 0 {
                        let k = load::<u16>(params + m.param_stride * (param - 1) + m.param_block_at);
                        block_written(t, &of, usize::from(k));
                    }
                }
            }
        }
        setting_leave(material);
    }

    /// `gbuf_material_copy_param_q(material, param, source, source param)`:
    /// the function, then, for a constant parameter, its block, which the
    /// function wrote whole in place whatever the instance's stamp.
    unsafe extern "C" fn material_param_copied(regs: *mut Regs) {
        if !heapfeed::on() {
            return;
        }
        if TABLE.get().is_none() {
            return;
        }
        // SAFETY: the thunk's saved registers: the function's four arguments.
        let (material, param, source, source_param) =
            unsafe { ((*regs).rcx, (*regs).rdx, (*regs).r8, (*regs).r9) };
        // SAFETY: as above; the return is taken for the block.
        unsafe {
            take(regs, MATERIAL_COPY_PARAM, [material, param, source, source_param], [0; 4]);
        }
    }

    /// # Safety
    /// The frame's material is the one the copy was called for, alive since.
    unsafe fn param_copied_done(frame: &Frame) {
        let material = frame.a[0] as usize;
        // A byte, in the low byte of its register.
        let param = frame.a[1] as usize & 0xff;
        if param != 0
            && let Some(&(t, _)) = TABLE.get()
        {
            let m = &t.materials;
            // SAFETY: the material the title passed, alive at the return: its
            // shader's parameter table (read only when not 0), the parameter's
            // kind and the block it names.
            unsafe {
                if let Some(of) = instances(t, material).filter(|of| of.handles != 0) {
                    let params: usize = load(of.shader + m.params_at);
                    if params != 0 {
                        let record = params + m.param_stride * (param - 1);
                        if load::<u8>(record + m.param_kind_at) == m.param_constant {
                            block_written(t, &of, usize::from(load::<u16>(record + m.param_block_at)));
                        }
                    }
                }
            }
        }
    }

    /// `gbuf_material_set_texture_index_q(material, slot)`: the function,
    /// then the table. A setter in flight from before the function to after
    /// the table.
    unsafe extern "C" fn material_texture_set(regs: *mut Regs) {
        if !heapfeed::on() {
            return;
        }
        if TABLE.get().is_none() {
            return;
        }
        // SAFETY: the thunk's saved registers: the function's argument.
        let material = unsafe { (*regs).rcx as usize };
        setting_enter(material);
        // SAFETY: as above; the return is taken for the table.
        unsafe { take(regs, MATERIAL_SET_TEXTURE, [material as u64, 0, 0, 0], [0; 4]) };
    }

    /// `gbuf_material_rebuild_texture_indices_q(material)`: the function,
    /// then the table. A setter in flight from before the function to after
    /// the table.
    unsafe extern "C" fn material_textures_rebuilt(regs: *mut Regs) {
        if !heapfeed::on() {
            return;
        }
        if TABLE.get().is_none() {
            return;
        }
        // SAFETY: the thunk's saved registers: the function's argument.
        let material = unsafe { (*regs).rcx as usize };
        setting_enter(material);
        // SAFETY: as above; the return is taken for the table.
        unsafe { take(regs, MATERIAL_REBUILD_TEXTURES, [material as u64, 0, 0, 0], [0; 4]) };
    }

    /// `gbuf_material_bind_instances_q(material, ctx, descriptor)`: each
    /// handle the descriptor names whose stamp is 0 (bound for the first time
    /// since it was written) is final; then the function, which reads the
    /// handles again, binds and stamps them all; then, while a setter of the
    /// material is in flight, the wait for its announcement.
    unsafe extern "C" fn material_binding(regs: *mut Regs) {
        if !heapfeed::on() {
            return;
        }
        // SAFETY: the thunk's saved registers: the function's arguments.
        let (material, _ctx, descriptor) = unsafe { ((*regs).rcx as usize, (*regs).rdx as usize, (*regs).r8 as usize) };
        if descriptor == 0 {
            return;
        }
        if let Some(&(t, _)) = TABLE.get() {
            let m = &t.materials;
            // SAFETY: the material and the descriptor the title passed, alive
            // for this call: the descriptor's bytes as the table lays them
            // out, the handles it names (which the function stamps).
            unsafe {
                if let Some(of) = instances(t, material).filter(|of| of.handles != 0) {
                    let root: u8 = load(descriptor + m.bind_root_at);
                    let view: u8 = load(descriptor + m.bind_view_at);
                    if (root != m.no_root_constant || view != 0) && of.slots != 0 && stamp(t, &of, of.blocks) == 0 {
                        table_written(t, &of);
                    }
                    let textures = usize::from(load::<u8>(descriptor + m.bind_textures_at));
                    let blocks_at = descriptor + m.bind_textures_at + 1 + textures;
                    let named = usize::from(load::<u8>(blocks_at));
                    for j in 0..named {
                        let k = usize::from(load::<u8>(blocks_at + 1 + j));
                        if k < of.blocks && stamp(t, &of, k) == 0 {
                            block_written(t, &of, k);
                        }
                    }
                }
            }
        }
        // SAFETY: as above; the return is taken for the stamps' fence and the
        // setter wait.
        unsafe { take(regs, MATERIAL_BIND, [material as u64, descriptor as u64, 0, 0], [0; 4]) };
    }

    /// # Safety
    /// The frame's material is the one the bind was called for, alive since.
    unsafe fn bind_done(frame: &Frame) {
        fence(Ordering::SeqCst);
        if SETTING.load(Ordering::Relaxed) != 0 {
            setters_done(frame.a[0] as usize);
        }
    }

    /// `gpupool_record48_rebuild_q(set)`: whether it writes a record is read
    /// at entry; then the function, and the record it wrote, by the index it
    /// returns.
    unsafe extern "C" fn record_rebuilt(regs: *mut Regs) {
        if !heapfeed::on() {
            return;
        }
        let Some(&(t, _)) = TABLE.get() else { return };
        // SAFETY: the thunk's saved registers: the function's argument, the
        // set whose word says whether a record is written.
        let set = unsafe { (*regs).rcx as usize };
        // SAFETY: the set the title passed, alive for this call.
        let writes = set != 0 && unsafe { load::<i64>(set + t.record_pool.rebuild_at) } < 0;
        if !writes {
            return;
        }
        // SAFETY: as above; the return is taken for the record's index.
        unsafe { take(regs, RECORD_REBUILD, [set as u64, 0, 0, 0], [0; 4]) };
    }

    /// # Safety
    /// The frame's set is the one `gpupool_record48_rebuild_q` was called
    /// with, alive since; `rax` is its return.
    unsafe fn record_rebuilt_done(rax: u64, _frame: &Frame) {
        let Some(&(t, image)) = TABLE.get() else { return };
        let r = &t.record_pool;
        // SAFETY: the title's global, the pool's descriptor (read only when
        // not 0): its records' base and stride.
        unsafe {
            let pool: usize = global(image + r.pool);
            if pool != 0 {
                let records: usize = load(pool + r.records_at);
                let stride = load::<u32>(pool + r.stride_at) as usize;
                let index = (rax & r.index_mask) as usize;
                if records != 0 {
                    heapfeed::written(records + index * stride, r.record, Event::RecordPool);
                }
            }
        }
    }

    /// `drawpacket_build(item, model, ...)`: the function, then the item's
    /// 92-byte draw record, which it writes on every path after its
    /// write-backs.
    unsafe extern "C" fn drawpacket_built(regs: *mut Regs) {
        if !heapfeed::on() {
            return;
        }
        if TABLE.get().is_none() {
            return;
        }
        // SAFETY: the thunk's saved registers: the function's first argument.
        let item = unsafe { (*regs).rcx as usize };
        if item == 0 {
            return;
        }
        // SAFETY: as above; the return is taken for the record.
        unsafe { take(regs, DRAWPACKET_BUILD, [item as u64, 0, 0, 0], [0; 4]) };
    }

    /// # Safety
    /// The frame's item is the one `drawpacket_build` was called with, alive
    /// since.
    unsafe fn drawpacket_built_done(frame: &Frame) {
        let Some(&(t, _)) = TABLE.get() else { return };
        let item = frame.a[0] as usize;
        // SAFETY: the item the title passed; its caller uses it after the
        // call, so it is alive at the return.
        let record: usize = unsafe { load(item + t.draw_record_at) };
        if record != 0 {
            heapfeed::written(record, t.draw_record, Event::WriteBack);
        }
    }

    /// The drawpacket item of `entity` for `view` with sub-item 0, as the
    /// title's `pass_entity_view_item_find(entity, view, 0)` finds it; 0 if
    /// it has none.
    ///
    /// # Safety
    /// `entity` is an entity the title's list for the view names, alive while
    /// the view's finish job runs, laid out as `t` says.
    unsafe fn view_item(t: &HeapEvents, entity: usize, view: u32) -> usize {
        let v = &t.view_items;
        // SAFETY: by the contract: the entity's count of items and their
        // addresses, each item's key read only when the address is not 0.
        unsafe {
            let count = (load::<u32>(entity + v.item_count_at) as usize).min(v.items_most);
            for i in 0..count {
                let item: usize = load(entity + v.items_at + size_of::<u64>() * i);
                if item == 0 {
                    continue;
                }
                let key: u32 = load(item + v.item_key_at);
                if key >> v.view_shift == view && (key >> v.sub_shift) & v.sub_mask == 0 {
                    return item;
                }
            }
        }
        0
    }

    /// `frameheap_view_finish_fill_items(vis)`: the function, then the
    /// per-LOD instance lists of the items it filled, final now: the items of
    /// the view's CPU-path entities, each list whole (as many entries as the
    /// item's draw record says; the function fills a part).
    unsafe extern "C" fn view_finished(regs: *mut Regs) {
        if !heapfeed::on() {
            return;
        }
        if TABLE.get().is_none() {
            return;
        }
        // SAFETY: the thunk's saved registers: the function's argument.
        let vis = unsafe { (*regs).rcx };
        // SAFETY: as above; the return is taken for the lists.
        unsafe { take(regs, VIEW_FINISH, [vis, 0, 0, 0], [0; 4]) };
    }

    /// The view's per-LOD instance lists as the finish job left them.
    ///
    /// # Safety
    /// `vis` is the view the title passed to its finish job, alive at the
    /// job's return.
    unsafe fn view_finished_done(vis: usize) {
        let Some(&(t, image)) = TABLE.get() else { return };
        if vis == 0 {
            return;
        }
        let v = &t.view_items;
        // SAFETY: the view the title passed, alive at the return (its finish
        // job goes on with it); the view's list of CPU-path instances, which
        // the function has just walked and no other thread changes while the
        // view's job runs; each entity and item as the function read them.
        unsafe {
            let view = load::<i32>(vis + v.view_at);
            if view < 0 {
                return;
            }
            let list = image + v.lists + v.list_stride * view as usize;
            let count = global::<u32>(list + v.count_at) as usize;
            let entries: usize = global(list + v.entries_at);
            if entries == 0 {
                return;
            }
            // Consecutive entries of one entity are the rule: its item is
            // told once.
            let (mut last, mut told) = (0, 0);
            for i in 0..count.min(WALK_GUARD) {
                let entity: usize = load(entries + v.entry * i + v.entry_entity_at);
                if entity == 0 || entity == last || load::<u8>(entity + v.skip_at) & v.skip_bit != 0 {
                    continue;
                }
                last = entity;
                let item = view_item(t, entity, view as u32);
                if item == 0 || item == told {
                    continue;
                }
                told = item;
                let record: usize = load(item + t.draw_record_at);
                if record == 0 {
                    continue;
                }
                let bytes = load::<u32>(record + v.record_count_at) as usize * v.list_entry;
                for lod in 0..v.lods {
                    let lod_list: usize = load(item + v.lod_lists_at + size_of::<u64>() * lod);
                    if lod_list != 0 && bytes != 0 {
                        heapfeed::written(lod_list, bytes, Event::InstanceLists);
                    }
                }
            }
            if count > WALK_GUARD {
                seen(WALK_STOPPED, 1);
            }
        }
    }

    /// Places the hooks in the image at `base`, if each function's bytes are
    /// the table's, and tells the check and the feed when all are in
    /// (`heapfeed::hooked`): fewer than all and their announcements are off
    /// (each hook returns at once while `heapfeed::on()` is false). Call
    /// before the title runs.
    pub(super) fn install(events: &'static HeapEvents, base: usize) {
        let stub = match callhook::after_stub(after()) {
            Ok(stub) => stub,
            Err(e) => {
                println!("heap check: the heap events' after stub not made: {e}; off");
                return;
            }
        };
        STUB.store(stub, Ordering::Relaxed);
        let _ = TABLE.set((events, base));
        let e = events;
        let hooks: [(&str, &Function, Before); 17] = [
            ("frame_gpuqueue_enqueue_lists", &e.enqueue_lists, enqueueing_lists),
            ("frame_gpuqueue_enqueue_batch", &e.enqueue_batch, enqueueing_batch),
            ("frame_gpuqueue_discard_batch_items_q", &e.discard_batch, discarding),
            ("gctx_kick_q", &e.kick, kicking),
            ("gctx_end_phase_submit", &e.end_phase_submit, phase_submitting),
            ("cctx_kick_async_q", &e.kick_async, kicking_async),
            ("frameheap_flip", &e.flip, flipping),
            ("xmem_cache_writeback_range", &e.writeback, written_back),
            ("gbuf_material_cb_instances_create_q", &e.material_create, material_created),
            ("gbuf_material_set_cb_param_q", &e.material_set_param, material_param_set),
            ("gbuf_material_copy_param_q", &e.material_copy_param, material_param_copied),
            ("gbuf_material_set_texture_index_q", &e.material_set_texture, material_texture_set),
            ("gbuf_material_rebuild_texture_indices_q", &e.material_rebuild_textures, material_textures_rebuilt),
            ("gbuf_material_bind_instances_q", &e.material_bind, material_binding),
            ("gpupool_record48_rebuild_q", &e.record_rebuild, record_rebuilt),
            ("drawpacket_build", &e.drawpacket_build, drawpacket_built),
            ("frameheap_view_finish_fill_items", &e.view_finish, view_finished),
        ];
        for (name, f, before) in hooks {
            // SAFETY: the table is for this exact image (its hash), mapped at
            // `base`, and no title code runs yet.
            match unsafe { callhook::hook_entry_relocated(base + f.rva, f.entry, f.rip_relative, before) } {
                Ok(()) => {}
                Err(e) => {
                    println!(
                        "heap check: {name} at title+{:#x} not placed: {e}; the hooks after it are not placed and the \
                         heap's announcements are off",
                        f.rva
                    );
                    return;
                }
            }
        }
        heapfeed::hooked();
        println!(
            "heap check: 17 hooks in; the title's statements that a range of the graphics heap is written are heard \
             (LVINUX_HEAP_CHECK=1: the check; LVINUX_HEAP_FEED=1: the feed)"
        );
    }
}

#[cfg(all(test, windows))]
mod from_hex_tests {
    use super::from_hex;

    /// A hex component with a multi-byte character is an error, not a panic:
    /// the length check counts bytes, so the slice would split the character
    /// (e.g. `LVINUX_TITLE_PATCH=1000:aéa:00`).
    #[test]
    fn a_multibyte_hex_component_is_an_error_not_a_panic() {
        assert!(from_hex("aéa").is_err(), "even byte length with a multi-byte character");
        assert!(from_hex("abc").is_err(), "odd length");
        assert!(from_hex("zz").is_err(), "not hex digits");
        assert_eq!(from_hex("00ff").unwrap(), vec![0, 255]);
    }
}
