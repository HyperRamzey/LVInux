//! Pipeline states. Both descriptions start as on PC: the root signature,
//! then the shader stages (five for graphics, one for compute); streams
//! carry the rest of the graphics state as subobjects of the standard
//! types.
//!
//! Host pipelines are made on a pipeline's first draw, not at creation:
//! The title creates some 60,000 pipelines in its first 20
//! seconds and draws with a few dozen (decision 0007, step 3). Shader
//! containers are shared by content hash and translated once, on first
//! use (decision 0003).
//!
//! shortcut: only pipelines created from a stream (vertex plus pixel, or
//! mesh) and compute pipelines get host pipelines; tessellation and geometry
//! stages, and the plain graphics description, keep their containers only. The 32-byte
//! packet after the header stays zero: titles only copy it inline, which
//! our null command-list limits keep from running.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::HashMap;
use std::mem::offset_of;
use std::sync::{Arc, Mutex, OnceLock};

use crate::object::{self, E_INVALIDARG, HRESULT, Iid, Object, PIPELINE, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

const PIPELINE_IIDS: [Iid; 4] = [
    guid(
        0x765a30f3,
        0xf624,
        0x4c6f,
        [0xa8, 0x28, 0xac, 0xe9, 0x48, 0x62, 0x24, 0x45],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
pub(crate) struct Bytecode {
    code: *const u8,
    size: usize,
}

#[repr(C)]
pub(crate) struct GraphicsHead {
    root: This,
    /// Vertex, pixel, domain, hull, geometry.
    stages: [Bytecode; 5],
}

#[repr(C)]
pub(crate) struct ComputeHead {
    root: This,
    stage: Bytecode,
}

/// A shader container a title passed, shared by every pipeline with the
/// same bytes.
pub(crate) struct Shader {
    pub(crate) stage: &'static str,
    /// The first 8 bytes of its BLAKE3, as logged.
    pub(crate) hash: String,
    container: Vec<u8>,
    /// Its part in the stand-in for the indirect light.
    #[cfg(windows)]
    pub(crate) ambient: Option<crate::ambient::Role>,
    /// A pixel program's part in a mirror's view ([`crate::mirror`]).
    #[cfg(windows)]
    pub(crate) mirror: Option<crate::mirror::Part>,
    #[cfg(windows)]
    translated: OnceLock<Option<Translated>>,
    /// A pixel shader translated for draws under the console's sample mask
    /// ([`Shader::masked`]).
    #[cfg(windows)]
    masked: bool,
    #[cfg(windows)]
    masked_twin: OnceLock<Arc<Shader>>,
}

impl std::fmt::Debug for Shader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.stage, self.hash)
    }
}

/// Every container seen, by stage and full content hash: the stage is part
/// of what a [`Shader`] is (its translation depends on it), so the same
/// bytes supplied under two stages are two entries.
static SHADERS: Mutex<Option<HashMap<(&'static str, [u8; 32]), Arc<Shader>>>> = Mutex::new(None);

/// For the memory lines: containers kept and their bytes, translations
/// kept and the bytes of their host code. None of them is ever let go.
static KEPT: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// What the shader table and the pipeline library keep in memory:
/// containers and their bytes, translations and their bytes, the bytes of
/// the library's file (kept whole while the library lives) and what its
/// last save wrote.
#[cfg(windows)]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn kept() -> [u64; 7] {
    use std::sync::atomic::Ordering::Relaxed;
    [
        KEPT[0].load(Relaxed),
        KEPT[1].load(Relaxed),
        KEPT[2].load(Relaxed),
        KEPT[3].load(Relaxed),
        library::BLOB.load(Relaxed),
        library::SAVED.load(Relaxed),
        library::TRIMMED_BYTES.load(Relaxed),
    ]
}

/// The shared container for `bytes`.
fn shader(stage: &'static str, bytes: &[u8]) -> Arc<Shader> {
    let full = blake3::hash(bytes);
    let mut shaders = SHADERS.lock().unwrap_or_else(|e| e.into_inner());
    shaders
        .get_or_insert_with(HashMap::new)
        .entry((stage, *full.as_bytes()))
        .or_insert_with(|| {
            KEPT[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            KEPT[1].fetch_add(bytes.len() as u64, std::sync::atomic::Ordering::Relaxed);
            Arc::new(Shader {
                stage,
                hash: full.to_hex()[..16].to_owned(),
                container: bytes.to_vec(),
                #[cfg(windows)]
                ambient: (stage == "compute").then(|| crate::ambient::role(bytes)).flatten(),
                #[cfg(windows)]
                mirror: (stage == "pixel").then(|| crate::mirror::part(bytes)).flatten(),
                #[cfg(windows)]
                translated: OnceLock::new(),
                #[cfg(windows)]
                masked: false,
                #[cfg(windows)]
                masked_twin: OnceLock::new(),
            })
        })
        .clone()
}

/// A translated shader and the console resources its code reads.
#[cfg(windows)]
pub(crate) struct Translated {
    pub(crate) host: lvinux_shader::emit::HostShader,
    /// Oversized mesh templates are linked to a pixel signature at PSO creation.
    mesh_requires_link: bool,
    /// A compute program's threads in a group.
    pub(crate) threads: Option<[u32; 3]>,
    pub(crate) used: Vec<lvinux_shader::UsedResource>,
    pub(crate) tables: crate::draw::TablePlan,
    /// Whether the shader's code can store to buffer memory ([`stores`]);
    /// true when its code is not known.
    pub(crate) stores: bool,
    /// Whether it can store through raw addresses ([`stores_by_address`]).
    pub(crate) stores_by_address: bool,
    /// Whether it can store anywhere a later command may read, textures
    /// included ([`writes`]).
    pub(crate) writes: bool,
    /// Whether it stores through a view it picks from the heap by an index,
    /// once asked (`crate::picked`).
    pub(crate) picks: std::sync::atomic::AtomicU8,
}

/// `LVINUX_SHADER_SAVE=<dir>`, resolved once through the asset policy: the
/// containers and translations written there are the game's, so they never go
/// into the repository ([`lvinux_core::ensure_outside_repo`], as `lvinux
/// shader` does). A folder the policy refuses is warned about once.
#[cfg(windows)]
fn shader_save_dir() -> Option<&'static std::path::Path> {
    static DIR: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| shader_save_path(std::env::var_os("LVINUX_SHADER_SAVE")))
        .as_deref()
}

/// The folder [`shader_save_dir`] resolves; `None` when unset, inside the
/// source tree, or unresolvable.
#[cfg(windows)]
fn shader_save_path(value: Option<std::ffi::OsString>) -> Option<std::path::PathBuf> {
    let dir = std::path::PathBuf::from(value?);
    match lvinux_core::ensure_outside_repo(&dir) {
        Ok(()) => Some(dir),
        Err(error) => {
            tracing::warn!(%error, dir = %dir.display(), "LVINUX_SHADER_SAVE refused");
            None
        }
    }
}

#[cfg(windows)]
impl Shader {
    /// The translation, made on first use; a shader that does not
    /// translate is logged once.
    pub(crate) fn translated(&self) -> Option<&Translated> {
        self.translated
            .get_or_init(|| {
                // Time spent here is part of a slow pipeline's time
                // (`slow-pipelines.txt`); this tells it from the driver's.
                let began = std::time::Instant::now();
                let done = translate(&self.container, self.masked);
                let ms = began.elapsed().as_millis() as u64;
                // `LVINUX_SHADER_SAVE=<dir>`: each shader as the title gave it (`.cdxil`) and as
                // translated (`.dxil`), by the hash crash reports name it with. The folder is
                // resolved once, outside the source tree only.
                if let Some(dir) = shader_save_dir() {
                    let _ = std::fs::create_dir_all(dir);
                    let stem = format!("{}.{}", self.hash, self.stage);
                    let _ = std::fs::write(dir.join(format!("{stem}.cdxil")), &self.container);
                    if let Ok(t) = &done {
                        let _ = std::fs::write(dir.join(format!("{stem}.dxil")), &t.host.dxil);
                    }
                }
                if let Ok(t) = &done {
                    KEPT[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    KEPT[3].fetch_add(t.host.dxil.len() as u64, std::sync::atomic::Ordering::Relaxed);
                }
                if let Ok(t) = &done
                    && t.host.root_uavs.contains(&lvinux_shader::emit::SLOT_PAIR_MISSES)
                {
                    crate::pairmiss::name(&self.container, &self.hash);
                }
                match &done {
                    Ok(t) => tracing::info!(
                        stage = self.stage,
                        hash = %self.hash,
                        user_data = t.host.user_data.len(),
                        samplers = t.host.samplers.len(),
                        ms,
                        "shader translated"
                    ),
                    Err(e) => {
                        refused::untranslated(&self.hash);
                        tracing::warn!(
                            stage = self.stage,
                            hash = %self.hash,
                            error = %e,
                            ms,
                            "shader does not translate; its pipelines' draws are dropped"
                        )
                    }
                }
                done.ok()
            })
            .as_ref()
    }
}

#[cfg(windows)]
impl Shader {
    /// This pixel shader as translated for draws under the console's sample
    /// mask (`lvinux_shader::emit::with_pixel_mask`): another shader to
    /// pipelines and the pipeline library (its hash ends in "-mask").
    pub(crate) fn masked(&self) -> Arc<Shader> {
        self.masked_twin
            .get_or_init(|| {
                Arc::new(Shader {
                    stage: self.stage,
                    hash: format!("{}-mask", self.hash),
                    container: self.container.clone(),
                    ambient: None,
                    mirror: self.mirror,
                    translated: OnceLock::new(),
                    masked: true,
                    masked_twin: OnceLock::new(),
                })
            })
            .clone()
    }

    /// The console programs of the container; `None` if they are not known.
    pub(crate) fn programs(&self) -> Option<Vec<lvinux_shader::NativeProgram>> {
        use lvinux_shader::{Container, FourCC};
        let c = Container::parse(&self.container).ok()?;
        let part = c.part(FourCC::DXIL).or(c.part(FourCC::ACCC))?;
        lvinux_shader::native_programs(part.data).ok()
    }
}

#[cfg(windows)]
fn translate(container: &[u8], masked: bool) -> Result<Translated, String> {
    use lvinux_shader::{Container, FourCC, HwStage};
    // The translation depends on it (a view index past a capped heap).
    crate::descriptor::host::probe_view_limit();
    let c = Container::parse(container).map_err(|e| e.to_string())?;
    let programs = match c.part(FourCC::DXIL).or(c.part(FourCC::ACCC)) {
        Some(part) => lvinux_shader::native_programs(part.data).map_err(|e| e.to_string())?,
        None => Vec::new(),
    };
    let host = if masked {
        crate::shader_cache::host_shader_masked(container)?
    } else {
        crate::shader_cache::host_shader(container)?
    };
    let (stores, stores_by_address) = store_kinds(&programs);
    let threads = programs.iter().find_map(|p| match &p.io {
        lvinux_shader::native::StageIo::Cs(cs) if cs.threads.iter().all(|&n| n > 0) => Some(cs.threads),
        _ => None,
    });
    let writes = stores || programs.iter().any(writes);
    let used = programs
        .into_iter()
        .find(|p| {
            matches!(
                p.stage,
                HwStage::Vs | HwStage::Ps | HwStage::Ms | HwStage::Cs
            )
        })
        .map(|p| p.used)
        .unwrap_or_default();
    let tables = crate::draw::TablePlan::new(&used, &host.root_indexed_views);
    crate::hwrt::note_program(container, &host.ray_queries);
    let mesh_requires_link = host.stage == HwStage::Ms
        && lvinux_shader::emit::mesh_link_enabled()
        && lvinux_shader::emit::mesh_requires_link(&host.dxil).map_err(|e| e.to_string())?;
    Ok(Translated {
        mesh_requires_link,
        host,
        threads,
        used,
        tables,
        stores,
        stores_by_address,
        writes,
        picks: Default::default(),
    })
}

/// The compute pipelines of the console's ray-tracing structure builder
/// (`XboxBvhBuilder.dll`; its programs are the ones with a spilled
/// user-data table) run **all or none**. Its stages feed each other
/// through memory: a stage that runs on what a dropped stage never wrote
/// computes its store offsets from garbage. The structures lie in plain
/// title memory, between the title's own objects, and a root view has no
/// size, so those stores land on the neighbours (run 98, with 14 of 35
/// stages translated: the title died within a second of the first builder
/// submission, on pointers that had become bounding-box bit patterns).
///
/// So a builder dispatch runs only while every builder pipeline the title
/// has created has a host pipeline; the first builder dispatch makes them
/// all on the spot instead of over the next frames (a stage "still being
/// made" would be a dropped stage). While one cannot be made the builder
/// is off; it is looked at again when the title creates another. A stage
/// that could not be bound stops the stages after it for the rest of that
/// frame and the next ([`builder_rests`]); it turned the builder off for the
/// rest of the run at first.
///
/// shortcut: and only with `LVINUX_BVH_BUILDER=1`, until a run has shown
/// the whole builder and the host side of title memory by address
/// (`memory.rs`) working on a card; nothing reads the structures before
/// the programs that walk them translate.
#[cfg(windows)]
struct Builder {
    pipelines: Vec<Arc<make::Pending>>,
    /// Every one of `pipelines` has a host pipeline.
    whole: bool,
    /// One could not be made, of so many (0: none).
    off: usize,
    /// No stage runs before this frame.
    rests: u64,
}

#[cfg(windows)]
static BUILDER: Mutex<Builder> = Mutex::new(Builder {
    pipelines: Vec::new(),
    whole: false,
    off: 0,
    rests: 0,
});

/// Whether `shaders` are a pipeline of the structure builder.
#[cfg(windows)]
fn of_builder(shaders: &[Arc<Shader>]) -> bool {
    use lvinux_shader::{Container, FourCC};
    let [shader] = shaders else { return false };
    if shader.stage != "compute" {
        return false;
    }
    let Ok(c) = Container::parse(&shader.container) else {
        return false;
    };
    c.part(FourCC::DXIL)
        .and_then(|part| lvinux_shader::native_programs(part.data).ok())
        .is_some_and(|programs| programs.iter().any(lvinux_shader::spill::is_spilled))
}

/// `LVINUX_BVH_QUARANTINE=1`: what the structure builder's stages store
/// stays in the host's copies and is not copied back into title memory. A
/// check for a first run of the whole builder: a stage that stores where
/// it should not can then not reach the title's own objects (run 98), and
/// the programs that walk the structures read the host's copies anyway.
/// shortcut: not a way to run: the title also reads results back (sizes,
/// counters) and gets none, and a copy's pages are overwritten from title
/// memory when the title writes them.
#[cfg(windows)]
pub(crate) fn builder_quarantined(this: This) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    is_builder(this) && *ON.get_or_init(|| std::env::var_os("LVINUX_BVH_QUARANTINE").is_some_and(|v| v == "1"))
}

/// Whether the title's pipeline `this` is one of the structure builder's.
#[cfg(windows)]
pub(crate) fn is_builder(this: This) -> bool {
    !this.is_null() && pipeline(this).builder
}

/// A stage of the builder was dropped after all: none runs for the rest of
/// this frame and the next (what it fed is not there).
#[cfg(windows)]
pub(crate) fn builder_rests(why: &'static str) {
    let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
    b.rests = crate::frame::current() + 2;
    static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 20 {
        tracing::warn!(why, "the ray-tracing structure builder rests for this frame and the next: its stages run all or none");
    }
}

/// `LVINUX_BVH_BUILDER=1`.
#[cfg(windows)]
pub(crate) fn builder_allowed() -> bool {
    static ALLOWED: OnceLock<bool> = OnceLock::new();
    *ALLOWED.get_or_init(|| std::env::var_os("LVINUX_BVH_BUILDER").is_some_and(|v| v == "1"))
}

/// Whether the title's rays find what is there this frame: its structure
/// builder runs, or hardware ray tracing (`LVINUX_HW_RT=1`, [`crate::hwrt`])
/// builds the structures. The stand-ins for traced light
/// (`crate::ambient`, `crate::mirror`) stand aside then.
#[cfg(windows)]
pub(crate) fn rays_found() -> bool {
    builder_runs() || crate::hwrt::active()
}

/// At a dispatch of a builder pipeline: whether the builder runs (see
/// [`Builder`]).
#[cfg(windows)]
pub(crate) fn builder_runs() -> bool {
    if !builder_allowed() {
        return false;
    }
    let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
    if b.off == b.pipelines.len() || crate::frame::current() < b.rests {
        return false;
    }
    if b.whole {
        return true;
    }
    let missing: Vec<String> = b.pipelines.iter().filter(|p| !make::now(p)).map(|p| make::hashes(p)).collect();
    if !missing.is_empty() {
        b.off = b.pipelines.len();
        tracing::warn!(
            missing = missing.len(),
            of = b.pipelines.len(),
            which = ?missing,
            "the ray-tracing structure builder stays off: not all of its programs have a host pipeline, and its stages run all or none"
        );
        return false;
    }
    b.off = 0;
    tracing::info!(
        pipelines = b.pipelines.len(),
        "the ray-tracing structure builder runs: all of its programs have host pipelines"
    );
    b.whole = true;
    true
}

/// Whether the programs can store to buffer memory and through raw addresses
/// (`crate::memory`). Empty programs are conservative for both answers.
#[cfg(windows)]
fn store_kinds(programs: &[lvinux_shader::NativeProgram]) -> (bool, bool) {
    if programs.is_empty() {
        return (true, true);
    }
    let mut out = (false, false);
    for program in programs {
        let (stores, stores_by_address) = classify_stores(program);
        out = (out.0 || stores, out.1 || stores_by_address);
        if out.0 && out.1 {
            break;
        }
    }
    out
}

/// Classifies a console program's store capabilities in a single decode
/// pass, returning `(stores, stores_by_address)`.
///
/// `stores`: the program can store to buffer memory (buffer, typed-buffer,
/// scalar-memory, flat or global store or atomic, or undecodable code).
/// Stores to textures and scratch do not count.
///
/// `stores_by_address`: the program can store through raw addresses (flat
/// or global store or atomic, or undecodable code).
#[cfg(windows)]
fn classify_stores(program: &lvinux_shader::NativeProgram) -> (bool, bool) {
    use lvinux_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return (true, true);
    };
    let mut out = (false, false);
    for instruction in code {
        let name = instruction.name();
        match instruction.encoding {
            Encoding::Mubuf
            | Encoding::Mtbuf
            | Encoding::Smem
            | Encoding::Flat
            | Encoding::Global => {
                if name.is_none_or(|n| {
                    (n.contains("store") || n.contains("atomic")) && !n.contains("scratch")
                }) {
                    out.0 = true;
                    if matches!(instruction.encoding, Encoding::Flat | Encoding::Global) {
                        out.1 = true;
                    }
                }
            }
            Encoding::Sop1 => {
                if name.is_none_or(|n| matches!(n, "s_setpc_b64" | "s_swappc_b64")) {
                    out.0 = true;
                }
            }
            _ => {}
        }
        if out.0 && out.1 {
            break;
        }
    }
    out
}

/// Whether a console program can store to a texture (an image store or
/// atomic), or code that does not decode: with [`stores`], whether a later
/// command may read what it wrote.
#[cfg(windows)]
fn writes(program: &lvinux_shader::NativeProgram) -> bool {
    use lvinux_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return true;
    };
    code.iter().any(|i| {
        i.encoding == Encoding::Mimg && i.name().is_none_or(|n| n.contains("store") || n.contains("atomic"))
    })
}

#[repr(C)]
struct Pipeline {
    object: Object,
    packet: [u32; 8],
    /// Each used stage's container.
    shaders: Vec<Arc<Shader>>,
    /// Whether a list has bound it yet (its shaders are logged then).
    bound: std::sync::atomic::AtomicBool,
    /// What its host pipeline is made from, and the host pipeline once made
    /// (by a worker: the title may release the pipeline meanwhile).
    #[cfg(windows)]
    host: Arc<make::Pending>,
    /// The host pipeline with its pixel shader translated for the console's
    /// sample mask, made on the first draw under one ([`host_pipeline_masked`]);
    /// `None` without a pixel shader.
    #[cfg(windows)]
    masked: OnceLock<Option<Arc<make::Pending>>>,
    /// One of the ray-tracing structure builder's ([`Builder`]).
    #[cfg(windows)]
    builder: bool,
    /// Process-local creation ID for correlating a trace across pointer reuse.
    #[cfg(windows)]
    trace_creation: u64,
}
const _: () = assert!(offset_of!(Pipeline, packet) == 0x10);

/// Stage names, in description order.
const GRAPHICS_STAGES: [&str; 5] = ["vertex", "pixel", "domain", "hull", "geometry"];

fn pipeline<'a>(this: This) -> &'a Pipeline {
    // SAFETY: the title passes one of our pipelines.
    unsafe { &*this.cast::<Pipeline>() }
}

/// List method: logs each pipeline's shaders the first time a list binds
/// it, so a run lists the shaders its frames need first.
pub(crate) fn bound(this: This) {
    if this.is_null() {
        return;
    }
    let p = pipeline(this);
    if p.bound.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let frame = crate::frame::current();
    for shader in &p.shaders {
        tracing::info!(pipeline = ?this, frame, stage = shader.stage, size = shader.container.len(), hash = %shader.hash, "first bind");
    }
    #[cfg(windows)]
    loose_trace::first_bind(this, p.trace_creation, &p.shaders);
}

/// The host pipeline of a title pipeline; `None` if one of its shaders does
/// not translate, the host refuses it, or it is still being made (its first
/// use starts that, see [`make`]).
#[cfg(windows)]
pub(crate) fn host_pipeline<'a>(this: This) -> Option<&'a host::HostPipeline> {
    if this.is_null() {
        return None;
    }
    make::ready(&pipeline(this).host)
}

/// The denoise census's identity of a title pipeline (`crate::host::census`):
/// the pipeline cache's own key and whether it is a compute pipeline. Read
/// without making, binding or translating anything; nothing is hashed here
/// (the key was computed once when the title described the pipeline).
#[cfg(windows)]
pub(crate) struct CensusIdentity<'a> {
    pub(crate) key: &'a str,
    pub(crate) compute: bool,
}

/// [`CensusIdentity`] of `this`; `None` for no pipeline.
#[cfg(windows)]
pub(crate) fn census_identity<'a>(this: This) -> Option<CensusIdentity<'a>> {
    if this.is_null() {
        return None;
    }
    let p = pipeline(this);
    Some(CensusIdentity {
        key: p.host.key(),
        compute: p.host.compute(),
    })
}

/// What the denoise census prints for a pipeline: its shaders' stage and
/// 16-hex hash names (the ones `LVINUX_LEAVE_OUT` matches) and whether a skip
/// heuristic already leaves it out. Called only for a pipeline not named yet.
#[cfg(windows)]
#[derive(Default)]
pub(crate) struct CensusDetails {
    pub(crate) shaders: Vec<(String, String)>,
    pub(crate) left_out: Option<&'static str>,
    pub(crate) leave_out_named: bool,
}

/// [`CensusDetails`] of `this`; all empty for no pipeline.
#[cfg(windows)]
pub(crate) fn census_details(this: This) -> CensusDetails {
    if this.is_null() {
        return CensusDetails::default();
    }
    let p = pipeline(this);
    CensusDetails {
        shaders: p.shaders.iter().map(|s| (s.stage.to_owned(), s.hash.clone())).collect(),
        left_out: p.host.left_out_reason(),
        leave_out_named: make::named_in_leave_out(&p.shaders),
    }
}

/// The host pipeline of a title pipeline for a draw under the console's
/// sample mask: its pixel shader discards the pixels the mask leaves out
/// (`lvinux_shader::emit::with_pixel_mask`). `None` while it is being made
/// (its first use starts that) or when there is none; the draw then takes
/// [`host_pipeline`].
#[cfg(windows)]
pub(crate) fn host_pipeline_masked<'a>(this: This) -> Option<&'a host::HostPipeline> {
    if this.is_null() {
        return None;
    }
    let p = pipeline(this);
    if p.host.left_out_reason().is_some() {
        // The base was left out on purpose and is never made; its masked
        // twin's hash (`{hash}-mask`) matches no leave-out list either, so it
        // must not be made and drawn here.
        return None;
    }
    let masked = p
        .masked
        .get_or_init(|| {
            let ps = p.shaders.iter().position(|s| s.stage == "pixel")?;
            let mut shaders = p.shaders.clone();
            shaders[ps] = shaders[ps].masked();
            let graphics = p.host.graphics.as_deref().map(|g| Box::new(g.clone()));
            Some(Arc::new(make::Pending::new(shaders, graphics)))
        })
        .as_ref()?;
    make::made_or_start(masked)
}

/// Whether one of the containers of the title pipeline `this` is one `f`
/// picks (false for none bound). Known at the call, before any host
/// pipeline is made.
#[cfg(windows)]
pub(crate) fn shaders_any(this: This, f: impl Fn(&Shader) -> bool) -> bool {
    !this.is_null() && pipeline(this).shaders.iter().any(|s| f(s))
}

/// A frame reached our window (`LVINUX_HELD_FRAME_MS`).
#[cfg(windows)]
pub(crate) fn presented() {
    make::presented();
}

/// Host pipelines queued and not made yet.
#[cfg(windows)]
pub(crate) fn making() -> u64 {
    make::waiting()
}

/// Draws and dispatches asked of pipelines left out on purpose since the last
/// call (ray-tracing passes without the structure builder).
#[cfg(windows)]
pub(crate) fn take_left_out() -> u64 {
    make::take_left_out()
}

/// Draws and dispatches dropped since the last [`take_drops`], by reason
/// (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
static DROPS: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);

/// The title's program name inside a shader container: the run of
/// `[A-Za-z0-9_:]` that ends at the first `_Wrapped`, when at least four
/// bytes long. The title labels each program `<group>:<NAME>_<8 hex
/// digits>_Wrapped` (`CS_Tree_BatchCull`, `crates/lvinux-shader/src/emit/mod.rs:1140`;
/// `BatchCullMeshlets`, `crates/lvinux-shader/src/emit/lower.rs:8612`), and
/// this tree already reads names from these same container bytes elsewhere
/// (`ambient::role`, `crates/lvinux-gpu/src/ambient.rs:98-111`; `mirror::part`;
/// `make::named`).
#[cfg(any(windows, test))]
fn program_name(container: &[u8]) -> Option<&str> {
    const END: &[u8] = b"_Wrapped";
    let at = container.windows(END.len()).position(|w| w == END)?;
    let start = container[..at]
        .iter()
        .rposition(|&b| !(b.is_ascii_alphanumeric() || b == b'_' || b == b':'))
        .map_or(0, |i| i + 1);
    if at - start < 4 {
        return None;
    }
    std::str::from_utf8(&container[start..at]).ok()
}

/// `name` without its `group:` prefix (`g:CS_Foo` -> `CS_Foo`) and its
/// 8-hex-digit variant suffix (`CS_Foo_0123abcd` -> `CS_Foo`).
#[cfg(any(windows, test))]
fn bare(name: &str) -> &str {
    let name = name.rsplit(':').next().unwrap_or(name);
    match name.rsplit_once('_') {
        Some((head, tail)) if tail.len() == 8 && tail.bytes().all(|b| b.is_ascii_hexdigit()) => head,
        _ => name,
    }
}

/// Whether a program named `name` is in the title's depth-pyramid /
/// batch-cull chain (the markers of gimmzy/larp `LARP_CULL_FIRST`, its
/// `cullfirst.rs`).
#[cfg(any(windows, test))]
fn in_cull_chain(name: &str) -> bool {
    let n = bare(name);
    let has = |s: &str| n.contains(s);
    has("DepthPyramid")
        || has("DownsampleMinDepth")
        || has("HiZ")
        || has("Hiz")
        || has("BatchCull")
        || has("CullMeshlets")
        || has("CulledMeshlet")
        || has("BatchCSCull")
        || has("BatchNoCull")
        || has("CullMaskPass")
        || n == "CS_Visibility"
}

/// The detection rule, over our pipeline metadata: a compute or pixel shader
/// whose container carries a program name ([`program_name`]) in the culling
/// chain ([`in_cull_chain`]). Nothing else is read (not the root signature,
/// the graphics state, or what the pipeline draws into).
///
/// A dropped or late culling dispatch leaves the frame's indirect mesh
/// dispatches reading another frame's counts (flicker): the title's compute
/// list that builds the depth pyramid gates the meshlet culling of the same
/// frame that reads it (`crates/lvinux-gpu/src/list.rs:4196-4198`).
#[cfg(any(windows, test))]
fn cull_container(stage: &str, container: &[u8]) -> bool {
    matches!(stage, "compute" | "pixel") && program_name(container).is_some_and(in_cull_chain)
}

/// Whether one of `shaders` is in the culling chain ([`cull_container`]).
#[cfg(any(windows, test))]
pub(crate) fn cull_chain(shaders: &[Arc<Shader>]) -> bool {
    shaders.iter().any(|shader| cull_container(shader.stage, &shader.container))
}

/// `LVINUX_CULL_FIRST=1`: the culling chain is never left out by
/// `LVINUX_SKIP_PIPELINES`, and its pipelines are waited for however long
/// they take to be made, outside the frame's budget (`make::ready`).
///
/// Ported from the gimmzy fork (`target/fork-review/gimmzy`, its
/// `crates/larp-gpu/src/cullfirst.rs`, `LARP_CULL_FIRST`; GPL-3.0, ours
/// GPL-3.0-or-later). Theirs is on by default; ours is off unless exactly
/// `1`: the markers are substrings of program names read from container
/// bytes, so a program merely named after one of them (not in the chain)
/// cannot be excluded from the match.
#[cfg(windows)]
pub(crate) fn cull_first() -> bool {
    let on = crate::asked_for!("LVINUX_CULL_FIRST");
    static SAID: std::sync::Once = std::sync::Once::new();
    if on {
        SAID.call_once(|| {
            tracing::info!(
                "culling chain: never left out by a skip list and waited for however long (LVINUX_CULL_FIRST)"
            );
        });
    }
    on
}

/// Shader hashes as printed in the pipeline diagnostics.
#[cfg(all(windows, feature = "diagnostics"))]
fn parse_skip_hashes(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|hash| !hash.is_empty())
        .filter_map(|hash| {
            if hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                Some(hash.to_ascii_lowercase())
            } else {
                tracing::warn!(
                    hash,
                    "LVINUX_SKIP_PIPELINES expects 16-digit shader hashes"
                );
                None
            }
        })
        .collect()
}

/// Whether one of `shaders` has a hash in `hashes`: the hash, or `None` when
/// none does or when it is the culling chain and `cull` is set. A cull
/// pipeline skipped here would leave the frame's indirect draws reading
/// another frame's counts ([`cull_container`]). Pure, with the switch given,
/// so a test picks either side without the process environment.
#[cfg(any(all(windows, feature = "diagnostics"), test))]
fn skipped<'a>(shaders: &'a [Arc<Shader>], hashes: &[String], cull: bool) -> Option<&'a str> {
    let found = shaders.iter().find(|shader| hashes.contains(&shader.hash))?;
    if cull && cull_chain(shaders) {
        return None;
    }
    Some(found.hash.as_str())
}

#[cfg(all(windows, feature = "diagnostics"))]
fn skipped_shader(p: &Pipeline) -> Option<&str> {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    let hashes = HASHES.get_or_init(|| {
        let value = std::env::var("LVINUX_SKIP_PIPELINES").unwrap_or_default();
        parse_skip_hashes(&value)
    });
    skipped(&p.shaders, hashes, cull_first())
}

#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn is_skipped(this: This) -> bool {
    !this.is_null() && skipped_shader(pipeline(this)).is_some()
}

/// Counts a draw or dispatch of `this` intentionally skipped or dropped
/// for want of a host pipeline (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn note_drop(this: This) {
    let why = if this.is_null() {
        Some("no pipeline set".to_owned())
    } else {
        let p = pipeline(this);
        skipped_shader(p)
            .map(|hash| format!("skipped shader {hash}"))
            .or_else(|| make::missing(&p.host))
    };
    if let Some(why) = why {
        note_why(why);
    }
}

/// Counts a draw or dispatch dropped for `why` (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn note_why(why: String) {
    crate::capture::op(0, || format!("DROPPED {why}"));
    let mut drops = DROPS.lock().unwrap_or_else(|e| e.into_inner());
    *drops.get_or_insert_with(HashMap::new).entry(why).or_default() += 1;
}

/// The drops counted since the last call, most first (diagnostics).
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn take_drops() -> Vec<(String, u64)> {
    let drops = DROPS.lock().unwrap_or_else(|e| e.into_inner()).take();
    let mut drops: Vec<(String, u64)> = drops.into_iter().flatten().collect();
    // Frame reports only show the first 40 reasons. Keep ties ordered so
    // a HashMap iteration order change cannot change which reasons appear.
    drops.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    drops
}

/// The stage's container, if it has one.
fn copy(stage: &'static str, code: &Bytecode) -> Option<Arc<Shader>> {
    if code.code.is_null() || code.size == 0 {
        return None;
    }
    // SAFETY: the title passes `size` bytes of shader code.
    Some(shader(stage, unsafe {
        std::slice::from_raw_parts(code.code, code.size)
    }))
}

/// The masked-variant cell of a new pipeline. Only a prewarmed variant fills
/// it: unset is what makes [`host_pipeline_masked`] create one on the first
/// masked draw, while `Some(None)` would send every masked draw to the plain
/// shader for good.
#[cfg(windows)]
fn masked_cell(prewarmed: Option<Arc<make::Pending>>) -> OnceLock<Option<Arc<make::Pending>>> {
    let cell = OnceLock::new();
    if let Some(masked) = prewarmed {
        let _ = cell.set(Some(masked));
    }
    cell
}

fn hand_out(
    shaders: Vec<Arc<Shader>>,
    #[cfg(windows)] graphics: Option<Box<host::GraphicsState>>,
    #[cfg(windows)] trace: Option<loose_trace::Created>,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    tracing::trace!(?shaders, "pipeline state");
    #[cfg(windows)]
    let host = make::adopt(make::Pending::new(shaders.clone(), graphics));
    #[cfg(windows)]
    known::note(host.key(), &shaders, host.graphics.as_deref());
    #[cfg(windows)]
    make::early(&host);
    // `LVINUX_QUAD_PREWARM`: the pipeline's quad mask variant (our
    // `host_pipeline_masked` description, unchanged) is made with the
    // pipeline while the early book is active (the title's load), instead of
    // being compiled on its first masked draw in world, 3 to 6 s each (larp
    // PR #970; `origin/engine/v1` `crates/bogdy-gpu/src/pipeline/make.rs:1634-1685`).
    #[cfg(windows)]
    let prewarmed = make::quad_variant_on(&host).map(|(shaders, graphics)| {
        let masked = Arc::new(make::Pending::new(shaders, graphics));
        make::prewarm_start(&masked);
        masked
    });
    #[cfg(windows)]
    let builder = of_builder(&shaders);
    #[cfg(windows)]
    if builder {
        // Another stage: the group is looked at again at its next dispatch.
        let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
        b.pipelines.push(host.clone());
        b.whole = false;
    }
    let pipeline = Box::new(Pipeline {
        object: Object::new(&FUNCTIONS),
        packet: [0; 8],
        #[cfg(windows)]
        host,
        #[cfg(windows)]
        masked: masked_cell(prewarmed),
        #[cfg(windows)]
        builder,
        shaders,
        bound: std::sync::atomic::AtomicBool::new(false),
        #[cfg(windows)]
        trace_creation: trace.as_ref().map_or(0, loose_trace::Created::seq),
    });
    #[cfg(windows)]
    let pointer = std::ptr::from_ref(&*pipeline) as usize;
    let result = object::hand_out(PIPELINE, pipeline, iid, &PIPELINE_IIDS, out);
    #[cfg(windows)]
    if let Some(trace) = trace {
        trace.record(if result == crate::object::S_OK { pointer } else { 0 }, result);
    }
    result
}

/// Device method.
pub(crate) extern "system" fn create_graphics(
    _: This,
    desc: *const GraphicsHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let stages = GRAPHICS_STAGES.iter().zip(&desc.stages);
    let shaders: Vec<_> = stages.filter_map(|(s, c)| copy(s, c)).collect();
    #[cfg(windows)]
    let trace = loose_trace::begin(loose_trace::Operation::Graphics)
        .map(|event| loose_trace::Created::new(event, desc.root as usize, &shaders));
    hand_out(
        shaders,
        #[cfg(windows)]
        None,
        #[cfg(windows)]
        trace,
        iid,
        out,
    )
}

/// Device method.
pub(crate) extern "system" fn create_compute(
    _: This,
    desc: *const ComputeHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    compute(desc, iid, out, false)
}

fn compute(desc: *const ComputeHead, iid: *const Iid, out: *mut This, _extended: bool) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let shaders: Vec<_> = copy("compute", &desc.stage).into_iter().collect();
    #[cfg(windows)]
    let trace = if _extended {
        loose_trace::begin(loose_trace::Operation::ComputeX)
            .map(|event| loose_trace::Created::new(event, desc.root as usize, &shaders))
    } else {
        None
    };
    hand_out(
        shaders,
        #[cfg(windows)]
        None,
        #[cfg(windows)]
        trace,
        iid,
        out,
    )
}

/// Device method 0x1f0: the plain compute description plus console
/// extensions `(desc, extension count, extensions, iid, out)`.
/// shortcut: the extensions (console shader settings) are ignored, as is
/// the rest of the description.
pub(crate) extern "system" fn create_compute_x(
    _: This,
    desc: *const ComputeHead,
    _extensions: u32,
    _extended: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    compute(desc, iid, out, true)
}

/// A container holding one `ACCC` part: an `FSPX` of `entries` (kind, data), as
/// the console compiler stores a compute program that another compiler made
/// (`lvinux_shader::native::fspx_program` reads it back).
#[allow(dead_code)]
fn fspx_container(entries: &[(u32, &[u8])]) -> Vec<u8> {
    let mut fspx = b"FSPX".to_vec();
    fspx.extend(1u32.to_le_bytes());
    fspx.extend((entries.len() as u32).to_le_bytes());
    fspx.extend(0u32.to_le_bytes());
    let mut at = 0x10 + 16 * entries.len();
    for (kind, data) in entries {
        for word in [*kind, at as u32, data.len() as u32, 0] {
            fspx.extend(word.to_le_bytes());
        }
        at += data.len();
    }
    for (_, data) in entries {
        fspx.extend_from_slice(data);
    }
    let size = fspx.len() as u32;
    fspx[12..16].copy_from_slice(&size.to_le_bytes());
    // The container: header, one part offset, the part.
    let total = 0x20 + 4 + 8 + fspx.len();
    let mut out = b"DXBC".to_vec();
    out.extend([0u8; 16]);
    out.extend(1u16.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out.extend((total as u32).to_le_bytes());
    out.extend(1u32.to_le_bytes());
    out.extend(0x24u32.to_le_bytes());
    out.extend(b"ACCC");
    out.extend(size.to_le_bytes());
    out.extend(fspx);
    out
}

/// One stage of a deserialize description: the native code and its
/// metadata, each a pointer and a byte count.
#[repr(C)]
pub(crate) struct DeserializedStage {
    code: *const u8,
    code_size: usize,
    metadata: *const u8,
    metadata_size: usize,
}

/// What device method 0x218 (`DeserializeComputePipelineStateX`) takes: the
/// root signature, the pipeline's register packet and metadata, then the
/// compute stage.
#[repr(C)]
pub(crate) struct DeserializeCompute {
    root: This,
    packet: *const u8,
    packet_size: usize,
    metadata: *const u8,
    metadata_size: usize,
    cs: DeserializedStage,
}

/// The kinds of an `FSPX` blob's entries that a compute pipeline has: the
/// register packet, the pipeline metadata, the code and its metadata.
const FSPX_KINDS: [u32; 4] = [0, 1, 6, 7];

/// The parts of a pipeline the console serialized, put back the way its
/// compiler stores them in a shader container: an `FSPX` blob (the four
/// parts, kinds [`FSPX_KINDS`], each 16-byte aligned) as the data of an
/// `ACCC` part, alone in a `DXBC` container. The translator reads that as
/// it reads the FidelityFX shaders that come as such containers
/// (`lvinux_shader::native::fspx_program`). The container's digest is the
/// blob's BLAKE3, cut to 16 bytes: no console compiler computed it.
pub(crate) fn fspx_container_parts(parts: [&[u8]; 4]) -> Vec<u8> {
    const HEADER: usize = 16;
    let align = |n: usize| n.next_multiple_of(16);
    let mut blob = vec![0u8; align(HEADER + 16 * parts.len())];
    let mut entries = Vec::with_capacity(parts.len());
    for (kind, part) in FSPX_KINDS.into_iter().zip(parts) {
        entries.push((kind, blob.len(), part.len()));
        blob.extend_from_slice(part);
        blob.resize(align(blob.len()), 0);
    }
    let total = blob.len();
    blob[0..4].copy_from_slice(b"FSPX");
    blob[4..8].copy_from_slice(&1u32.to_le_bytes());
    blob[8..12].copy_from_slice(&(entries.len() as u32).to_le_bytes());
    blob[12..16].copy_from_slice(&(total as u32).to_le_bytes());
    for (i, (kind, offset, size)) in entries.into_iter().enumerate() {
        let at = HEADER + 16 * i;
        blob[at..at + 4].copy_from_slice(&kind.to_le_bytes());
        blob[at + 4..at + 8].copy_from_slice(&(offset as u32).to_le_bytes());
        blob[at + 8..at + 12].copy_from_slice(&(size as u32).to_le_bytes());
    }
    // DXBC: magic, digest, version 1.0, total size, one part at 0x24.
    const PART: usize = 0x24;
    let size = PART + 8 + blob.len();
    let mut container = Vec::with_capacity(size);
    container.extend_from_slice(b"DXBC");
    container.extend_from_slice(&blake3::hash(&blob).as_bytes()[..16]);
    container.extend_from_slice(&1u16.to_le_bytes());
    container.extend_from_slice(&0u16.to_le_bytes());
    container.extend_from_slice(&(size as u32).to_le_bytes());
    container.extend_from_slice(&1u32.to_le_bytes());
    container.extend_from_slice(&(PART as u32).to_le_bytes());
    container.extend_from_slice(b"ACCC");
    container.extend_from_slice(&(blob.len() as u32).to_le_bytes());
    container.extend_from_slice(&blob);
    container
}

/// Whether compute pipelines the console serialized are loaded
/// (`LVINUX_DESERIALIZE_COMPUTE=1`). Off by default: refused, the title
/// builds those pipelines itself, from shaders that translate. Loaded, many
/// of its own compute pipelines (not only FidelityFX's) came from console
/// code the translator does not take, and their dispatches were dropped:
/// the scene stayed grey behind the interface (2026-11-28).
fn deserialize_compute_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LVINUX_DESERIALIZE_COMPUTE").is_some_and(|v| v == "1"))
}

/// Device method 0x218 `DeserializeComputePipelineStateX(desc, iid, out)`:
/// a compute pipeline from the parts `SerializeComputePipelineStateX` gave
/// on a console. The title's FidelityFX upscaler loads its pipelines this
/// way, from the same `FSPX` parts its shader containers carry, so they
/// become such a container ([`fspx_container`]) and a pipeline like any
/// other. Like [`create_compute`], the root signature is the one the list
/// binds. Only with [`deserialize_compute_on`]; otherwise refused as an
/// unloaded pipeline is ([`crate::device::unknown_pipeline`]).
pub(crate) extern "system" fn deserialize_compute(
    this: This,
    desc: *const DeserializeCompute,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    if !out.is_null() {
        // SAFETY: the title's out pointer.
        unsafe { *out = std::ptr::null() };
    }
    if !deserialize_compute_on() {
        return crate::device::unknown_pipeline::<0x218>(this, desc.cast(), iid, out);
    }
    load_compute(desc, iid, out)
}

/// The largest part of a compute pipeline description that is believed: the
/// biggest console container seen is 127 KiB of code, and the loose path
/// this replaces bounded its parts at 16 MiB.
const MAX_DESERIALIZE_PART: usize = 16 << 20;

/// Whether a part size is plausible: non-zero and no larger than
/// [`MAX_DESERIALIZE_PART`]. A corrupted description must be refused before
/// a slice is formed, not read past its end.
fn part_size_ok(size: usize) -> bool {
    (1..=MAX_DESERIALIZE_PART).contains(&size)
}

/// [`deserialize_compute`]'s loading. A description with a part missing,
/// or whose program does not read, fails as a bad argument with `out` null.
fn load_compute(desc: *const DeserializeCompute, iid: *const Iid, out: *mut This) -> HRESULT {
    if !out.is_null() {
        // SAFETY: the title's out pointer.
        unsafe { *out = std::ptr::null() };
    }
    // SAFETY: the title passes a description (null is tolerated).
    let Some(d) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let part = |at: *const u8, size: usize| -> Option<&[u8]> {
        // SAFETY: the title passes `size` bytes at each part, and `size` is
        // bounded before the slice is formed.
        (!at.is_null() && part_size_ok(size)).then(|| unsafe { std::slice::from_raw_parts(at, size) })
    };
    let parts = [
        part(d.packet, d.packet_size),
        part(d.metadata, d.metadata_size),
        part(d.cs.code, d.cs.code_size),
        part(d.cs.metadata, d.cs.metadata_size),
    ];
    let [
        Some(packet),
        Some(metadata),
        Some(code),
        Some(code_metadata),
    ] = parts
    else {
        tracing::warn!("DeserializeComputePipelineStateX: a part is missing");
        return E_INVALIDARG;
    };
    let container = fspx_container_parts([packet, metadata, code, code_metadata]);
    if let Err(e) = lvinux_shader::native::fspx_program(&container[0x2c..]) {
        tracing::warn!(%e, "DeserializeComputePipelineStateX: the program does not read");
        return E_INVALIDARG;
    }
    hand_out(
        vec![shader("compute", &container)],
        #[cfg(windows)]
        None,
        #[cfg(windows)]
        None,
        iid,
        out,
    )
}

/// A pipeline described as a stream: its size and the subobjects, each a
/// type then its data, padded to 8 bytes.
#[repr(C)]
pub(crate) struct StreamDesc {
    size: usize,
    stream: *const u8,
}

/// A subobject type's size (type included), and the stage it is if it is a
/// shader. The console numbers amplification and mesh shaders 23 and 24
/// (PC: 24 and 25); its own types from 25 on are not sized yet.
fn subobject(kind: u32) -> Option<(usize, Option<&'static str>)> {
    let stage = |name| Some((24, Some(name)));
    match kind {
        1 => stage("vertex"),
        2 => stage("pixel"),
        3 => stage("domain"),
        4 => stage("hull"),
        5 => stage("geometry"),
        6 => stage("compute"),
        23 => stage("amplification"),
        24 => stage("mesh"),
        0 => Some((16, None)),
        12 | 19 => Some((24, None)),
        7 | 15 => Some((40, None)),
        8 => Some((336, None)),
        10 => Some((48, None)),
        11 => Some((56, None)),
        17 => Some((16, None)),
        21 => Some((64, None)),
        22 => Some((32, None)),
        9 | 13 | 14 | 16 | 18 | 20 => Some((8, None)),
        _ => None,
    }
}

/// Device method: a pipeline from a stream; the shaders are kept, and the
/// graphics state for the host pipeline.
pub(crate) extern "system" fn create_stream(
    _: This,
    desc: *const StreamDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if desc.stream.is_null() {
        return E_INVALIDARG;
    }
    let mut shaders = Vec::new();
    #[cfg(windows)]
    let mut graphics = host::GraphicsState::default();
    #[cfg(windows)]
    let mut has_depth_stencil = false;
    #[cfg(windows)]
    let event = loose_trace::begin(loose_trace::Operation::Stream);
    #[cfg(windows)]
    let mut root = 0;
    let mut at = 0;
    while desc.size.saturating_sub(at) >= 8 {
        // SAFETY: inside the stream the title passes.
        let kind = unsafe { desc.stream.add(at).cast::<u32>().read_unaligned() };
        let Some((size, stage)) = subobject(kind) else {
            tracing::warn!(
                kind,
                at,
                "pipeline subobject of unknown size; the rest is ignored"
            );
            break;
        };
        if at.checked_add(size).is_none_or(|end| end > desc.size) {
            tracing::warn!(
                kind,
                at,
                size,
                stream = desc.size,
                "truncated pipeline subobject; the rest is ignored"
            );
            break;
        }
        if let Some(stage) = stage {
            // SAFETY: a shader subobject has its bytecode at +8 (may be unaligned).
            let code = unsafe { desc.stream.add(at + 8).cast::<Bytecode>().read_unaligned() };
            shaders.extend(copy(stage, &code));
        }
        // The guard above has already checked `at + size <= desc.size`.
        #[cfg(windows)]
        if kind == 0 && event.is_some() {
            root = loose_trace::stream_root(desc.stream, at + 8);
        }
        #[cfg(windows)]
        {
            // SAFETY: a whole subobject of this kind lies at `at`.
            unsafe {
                graphics.read(kind, desc.stream.add(at))
            };
            has_depth_stencil |= matches!(kind, 11 | 21);
        }
        at += size;
    }
    #[cfg(windows)]
    graphics.apply_stream_defaults(has_depth_stencil);
    #[cfg(windows)]
    let trace = event.map(|event| loose_trace::Created::new(event, root, &shaders));
    hand_out(
        shaders,
        #[cfg(windows)]
        Some(Box::new(graphics)),
        #[cfg(windows)]
        trace,
        iid,
        out,
    )
}

#[cfg(all(test, windows))]
pub(super) fn read_stream_graphics(stream: &[u8]) -> host::GraphicsState {
    let desc = StreamDesc {
        size: stream.len(),
        stream: stream.as_ptr(),
    };
    let mut out = std::ptr::null();
    assert_eq!(create_stream(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut out), object::S_OK);
    // SAFETY: `create_stream` returned one of our `Pipeline` objects.
    let g = unsafe { &*out.cast::<Pipeline>() }
        .host
        .graphics
        .as_deref()
        .expect("stream pipeline has graphics state")
        .clone();
    assert_eq!(release(out), 0);
    g
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &PIPELINE_IIDS).then_some(this);
    object::answer(PIPELINE, iid, found, out)
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Pipeline>(this)
}

/// `GetInformationX(type, options, blob)` (0x58): the console
/// driver's facts about the pipeline's own native shader, its scratch size
/// per wave (type 0) or its symbol table (type 1). The host's translated
/// shaders have neither, so this fails with the blob null, as `_Out_`
/// asks (the generic stub left it as the caller had it); each type is
/// logged once. AMD's upscaler asks on Series S.
extern "system" fn information_x(
    _: This,
    kind: u32,
    _options: u64,
    out: *mut *mut std::ffi::c_void,
) -> HRESULT {
    use std::sync::atomic::{AtomicU32, Ordering};
    static ASKED: AtomicU32 = AtomicU32::new(0);
    if !out.is_null() {
        // SAFETY: the caller's out pointer.
        unsafe { out.write(std::ptr::null_mut()) };
    }
    if kind < 32 && ASKED.fetch_or(1 << kind, Ordering::Relaxed) & (1 << kind) == 0 {
        tracing::info!(
            kind,
            "GetInformationX: the console shader's information is not known here"
        );
    }
    object::E_NOTIMPL
}

/// IUnknown 3, object 4, device child 1, pipeline 3.
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<PIPELINE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    f[11] = information_x as *const (); // 0x58
    Table(f)
};
const _: () = assert!(object::slots(&FUNCTIONS) >= object::console_slots::PIPELINE);

#[cfg(windows)]
pub(crate) mod host;
#[cfg(windows)]
pub mod known;
#[cfg(windows)]
mod library;
#[cfg(windows)]
pub(crate) mod loose_trace;
#[cfg(windows)]
mod make;
#[cfg(windows)]
pub(crate) mod samplers;
#[cfg(windows)]
pub(crate) mod refused;

/// Lets the pipeline library's mapped file go from memory when no pipeline
/// has loaded for a while (`library::trim`); called by the host's sweep.
#[cfg(windows)]
pub(crate) fn trim_library() {
    library::trim();
}

/// The pipeline library's part of the report when the host device is
/// removed (`library::removal_note`).
#[cfg(windows)]
pub(crate) fn library_removal_note() -> String {
    library::removal_note()
}

/// Keeps compiled host pipelines, and the list of title pipelines to start
/// early, in `dir` (a folder of the cache) across runs.
#[cfg(windows)]
pub fn use_pipeline_cache(dir: std::path::PathBuf) {
    library::use_pipeline_cache(dir);
}

/// Saves the pipeline cache now if anything was added (at the end of a
/// title's run: a library grown too large is rebuilt with the pipelines the
/// run used, `library::finish`).
#[cfg(windows)]
pub fn save_pipeline_cache() {
    refused::summary(true);
    library::finish();
}

#[cfg(test)]
mod tests {
    /// `GetInformationX` (slot 0x58) fails for both of its types and leaves
    /// the blob null, whatever the caller's pointer held.
    #[test]
    fn information_is_refused_with_a_null_blob() {
        type Info =
            extern "system" fn(super::This, u32, u64, *mut *mut std::ffi::c_void) -> super::HRESULT;
        // SAFETY: slot 0x58 holds `information_x`, of this signature.
        let info: Info = unsafe { std::mem::transmute(super::FUNCTIONS.0[0x58 / 8]) };
        for kind in [0, 1] {
            let mut blob = std::ptr::dangling_mut::<std::ffi::c_void>();
            assert_eq!(
                info(std::ptr::null(), kind, 0, &mut blob),
                crate::object::E_NOTIMPL
            );
            assert!(blob.is_null());
        }
        assert_eq!(
            info(std::ptr::null(), 0, 0, std::ptr::null_mut()),
            crate::object::E_NOTIMPL
        );
    }

    #[cfg(all(windows, feature = "diagnostics"))]
    #[test]
    fn skip_hashes_accepts_full_hashes_only() {
        assert!(super::parse_skip_hashes(" , ").is_empty());
        assert_eq!(
            super::parse_skip_hashes(" 0123456789ABCDEF, 0123456789abcde, xyz, 0011223344556677,"),
            ["0123456789abcdef", "0011223344556677"]
        );
    }

    use super::*;
    use crate::object::{S_OK, slot};

    /// The same container bytes under two stages are two shaders: the stage
    /// is part of the key and of the translation, so neither stage can take
    /// the other's shader.
    #[test]
    fn the_shader_table_keys_by_stage_as_well_as_bytes() {
        let bytes = b"DXBC the same container under two stages";
        let vertex = shader("vertex", bytes);
        let pixel = shader("pixel", bytes);
        assert!(!Arc::ptr_eq(&vertex, &pixel), "one entry per stage");
        assert_eq!((vertex.stage, pixel.stage), ("vertex", "pixel"));
        assert!(Arc::ptr_eq(&vertex, &shader("vertex", bytes)), "same stage, one entry");
    }

    /// The detection rule, over container bytes only: the title's program name
    /// before `_Wrapped` with its `group:` prefix and 8-hex-digit variant
    /// suffix dropped, matched against the culling chain's markers; compute
    /// and pixel stages only. Names are the fork's (`cullfirst.rs` tests) and
    /// ours (`BatchCullMeshlets` is the title's, `emit/lower.rs:8612`).
    #[test]
    fn cull_programs_are_named_in_their_containers() {
        for name in [
            "g:CS_InitDepthPyramid3x3_0123abcd",
            "CS_DepthPyramid4",
            "PS_DownsampleMinDepth",
            "CS_InitBatchCullDispatchArgs",
            "CS_BatchCullInitArgs",
            "CS_InitTotalCulledMeshlets",
            "CS_ClearCulledMeshletOffsets",
            "CS_AllocBatchCSCullOutput",
            "x:CS_BatchCullMeshlets_Prev_deadbeef",
            "CS_Tree_BatchCull",
            "CS_Visibility",
            "CS_CullMaskPass",
        ] {
            let container = format!("..{name}_Wrapped\0..");
            assert!(
                cull_container("compute", container.as_bytes()) || cull_container("pixel", container.as_bytes()),
                "{name}"
            );
        }
        for name in ["CS_LodBlend", "CS_RaytracingResolve", "PS_Visibility2", "CS_Tonemap_0123abcd"] {
            let container = format!("..{name}_Wrapped\0..");
            assert!(!cull_container("compute", container.as_bytes()), "{name}");
            assert!(!cull_container("pixel", container.as_bytes()), "{name}");
        }
        assert!(
            !cull_container("vertex", b"..CS_DepthPyramid4_Wrapped\0.."),
            "a vertex stage is never the culling chain here"
        );
        assert!(!cull_container("compute", b"no name here"), "no `_Wrapped`: nothing named");
    }

    /// `LVINUX_SKIP_PIPELINES` never names the culling chain when the switch
    /// is on: a skipped cull pipeline leaves the frame's indirect draws
    /// reading another frame's counts. With the switch off, and for a
    /// pipeline not in the chain, the list skips as before.
    #[test]
    fn the_skip_list_never_names_the_culling_chain() {
        let cull = shader("compute", b"..g:CS_InitDepthPyramid3x3_0123abcd_Wrapped\0..");
        let listed = [cull.clone()];
        let hashes = [cull.hash.clone()];
        assert_eq!(skipped(&listed, &hashes, false), Some(cull.hash.as_str()));
        assert_eq!(skipped(&listed, &hashes, true), None, "the chain is never skipped");
        assert_eq!(skipped(&listed, &[], true), None, "not on the list: drawn either way");

        let other = shader("compute", b"..CS_LodBlend_0123abcd_Wrapped\0..");
        let listed = [other.clone()];
        let hashes = [other.hash.clone()];
        assert_eq!(
            skipped(&listed, &hashes, true),
            Some(other.hash.as_str()),
            "a pipeline not in the chain is skipped as before"
        );
    }

    /// A part of a deserialize description is bounded before a slice is
    /// formed: zero is a missing part, anything past the bound a corrupt one.
    #[test]
    fn deserialize_parts_are_bounded() {
        assert!(!part_size_ok(0));
        assert!(part_size_ok(1));
        assert!(part_size_ok(MAX_DESERIALIZE_PART));
        assert!(!part_size_ok(MAX_DESERIALIZE_PART + 1));
        assert!(!part_size_ok(usize::MAX));
    }

    /// `LVINUX_SHADER_SAVE` is resolved through the asset policy: a folder in
    /// the source tree (this crate's manifest directory) is refused, one
    /// outside it is taken, and an unset variable saves nothing.
    #[test]
    fn shader_saves_go_outside_the_repository_only() {
        let inside = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        assert_eq!(super::shader_save_path(Some(inside.into_os_string())), None);
        let outside = std::env::temp_dir().join("lvinux-shader-save-test");
        assert_eq!(
            super::shader_save_path(Some(outside.clone().into_os_string())),
            Some(outside)
        );
        assert_eq!(super::shader_save_path(None), None, "unset saves nothing");
    }

    #[cfg(windows)]
    fn program(words: &[u32]) -> lvinux_shader::NativeProgram {
        lvinux_shader::NativeProgram {
            stage: lvinux_shader::HwStage::Cs,
            wave64: false,
            vgprs: 0,
            layout: Vec::new(),
            used: Vec::new(),
            io: lvinux_shader::native::StageIo::None,
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        }
    }

    /// The two store answers come from one decode of each program, and keep
    /// the conservative answers for empty and undecodable code.
    #[cfg(windows)]
    #[test]
    fn store_classification_keeps_both_kinds() {
        const ENDPGM: u32 = 0xBF81_0000;
        let classification = |words: &[u32]| classify_stores(&program(words));
        assert_eq!(classification(&[ENDPGM]), (false, false));
        assert_eq!(
            classification(&[0xE070_0000, 0, ENDPGM]),
            (true, false),
            "buffer_store_dword"
        );
        assert_eq!(
            classification(&[0xDC70_0000, 0, ENDPGM]),
            (true, true),
            "flat_store_dword"
        );
        assert_eq!(
            classification(&[0xDC70_8000, 0, ENDPGM]),
            (true, true),
            "global_store_dword"
        );
        assert_eq!(
            classification(&[0xDC70_4000, 0, ENDPGM]),
            (false, false),
            "scratch_store_dword"
        );

        assert_eq!(store_kinds(&[]), (true, true));
        assert_eq!(
            store_kinds(&[
                program(&[0xE070_0000, 0, ENDPGM]),
                program(&[ENDPGM]),
                program(&[0xDC70_0000, 0, ENDPGM]),
            ]),
            (true, true)
        );
        let mut undecodable = program(&[ENDPGM]);
        undecodable.code.push(0);
        assert_eq!(store_kinds(&[undecodable]), (true, true));
    }

    /// The parts of a `LVINUX_DUMP_PSO` file: the 128-byte description, then
    /// each (address, size, bytes).
    fn dumped_parts(file: &[u8]) -> Vec<&[u8]> {
        let (mut parts, mut at) = (Vec::new(), 128);
        while at + 16 <= file.len() {
            let size = u64::from_le_bytes(file[at + 8..at + 16].try_into().unwrap()) as usize;
            parts.push(&file[at + 16..at + 16 + size]);
            at += 16 + size;
        }
        parts
    }

    /// The four parts of a program that does nothing (`s_endpgm`, one thread
    /// to a group), made by hand, go into a container that reads back as one
    /// compute program of that code.
    #[test]
    fn loose_parts_make_a_container_that_reads_back() {
        let code = 0xBF81_0000u32.to_le_bytes();
        // Registers (0x1c bytes): thread-group size 1 x 1 x 1 at +0x0c, flags at +0x12.
        let mut packet = vec![0u8; 0x1c];
        for axis in 0..3 {
            packet[0x0c + 2 * axis] = 1;
        }
        let hash = [0u8; 0x14];
        // Metadata: the header (0x403, its size less 0x14, code dwords, 0, 0x40, first
        // user data dword, no 0x41 record), then the 0x43 record that ends it.
        let mut meta = vec![0u8; 0x18 + 32];
        meta[0..4].copy_from_slice(&0x403u32.to_le_bytes());
        let size = meta.len() as u32 - 0x14;
        meta[4..8].copy_from_slice(&size.to_le_bytes());
        meta[8..12].copy_from_slice(&1u32.to_le_bytes());
        meta[20] = 0x40;
        meta[0x18] = 0x43;
        let container = fspx_container(&[(0, &packet), (1, &hash), (6, &code), (7, &meta)]);
        let c = lvinux_shader::Container::parse(&container).expect("a container");
        let part = c.part(lvinux_shader::FourCC::ACCC).expect("the ACCC part");
        let programs = lvinux_shader::native_programs(part.data).expect("reads as native programs");
        let [program] = programs.as_slice() else { panic!("{} programs", programs.len()) };
        assert_eq!(program.stage, lvinux_shader::HwStage::Cs);
        assert_eq!(program.code, code);
        // The same parts give the same container; another code another one.
        let again = fspx_container(&[(0, &packet), (1, &hash), (6, &code), (7, &meta)]);
        assert_eq!(container, again);
        let other = fspx_container(&[(0, &packet), (1, &hash), (6, &[0u8; 4]), (7, &meta)]);
        assert_ne!(container, other);
    }

    /// `LVINUX_TEST_PSO_DIR=<dir>` of `LVINUX_DUMP_PSO` files: every
    /// `0x218-*.bin` goes into a container, which has to read as a compute
    /// program and translate.
    #[test]
    #[ignore = "needs LVINUX_TEST_PSO_DIR"]
    fn loose_compute_dumps_translate() {
        let Some(dir) = std::env::var_os("LVINUX_TEST_PSO_DIR") else { return };
        // A host with 32 lanes in a wave, as the run's GPU says.
        lvinux_shader::emit::set_host_max_wave(32);
        let (mut seen, mut read, mut translated) = (0, 0, 0);
        let mut errors = std::collections::BTreeMap::<String, u32>::new();
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            if !entry.file_name().to_string_lossy().starts_with("0x218-") {
                continue;
            }
            let file = std::fs::read(entry.path()).unwrap();
            let parts = dumped_parts(&file);
            let [packet, hash, code, meta, ..] = parts.as_slice() else { continue };
            seen += 1;
            let container = fspx_container(&[(0, packet), (1, hash), (6, code), (7, meta)]);
            let c = lvinux_shader::Container::parse(&container).unwrap();
            let part = c.part(lvinux_shader::FourCC::ACCC).unwrap();
            match lvinux_shader::native_programs(part.data) {
                Ok(programs) if programs.len() == 1 => read += 1,
                other => {
                    *errors.entry(format!("read: {:?}", other.err())).or_default() += 1;
                    continue;
                }
            }
            match lvinux_shader::emit::translate(&container) {
                Ok(_) => translated += 1,
                Err(e) => *errors.entry(format!("translate: {e}")).or_default() += 1,
            }
        }
        eprintln!("{seen} dumps, {read} read, {translated} translated");
        for (what, n) in &errors {
            eprintln!("  {n:4} {what}");
        }
        assert!(seen > 0 && read == seen, "{seen} dumps, {read} read");
    }

    fn shaders(p: This) -> Vec<(&'static str, Vec<u8>)> {
        pipeline(p)
            .shaders
            .iter()
            .map(|s| (s.stage, s.container.clone()))
            .collect()
    }

    /// A compute pipeline's serialized parts, made up: an 8x4x2 group of
    /// wave32 lanes, two code dwords, no resources (the metadata's records
    /// end at once with the hash record).
    fn compute_parts() -> [Vec<u8>; 4] {
        let mut packet = vec![0u8; 0x1c];
        for (i, n) in [8u16, 4, 2].into_iter().enumerate() {
            packet[0x0c + 2 * i..0x0e + 2 * i].copy_from_slice(&n.to_le_bytes());
        }
        packet[0x12..0x14].copy_from_slice(&(1u16 << 4).to_le_bytes());
        packet[0x14..0x18].copy_from_slice(&3u32.to_le_bytes());
        packet[0x18..0x1c].copy_from_slice(&0x90u32.to_le_bytes());
        let metadata = vec![7u8; 20];
        let code = [0xbf81_0000u32, 0xbf81_0000]
            .iter()
            .flat_map(|w| w.to_le_bytes())
            .collect::<Vec<u8>>();
        let mut code_metadata = vec![0u8; 0x18 + 32];
        code_metadata[0..4].copy_from_slice(&0x403u32.to_le_bytes());
        code_metadata[4..8].copy_from_slice(&((0x18 + 32 - 0x14) as u32).to_le_bytes());
        code_metadata[8..12].copy_from_slice(&2u32.to_le_bytes());
        code_metadata[0x18] = 0x43;
        [packet, metadata, code, code_metadata]
    }

    /// The parts come back as the compiler's own containers carry them: the
    /// translator's reader finds the same program in them.
    #[test]
    fn serialized_compute_parts_read_as_a_shader_container() {
        let parts = compute_parts();
        let container = fspx_container_parts([&parts[0], &parts[1], &parts[2], &parts[3]]);
        let c = lvinux_shader::Container::parse(&container).unwrap();
        assert_eq!(c.parts.len(), 1);
        let accc = c.part(lvinux_shader::FourCC::ACCC).unwrap();
        let programs = lvinux_shader::native_programs(accc.data).unwrap();
        assert_eq!(programs.len(), 1);
        let p = &programs[0];
        assert!(!p.wave64);
        assert_eq!(p.vgprs, 32);
        assert_eq!(p.code, parts[2]);
        match &p.io {
            lvinux_shader::native::StageIo::Cs(cs) => {
                assert_eq!(cs.threads, [8, 4, 2]);
                assert_eq!(cs.rsrc2, 0x90);
            }
            other => panic!("not a compute program: {other:?}"),
        }
    }

    /// `DeserializeComputePipelineStateX` makes a pipeline of that container;
    /// one with a part missing or a program that does not read fails with
    /// `out` null.
    #[test]
    fn serialized_compute_pipelines_load() {
        let parts = compute_parts();
        let stage = |code: &[u8], meta: &[u8]| DeserializedStage {
            code: code.as_ptr(),
            code_size: code.len(),
            metadata: meta.as_ptr(),
            metadata_size: meta.len(),
        };
        let desc = |cs| DeserializeCompute {
            root: std::ptr::null(),
            packet: parts[0].as_ptr(),
            packet_size: parts[0].len(),
            metadata: parts[1].as_ptr(),
            metadata_size: parts[1].len(),
            cs,
        };
        let mut p = std::ptr::dangling();
        let whole = desc(stage(&parts[2], &parts[3]));
        assert_eq!(
            load_compute(&whole, &PIPELINE_IIDS[0], &mut p),
            S_OK
        );
        let expected = fspx_container_parts([&parts[0], &parts[1], &parts[2], &parts[3]]);
        assert_eq!(shaders(p), [("compute", expected)]);
        assert_eq!(slot::<extern "system" fn(This) -> u32>(p, 0x10)(p), 0);

        let mut q = std::ptr::dangling();
        let no_code = desc(stage(&[], &parts[3]));
        assert_eq!(
            load_compute(&no_code, &PIPELINE_IIDS[0], &mut q),
            E_INVALIDARG
        );
        assert!(q.is_null());
        // The code's size disagrees with its metadata.
        let short = desc(stage(&parts[2][..4], &parts[3]));
        let mut r = std::ptr::dangling();
        assert_eq!(
            load_compute(&short, &PIPELINE_IIDS[0], &mut r),
            E_INVALIDARG
        );
        assert!(r.is_null());
    }

    /// Every `FSPX` blob in the title's FidelityFX upscaler, taken apart
    /// into the parts a deserialize description holds and put back with
    /// [`fspx_container`], reads as the same program as the blob itself.
    /// `LVINUX_FFX_DLL` names the DLL (`amd_fidelityfx_upscaler_xbox.dll`).
    #[test]
    #[ignore = "needs the title's FidelityFX upscaler: set LVINUX_FFX_DLL"]
    fn the_upscalers_serialized_pipelines_read_back() {
        let path = std::env::var_os("LVINUX_FFX_DLL").expect("LVINUX_FFX_DLL");
        let image = std::fs::read(path).unwrap();
        let le32 =
            |b: &[u8], at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize;
        let mut checked = 0;
        let mut at = 0;
        while let Some(found) = image[at..].windows(4).position(|w| w == b"FSPX") {
            let start = at + found;
            at = start + 4;
            let Some(blob) = image.get(start..start + le32(&image, start + 12)) else {
                continue;
            };
            let part = |kind: usize| {
                (0..le32(blob, 8))
                    .map(|i| 16 + 16 * i)
                    .find(|&e| le32(blob, e) == kind)
                    .map(|e| {
                        let (offset, size) = (le32(blob, e + 4), le32(blob, e + 8));
                        &blob[offset..offset + size]
                    })
            };
            let (Some(packet), Some(metadata), Some(code), Some(meta)) =
                (part(0), part(1), part(6), part(7))
            else {
                continue;
            };
            let original = lvinux_shader::native::fspx_program(blob).unwrap();
            let container = fspx_container_parts([packet, metadata, code, meta]);
            let back = lvinux_shader::native::fspx_program(&container[0x2c..]).unwrap();
            assert_eq!(
                format!("{back:?}"),
                format!("{original:?}"),
                "blob at {start:#x}"
            );
            checked += 1;
        }
        assert!(checked > 0, "no FSPX blob found");
        println!("{checked} serialized pipelines read back");
    }

    #[test]
    fn pipelines_keep_their_shaders() {
        let (vs, ps) = ([1u8, 2, 3], [4u8; 5]);
        let none = || Bytecode {
            code: std::ptr::null(),
            size: 0,
        };
        let desc = GraphicsHead {
            root: std::ptr::null(),
            stages: [
                Bytecode {
                    code: vs.as_ptr(),
                    size: vs.len(),
                },
                Bytecode {
                    code: ps.as_ptr(),
                    size: ps.len(),
                },
                none(),
                none(),
                none(),
            ],
        };
        let mut p = std::ptr::null();
        assert_eq!(
            create_graphics(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut p),
            S_OK
        );
        assert_eq!(
            shaders(p),
            [("vertex", vs.to_vec()), ("pixel", ps.to_vec())]
        );
        // A second pipeline with the same pixel shader shares its container.
        let mut q = std::ptr::null();
        create_graphics(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut q);
        assert!(Arc::ptr_eq(
            &pipeline(p).shaders[1],
            &pipeline(q).shaders[1]
        ));
        assert_eq!(slot::<extern "system" fn(This) -> u32>(p, 0x10)(p), 0);
    }

    /// The stream layout the title builds (title+0x86f090): root
    /// signature, five shader slots (the first a mesh shader), blend, sample
    /// mask, rasterizer, depth-stencil 1, sample description, input layout,
    /// topology, render target and depth formats: 0x2b0 bytes.
    #[test]
    fn streams_yield_their_shaders() {
        let (ms, ps) = ([9u8; 7], [4u8; 5]);
        let mut stream = vec![0u8; 0x2b0];
        let mut put = |at: usize, v: u64| stream[at..at + 8].copy_from_slice(&v.to_le_bytes());
        for (at, kind) in [
            (0x10, 24),
            (0x28, 2),
            (0x40, 3),
            (0x58, 4),
            (0x70, 5),
            (0x88, 8),
            (0x1d8, 9),
            (0x1e0, 10),
            (0x210, 21),
            (0x250, 17),
            (0x260, 12),
            (0x278, 14),
            (0x280, 15),
            (0x2a8, 16),
        ] {
            put(at, kind);
        }
        put(0x18, ms.as_ptr() as u64);
        put(0x20, ms.len() as u64);
        put(0x30, ps.as_ptr() as u64);
        put(0x38, ps.len() as u64);
        // Topology type 3 (triangles), one render target of format 28.
        put(0x278, 14 | 3 << 32);
        put(0x280, 15 | 28 << 32);
        put(0x2a0, 1 << 32);
        let desc = StreamDesc {
            size: stream.len(),
            stream: stream.as_ptr(),
        };
        let mut p = std::ptr::null();
        let hr = create_stream(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut p);
        assert_eq!(hr, S_OK);
        assert_eq!(shaders(p), [("mesh", ms.to_vec()), ("pixel", ps.to_vec())]);
        #[cfg(windows)]
        {
            let g = pipeline(p).host.graphics.as_deref().unwrap();
            assert_eq!(g.topology.0, 3);
            assert_eq!(
                (g.targets.NumRenderTargets, g.targets.RTFormats[0].0),
                (1, 28)
            );
        }
    }

    /// A compute pipeline created through the stream API carries a graphics
    /// description (a defaulted one, handed out for every stream), and the
    /// census must still name it compute with its shader hash: the old proxy
    /// `graphics.is_none()` called it a draw and returned before the hash.
    #[cfg(windows)]
    #[test]
    fn a_stream_compute_pipeline_is_named_by_the_census() {
        let cs = b"a compute container the census names";
        let mut stream = [0u8; 24];
        stream[0..4].copy_from_slice(&6u32.to_le_bytes());
        stream[8..16].copy_from_slice(&(cs.as_ptr() as usize).to_le_bytes());
        stream[16..24].copy_from_slice(&cs.len().to_le_bytes());
        let desc = StreamDesc {
            size: stream.len(),
            stream: stream.as_ptr(),
        };
        let mut p = std::ptr::null();
        assert_eq!(
            create_stream(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut p),
            S_OK
        );
        assert!(
            pipeline(p).host.graphics.is_some(),
            "every stream hands out a graphics description"
        );
        let identity = census_identity(p).expect("a pipeline");
        assert!(identity.compute, "compute by its shader list, not its graphics description");
        let hash = shader("compute", cs).hash.clone();
        assert_eq!(
            census_details(p).shaders,
            vec![("compute".to_owned(), hash)],
            "the census names it with its shader hash"
        );
        assert_eq!(release(p), 0);
    }
}

#[cfg(test)]
mod safety_tests {
    use super::*;
    use crate::object::{S_OK, slot};

    struct PipelineGuard(This);
    impl PipelineGuard {
        fn release_now(&mut self) -> u32 {
            let ptr = std::mem::replace(&mut self.0, std::ptr::null());
            if ptr.is_null() {
                0
            } else {
                slot::<extern "system" fn(This) -> u32>(ptr, 0x10)(ptr)
            }
        }
    }
    impl Drop for PipelineGuard {
        fn drop(&mut self) {
            let _ = self.release_now();
        }
    }

    fn shaders(p: This) -> Vec<(&'static str, Vec<u8>)> {
        pipeline(p)
            .shaders
            .iter()
            .map(|s| (s.stage, s.container.clone()))
            .collect()
    }

    #[test]
    fn unaligned_stream_yields_its_shaders() {
        let vs = [1u8, 2, 3, 4];
        let mut backing = [0u64; 5];
        // SAFETY: `backing` is 40 contiguous bytes; slicing at +1 leaves 39
        // bytes and guarantees non-8-byte alignment.
        let bytes = unsafe {
            std::slice::from_raw_parts_mut(backing.as_mut_ptr().cast::<u8>(), size_of_val(&backing))
        };
        let stream = &mut bytes[1..25];
        assert_ne!(stream.as_ptr() as usize % 8, 0);
        stream[0..4].copy_from_slice(&1u32.to_le_bytes());
        stream[8..16].copy_from_slice(&(vs.as_ptr() as usize).to_le_bytes());
        stream[16..24].copy_from_slice(&vs.len().to_le_bytes());

        let desc = StreamDesc {
            size: stream.len(),
            stream: stream.as_ptr(),
        };
        let mut raw = std::ptr::null();
        assert_eq!(
            create_stream(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut raw),
            S_OK
        );
        let mut p = PipelineGuard(raw);
        assert_eq!(shaders(p.0), [("vertex", vs.to_vec())]);
        assert_eq!(p.release_now(), 0);
    }

    #[test]
    fn truncated_shader_subobject_does_not_read_past_stream() {
        let mut stream = [0u8; 16];
        stream[0..4].copy_from_slice(&1u32.to_le_bytes());
        let desc = StreamDesc {
            size: stream.len(),
            stream: stream.as_ptr(),
        };
        let mut raw = std::ptr::null();
        assert_eq!(
            create_stream(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut raw),
            S_OK
        );
        let mut p = PipelineGuard(raw);
        assert!(shaders(p.0).is_empty());
        assert_eq!(p.release_now(), 0);
    }

    /// A pipeline with no prewarmed variant leaves its masked cell unset, so
    /// the first masked draw makes the variant; `Some(None)` would send every
    /// masked draw to the plain shader instead.
    #[cfg(windows)]
    #[test]
    fn a_pipeline_without_a_prewarmed_variant_leaves_its_masked_cell_unset() {
        assert!(super::masked_cell(None).get().is_none(), "unset, not Some(None)");
        let variant = std::sync::Arc::new(super::make::Pending::new(Vec::new(), None));
        let cell = super::masked_cell(Some(std::sync::Arc::clone(&variant)));
        assert!(
            matches!(cell.get(), Some(Some(kept)) if std::sync::Arc::ptr_eq(kept, &variant)),
            "a prewarmed variant fills the cell"
        );
    }

    /// A base left out on purpose (`make::Pending::left_out`) never has its
    /// masked twin made at its first sample-mask draw either: the guard in
    /// [`host_pipeline_masked`] returns before the cell is filled, so it stays
    /// unset, not `Some(None)` and not `Some(Some(_))`. Without the guard the
    /// draw would create the variant the prewarm refuses to make
    /// (`make::quad_variant_on`) for a base that is never made.
    #[cfg(windows)]
    #[test]
    fn a_left_out_pipeline_makes_no_masked_variant_on_a_masked_draw() {
        // The default leave-out: a compute shader that shades ray-tracing
        // hits while the structure builder is off (no such ambient switch
        // here, so `left_out` names it).
        let shaders = vec![
            super::shader("compute", b"left-out test: CS_RaytracingResolve"),
            super::shader("pixel", b"left-out test pixel"),
        ];
        let host = std::sync::Arc::new(super::make::Pending::new(shaders.clone(), None));
        assert!(
            host.left_out_reason().is_some(),
            "the ray-tracing resolve leaves this base out"
        );
        let p = Box::new(super::Pipeline {
            object: super::Object::new(&super::FUNCTIONS),
            packet: [0; 8],
            shaders,
            bound: std::sync::atomic::AtomicBool::new(false),
            host,
            masked: super::masked_cell(None),
            builder: false,
            trace_creation: 0,
        });
        let this: super::This = std::ptr::from_ref(&*p).cast::<super::Object>();
        assert!(
            super::host_pipeline_masked(this).is_none(),
            "a base left out has no masked pipeline"
        );
        assert!(
            p.masked.get().is_none(),
            "and its first masked draw leaves the cell unset, not Some(None)"
        );
    }
}
