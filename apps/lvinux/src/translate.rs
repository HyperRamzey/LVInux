//! The offline batch: every shader found goes through the translator, and
//! what it cannot handle yet is tallied (decision 0003).

use std::any::Any;
use std::collections::{BTreeMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, Result};
use lvinux_shader::emit::host::{self, Host};
use lvinux_shader::emit::{self, validator::Validator};
use lvinux_shader::structure::{self, Atom, LaneExit};
use lvinux_shader::{
    Container, FourCC, HwStage, NativeProgram, RootType, ShaderError, ir, native_programs,
};
use lvinux_shader::{io, resource};

use crate::shader::{MAX_FILE, Source, sources};

#[derive(Default)]
struct Tally {
    containers: usize,
    duplicates: usize,
    programs: usize,
    translated: usize,
    instructions: usize,
    structured: usize,
    vector: usize,
    guarded: usize,
    /// Guards that read a mask the pass cannot see into.
    opaque: usize,
    lane_branches: usize,
    uniform_branches: usize,
    tracked: usize,
    loaded: usize,
    built: usize,
    constant: usize,
    /// Descriptors and scalar accesses with a computed address term.
    dynamic: usize,
    scalar: usize,
    used: usize,
    /// Used-resource entries whose root parameter no descriptor traces
    /// to, by resource and root type.
    untraced_used: BTreeMap<String, usize>,
    /// Root parameters descriptors trace to that no used entry names.
    unlisted: usize,
    /// Vertex and pixel programs, and those whose I/O was raised.
    io_programs: usize,
    io_raised: usize,
    interpolated: usize,
    vertex_values: usize,
    /// Exports by target kind.
    exports: BTreeMap<&'static str, usize>,
    /// Exports still packed as f16 pairs after the export patch.
    compressed: usize,
    /// Vertex and pixel programs every earlier stage handled, and how far
    /// emission got with them.
    emit_programs: usize,
    emitted: usize,
    validated: usize,
    pipelines: usize,
    /// The same for compute programs.
    cs_programs: usize,
    cs_emitted: usize,
    cs_validated: usize,
    cs_pipelines: usize,
    /// The same for mesh programs.
    ms_programs: usize,
    ms_emitted: usize,
    ms_validated: usize,
    ms_pipelines: usize,
    /// Reason → programs stopped by it, and the first one.
    failed: BTreeMap<String, (usize, String)>,
    /// With `--list`: one line per program and outcome.
    list: bool,
    lines: Vec<String>,
}

impl Tally {
    fn fail(&mut self, reason: String, example: impl FnOnce() -> String) {
        if self.list {
            let e = example();
            self.lines.push(format!("{e}  {reason}"));
            self.failed.entry(reason).or_insert((0, e)).0 += 1;
            return;
        }
        self.failed
            .entry(reason)
            .or_insert_with(|| (0, example()))
            .0 += 1;
    }

    fn merge(&mut self, other: Tally) {
        self.containers += other.containers;
        self.duplicates += other.duplicates;
        self.programs += other.programs;
        self.translated += other.translated;
        self.instructions += other.instructions;
        self.structured += other.structured;
        self.vector += other.vector;
        self.guarded += other.guarded;
        self.opaque += other.opaque;
        self.lane_branches += other.lane_branches;
        self.uniform_branches += other.uniform_branches;
        self.tracked += other.tracked;
        self.loaded += other.loaded;
        self.built += other.built;
        self.constant += other.constant;
        self.dynamic += other.dynamic;
        self.scalar += other.scalar;
        self.used += other.used;
        for (k, n) in other.untraced_used {
            *self.untraced_used.entry(k).or_default() += n;
        }
        self.unlisted += other.unlisted;
        self.io_programs += other.io_programs;
        self.io_raised += other.io_raised;
        self.interpolated += other.interpolated;
        self.vertex_values += other.vertex_values;
        self.compressed += other.compressed;
        self.emit_programs += other.emit_programs;
        self.emitted += other.emitted;
        self.validated += other.validated;
        self.pipelines += other.pipelines;
        self.cs_programs += other.cs_programs;
        self.cs_emitted += other.cs_emitted;
        self.cs_validated += other.cs_validated;
        self.cs_pipelines += other.cs_pipelines;
        self.ms_programs += other.ms_programs;
        self.ms_emitted += other.ms_emitted;
        self.ms_validated += other.ms_validated;
        self.ms_pipelines += other.ms_pipelines;
        for (k, n) in other.exports {
            *self.exports.entry(k).or_default() += n;
        }
        self.lines.extend(other.lines);
        for (reason, (n, example)) in other.failed {
            self.failed.entry(reason).or_insert((0, example)).0 += n;
        }
    }
}

/// Emitted shaders by label, shared between threads.
type Kept = std::sync::Arc<Mutex<Vec<(String, emit::HostShader, Vec<u8>)>>>;

/// The optional checks after emission, one set per thread.
struct Checks<'a> {
    pairs: &'a [(String, String)],
    /// Shaders named in `LVINUX_PAIRS` (`vs+ps,...`, label substrings),
    /// kept to build those pipelines after the walk.
    keep: Option<Kept>,
    validator: Option<Validator>,
    host: Option<(Host, emit::HostShader)>,
}

/// `translate --warm <file>`: the containers whose hash the file names are
/// translated into the run's shader cache, on `jobs` threads; nothing is
/// made on the GPU. A run of the title then finds them there instead of
/// translating each at its first use.
pub fn warm(paths: Vec<PathBuf>, file: &Path, jobs: Option<usize>) -> Result<()> {
    // `--warm all`: every container found, whatever its hash.
    let all = file.as_os_str() == "all";
    let mut wanted: HashSet<String> = HashSet::new();
    if !all {
        let text = std::fs::read_to_string(file)?;
        for line in text.lines() {
            for word in line.split(|c: char| !c.is_ascii_hexdigit()) {
                if word.len() == 16 {
                    wanted.insert(word.to_ascii_lowercase());
                }
            }
        }
        anyhow::ensure!(!wanted.is_empty(), "no 16-digit shader hash in {}", file.display());
    }
    // `LVINUX_WARM_SECONDS=<n>`: stop taking new shaders after n seconds
    // (what is done stays in the cache; the next warm-up goes on from there).
    let limit = std::env::var("LVINUX_WARM_SECONDS").ok().and_then(|v| v.trim().parse::<u64>().ok());
    let cfg = lvinux_core::Config::load()?;
    lvinux_hle::modules::d3d12x::use_shader_cache(cfg.cache_subdir("shaders")?);
    let paths = crate::default_paths(paths)?;
    let threads = warm_threads(jobs);
    let began = std::time::Instant::now();
    // Resolve and validate the optional dump directory once, through the
    // policy check (the containers are game-derived) and make it, as
    // `shader-info` does. Doing this inside every worker iteration would
    // perform an environment lookup and policy check for every shader.
    let shader_save = save_dir(std::env::var_os("LVINUX_SHADER_SAVE"))?;
    let done = Mutex::new(HashSet::new());
    let counts = [const { AtomicUsize::new(0) }; 5];
    for root in &paths {
        for entry in walkdir::WalkDir::new(root).into_iter().filter_map(Result::ok) {
            // Avoid reading common texture, media, audio, and metadata packs.
            // They cannot contain shader containers and are frequent in title dumps.
            if !entry.file_type().is_file()
                || !may_hold_shaders(entry.path())
                || entry.metadata().map_or(0, |m| m.len()) > MAX_FILE
            {
                continue;
            }
            let Ok(data) = std::fs::read(entry.path()) else {
                continue;
            };
            let jobs = sources(&data);
            let next = AtomicUsize::new(0);
            std::thread::scope(|s| {
                for _ in 0..threads.min(jobs.len()) {
                    s.spawn(|| {
                        while let Some(job) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                            let Some(bytes) = job.bytes() else {
                                continue;
                            };
                            let hash = blake3::hash(&bytes).to_hex()[..16].to_owned();
                            if limit.is_some_and(|n| began.elapsed().as_secs() >= n) {
                                counts[3].fetch_add(1, Ordering::Relaxed);
                                break;
                            }
                            if (!all && !wanted.contains(&hash)) || !lock(&done).insert(hash.clone()) {
                                continue;
                            }
                            // `LVINUX_SHADER_SAVE=<dir>` (outside the repository): each container asked for,
                            // as `<hash>.cdxil`, for `shader-info --disasm` and `translate --list`.
                            if let Some(dir) = shader_save.as_deref() {
                                let _ = std::fs::write(dir.join(format!("{hash}.cdxil")), &bytes);
                            }
                            let n = counts[4].fetch_add(1, Ordering::Relaxed) + 1;
                            if n.is_multiple_of(1000) {
                                println!("warm-up      {n} shaders so far, {:.0} s", began.elapsed().as_secs_f64());
                            }
                            let which = match lvinux_hle::modules::d3d12x::warm_shader(&bytes) {
                                Ok(true) => 0,
                                Ok(false) => 1,
                                Err(_) => 2,
                            };
                            counts[which].fetch_add(1, Ordering::Relaxed);
                        }
                    });
                }
            });
        }
    }
    let [translated, there, failed] = [0, 1, 2].map(|i| counts[i].load(Ordering::Relaxed));
    let asked = if all { "all".to_owned() } else { wanted.len().to_string() };
    let stopped = if counts[3].load(Ordering::Relaxed) > 0 { " (stopped at the time limit)" } else { "" };
    println!(
        "warm-up      {asked} hashes asked, {} found: {translated} translated now, {there} in the cache already, {failed} do not translate; {:.1} s on {threads} threads{stopped}",
        translated + there + failed,
        began.elapsed().as_secs_f64()
    );
    Ok(())
}

/// The threads `--warm` translates on: `--jobs`, else every logical core (as
/// `translate` and the `--jobs` help say), never fewer than one.
fn warm_threads(jobs: Option<usize>) -> usize {
    jobs.unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get())).max(1)
}

/// `LVINUX_SHADER_SAVE`: the folder `warm` dumps the containers it translates
/// into, made when it is named. Refused inside a source tree (rule #1: the
/// containers are game-derived), as `shader-info` refuses it.
fn save_dir(value: Option<std::ffi::OsString>) -> Result<Option<PathBuf>> {
    let Some(dir) = value else { return Ok(None) };
    let path = PathBuf::from(dir);
    lvinux_core::ensure_outside_repo(&path)?;
    std::fs::create_dir_all(&path).with_context(|| format!("creating {}", path.display()))?;
    Ok(Some(path))
}

/// The switches whose values are destinations for game-derived dumps (rule #1).
const DUMP_SWITCHES: [&str; 5] = [
    "LVINUX_EMIT_DUMP",
    "LVINUX_DUMP_MATCH",
    "LVINUX_FAIL_DUMP",
    "LVINUX_EMIT_OUT",
    "LVINUX_SHADER_CENSUS",
];

/// Refuses a dump destination inside a source tree before anything is written
/// to it. `value` is the switch's value as it came: `LVINUX_DUMP_MATCH` is
/// `<dir>;<texts>`, the others name a directory or a file.
fn checked_output(var: &str, value: &std::ffi::OsStr) -> Result<()> {
    let value = value.to_string_lossy();
    let path = if var == "LVINUX_DUMP_MATCH" {
        // `<dir>;<texts>`: the folder before the `;` is what is written, and
        // without a `;` the switch names no folder and writes nothing.
        match value.split_once(';') {
            Some((dir, _)) => Path::new(dir),
            None => return Ok(()),
        }
    } else {
        // The others name a directory or a file as they came, `;` and all.
        Path::new(value.as_ref())
    };
    lvinux_core::ensure_outside_repo(path).with_context(|| format!("{var} ({})", path.display()))
}

/// Checks every dump switch that names a destination, as `run` reads them.
fn check_outputs(get: impl Fn(&str) -> Option<std::ffi::OsString>) -> Result<()> {
    for var in DUMP_SWITCHES {
        if let Some(value) = get(var) {
            checked_output(var, &value)?;
        }
    }
    Ok(())
}

pub fn run(
    paths: Vec<PathBuf>,
    validate: bool,
    pipelines: bool,
    list: bool,
    jobs: Option<usize>,
) -> Result<()> {
    // Dumped shaders and reports are game-derived (rule #1): refuse a
    // source-tree destination before the walk writes anything there.
    check_outputs(|name| std::env::var_os(name))?;
    let paths = crate::default_paths(paths)?;
    let dll = validate.then(Validator::default_path).flatten();
    if validate {
        Validator::load(dll.as_deref()).map_err(anyhow::Error::msg)?;
        println!(
            "validator    {}",
            dll.as_ref()
                .map_or("dxil.dll".into(), |p| p.display().to_string())
        );
    }
    if pipelines {
        Host::new(false).map_err(anyhow::Error::msg)?;
    }
    let pairs: Vec<(String, String)> = std::env::var("LVINUX_PAIRS")
        .unwrap_or_default()
        .split(',')
        .filter_map(|p| p.split_once('+'))
        .map(|(v, p)| (v.trim().to_owned(), p.trim().to_owned()))
        .collect();
    let kept = std::sync::Arc::new(Mutex::new(Vec::new()));
    let threads =
        jobs.unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get()));
    let seen = Mutex::new(HashSet::new());
    let total = Mutex::new(Tally::default());
    for root in &paths {
        for entry in walkdir::WalkDir::new(root)
            .into_iter()
            .filter_map(Result::ok)
        {
            if !entry.file_type().is_file()
                || !may_hold_shaders(entry.path())
                || entry.metadata().map_or(0, |m| m.len()) > MAX_FILE
            {
                continue;
            }
            let Ok(data) = std::fs::read(entry.path()) else {
                continue;
            };
            let jobs = sources(&data);
            let next = AtomicUsize::new(0);
            std::thread::scope(|s| {
                for _ in 0..threads.min(jobs.len()) {
                    s.spawn(|| {
                        let mut t = Tally {
                            list,
                            ..Tally::default()
                        };
                        let mut checks = Checks {
                            pairs: &pairs,
                            keep: (!pairs.is_empty()).then(|| kept.clone()),
                            validator: validate
                                .then(|| Validator::load(dll.as_deref()).ok())
                                .flatten(),
                            host: pipelines
                                .then(|| Host::new(false).ok().map(|h| (h, host::stub_ps())))
                                .flatten(),
                        };
                        while let Some(job) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                            translate(job, entry.path(), &seen, &mut t, &mut checks);
                        }
                        lock(&total).merge(t);
                    });
                }
            });
        }
    }
    let t = total.into_inner().unwrap_or_else(|e| e.into_inner());
    println!(
        "containers   {} ({} duplicates skipped)",
        t.containers, t.duplicates
    );
    println!(
        "programs     {} translated of {} ({} IR instructions)",
        t.translated, t.programs, t.instructions
    );
    println!(
        "structured   {} of {} ({} vector instructions, {} guarded, {} on opaque masks; \
         branches {} per lane, {} uniform)",
        t.structured,
        t.translated,
        t.vector,
        t.guarded,
        t.opaque,
        t.lane_branches,
        t.uniform_branches
    );
    println!(
        "resources    {} of {} tracked (descriptors {} loaded, {} built, {} constant; \
         {} scalar accesses; {} with a computed term)",
        t.tracked, t.translated, t.loaded, t.built, t.constant, t.scalar, t.dynamic
    );
    println!(
        "  used-resource entries {}: {} not traced {:?}; {} traced parameters not listed",
        t.used,
        t.untraced_used.values().sum::<usize>(),
        t.untraced_used,
        t.unlisted
    );
    println!(
        "I/O          {} of {} vertex and pixel programs raised ({} interpolations, \
         {} vertex values; exports {:?}, {} still f16 pairs)",
        t.io_raised, t.io_programs, t.interpolated, t.vertex_values, t.exports, t.compressed
    );
    println!(
        "DXIL         {} emitted of {} vertex and pixel programs; {} validated, {} pipelines",
        t.emitted, t.emit_programs, t.validated, t.pipelines
    );
    println!(
        "             {} emitted of {} compute programs; {} validated, {} pipelines",
        t.cs_emitted, t.cs_programs, t.cs_validated, t.cs_pipelines
    );
    println!(
        "             {} emitted of {} mesh programs; {} validated, {} pipelines",
        t.ms_emitted, t.ms_programs, t.ms_validated, t.ms_pipelines
    );
    if !pairs.is_empty() {
        let host = Host::new(false).map_err(anyhow::Error::msg)?;
        let kept = lock(&kept);
        let find = |name: &str| kept.iter().find(|(l, _, _)| l.contains(name));
        for (v, p) in &pairs {
            let made = match (find(v), find(p)) {
                (Some((_, vs, source)), Some((_, ps, pixel_source))) => if vs.stage == HwStage::Ms
                    && emit::mesh_link_enabled()
                    && emit::mesh_requires_link(&vs.dxil).unwrap_or(false)
                {
                    emit::link_pixel(pixel_source).map_err(|e| e.to_string()).and_then(|mut ps| {
                        let mut ms = emit::link_mesh(source, Some(&ps.dxil)).map_err(|e| e.to_string())?;
                        if validate {
                            let mut validator = Validator::load(dll.as_deref())?;
                            validator.validate(&mut ps.dxil)?;
                            validator.validate(&mut ms.dxil)?;
                        }
                        host.mesh_pipeline(&ms, &ps)
                    })
                } else if vs.stage == HwStage::Ms {
                    host.mesh_pipeline(vs, ps)
                } else {
                    host.pipeline(vs, ps)
                }
                .map(|_| "pipeline created".to_owned())
                .unwrap_or_else(|e| e),
                _ => "not emitted".to_owned(),
            };
            println!("pair {v} + {p}: {made}");
        }
    }
    let mut lines = t.lines;
    lines.sort();
    for l in lines {
        println!("{l}");
    }
    let mut failed: Vec<_> = t.failed.into_iter().collect();
    failed.sort_by_key(|(_, (n, _))| std::cmp::Reverse(*n));
    for (reason, (n, example)) in failed {
        println!("  {n:>7}  {reason}  (e.g. {example})");
    }
    Ok(())
}

/// Skip known texture, media, and metadata packs that cannot contain shader containers.
fn may_hold_shaders(path: &std::path::Path) -> bool {
    match path.extension().and_then(|e| e.to_str()) {
        None => true,
        Some(ext) => !matches!(
            ext.to_ascii_lowercase().as_str(),
            "ttpf"
                | "png"
                | "jpg"
                | "jpeg"
                | "dds"
                | "bik"
                | "bk2"
                | "wem"
                | "bnk"
                | "xml"
                | "pri"
                | "config"
                | "alignmentchunk"
        ),
    }
}

/// Runs one shader's precompile so a panic is recorded as that shader's
/// failure instead of escaping a scoped worker and stopping the whole batch.
fn contain_panic<T>(f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(result) => result,
        Err(payload) => Err(format!("translation panicked: {}", panic_text(payload.as_ref()))),
    }
}

/// What a caught panic said, for the failure summary.
fn panic_text(payload: &(dyn Any + Send)) -> &str {
    if let Some(text) = payload.downcast_ref::<&str>() {
        text
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text
    } else {
        "non-string panic"
    }
}

#[cfg(test)]
mod scan_tests {
    use super::may_hold_shaders;
    use std::path::Path;

    #[test]
    fn skips_known_non_shader_assets_case_insensitively() {
        for extension in [
            "ttpf", "png", "jpg", "jpeg", "dds", "bik", "bk2", "wem", "bnk", "xml", "pri",
            "config", "alignmentchunk",
        ] {
            assert!(!may_hold_shaders(Path::new(&format!("asset.{extension}"))));
            assert!(!may_hold_shaders(Path::new(&format!(
                "asset.{}",
                extension.to_ascii_uppercase()
            ))));
        }
    }

    #[test]
    fn keeps_unknown_and_extensionless_files() {
        for path in [
            "game_scarlett_master.exe",
            "chunk.bin",
            "shader.pack",
            "no-extension",
        ] {
            assert!(may_hold_shaders(Path::new(path)));
        }
    }
}

/// One file at a time. A single worker cannot overlap another file here,
/// so use the caller rather than spawning a thread and immediately joining it.
fn for_sources<T: Sync>(jobs: &[T], threads: usize, work: impl Fn(&T) + Sync) {
    match threads.min(jobs.len()) {
        0 => (),
        1 => jobs.iter().for_each(work),
        n => {
            let next = AtomicUsize::new(0);
            std::thread::scope(|s| {
                for _ in 0..n {
                    s.spawn(|| {
                        while let Some(job) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                            work(job);
                        }
                    });
                }
            });
        }
    }
}

#[test]
fn precompile_visits_each_source_once_and_singletons_stay_on_the_caller() {
    let caller = std::thread::current().id();
    for (n, threads) in [(0, 8), (1, 8), (7, 1), (137, 6)] {
        let jobs: Vec<_> = (0..n).map(|_| AtomicUsize::new(0)).collect();
        for_sources(&jobs, threads, |seen| {
            if n.min(threads) == 1 { assert_eq!(caller, std::thread::current().id()); }
            seen.fetch_add(1, Ordering::Relaxed);
        });
        assert!(jobs.into_iter().all(|s| s.into_inner() == 1));
    }
}

/// `precompile`'s progress: the file being worked on out of all of them, and the bytes of
/// the files before it out of all their bytes.
fn progress_line(shaders: usize, at: (usize, usize, u64, u64), secs: f64) -> String {
    let (file, files, bytes_before, total_bytes) = at;
    format!(
        "{shaders} shaders in the cache, file {file} of {files} ({} %, {} % of bytes), {secs:.0} s",
        file * 100 / files.max(1),
        bytes_before * 100 / total_bytes.max(1),
    )
}

/// Every shader found into the cache runs translate from.
pub fn precompile(paths: Vec<PathBuf>, jobs: Option<usize>) -> Result<()> {
    let cfg = lvinux_core::Config::load()?;
    lvinux_hle::modules::d3d12x::use_shader_cache(cfg.cache_subdir("shaders")?);
    let paths = crate::default_paths(paths)?;
    let threads =
        jobs.unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get()));
    let started = std::time::Instant::now();
    let seen = Mutex::new(HashSet::new());
    let done = AtomicUsize::new(0);
    let failed = Mutex::new(BTreeMap::<String, (usize, String)>::new());
    // Counted first, from metadata alone, so progress has a total to print against.
    let mut files = Vec::new();
    for root in &paths {
        for entry in walkdir::WalkDir::new(root).into_iter().filter_map(Result::ok) {
            if !entry.file_type().is_file() || !may_hold_shaders(entry.path()) {
                continue;
            }
            let len = entry.metadata().map_or(0, |m| m.len());
            if len <= MAX_FILE {
                files.push((entry.into_path(), len));
            }
        }
    }
    let total_bytes: u64 = files.iter().map(|f| f.1).sum();
    let mut bytes_before = 0;
    for (index, (path, len)) in files.iter().enumerate() {
        let at = (index + 1, files.len(), bytes_before, total_bytes);
        bytes_before += len;
        let Ok(data) = std::fs::read(path) else {
            continue;
        };
        let jobs = sources(&data);
        for_sources(&jobs, threads, |job| {
            let Some(bytes) = job.bytes() else { return };
            let hash = blake3::hash(&bytes);
            if !lock(&seen).insert(hash) {
                return;
            }
            match contain_panic(|| lvinux_hle::modules::d3d12x::precompile(&bytes)) {
                Ok(_) => {
                    let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                    if n.is_multiple_of(1000) {
                        println!("{}", progress_line(n, at, started.elapsed().as_secs_f64()));
                    }
                }
                Err(why) => {
                    let mut failed = lock(&failed);
                    failed.entry(why).or_insert_with(|| (0, hash.to_hex()[..16].to_owned())).0 += 1;
                }
            }
        });
    }
    let failed = failed.into_inner().unwrap_or_else(|e| e.into_inner());
    println!(
        "{} shaders in the cache, {} do not translate, {:.0} s",
        done.load(Ordering::Relaxed),
        failed.values().map(|f| f.0).sum::<usize>(),
        started.elapsed().as_secs_f64()
    );
    for (why, (n, hash)) in failed {
        println!("  {n:>5}  {why}  (e.g. {hash})");
    }
    Ok(())
}

/// Translates every shader container the pipeline book recorded under
/// `pipelines` (`known-shaders.bin`: the containers the title created
/// pipelines from in earlier sessions), including ones inside the title's
/// packed archives that [`precompile`]'s folder walk cannot see. `shaders` is
/// the translation cache `precompile` opens. Returns how many distinct
/// containers the record held.
///
/// `lvinux preload --max` (`LVINUX_PRELOAD_MAX=1`) runs this after the folder
/// walk, then warms every known pipeline. The translation key includes
/// `LVINUX_HW_RT`, so a preload for a run with hardware ray tracing must carry
/// that switch too; play's preload inherits it. The title's ray tracing makes
/// no separate state objects: its ray-tracing work is compute and graphics
/// pipelines whose traversal loops the translator lifts to `RayQuery`, and
/// they are recorded and warmed like every other pipeline.
///
/// Returns (distinct containers in the record, translated, do not translate).
#[cfg(windows)]
pub fn precompile_recorded(pipelines: &Path, shaders: &Path, jobs: Option<usize>) -> Result<(usize, usize, usize)> {
    lvinux_hle::modules::d3d12x::use_shader_cache(shaders.to_path_buf());
    let threads = jobs
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get()))
        .max(1);
    let started = std::time::Instant::now();
    let done = AtomicUsize::new(0);
    let failed = Mutex::new(BTreeMap::<String, (usize, String)>::new());
    // Bounded: the record is read one container at a time and handed to the
    // translators, so a record of gigabytes is never held in memory at once.
    let (send, recv) = std::sync::mpsc::sync_channel::<([u8; 32], Vec<u8>)>(threads.saturating_mul(4));
    let recv = std::sync::Arc::new(Mutex::new(recv));
    let total = std::thread::scope(|s| {
        for _ in 0..threads {
            let recv = recv.clone();
            let (done, failed) = (&done, &failed);
            s.spawn(move || {
                loop {
                    // The lock is let go before translating: one worker waits
                    // on the channel, the others translate.
                    let next = recv.lock().unwrap_or_else(|e| e.into_inner()).recv();
                    let Ok((hash, bytes)) = next else { break };
                    match contain_panic(|| lvinux_hle::modules::d3d12x::precompile(&bytes)) {
                        Ok(_) => {
                            done.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(why) => {
                            let example = hash[..8].iter().map(|b| format!("{b:02x}")).collect();
                            let mut failed = lock(failed);
                            failed.entry(why).or_insert_with(|| (0, example)).0 += 1;
                        }
                    }
                }
            });
        }
        let total = lvinux_hle::known_pipelines::each_shader(pipelines, |_, hash, bytes| {
            let _ = send.send((hash, bytes.to_vec()));
        });
        drop(send);
        total
    });
    let failed = failed.into_inner().unwrap_or_else(|e| e.into_inner());
    let translated = done.load(Ordering::Relaxed);
    let refused = failed.values().map(|f| f.0).sum::<usize>();
    if total == 0 {
        println!("No recorded shader containers: a session with LVINUX_PIPELINE_BOOK=1 (play sets it) or LVINUX_RECORD=1 writes them down.");
        return Ok((0, 0, 0));
    }
    println!(
        "{total} shader containers in the record, {translated} translated, {refused} do not translate, {:.0} s",
        started.elapsed().as_secs_f64()
    );
    for (why, (n, hash)) in failed {
        println!("  {n:>5}  {why}  (e.g. {hash})");
    }
    Ok((total, translated, refused))
}

/// The record→precompile round trip: a synthetic `known-shaders.bin` names two
/// distinct containers, one of them twice; each reaches the translator once.
/// The containers are synthetic bytes, not the title's, and neither is DXIL,
/// so both are counted as refused rather than silently skipped.
#[cfg(windows)]
#[test]
fn precompile_recorded_hands_each_recorded_container_to_the_translator() {
    let base = tempfile::tempdir().expect("a temporary folder");
    let pipelines = base.path().join("pipelines");
    std::fs::create_dir_all(&pipelines).expect("the pipelines folder");
    let a = b"synthetic record container a";
    let b = b"synthetic record container b";
    let mut record = Vec::new();
    for (stage, container) in [(5u8, &a[..]), (1u8, &b[..]), (5u8, &a[..])] {
        record.push(stage);
        record.extend(blake3::hash(container).as_bytes());
        record.extend((container.len() as u32).to_le_bytes());
        record.extend(container);
    }
    std::fs::write(pipelines.join("known-shaders.bin"), &record).expect("the record");
    let shaders = base.path().join("shaders");
    let (total, translated, refused) =
        precompile_recorded(&pipelines, &shaders, Some(2)).expect("the record is read");
    assert_eq!(total, 2, "the duplicate is one container");
    assert_eq!(
        (translated, refused),
        (0, 2),
        "neither synthetic container is DXIL: both are attempted and counted"
    );
}

fn translate(
    source: &Source,
    path: &Path,
    seen: &Mutex<HashSet<blake3::Hash>>,
    t: &mut Tally,
    checks: &mut Checks,
) {
    let example = || format!("{}{}", path.display(), source.label());
    let Some(bytes) = source.bytes() else {
        return t.fail("corrupt record".into(), example);
    };
    // The hash a run's log names the shader by (`hash=` in "first bind",
    // "shader does not translate", "host pipeline refused").
    let hash = blake3::hash(&bytes).to_hex()[..16].to_owned();
    // Diagnostics: `LVINUX_TRANSLATE_ONLY=<hash prefix>,...` translates
    // those containers alone.
    static ONLY: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    let only = ONLY.get_or_init(|| {
        std::env::var("LVINUX_TRANSLATE_ONLY")
            .unwrap_or_default()
            .split(',')
            .map(|h| h.trim().to_lowercase())
            .filter(|h| !h.is_empty())
            .collect()
    });
    if !only.is_empty() && !only.iter().any(|o| hash.starts_with(o.as_str())) {
        return;
    }
    let example = || format!("{}{} #{hash}", path.display(), source.label());
    t.containers += 1;
    let Ok(container) = Container::parse(&bytes) else {
        return t.fail("no DXIL part (SM5 or older)".into(), example);
    };
    let Some(dxil) = container.part(FourCC::DXIL).or(container.part(FourCC::ACCC)).map(|p| p.data) else {
        return t.fail("no DXIL part (SM5 or older)".into(), example);
    };
    // `~`: the hash of the code alone; containers that differ only around
    // it are translated once, the others listed as duplicates of it.
    let code = blake3::hash(dxil);
    let code8 = code.to_hex()[..8].to_owned();
    let example = || format!("{} ~{code8}", example());
    // `LVINUX_DUMP_MATCH=<dir>;<text>|<text>...`: the containers whose
    // line holds one of the texts (a name, `#hash`), as the title has them.
    if let Ok(spec) = std::env::var("LVINUX_DUMP_MATCH")
        && let Some((dir, texts)) = spec.split_once(';')
    {
        let line = example();
        if texts.split('|').any(|text| !text.is_empty() && line.contains(text)) {
            let name: String = source
                .label()
                .chars()
                .skip_while(|c| *c != ' ')
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                .take(70)
                .collect();
            let _ = std::fs::create_dir_all(dir);
            let _ = std::fs::write(std::path::Path::new(dir).join(format!("{name}.{hash}.cdxil")), &bytes[..]);
        }
    }
    if !lock(seen).insert(code) {
        t.duplicates += 1;
        if t.list {
            t.lines.push(format!("{}  duplicate", example()));
        }
        return;
    }
    let programs = match native_programs(dxil) {
        Ok(p) => p,
        Err(e) => return t.fail(e.to_string(), example),
    };
    // `LVINUX_FAIL_DUMP=<dir>`: the first 3 containers of each failure reason, as the title
    // has them (`.cdxil`), to work on a translator gap offline
    let dump = std::env::var_os("LVINUX_FAIL_DUMP");
    let before: Option<BTreeMap<String, usize>> = dump.as_ref().map(|_| t.failed.iter().map(|(k, v)| (k.clone(), v.0)).collect());
    translate_programs(&container, &bytes, programs, &example, t, checks);
    if let (Some(dir), Some(before)) = (dump, before) {
        for (reason, (n, _)) in &t.failed {
            let was = before.get(reason).copied().unwrap_or(0);
            if *n > was && was < 3 {
                let stem: String = reason.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).take(60).collect();
                let _ = std::fs::create_dir_all(&dir);
                let _ = std::fs::write(std::path::Path::new(&dir).join(format!("{stem}_{was}.cdxil")), &bytes[..]);
            }
        }
    }
}

fn translate_programs(
    container: &Container,
    bytes: &[u8],
    programs: Vec<NativeProgram>,
    example: &dyn Fn() -> String,
    t: &mut Tally,
    checks: &mut Checks,
) {
    // The hash a run's log names the container by, as the caller has it: the program
    // `LVINUX_PAIRED_FOR` names is translated with it on the thread (`with_program`).
    let hash = blake3::hash(bytes).to_hex()[..16].to_owned();
    for p in programs {
        t.programs += 1;
        match lvinux_shader::spill::build(&p) {
            Ok(program) => {
                // The run-time path's pixel-form stage, applied at the same
                // point: a pixel program without its kills' early-outs
                // (`emit::translate_plain`,
                // crates/lvinux-shader/src/emit/mod.rs:1064:
                // `let p = pixel_form(crate::spill::build(&native)?, native.stage);`).
                // Structure, resources, I/O and emission below see that form, as
                // the run-time path's do, so the census and `LVINUX_EMIT_OUT` are
                // of it, not of the raw kill form. Two run-time steps stay out of
                // scope here: the water-tile rewrite and the FIRST_HALF retry.
                let program = emit::pixel_form(program, p.stage);
                t.translated += 1;
                t.instructions += program.blocks.iter().map(|b| b.insts.len()).sum::<usize>();
                // Per-lane descriptors are traced on the per-lane form; its
                // failure is listed after the resources' and I/O's.
                let structured = structure::structure(&program);
                let lanes = structured.as_ref().ok();
                let res = match resource::track(&program, &p.layout, p.stage, lanes) {
                    Ok(r) => {
                        tally_resources(&p, &r, t);
                        Some(r)
                    }
                    Err(ShaderError::Unsupported { offset, what }) => {
                        t.fail(format!("resources: {what}"), || {
                            format!("{} {:?} at {offset:#x}", example(), p.stage)
                        });
                        None
                    }
                    Err(e) => {
                        t.fail(e.to_string(), || format!("{} {:?}", example(), p.stage));
                        None
                    }
                };
                let graphics = matches!(p.stage, HwStage::Vs | HwStage::Ps);
                let compute = p.stage == HwStage::Cs;
                let mut raised = None;
                if graphics || compute || p.stage == HwStage::Ms {
                    t.io_programs += usize::from(graphics);
                    match io::raise(&program, &p) {
                        Ok(r) => {
                            if graphics {
                                tally_io(&r, t);
                            }
                            raised = Some(r);
                        }
                        Err(ShaderError::Unsupported { offset, what }) => t
                            .fail(format!("I/O: {what}"), || {
                                format!("{} {:?} at {offset:#x}", example(), p.stage)
                            }),
                        Err(e) => t.fail(e.to_string(), || format!("{} {:?}", example(), p.stage)),
                    }
                }
                let structured = match structured {
                    Ok(s) => {
                        tally_structured(&program, &s, t);
                        Some(s)
                    }
                    Err(e) => {
                        let reason = match e {
                            ShaderError::Unsupported { what, .. } => format!("structure: {what}"),
                            ShaderError::Isa { reason, .. } => format!("structure: {reason}"),
                            e => e.to_string(),
                        };
                        t.fail(reason, || format!("{} {:?}", example(), p.stage));
                        None
                    }
                };
                if let (Some(r), Some(i), Some(s)) = (res, raised, structured) {
                    let label = || format!("{} {:?}", example(), p.stage);
                    *counter(t, p.stage, 0) += 1;
                    match emit::with_program(&hash, || emit::emit(container, &p, &program, &s, &i, &r)) {
                        Ok(shader) => {
                            census_line(&label(), &p, &program, &shader);
                            // `LVINUX_EMIT_OUT=<dir>`: each emitted shader's DXIL, to read with `dxc -dumpbin`
                            if let Some(dir) = std::env::var_os("LVINUX_EMIT_OUT") {
                                let name: String = label().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
                                let _ = std::fs::create_dir_all(&dir);
                                let _ = std::fs::write(std::path::Path::new(&dir).join(format!("{name}.dxil")), &shader.dxil);
                            }
                            let line = label();
                            if line.contains("02384a60fda6f2d0") {
                                let (lds_reads, lds_writes) = emit::defrag_lds_sites();
                                eprintln!(
                                    "meet sites={} lds_reads={lds_reads} lds_writes={lds_writes}",
                                    emit::defrag_meet_sites()
                                );
                            }
                            *counter(t, p.stage, 1) += 1;
                            check(shader, bytes, t, checks, label);
                        }
                        Err(ShaderError::Unsupported { offset, what }) => t
                            .fail(format!("emit: {what}"), || {
                                format!("{} at {offset:#x}", label())
                            }),
                        Err(e) => t.fail(format!("emit: {e}"), label),
                    }
                }
            }
            Err(e) => {
                let reason = match e {
                    ShaderError::Unsupported { what, .. } => format!("unsupported: {what}"),
                    e => e.to_string(),
                };
                t.fail(reason, || format!("{} {:?}", example(), p.stage));
            }
        }
    }
}

/// `LVINUX_SHADER_CENSUS=<file>`: one line per emitted program, appended:
/// its label, the console program's instructions by encoding class (a
/// static count of the whole program, not of one thread's path), and the
/// host module's instructions by kind (`emit::census::KINDS`).
fn census_line(label: &str, native: &NativeProgram, p: &ir::Program, shader: &emit::HostShader) {
    use std::io::Write;
    use lvinux_shader::gfx10::Fields;
    static OUT: std::sync::OnceLock<Option<Mutex<std::fs::File>>> = std::sync::OnceLock::new();
    let Some(out) = OUT.get_or_init(|| {
        let path = std::env::var_os("LVINUX_SHADER_CENSUS")?;
        let file = std::fs::OpenOptions::new().create(true).append(true).open(path).ok()?;
        Some(Mutex::new(file))
    }) else {
        return;
    };
    let Some(census) = emit::census::take(&shader.dxil) else {
        return;
    };
    // total, vector, scalar, descriptor loads, buffer and memory, image, LDS, control, other
    let mut console = [0u32; 9];
    for inst in p.blocks.iter().flat_map(|b| &b.insts) {
        console[0] += 1;
        let k = match &inst.fields {
            Fields::Valu(_) => 1,
            Fields::Sop { .. } => 2,
            Fields::Smem { .. } => 3,
            Fields::Buffer { .. } | Fields::Flat { .. } => 4,
            Fields::Image { .. } => 5,
            Fields::Ds { .. } => 6,
            Fields::Sopp { .. } => 7,
            _ => 8,
        };
        console[k] += 1;
    }
    let mut line = format!("{label}\twave64={}", u8::from(native.wave64));
    for (name, n) in ["c_total", "c_valu", "c_sop", "c_smem", "c_buffer", "c_image", "c_ds", "c_sopp", "c_other"].iter().zip(console) {
        line.push_str(&format!("\t{name}={n}"));
    }
    for (name, n) in emit::census::KINDS.iter().zip(census.counts) {
        line.push_str(&format!("\t{name}={n}"));
    }
    line.push('\n');
    let _ = lock(out).write_all(line.as_bytes());
}

/// Validates an emitted shader if asked to.
fn check(
    mut shader: emit::HostShader,
    source: &[u8],
    t: &mut Tally,
    checks: &mut Checks,
    label: impl Fn() -> String,
) {
    let oversized = shader.stage == HwStage::Ms
        && emit::mesh_link_enabled()
        && emit::mesh_requires_link(&shader.dxil).unwrap_or(false);
    if let Some(keep) = &checks.keep {
        let name = label();
        if checks.pairs.iter().any(|(vs, ps)| name.contains(vs) || name.contains(ps)) {
            lock(keep).push((name, shader.clone(), source.to_vec()));
        }
    }
    if oversized && (checks.validator.is_some() || checks.host.is_some()) {
        // The standalone check pairs the mesh with a pixel shader reading no
        // varyings. LVINUX_PAIRS above checks the material-specific link.
        match emit::link_mesh(source, None) {
            Ok(linked) => shader = linked,
            Err(e) => return t.fail(format!("mesh link: {e}"), label),
        }
        if t.list {
            t.lines.push(format!("{}  linked (no pixel inputs)", label()));
        }
    }
    // With `--list`: a hash of the module and of what the host binds for it,
    // to show which shaders a change to the translator touches.
    if t.list {
        let hash = blake3::hash(format!("{shader:?}").as_bytes()).to_hex();
        t.lines.push(format!("{}  emitted {}", label(), &hash[..16]));
    }
    // `LVINUX_EMIT_DUMP` with `--list`: every emitted shader as a file.
    if t.list
        && let Ok(dir) = std::env::var("LVINUX_EMIT_DUMP")
    {
        let name: String = label()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        let _ = std::fs::write(
            format!("{dir}/{}.dxil", &name[name.len().saturating_sub(100)..]),
            &shader.dxil,
        );
    }
    if let Some((h, stub_ps)) = &checks.host {
        let made = match shader.stage {
            HwStage::Vs => h.pipeline(&shader, stub_ps).map(drop),
            HwStage::Cs => h.compute_pipeline(&shader).map(drop),
            HwStage::Ms => h.mesh_pipeline(&shader, stub_ps).map(drop),
            _ => host::stub_vs(&shader).and_then(|vs| h.pipeline(&vs, &shader).map(drop)),
        };
        match made {
            Ok(()) => {
                *counter(t, shader.stage, 3) += 1;
                if t.list {
                    t.lines.push(format!("{}  pipeline created", label()));
                }
            }
            Err(e) => t.fail(format!("pipeline: {e}"), &label),
        }
    }
    let Some(v) = checks.validator.as_mut() else {
        if t.list && checks.host.is_none() {
            t.lines.push(format!("{}  emitted", label()));
        }
        return;
    };
    match v.validate(&mut shader.dxil) {
        Ok(()) => {
            *counter(t, shader.stage, 2) += 1;
            if t.list {
                t.lines.push(format!("{}  validated", label()));
            }
        }
        Err(text) => {
            let first = text
                .lines()
                .find(|l| l.contains("error"))
                .unwrap_or(text.lines().next().unwrap_or(""))
                .to_owned();
            if let Ok(dir) = std::env::var("LVINUX_EMIT_DUMP") {
                let n = t
                    .failed
                    .get(&format!("validator: {first}"))
                    .map_or(0, |f| f.0);
                if n < 3 {
                    let name = format!(
                        "{dir}/{}_{n}",
                        first
                            .chars()
                            .filter(char::is_ascii_alphanumeric)
                            .take(40)
                            .collect::<String>()
                    );
                    let _ = std::fs::write(format!("{name}.dxil"), &shader.dxil);
                    let _ = std::fs::write(format!("{name}.txt"), format!("{}\n{text}", label()));
                }
            }
            t.fail(format!("validator: {first}"), label);
        }
    }
}

/// Emission counts of `stage`'s kind: 0 programs, 1 emitted, 2 validated,
/// 3 pipelines.
fn counter(t: &mut Tally, stage: HwStage, k: usize) -> &mut usize {
    let [a, b, c, d] = match stage {
        HwStage::Cs => [
            &mut t.cs_programs,
            &mut t.cs_emitted,
            &mut t.cs_validated,
            &mut t.cs_pipelines,
        ],
        HwStage::Ms => [
            &mut t.ms_programs,
            &mut t.ms_emitted,
            &mut t.ms_validated,
            &mut t.ms_pipelines,
        ],
        _ => [
            &mut t.emit_programs,
            &mut t.emitted,
            &mut t.validated,
            &mut t.pipelines,
        ],
    };
    [a, b, c, d].into_iter().nth(k).expect("0 to 3")
}

fn tally_io(r: &io::Io, t: &mut Tally) {
    t.io_raised += 1;
    for (_, i) in &r.interps {
        match i {
            io::Interp::Interpolated { .. } => t.interpolated += 1,
            io::Interp::Vertex { .. } => t.vertex_values += 1,
            io::Interp::Weighted { .. } => t.interpolated += 1,
        }
    }
    for e in &r.exports {
        let kind = match e.target {
            io::Target::Color(_) => "color",
            io::Target::Depth => "depth",
            io::Target::Null => "null",
            io::Target::Position(_) => "position",
            io::Target::Param { .. } => "param",
            io::Target::Unread => "unread param",
            io::Target::Primitive => "primitive",
            io::Target::PrimitiveParam { .. } => "primitive param",
        };
        *t.exports.entry(kind).or_default() += 1;
        t.compressed += usize::from(e.compressed);
    }
}

fn tally_resources(p: &NativeProgram, r: &resource::Resources, t: &mut Tally) {
    t.tracked += 1;
    t.scalar += r.scalar.len();
    t.dynamic += r.scalar.iter().filter(|s| s.1.dynamic.is_some()).count();
    let address = |load| r.scalar.iter().find(|s| s.0 == load).map(|s| s.1);
    let mut traced = HashSet::new();
    for leaf in r.descriptors.iter().flat_map(|d| d.source.leaves()) {
        let a = match *leaf {
            resource::Source::Loaded { load, .. } | resource::Source::Fetched { load, .. } => {
                t.loaded += 1;
                address(load)
            }
            resource::Source::Built { address, .. } => {
                t.built += 1;
                t.dynamic += usize::from(address.dynamic.is_some());
                Some(address)
            }
            resource::Source::Constant(_) => {
                t.constant += 1;
                None
            }
            resource::Source::Phi { .. }
            | resource::Source::Select { .. }
            | resource::Source::Lanes { .. }
            | resource::Source::LanePhi { .. } => {
                unreachable!("leaves are no phis, selects or per-lane choices")
            }
        };
        // Heaps have no used entry; code tables and raw memory are not root parameters.
        if let Some(param) = a.and_then(|a| p.layout.get(a.param))
            && !matches!(param.root, RootType::ResourceHeap | RootType::SamplerHeap)
        {
            traced.insert(param.user_data);
        }
    }
    // Root constants are listed as a CBV, read straight from the SGPRs.
    traced.extend(
        r.params
            .iter()
            .map(|&(_, param, _)| &p.layout[param])
            .filter(|l| l.root == RootType::Constants)
            .map(|l| l.user_data),
    );
    let listed: HashSet<u8> = p.used.iter().map(|u| u.user_data).collect();
    t.used += p.used.len();
    // Immediate samplers are literals in the code: the distinct sampler
    // values (decoded) are matched against the listed entries, which do not
    // say which value is whose.
    let mut values: Vec<emit::StaticSampler> = Vec::new();
    for d in r
        .descriptors
        .iter()
        .filter(|d| d.role == resource::Role::Sampler)
    {
        for leaf in d.source.leaves() {
            if let resource::Source::Constant(words) = leaf
                && let Ok(w) = <[u32; 4]>::try_from(&words[..words.len().min(4)])
            {
                let s = emit::StaticSampler::from_words(w);
                if !values.contains(&s) {
                    values.push(s);
                }
            }
        }
    }
    // Engines often declare equal samplers at several registers, so equal
    // values may stand for several entries, but never more values than
    // entries.
    let immediate = p
        .used
        .iter()
        .filter(|u| u.root == RootType::ImmediateSampler)
        .count();
    let samplers_match = !values.is_empty() && values.len() <= immediate;
    let matched = |u: &&lvinux_shader::UsedResource| {
        if u.root == RootType::ImmediateSampler {
            samplers_match
        } else {
            traced.contains(&u.user_data)
        }
    };
    for u in p.used.iter().filter(|u| !matched(u)) {
        *t.untraced_used
            .entry(format!("{:?} via {:?}", u.kind, u.root))
            .or_default() += 1;
    }
    t.unlisted += traced.difference(&listed).count();
}

fn tally_structured(program: &ir::Program, s: &structure::Structured, t: &mut Tally) {
    t.structured += 1;
    for (block, guards) in program.blocks.iter().zip(&s.guards) {
        t.vector += block
            .insts
            .iter()
            .filter(|i| i.read(ir::Reg::S(ir::EXEC)).is_some())
            .count();
        for &g in guards.iter().flatten() {
            t.guarded += 1;
            let support = s.bools.support(g);
            t.opaque += usize::from(support.iter().any(|a| matches!(a, Atom::Opaque(_))));
        }
    }
    for exit in &s.exits {
        if let LaneExit::Branch { when, .. } = *exit {
            if s.bools
                .support(when)
                .iter()
                .all(|a| matches!(a, Atom::Uniform(_)))
            {
                t.uniform_branches += 1;
            } else {
                t.lane_branches += 1;
            }
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    /// One shader's panic is a failed shader; the next job still runs.
    #[test]
    fn a_shader_panic_does_not_escape_the_precompile_job() {
        let failed: Result<(), String> = super::contain_panic(|| panic!("bad shader"));
        assert_eq!(failed, Err("translation panicked: bad shader".to_owned()));
        assert_eq!(super::contain_panic(|| Ok::<_, String>(7)), Ok(7));
        let unknown: Result<(), String> =
            super::contain_panic(|| std::panic::panic_any(17_u32));
        assert_eq!(unknown, Err("translation panicked: non-string panic".to_owned()));
    }

    #[test]
    fn progress_line_prints_against_the_totals() {
        assert_eq!(
            super::progress_line(25000, (812, 2410, 41, 100), 173.2),
            "25000 shaders in the cache, file 812 of 2410 (33 %, 41 % of bytes), 173 s"
        );
        assert_eq!(
            super::progress_line(1000, (1, 1, 0, 0), 0.0),
            "1000 shaders in the cache, file 1 of 1 (100 %, 0 % of bytes), 0 s"
        );
    }

    /// Shader dumps are game-derived, so a dump directory in the repo is refused.
    #[test]
    fn emit_dump_inside_repo_is_refused() {
        // SAFETY: no other test in this binary touches the environment.
        unsafe { std::env::set_var("LVINUX_EMIT_DUMP", env!("CARGO_MANIFEST_DIR")) };
        let missing = std::env::temp_dir().join("lvinux-translate-no-such-dir");
        let err = super::run(vec![missing], false, false, false, Some(1)).unwrap_err();
        // SAFETY: as above; unset so a later test's `run` is not refused.
        unsafe { std::env::remove_var("LVINUX_EMIT_DUMP") };
        assert!(
            matches!(
                err.downcast_ref(),
                Some(lvinux_core::PolicyError::InsideRepo { .. })
            ),
            "{err}"
        );
    }

    /// Every dump switch that names a destination is refused inside the source
    /// tree: what they write is game-derived (rule #1).
    #[test]
    fn game_derived_dump_destinations_are_refused_inside_the_repository() {
        let inside = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("dumps");
        for var in super::DUMP_SWITCHES {
            let get = |key: &str| (key == var).then(|| inside.clone().into_os_string());
            if var == "LVINUX_DUMP_MATCH" {
                // `LVINUX_DUMP_MATCH` writes only with `<dir>;<texts>`: a bare
                // value names no folder (its `;` form is checked below).
                assert!(super::check_outputs(get).is_ok(), "a bare DUMP_MATCH writes nothing");
            } else {
                assert!(
                    super::check_outputs(get).is_err(),
                    "{var} inside the tree was accepted"
                );
            }
        }
        // `LVINUX_DUMP_MATCH` carries the match texts after the folder's `;`.
        let spec = format!("{};*", inside.display());
        let get = |key: &str| (key == "LVINUX_DUMP_MATCH").then(|| spec.clone().into());
        assert!(
            super::check_outputs(get).is_err(),
            "DUMP_MATCH's folder is the part before its `;`"
        );
        let outside = std::env::temp_dir().join("lvinux-translate-dumps");
        let get = |key: &str| (key == "LVINUX_EMIT_DUMP").then(|| outside.clone().into_os_string());
        assert!(super::check_outputs(get).is_ok());
    }

    /// A warm dump folder inside the source tree is an error, not a silent
    /// no-op, and nothing is made for it (`shader-info` is the same).
    #[test]
    fn a_warm_save_folder_inside_the_repository_is_refused() {
        let inside = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("shader-save-not-made");
        let err = super::save_dir(Some(inside.clone().into_os_string())).unwrap_err();
        assert!(
            matches!(
                err.downcast_ref(),
                Some(lvinux_core::PolicyError::InsideRepo { .. })
            ),
            "{err}"
        );
        assert!(!inside.exists(), "a refused folder must not be made");
        assert!(super::save_dir(None).unwrap().is_none());
        let outside = std::env::temp_dir().join(format!("lvinux-warm-save-{}", std::process::id()));
        assert_eq!(
            super::save_dir(Some(outside.clone().into_os_string())).unwrap(),
            Some(outside.clone())
        );
        let _ = std::fs::remove_dir_all(&outside);
    }

    /// The warm-up's default worker count is the one `--jobs` documents
    /// ("every logical core"), not a fixed four.
    #[test]
    fn warm_translates_on_every_logical_core_by_default() {
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        assert_eq!(super::warm_threads(None), cores.max(1));
        assert_eq!(super::warm_threads(Some(3)), 3);
        assert_eq!(super::warm_threads(Some(0)), 1);
    }

    /// The offline walk applies the run-time path's pixel-form stage.
    /// `emit::translate_plain` puts the built program through `emit::pixel_form`
    /// before structuring (crates/lvinux-shader/src/emit/mod.rs:1064), leaving
    /// the console kill's early-out out; the walk has to do the same, so what it
    /// counts and emits is of that form, not of the raw kill form. The run-time
    /// path's water-tile rewrite and FIRST_HALF retry are out of scope here.
    #[test]
    fn the_offline_walk_emits_a_pixel_program_in_the_run_time_form() {
        use lvinux_shader::native::StageIo;
        use lvinux_shader::{
            Container, FourCC, HwStage, NativeProgram, emit, io, ir, resource, structure,
        };

        // The kill shape of `PS_Textured_Eight`, as `emit`'s own
        // `a_pixel_kill_keeps_its_quads` builds it: live, whole-quad mode, the
        // lanes to kill, the `s_andn2` + `s_cbranch_scc0` early-out to the null
        // export, and the exports the shading lanes reach.
        let words = [
            0x7E06_02F2u32, // 0:  v_mov_b32 v3, 1.0
            0x7E10_0280,    // 4:  v_mov_b32 v8, 0
            0xBE86_037E,    // 8:  s_mov_b32 s6, exec_lo            (live)
            0xBEFE_097E,    // 12: s_wqm_b32 exec_lo, exec_lo
            0x7C28_10F2,    // 16: v_cmpx_gt_f32 exec_lo, 1.0, v8   (the lanes to kill)
            0x8A06_7E06,    // 20: s_andn2_b32 s6, s6, exec_lo
            0xBF84_0007,    // 24: s_cbranch_scc0 -> 56             (no lane left)
            0xBE81_0906,    // 28: s_wqm_b32 s1, s6
            0x877E_017E,    // 32: s_and_b32 exec_lo, exec_lo, s1
            0xF800_100F,    // 36: exp mrt0, v3, v3, v3, v3
            0x0303_0303,
            0xF800_181F, // 44: exp mrt1, v3, v3, v3, v3 done vm
            0x0303_0303,
            0xBF81_0000, // 52: s_endpgm
            0xBEFE_0306, // 56: s_mov_b32 exec_lo, s6
            0xF800_1890, // 60: exp null off, off, off, off done vm
            0x0000_0000,
            0xBF81_0000, // 68: s_endpgm
        ];
        let native = NativeProgram {
            stage: HwStage::Ps,
            wave64: false,
            vgprs: 16,
            layout: vec![],
            used: vec![],
            io: StageIo::Ps {
                inputs: vec![],
                input_addr: 0,
                db_shader_control: 0,
                patches: vec![],
            },
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        // The output signature `emit` reads: two `SV_Target` rows, in the bytes
        // `emit`'s own tests write with the crate-private `container::signature`.
        let targets = |rows: u32| -> Vec<u8> {
            let name_at = 8 + 32 * rows;
            let mut out = Vec::new();
            out.extend(rows.to_le_bytes());
            out.extend(8u32.to_le_bytes());
            for row in 0..rows {
                for v in [0, name_at, row, 64, 3, row] {
                    out.extend(v.to_le_bytes());
                }
                out.extend([0x0f, 0x0f, 0, 0]);
                out.extend(0u32.to_le_bytes());
            }
            out.extend(b"SV_Target\0");
            out
        };
        let bytes = lvinux_shader::dxbc::build(&[(FourCC::OSG1, &targets(2))]);
        let container = Container::parse(&bytes).unwrap();

        let raw = lvinux_shader::spill::build(&native).unwrap();
        assert!(
            raw.blocks
                .iter()
                .flat_map(|b| &b.insts)
                .any(|i| i.name() == "s_cbranch_scc0"),
            "the fixture's early-out"
        );
        assert_eq!(native.stage, HwStage::Ps, "the fixture is a pixel program");
        let formed = emit::pixel_form(raw.clone(), native.stage);
        let insts = |p: &ir::Program| p.blocks.iter().map(|b| b.insts.len()).sum::<usize>();
        assert!(insts(&formed) < insts(&raw), "the pixel form drops the early-out");

        // The run-time path's module for the same program: the body of
        // `emit::translate_plain` from the built program on.
        let hash = blake3::hash(&bytes).to_hex()[..16].to_owned();
        let emitted = |p: &ir::Program| -> Option<emit::HostShader> {
            let st = structure::structure(p).ok()?;
            let res = resource::track(p, &native.layout, native.stage, Some(&st)).ok()?;
            let io = io::raise(p, &native).ok()?;
            emit::with_program(&hash, || emit::emit(&container, &native, p, &st, &io, &res)).ok()
        };
        let expected = emitted(&formed).expect("the run-time form translates");

        // The offline walk, keeping the emitted shader as `LVINUX_PAIRS` does.
        let pairs = [("offline-pixel-form".to_owned(), "offline-pixel-form".to_owned())];
        let keep = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut checks = super::Checks {
            pairs: &pairs,
            keep: Some(keep.clone()),
            validator: None,
            host: None,
        };
        let mut t = super::Tally::default();
        super::translate_programs(
            &container,
            &bytes,
            vec![native.clone()],
            &|| "offline-pixel-form".to_owned(),
            &mut t,
            &mut checks,
        );
        let kept = super::lock(&keep);
        let (_, got, _) = kept.first().expect("the walk emitted the fixture");
        assert_eq!(got, &expected, "the walk emitted the run-time form's module");
        assert_eq!(t.instructions, insts(&formed), "the tally counted the pixel form");
        // The pre-fix form is a different module, so the equality above
        // discriminates (the walk without the transform emits that one).
        assert_ne!(
            emitted(&raw).map(|s| s.dxil),
            Some(expected.dxil.clone()),
            "the pre-fix form is a different module"
        );

        // The pixel form is the program's stage, not a constant: the same words
        // in a non-pixel program keep their early-out. A walk that passed
        // `HwStage::Ps` instead of `p.stage` would drop it and tally the shorter
        // form, so this counts the words as they are.
        drop(kept);
        let mut vs = native.clone();
        vs.stage = HwStage::Vs;
        vs.io = StageIo::Vs {
            inputs: vec![],
            outputs: vec![],
        };
        let mut vs_checks = super::Checks {
            pairs: &pairs,
            keep: None,
            validator: None,
            host: None,
        };
        let mut vs_t = super::Tally::default();
        super::translate_programs(
            &container,
            &bytes,
            vec![vs],
            &|| "offline-non-pixel".to_owned(),
            &mut vs_t,
            &mut vs_checks,
        );
        assert_eq!(
            vs_t.instructions,
            insts(&raw),
            "a non-pixel program keeps its early-out"
        );
    }
}
